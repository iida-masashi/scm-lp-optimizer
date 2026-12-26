//! Clip lot-rounded production down to line / location capacity (`solver_base._clip_by_capacity`).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::lp_model::carryover::setup_capacity;
use crate::lp_model::soft::units_per_capacity;
use crate::lookups::round_down_to_lot;
use crate::lp_model::{FormulatedLp, LpModel};

use super::makers::{made, set_made};
use super::PairWeekKey;

/// What the lines already have to do, so spillover sees what is left.
#[derive(Default)]
struct LineLoad {
    /// Units per `(location, line, week)`, setups included.
    units: HashMap<(String, String, usize), f64>,
    /// Hours on the lines in [`LpUse::by_hours`].
    hours: HashMap<(String, String, usize), f64>,
    /// Setups on alternate lines (`(edge, week)`) that `units` includes.
    set_up: HashSet<PairWeekKey>,
    /// Good units per `(edge, week)` on alternate lines.
    alternate: HashMap<PairWeekKey, f64>,
}

/// Production with setups as it fits the lines.
#[derive(Default)]
pub struct AlternateSplit {
    /// Good units per `(edge, week)` on alternate lines.
    pub qty: HashMap<PairWeekKey, f64>,
    /// What the standard recipe of a pair makes with it on all lines.
    pub made: HashMap<PairWeekKey, i64>,
}

impl LineLoad {
    fn on(&self, key: &(String, String, usize)) -> f64 {
        self.units.get(key).copied().unwrap_or(0.0)
    }

    fn hours_on(&self, key: &(String, String, usize)) -> f64 {
        self.hours.get(key).copied().unwrap_or(0.0)
    }

    fn add(&mut self, key: (String, String, usize), units: f64) {
        *self.units.entry(key).or_insert(0.0) += units;
    }
}

