//! Clip lot-rounded production down to line / location capacity (`solver_base._clip_by_capacity`).

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::lp_model::LpModel;

use super::PairWeekKey;

/// `(location, line, week) -> quantity already loaded`, so spillover sees what is left.
type LineLoad = HashMap<(String, String, usize), f64>;

/// Clip rounded production DOWN to respect per-line / per-location capacity.
///
/// Mirrors openSCM: firmed (protected) cells keep their quantity and consume capacity first,
/// the rest is allocated by descending margin, and alternate-line spillover
/// (`line_eligibility`) may absorb the part of a SKU's production that no longer fits.
pub fn clip_by_capacity(prod_raw: &mut HashMap<PairWeekKey, i64>, model: &LpModel) {
    let mut line_pairs: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    let mut loc_producible: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut loc_has_unassigned: BTreeSet<String> = BTreeSet::new();

    for (p, pair) in model.all_pairs.iter().enumerate() {
        if !pair.can_produce {
            continue;
        }
        loc_producible.entry(pair.location.clone()).or_default().push(p);
        if let Some(line) = model.lookups.sku_to_line.get(&model.key(p)) {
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
            let per_unit: HashMap<usize, f64> = pairs
                .iter()
                .map(|&p| (p, model.hours_per_unit(p).unwrap_or(1.0)))
                .collect();
            let group = Group { loc, line, pairs };
            clip_group(model, prod_raw, &mut load, &group, &Mode::Hours { per_unit });
        } else if model.lookups.line_capacity.contains_key(&(loc.clone(), line.clone())) {
            let cap = |t: usize| model.line_cap_at(loc, line, t) as i64;
            let group = Group { loc, line, pairs };
            clip_group(model, prod_raw, &mut load, &group, &Mode::Quantity(&cap));
        }
    }

    // Location capacity covers every producible pair of a location that has an unassigned pair.
    for loc in &loc_has_unassigned {
        if !model.lookups.location_capacity.contains_key(loc) {
            continue;
        }
        let cap = |t: usize| model.loc_cap_at(loc, t) as i64;
        let group = Group { loc, line: "", pairs: &loc_producible[loc] };
        clip_group(model, prod_raw, &mut load, &group, &Mode::Quantity(&cap));
    }
}

/// Pairs sharing one capacity (a line, or a location when `line` is empty).
struct Group<'a> {
    loc: &'a str,
    line: &'a str,
    pairs: &'a [usize],
}

/// How a group's capacity is measured.
enum Mode<'a> {
    /// Units per week; capacity already loaded by spillover from other SKUs counts against it.
    Quantity(&'a dyn Fn(usize) -> i64),
    /// Line hours per week; `per_unit` = hours per good unit.
    Hours { per_unit: HashMap<usize, f64> },
}

/// Capacity left in one week while allocating it.
enum Remaining<'a> {
    Quantity(i64),
    Hours { hours: f64, per_unit: &'a HashMap<usize, f64> },
}

impl Remaining<'_> {
    /// Whole units of pair `p` that still fit.
    fn fits(&self, p: usize) -> i64 {
        match self {
            Remaining::Quantity(q) => *q,
            Remaining::Hours { hours, per_unit } => {
                if *hours > 0.0 {
                    ((hours / per_unit[&p]) + 1e-9).floor() as i64
                } else {
                    0
                }
            }
        }
    }

    fn consume(&mut self, p: usize, qty: i64) {
        match self {
            Remaining::Quantity(q) => *q -= qty,
            Remaining::Hours { hours, per_unit } => *hours -= (qty as f64) * per_unit[&p],
        }
    }
}

