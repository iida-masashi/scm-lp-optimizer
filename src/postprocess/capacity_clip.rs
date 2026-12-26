//! Clip lot-rounded production down to line / location capacity (`solver_base._clip_by_capacity`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::lp_model::carryover::setup_capacity;
use crate::lp_model::soft::units_per_capacity;
use crate::lookups::round_down_to_lot;
use crate::lp_model::{FormulatedLp, LpModel};

use super::makers::{made, set_made};
use super::PairWeekKey;

/// `(location, line, week) -> quantity already loaded`, so spillover sees what is left.
type LineLoad = HashMap<(String, String, usize), f64>;

/// How the LP solution uses capacity other than the regular one of the primary line.
#[derive(Default)]
pub(super) struct LpUse {
    /// Overtime the integer plan may use per line (and per location, with an empty line): up to the
    /// maximum where the LP uses any, so that rounding up to a lot fits, and none where the LP found
    /// it too expensive.
    overtime: HashMap<(String, String, usize), f64>,
    /// Good units per pair and week on each alternate line.
    alternate: HashMap<PairWeekKey, Vec<(String, f64)>>,
    /// With demand classes: what the LP makes on the primary line, in whole lots. It is kept for each
    /// item before rounding surplus gets capacity, so that the priorities survive rounding.
    keep: HashMap<PairWeekKey, i64>,
    /// What setups take from lines with `setup_carryover`.
    setups: HashMap<(String, String, usize), f64>,
}

/// The solver keeps to a capacity up to its tolerance.
const SETUP_SLACK: f64 = 1e-5;

impl LpUse {
    pub(super) fn new(x: &[f64], lp: Option<&FormulatedLp>, model: &LpModel) -> Self {
        /// Stands for "no maximum"; small enough to add up and convert to `i64`.
        const NO_MAX: f64 = 1e12;
        let mut out = Self::default();
        let Some(lp) = lp.filter(|_| !model.legacy) else { return out };
        for ((loc, line, t), &col) in &lp.soft.overtime {
            if x[col] <= model.zero_tol {
                continue;
            }
            let max = lp.bounds[col].1.min(NO_MAX);
            let key = (loc.clone(), line.clone());
            let time_based = lp.line_mode.get(&key).is_some_and(|m| m.0);
            *out.overtime.entry((loc.clone(), String::new(), *t)).or_insert(0.0) +=
                max * units_per_capacity(model, &key, time_based);
            out.overtime.insert((loc.clone(), line.clone(), *t), max);
        }
        if let Some(base) = lp.pa_base {
            for (e, edge) in model.alt_line_edges.iter().enumerate() {
                for t in 0..model.t_len {
                    let qty = model.plan_value(x[base + e * model.t_len + t]);
                    if qty > 0.0 {
                        out.alternate.entry((edge.p, t)).or_default().push((edge.alt_line.clone(), qty));
                    }
                }
            }
        }
        if !model.demand_model.segments.is_empty() {
            for p in model.all_makers() {
                for t in 0..model.t_len {
                    let elsewhere: f64 = out.alternate.get(&(p, t)).into_iter().flatten().map(|a| a.1).sum();
                    let (moq, lot) = model.production_lots(p, t);
                    let made = model.maker_terms(p, t).into_iter().map(|(col, v)| v * x[col]).sum::<f64>() - elsewhere;
                    out.keep.insert((p, t), round_down_to_lot(made, moq, lot, 1e-2));
                }
            }
        }
        for line in &model.carryover.lines {
            for t in 0..model.t_len.min(model.discrete.setups) {
                let started = lp.carryover.iter().filter(|c| {
                    line.pairs.contains(&c.p) && !model.protected_p.contains(&(c.p, t)) && x[c.start[t]] > 0.5
                });
                let taken = started.map(|c| setup_capacity(model, &lp.line_mode, line, c.p)).sum();
                out.setups.insert((line.location.clone(), line.line.clone(), t), taken);
            }
        }
        out
    }

    /// `capacity` left for production after the setups of the solver's solution.
    fn after_setups(&self, loc: &str, line: &str, t: usize, capacity: f64) -> f64 {
        match self.setups.get(&(loc.to_string(), line.to_string(), t)) {
            Some(taken) => (capacity - taken + SETUP_SLACK).max(0.0),
            None => capacity,
        }
    }
}