/// How the LP solution uses capacity other than the regular one of the primary line.
#[derive(Default)]
pub(super) struct LpUse {
    /// Overtime the integer plan may use per line (and per location, with an empty line): up to the
    /// maximum where the LP uses any, so that rounding up to a lot fits, and none where the LP found
    /// it too expensive.
    overtime: HashMap<(String, String, usize), f64>,
    /// Good units per pair and week on each alternate line.
    alternate: HashMap<PairWeekKey, Vec<(String, f64)>>,
    /// With demand classes or setups: what the LP makes on the primary line, in whole lots. It is kept for
    /// each item before rounding surplus gets capacity, so that the priorities and the runs survive rounding.
    keep: HashMap<PairWeekKey, i64>,
    /// What setups take from lines with `setup_carryover`.
    setups: HashMap<(String, String, usize), f64>,
    /// Hours that a run of a maker takes from its line, on other lines.
    run_hours: HashMap<PairWeekKey, f64>,
    /// The same per `(edge, week)` on an alternate line, and whether the solution has the run.
    alternate_run_hours: HashMap<PairWeekKey, (f64, bool)>,
    /// With setups: the lines whose capacity is in hours, so that their own items and those for which they are an
    /// alternate line share it.
    by_hours: HashSet<(String, String)>,
    /// With setups: what the solution makes on alternate lines has its capacity before the lines' own items get
    /// theirs for rounding surplus.
    reserves: bool,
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
        for s in model.setup_times(lp) {
            match s.alternate {
                None => _ = out.run_hours.insert((s.maker, s.t), s.hours),
                Some(e) => _ = out.alternate_run_hours.insert((e, s.t), (s.hours, x[s.col] > 0.5)),
            }
        }
        if !(out.run_hours.is_empty() && out.alternate_run_hours.is_empty()) {
            out.reserves = true;
            out.by_hours = lp.line_mode.iter().filter(|(_, mode)| mode.0).map(|(line, _)| line.clone()).collect();
        }
        out.run_hours.retain(|&(m, t), _| !model.carries_setup(m, t));
        if !model.demand_model.segments.is_empty() || !out.run_hours.is_empty() {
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

    /// Units that the item can still make on the alternate line.
    fn alternate_room(&self, model: &LpModel, load: &LineLoad, edge: &Alternate<'_>, t: usize) -> f64 {
        let key = (edge.loc.to_string(), edge.line.to_string(), t);
        let overtime = self.overtime.get(&key).copied().unwrap_or(0.0);
        let run = self.new_run(load, edge, t);
        let room = match self.hours_per_unit(model, edge, t) {
            Some(hours) => (model.line_hours_at(edge.loc, edge.line, t) + overtime - load.hours_on(&key) - run) / hours,
            None => model.line_cap_at(edge.loc, edge.line, t) + overtime - load.on(&key) - model.setup_units(edge.loc, edge.line, run),
        };
        room.max(0.0) * edge.efficiency
    }

    /// Hours of a unit on the alternate line at full efficiency, if the line is in `by_hours`.
    fn hours_per_unit(&self, model: &LpModel, edge: &Alternate<'_>, t: usize) -> Option<f64> {
        let line = (edge.loc.to_string(), edge.line.to_string());
        self.by_hours.contains(&line).then(|| model.hours_per_unit(edge.p, t)).flatten()
    }

    /// Hours of a run on the alternate line unless `load` has it already.
    fn new_run(&self, load: &LineLoad, edge: &Alternate<'_>, t: usize) -> f64 {
        let run = self.alternate_run_hours.get(&(edge.index, t)).filter(|_| !load.set_up.contains(&(edge.index, t)));
        run.map_or(0.0, |r| r.0)
    }

    /// Load `qty` good units onto the alternate line.
    fn load_alternate(&self, model: &LpModel, load: &mut LineLoad, edge: &Alternate<'_>, t: usize, qty: f64) {
        let key = (edge.loc.to_string(), edge.line.to_string(), t);
        let run = self.new_run(load, edge, t);
        if let Some(hours) = self.hours_per_unit(model, edge, t) {
            *load.hours.entry(key.clone()).or_insert(0.0) += qty / edge.efficiency * hours + run;
        }
        load.add(key, qty / edge.efficiency + model.setup_units(edge.loc, edge.line, run));
        load.set_up.insert((edge.index, t));
        *load.alternate.entry((edge.index, t)).or_insert(0.0) += qty;
    }

    /// What the solution makes of `p` on its alternate lines, if that has been loaded from the start.
    fn reserved(&self, p: usize, t: usize) -> f64 {
        let planned = self.alternate.get(&(p, t)).filter(|_| self.reserves);
        planned.into_iter().flatten().map(|a| a.1).sum()
    }
}

/// An alternate line of an item.
struct Alternate<'a> {
    p: usize,
    /// Position in `alt_line_edges`; past its end without one.
    index: usize,
    loc: &'a str,
    line: &'a str,
    efficiency: f64,
}

/// Clip rounded production DOWN to respect per-line / per-location capacity.
///
/// Mirrors openSCM: firmed (protected) cells keep their quantity and consume capacity first,
/// the rest is allocated by descending margin, and alternate-line spillover
/// (`line_eligibility`) may absorb the part of a SKU's production that no longer fits.
pub fn clip_by_capacity(prod_raw: &mut HashMap<PairWeekKey, i64>, model: &LpModel) {
    clip_with_lp_use(prod_raw, model, &LpUse::default());
}