fn clip_group(
    model: &LpModel,
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    load: &mut LineLoad,
    group: &Group<'_>,
    mode: &Mode<'_>,
) {
    let pairs = group.pairs;
    let has_alt = pairs.iter().any(|&p| eligible_lines(model, p).is_some());
    for t in 0..model.t_len {
        let qty_of = |prod_raw: &HashMap<PairWeekKey, i64>, p: usize| *prod_raw.get(&(p, t)).unwrap_or(&0);
        let ukey = (group.loc.to_string(), group.line.to_string(), t);
        let total: i64 = pairs.iter().map(|&p| qty_of(prod_raw, p)).sum();
        let is_fixed = |p: &usize| model.protected_p.contains(&(*p, t));
        let fixed_qty: i64 = pairs.iter().filter(|p| is_fixed(p)).map(|&p| qty_of(prod_raw, p)).sum();

        let mut remaining = match mode {
            Mode::Quantity(cap_for_t) => {
                let cap_w = cap_for_t(t);
                let used_now = load.get(&ukey).copied().unwrap_or(0.0);
                if (total as f64) + used_now <= cap_w as f64 {
                    *load.entry(ukey).or_insert(0.0) += total as f64;
                    continue;
                }
                *load.entry(ukey.clone()).or_insert(0.0) += fixed_qty as f64;
                Remaining::Quantity((cap_w as f64 - load[&ukey]).max(0.0) as i64)
            }
            Mode::Hours { per_unit } => {
                let avail = model.line_hours_at(group.loc, group.line, t);
                let hours_of = |p: usize| (qty_of(prod_raw, p) as f64) * per_unit[&p];
                let total_hours: f64 = pairs.iter().map(|&p| hours_of(p)).sum();
                if total_hours <= avail + 1e-9 {
                    *load.entry(ukey).or_insert(0.0) += total as f64;
                    continue;
                }
                let fixed_hours: f64 = pairs.iter().filter(|p| is_fixed(p)).map(|&p| hours_of(p)).sum();
                *load.entry(ukey.clone()).or_insert(0.0) += fixed_qty as f64;
                Remaining::Hours { hours: avail - fixed_hours, per_unit }
            }
        };

        for p in sort_pairs_by_margin(model, prod_raw, pairs, t)
            .into_iter()
            .filter(|p| !is_fixed(p))
        {
            let cur = qty_of(prod_raw, p);
            if cur == 0 {
                continue;
            }
            let (moq, lot) = lot_info_of(model, p);
            let fits = remaining.fits(p);
            let alt_extra = if has_alt { alt_eff_cap(model, load, p, group.line, t) as i64 } else { 0 };
            let clipped = clip_with_lot_and_moq(cur, fits + alt_extra, moq, lot);
            prod_raw.insert((p, t), clipped);
            let on_primary = clipped.min(fits);
            remaining.consume(p, on_primary);
            *load.entry(ukey.clone()).or_insert(0.0) += on_primary as f64;
            if clipped > on_primary && has_alt {
                consume_alt_cap(model, load, p, group.line, t, (clipped - on_primary) as f64);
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

fn lot_info_of(model: &LpModel, p: usize) -> (i64, i64) {
    let (moq, lot) = model.production_lots(p);
    (moq, lot.max(1))
}

fn eligible_lines(model: &LpModel, p: usize) -> Option<&Vec<(String, f64)>> {
    model.lookups.line_eligibility_map.get(&model.key(p))
}

/// Descending margin, then descending quantity, then pair index.
fn sort_pairs_by_margin(
    model: &LpModel,
    prod_raw: &HashMap<PairWeekKey, i64>,
    pairs: &[usize],
    t: usize,
) -> Vec<usize> {
    let margin = |p: usize| -> f64 { *model.lookups.margin_map.get(&model.key(p)).unwrap_or(&0.0) };
    let mut ordered: Vec<usize> = pairs.to_vec();
    ordered.sort_by(|&pa, &pb| {
        let qa = *prod_raw.get(&(pa, t)).unwrap_or(&0);
        let qb = *prod_raw.get(&(pb, t)).unwrap_or(&0);
        margin(pb)
            .partial_cmp(&margin(pa))
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| qb.cmp(&qa))
            .then_with(|| pa.cmp(&pb))
    });
    ordered
}

/// Good units pair `p` could still make on its alternate lines in week `t`.
fn alt_eff_cap(model: &LpModel, load: &LineLoad, p: usize, primary: &str, t: usize) -> f64 {
    let loc = &model.all_pairs[p].location;
    let mut extra = 0.0;
    for (al, eff) in eligible_lines(model, p).into_iter().flatten() {
        if al == primary {
            continue;
        }
        let u = load.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        extra += (model.line_cap_at(loc, al, t) - u).max(0.0) * eff;
    }
    extra
}

/// Load `spill` good units of pair `p` onto its alternate lines, most efficient first.
fn consume_alt_cap(model: &LpModel, load: &mut LineLoad, p: usize, primary: &str, t: usize, spill: f64) {
    let loc = &model.all_pairs[p].location;
    let mut rem = spill;
    for (al, eff) in eligible_lines(model, p).into_iter().flatten() {
        if al == primary || rem <= 0.0 {
            continue;
        }
        let u = load.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        let rem_al = (model.line_cap_at(loc, al, t) - u).max(0.0);
        let take = rem.min(rem_al * eff);
        if take > 0.0 {
            *load.entry((loc.clone(), al.clone(), t)).or_insert(0.0) += take / eff;
            rem -= take;
        }
    }
}