/// Clip rounded production DOWN to respect per-line / per-location capacity.
///
/// Mirrors openSCM: firmed (protected) cells keep their quantity and consume capacity first,
/// the rest is allocated by descending margin, and alternate-line spillover
/// (`line_eligibility`) may absorb the part of a SKU's production that no longer fits.
pub fn clip_by_capacity(prod_raw: &mut HashMap<PairWeekKey, i64>, model: &LpModel) {
    clip_with_lp_use(prod_raw, model, &LpUse::default());
}

pub(super) fn clip_with_lp_use(prod_raw: &mut HashMap<PairWeekKey, i64>, model: &LpModel, lp_use: &LpUse) {
    let extra = |loc: &str, line: &str, t: usize| {
        lp_use.overtime.get(&(loc.to_string(), line.to_string(), t)).copied().unwrap_or(0.0)
    };
    let mut line_pairs: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    let mut loc_producible: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut loc_has_unassigned: BTreeSet<String> = BTreeSet::new();

    for p in model.all_makers() {
        let pair = &model.all_pairs[model.maker_pair(p)];
        loc_producible.entry(pair.location.clone()).or_default().push(p);
        if let Some(line) = model.maker_line(p) {
            line_pairs
                .entry((pair.location.clone(), line.clone()))
                .or_default()
                .push(p);
        } else {
            loc_has_unassigned.insert(pair.location.clone());
        }
    }

    let mut load: LineLoad = HashMap::new();

    for ((loc, line), pairs) in &line_pairs {
        if model.line_is_time_based(loc, line, pairs) {
            let group = Group { loc, line, pairs };
            clip_group(model, prod_raw, &mut load, &group, &Mode::Hours, lp_use);
        } else if model.lookups.line_capacity.contains_key(&(loc.clone(), line.clone())) {
            let cap = |t: usize| lp_use.after_setups(loc, line, t, model.line_cap_at(loc, line, t) + extra(loc, line, t)) as i64;
            let group = Group { loc, line, pairs };
            clip_group(model, prod_raw, &mut load, &group, &Mode::Quantity(&cap), lp_use);
        }
    }

    // Location capacity covers every producible pair of a location that has an unassigned pair.
    for loc in &loc_has_unassigned {
        if !model.lookups.location_capacity.contains_key(loc) {
            continue;
        }
        let cap = |t: usize| (model.loc_cap_at(loc, t) + extra(loc, "", t)) as i64;
        let group = Group { loc, line: "", pairs: &loc_producible[loc] };
        clip_group(model, prod_raw, &mut load, &group, &Mode::Quantity(&cap), lp_use);
    }
}

/// Makers sharing one capacity (a line, or a location when `line` is empty).
struct Group<'a> {
    loc: &'a str,
    line: &'a str,
    pairs: &'a [usize],
}

/// How a group's capacity is measured.
enum Mode<'a> {
    /// Units per week; capacity already loaded by spillover from other SKUs counts against it.
    Quantity(&'a dyn Fn(usize) -> i64),
    /// Line hours per week.
    Hours,
}

/// Capacity left in one week while allocating it.
#[derive(Clone)]
enum Remaining<'a> {
    Quantity(f64),
    /// `per_unit` = hours per good unit.
    Hours { hours: f64, per_unit: &'a HashMap<usize, f64> },
}

impl Remaining<'_> {
    /// Whole units of pair `p` that still fit.
    fn fits(&self, p: usize) -> i64 {
        match self {
            Remaining::Quantity(q) => (q + 1e-6).floor() as i64,
            Remaining::Hours { hours, per_unit } => {
                if *hours > 0.0 {
                    ((hours / per_unit[&p]) + 1e-9).floor() as i64
                } else {
                    0
                }
            }
        }
    }

    fn consume(&mut self, p: usize, qty: f64) {
        match self {
            Remaining::Quantity(q) => *q -= qty,
            Remaining::Hours { hours, per_unit } => *hours -= qty * per_unit[&p],
        }
    }
}