/// Returns the use of alternate lines if setups take time from the lines.
pub(super) fn clip_with_lp_use(
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    model: &LpModel,
    lp_use: &LpUse,
) -> Option<AlternateSplit> {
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

    let mut load = LineLoad::default();
    for (&(e, t), &(hours, _)) in lp_use.alternate_run_hours.iter().filter(|(_, run)| run.1) {
        let edge = &model.alt_line_edges[e];
        let key = (edge.location.clone(), edge.alt_line.clone(), t);
        load.add(key.clone(), model.setup_units(&edge.location, &edge.alt_line, hours));
        *load.hours.entry(key).or_insert(0.0) += hours;
        load.set_up.insert((e, t));
    }
    if lp_use.reserves {
        for (&(p, t), lines) in &lp_use.alternate {
            for (line, qty) in lines {
                if let Some(edge) = alternates(model, p, "").find(|e| e.line == line) {
                    lp_use.load_alternate(model, &mut load, &edge, t, *qty);
                }
            }
        }
    }

    for ((loc, line), pairs) in &line_pairs {
        if model.line_is_time_based(loc, line, pairs) {
            let group = Group { loc, line, pairs };
            clip_group(model, prod_raw, &mut load, &group, &Mode::Hours, lp_use);
        } else if model.lookups.line_capacity.contains_key(&(loc.clone(), line.clone())) {
            let cap = |t: usize| lp_use.after_setups(loc, line, t, model.line_cap_at(loc, line, t) + extra(loc, line, t));
            let group = Group { loc, line, pairs };
            clip_group(model, prod_raw, &mut load, &group, &Mode::Quantity(&cap), lp_use);
        }
    }

    // Location capacity covers every producible pair of a location that has an unassigned pair.
    for loc in &loc_has_unassigned {
        if !model.lookups.location_capacity.contains_key(loc) {
            continue;
        }
        let cap = |t: usize| model.loc_cap_at(loc, t) + extra(loc, "", t);
        let group = Group { loc, line: "", pairs: &loc_producible[loc] };
        clip_group(model, prod_raw, &mut load, &group, &Mode::Quantity(&cap), lp_use);
    }
    lp_use.reserves.then(|| {
        let cells = model.alt_line_edges.iter().flat_map(|e| (0..model.t_len).map(|t| (e.p, t)));
        AlternateSplit { made: cells.map(|(p, t)| ((p, t), made(model, prod_raw, p, t))).collect(), qty: load.alternate }
    })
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
    Quantity(&'a dyn Fn(usize) -> f64),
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

    /// Take the capacity of a setup.
    fn set_up(&mut self, takes: f64) {
        match self {
            Remaining::Quantity(q) => *q -= takes,
            Remaining::Hours { hours, .. } => *hours -= takes,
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
        // What a run of `p` takes, in units and in the mode's own measure.
        let run_units = |p: usize| match lp_use.run_hours.get(&(p, t)) {
            Some(&hours) if !group.line.is_empty() => model.setup_units(group.loc, group.line, hours),
            _ => 0.0,
        };
        let run = |p: usize| match mode {
            Mode::Quantity(_) => run_units(p),
            Mode::Hours => lp_use.run_hours.get(&(p, t)).copied().unwrap_or(0.0),
        };
        let runs = |of: &dyn Fn(usize) -> f64| -> f64 { pairs.iter().filter(|&&p| qty_of(prod_raw, p) > 0).map(|&p| of(p)).sum() };
        let taken = runs(&run);
        let fixed_qty: i64 = pairs.iter().filter(|p| is_fixed(p)).map(|&p| qty_of(prod_raw, p)).sum();

        let per_unit: HashMap<usize, f64> = match mode {
            Mode::Quantity(_) => HashMap::new(),
            Mode::Hours => pairs.iter().map(|&p| (p, model.hours_per_unit(p, t).unwrap_or(1.0))).collect(),
        };
        let mut remaining = match mode {
            Mode::Quantity(cap_for_t) => {
                let cap_w = if taken > 0.0 { cap_for_t(t) + SETUP_SLACK } else { cap_for_t(t).trunc() };
                if (total as f64) + load.on(&ukey) + taken <= cap_w {
                    load.add(ukey, total as f64 + taken);
                    continue;
                }
                load.add(ukey.clone(), fixed_qty as f64);
                let left = (cap_w - load.on(&ukey)).max(0.0);
                Remaining::Quantity(if taken > 0.0 { left } else { left.floor() })
            }
            Mode::Hours => {
                let avail = model.line_hours_at(group.loc, group.line, t) + lp_use.overtime.get(&ukey).copied().unwrap_or(0.0);
                let avail = lp_use.after_setups(group.loc, group.line, t, avail) - load.hours_on(&ukey)
                    + if taken > 0.0 { SETUP_SLACK } else { 0.0 };
                let hours_of = |p: usize| (qty_of(prod_raw, p) as f64) * per_unit[&p];
                let total_hours: f64 = pairs.iter().map(|&p| hours_of(p)).sum();
                if total_hours + taken <= avail + 1e-9 {
                    *load.hours.entry(ukey.clone()).or_insert(0.0) += total_hours + taken;
                    load.add(ukey, total as f64 + runs(&run_units));
                    continue;
                }
                let fixed_hours: f64 = pairs.iter().filter(|p| is_fixed(p)).map(|&p| hours_of(p)).sum();
                *load.hours.entry(ukey.clone()).or_insert(0.0) += fixed_hours;
                load.add(ukey.clone(), fixed_qty as f64);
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
            for &q in &queue[i + 1..] {
                let kept = keep(q).min(qty_of(prod_raw, q));
                free.consume(q, kept as f64);
                free.set_up(if kept > 0 { run(q) } else { 0.0 });
            }
            let after_setup = |left: &Remaining<'_>| {
                let mut left = left.clone();
                left.set_up(run(p));
                left.fits(p)
            };
            let fits = after_setup(&free).max(keep(p).min(after_setup(&remaining))).max(0);
            let alt_extra = if has_alt { (alt_eff_cap(model, load, p, group.line, t, lp_use) + lp_use.reserved(p, t)) as i64 } else { 0 };
            let clipped = clip_with_lot_and_moq(cur, fits + alt_extra, moq, lot);
            set_made(model, prod_raw, p, t, clipped);
            // What the LP makes on alternate lines stays there, so the primary line keeps its room for
            // the items that have no other.
            let planned = if has_alt { consume_planned_alt(model, load, p, t, clipped as f64, lp_use) } else { 0.0 };
            let on_primary = (clipped as f64 - planned).min(fits as f64);
            remaining.consume(p, on_primary);
            load.add(ukey.clone(), on_primary);
            if let (Mode::Hours, true) = (mode, on_primary > 0.0) {
                *load.hours.entry(ukey.clone()).or_insert(0.0) += on_primary * per_unit[&p] + run(p);
            }
            if on_primary > 0.0 {
                remaining.set_up(run(p));
                load.add(ukey.clone(), run_units(p));
            }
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

/// Alternate lines of `p` besides `primary`, most efficient first.
fn alternates<'a>(model: &'a LpModel, p: usize, primary: &'a str) -> impl Iterator<Item = Alternate<'a>> {
    let loc = model.all_pairs[model.maker_pair(p)].location.as_str();
    let index = move |line: &str| {
        let found = model.alt_line_edges.iter().position(|e| e.p == p && e.alt_line == line);
        found.unwrap_or(model.alt_line_edges.len())
    };
    let lines = eligible_lines(model, p).into_iter().flatten().filter(move |l| l.0 != primary);
    lines.map(move |(line, eff)| Alternate { p, index: index(line), loc, line, efficiency: *eff })
}

/// Good units pair `p` could still make on its alternate lines in week `t`.
fn alt_eff_cap(model: &LpModel, load: &LineLoad, p: usize, primary: &str, t: usize, lp_use: &LpUse) -> f64 {
    alternates(model, p, primary).map(|edge| lp_use.alternate_room(model, load, &edge, t)).sum()
}

/// Load up to `made` good units of pair `p` onto its alternate lines as in the LP solution. Returns
/// the units loaded.
fn consume_planned_alt(model: &LpModel, load: &mut LineLoad, p: usize, t: usize, made: f64, lp_use: &LpUse) -> f64 {
    let mut done = 0.0;
    for (line, qty) in lp_use.alternate.get(&(p, t)).into_iter().flatten() {
        let Some(edge) = alternates(model, p, "").find(|e| e.line == line) else { continue };
        if lp_use.reserves {
            let take = qty.min(made - done);
            lp_use.load_alternate(model, load, &edge, t, take - qty);
            done += take;
            continue;
        }
        let take = qty.min(made - done).min(lp_use.alternate_room(model, load, &edge, t));
        if take > 0.0 {
            lp_use.load_alternate(model, load, &edge, t, take);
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
    let mut rem = spill;
    for edge in alternates(model, p, primary) {
        let take = rem.min(lp_use.alternate_room(model, load, &edge, t));
        if take > 0.0 {
            lp_use.load_alternate(model, load, &edge, t, take);
            rem -= take;
        }
    }
}