fn clip_group(
    model: &LpModel,
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    load: &mut LineLoad,
    group: &Group<'_>,
    mode: &Mode<'_>,
    lp_use: &LpUse,
) {
    let pairs = group.pairs;
    let has_alt = pairs.iter().any(|&p| eligible_lines(model, p).is_some());
    for t in 0..model.t_len {
        let qty_of = |prod_raw: &HashMap<PairWeekKey, i64>, p: usize| made(model, prod_raw, p, t);
        let ukey = (group.loc.to_string(), group.line.to_string(), t);
        let total: i64 = pairs.iter().map(|&p| qty_of(prod_raw, p)).sum();
        let is_fixed = |p: &usize| model.production_is_firm(*p, t);
        let fixed_qty: i64 = pairs.iter().filter(|p| is_fixed(p)).map(|&p| qty_of(prod_raw, p)).sum();

        let per_unit: HashMap<usize, f64> = match mode {
            Mode::Quantity(_) => HashMap::new(),
            Mode::Hours => pairs.iter().map(|&p| (p, model.hours_per_unit(p, t).unwrap_or(1.0))).collect(),
        };
        let mut remaining = match mode {
            Mode::Quantity(cap_for_t) => {
                let cap_w = cap_for_t(t);
                let used_now = load.get(&ukey).copied().unwrap_or(0.0);
                if (total as f64) + used_now <= cap_w as f64 {
                    *load.entry(ukey).or_insert(0.0) += total as f64;
                    continue;
                }
                *load.entry(ukey.clone()).or_insert(0.0) += fixed_qty as f64;
                Remaining::Quantity((cap_w as f64 - load[&ukey]).max(0.0).floor())
            }
            Mode::Hours => {
                let avail = model.line_hours_at(group.loc, group.line, t) + lp_use.overtime.get(&ukey).copied().unwrap_or(0.0);
                let avail = lp_use.after_setups(group.loc, group.line, t, avail);
                let hours_of = |p: usize| (qty_of(prod_raw, p) as f64) * per_unit[&p];
                let total_hours: f64 = pairs.iter().map(|&p| hours_of(p)).sum();
                if total_hours <= avail + 1e-9 {
                    *load.entry(ukey).or_insert(0.0) += total as f64;
                    continue;
                }
                let fixed_hours: f64 = pairs.iter().filter(|p| is_fixed(p)).map(|&p| hours_of(p)).sum();
                *load.entry(ukey.clone()).or_insert(0.0) += fixed_qty as f64;
                Remaining::Hours { hours: avail - fixed_hours, per_unit: &per_unit }
            }
        };

        let queue: Vec<usize> =
            sort_pairs_by_margin(model, prod_raw, pairs, t).into_iter().filter(|p| !is_fixed(p)).collect();
        let keep = |p: usize| lp_use.keep.get(&(p, t)).copied().unwrap_or(0);
        for (i, &p) in queue.iter().enumerate() {
            let cur = qty_of(prod_raw, p);
            if cur == 0 {
                continue;
            }
            let (moq, lot) = lot_info_of(model, p, t);
            let mut free = remaining.clone();
            queue[i + 1..].iter().for_each(|&q| free.consume(q, keep(q).min(qty_of(prod_raw, q)) as f64));
            let fits = free.fits(p).max(keep(p).min(remaining.fits(p)));
            let alt_extra = if has_alt { alt_eff_cap(model, load, p, group.line, t, lp_use) as i64 } else { 0 };
            let clipped = clip_with_lot_and_moq(cur, fits + alt_extra, moq, lot);
            set_made(model, prod_raw, p, t, clipped);
            // What the LP makes on alternate lines stays there, so the primary line keeps its room for
            // the items that have no other.
            let planned = if has_alt { consume_planned_alt(model, load, p, t, clipped as f64, lp_use) } else { 0.0 };
            let on_primary = (clipped as f64 - planned).min(fits as f64);
            remaining.consume(p, on_primary);
            *load.entry(ukey.clone()).or_insert(0.0) += on_primary;
            let spill = clipped as f64 - planned - on_primary;
            if spill > 0.0 && has_alt {
                consume_alt_cap(model, load, p, group.line, t, spill, lp_use);
            }
        }
    }
}

/// Largest quantity `<= cur` that fits in `cap` whole lots and respects the MOQ (else 0).
fn clip_with_lot_and_moq(cur: i64, cap: i64, moq: i64, lot: i64) -> i64 {
    let allowed = (cap / lot) * lot;
    let mut clipped = if allowed <= 0 { 0 } else { cur.min(allowed) };
    if clipped > 0 && clipped < moq {
        clipped = 0;
    }
    clipped
}

fn lot_info_of(model: &LpModel, p: usize, t: usize) -> (i64, i64) {
    let (moq, lot) = model.production_lots(p, t);
    (moq, lot.max(1))
}

fn eligible_lines(model: &LpModel, p: usize) -> Option<&Vec<(String, f64)>> {
    // Only the standard recipe has alternate lines.
    (p < model.n).then(|| model.lookups.line_eligibility_map.get(&model.key(p))).flatten()
}

/// Descending margin, then descending quantity, then pair index.
fn sort_pairs_by_margin(
    model: &LpModel,
    prod_raw: &HashMap<PairWeekKey, i64>,
    pairs: &[usize],
    t: usize,
) -> Vec<usize> {
    let margin = |p: usize| -> f64 {
        model.lookups.margin_map.get(&model.key(model.maker_pair(p))).copied().unwrap_or(0.0) - model.recipe_extra(p)
    };
    let mut ordered: Vec<usize> = pairs.to_vec();
    ordered.sort_by(|&pa, &pb| {
        let (qa, qb) = (made(model, prod_raw, pa, t), made(model, prod_raw, pb, t));
        margin(pb)
            .partial_cmp(&margin(pa))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| qb.cmp(&qa))
            .then_with(|| pa.cmp(&pb))
    });
    ordered
}

/// Good units pair `p` could still make on its alternate lines in week `t`.
fn alt_eff_cap(model: &LpModel, load: &LineLoad, p: usize, primary: &str, t: usize, lp_use: &LpUse) -> f64 {
    let loc = &model.all_pairs[p].location;
    let mut extra = 0.0;
    for (al, eff) in eligible_lines(model, p).into_iter().flatten() {
        if al == primary {
            continue;
        }
        let u = load.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        let ot = lp_use.overtime.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        extra += (model.line_cap_at(loc, al, t) + ot - u).max(0.0) * eff;
    }
    extra
}

/// Load up to `made` good units of pair `p` onto its alternate lines as in the LP solution. Returns
/// the units loaded.
fn consume_planned_alt(model: &LpModel, load: &mut LineLoad, p: usize, t: usize, made: f64, lp_use: &LpUse) -> f64 {
    let loc = &model.all_pairs[p].location;
    let mut done = 0.0;
    for (line, qty) in lp_use.alternate.get(&(p, t)).into_iter().flatten() {
        let eff = eligible_lines(model, p).into_iter().flatten().find(|l| &l.0 == line).map_or(1.0, |l| l.1);
        let key = (loc.clone(), line.clone(), t);
        let room = model.line_cap_at(loc, line, t) + lp_use.overtime.get(&key).copied().unwrap_or(0.0)
            - load.get(&key).copied().unwrap_or(0.0);
        let take = qty.min(made - done).min(room.max(0.0) * eff);
        if take > 0.0 {
            *load.entry(key).or_insert(0.0) += take / eff;
            done += take;
        }
    }
    done
}

/// Load `spill` good units of pair `p` onto its alternate lines, most efficient first.
fn consume_alt_cap(
    model: &LpModel,
    load: &mut LineLoad,
    p: usize,
    primary: &str,
    t: usize,
    spill: f64,
    lp_use: &LpUse,
) {
    let loc = &model.all_pairs[p].location;
    let mut rem = spill;
    for (al, eff) in eligible_lines(model, p).into_iter().flatten() {
        if al == primary || rem <= 0.0 {
            continue;
        }
        let u = load.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        let ot = lp_use.overtime.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        let rem_al = (model.line_cap_at(loc, al, t) + ot - u).max(0.0);
        let take = rem.min(rem_al * eff);
        if take > 0.0 {
            *load.entry((loc.clone(), al.clone(), t)).or_insert(0.0) += take / eff;
            rem -= take;
        }
    }
}
