use crate::graph::supplier_to_consumer_order;
use crate::lookups::apply_lot_sizing;
use crate::lp_model::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R};
use crate::schema::{FactRow, ModelWarning, OptimizeRequestPayload, PlanEditRow};
use std::collections::{BTreeMap, BTreeSet, HashMap};

pub type PairWeekKey = (usize, usize);

/// Round the LP's continuous P/R/E variables UP to their lot sizes (`solver._round_lp_solution`).
pub fn round_lp_solution(
    x: &[f64],
    model: &LpModel,
) -> (
    HashMap<PairWeekKey, i64>,
    HashMap<PairWeekKey, i64>,
    HashMap<PairWeekKey, i64>,
) {
    let t_len = model.t_len;
    let mut prod_raw: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);
    let mut replen_out: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);
    let mut release_out: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);

    // Note: in Python `max(0.0, x[idx])`, interior-point solvers (Clarabel) may have tiny noise
    // around 0 (e.g. 1e-11) on zero variables. Clamp values <= 1e-7 to 0.0 so a zero variable
    // does not get rounded up to MOQ/lot_size.
    const ZERO_TOL: f64 = 1e-7;

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let (p_min, p_lot) = *model
            .lookups
            .production_lot_map
            .get(&key)
            .unwrap_or(&(0, 1));
        let (s_min, s_lot) = *model.lookups.shipping_lot_map.get(&key).unwrap_or(&(0, 1));
        let (r_min, r_lot) = *model
            .lookups
            .procurement_lot_map
            .get(&key)
            .unwrap_or(&(0, 1));
        let e_lt = *model.lookups.procurement_lt_map.get(&key).unwrap_or(&0);

        for t in 0..t_len {
            let p_val = x[var_idx(p, t, SLOT_P, t_len)];
            let e_val = x[var_idx(p, t, SLOT_E, t_len)];
            let prod = if p_val > ZERO_TOL { p_val } else { 0.0 };
            let ext = if e_val > ZERO_TOL { e_val } else { 0.0 };
            prod_raw.insert((p, t), apply_lot_sizing(prod, p_min, p_lot));
            release_out.insert((p, t), apply_lot_sizing(ext, r_min, r_lot));
        }

        for t in 0..t_len {
            let r_val = x[var_idx(p, t, SLOT_R, t_len)];
            let replen = if r_val > ZERO_TOL { r_val } else { 0.0 };
            let received = if (t as i64) - e_lt >= 0 {
                let t_order = ((t as i64) - e_lt) as usize;
                *release_out.get(&(p, t_order)).unwrap_or(&0)
            } else {
                0
            };
            let shipped = apply_lot_sizing(replen, s_min, s_lot);
            replen_out.insert((p, t), shipped + received);
        }
    }

    (prod_raw, replen_out, release_out)
}

fn clip_with_lot_and_moq(cur: i64, cap_plus_alt: i64, moq: i64, lot: i64) -> i64 {
    let allowed = (cap_plus_alt / lot) * lot;
    let mut clipped = if allowed <= 0 { 0 } else { cur.min(allowed) };
    if clipped > 0 && clipped < moq {
        clipped = 0;
    }
    clipped
}

fn line_cap_at(model: &LpModel, loc: &str, line: &str, t: usize) -> f64 {
    model
        .calendar
        .line_cap_t
        .get(&(loc.to_string(), line.to_string(), t))
        .copied()
        .or_else(|| {
            model
                .lookups
                .line_capacity
                .get(&(loc.to_string(), line.to_string()))
                .copied()
        })
        .unwrap_or(0.0)
}

fn lot_info_of(model: &LpModel, p: usize) -> (i64, i64) {
    let k = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
    let (moq, lot_raw) = *model.lookups.production_lot_map.get(&k).unwrap_or(&(0, 1));
    (moq, lot_raw.max(1))
}

fn elig_of<'a>(model: &'a LpModel, p: usize) -> Option<&'a Vec<(String, f64)>> {
    let k = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
    model.lookups.line_eligibility_map.get(&k)
}

fn sort_pairs_by_margin(
    model: &LpModel,
    prod_raw: &HashMap<PairWeekKey, i64>,
    pairs: &[usize],
    t: usize,
) -> Vec<usize> {
    let margin = |p: usize| -> f64 {
        let k = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
        *model.lookups.margin_map.get(&k).unwrap_or(&0.0)
    };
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

fn alt_eff_cap(
    model: &LpModel,
    used: &HashMap<(String, String, usize), f64>,
    p: usize,
    primary: &str,
    t: usize,
) -> f64 {
    let loc = &model.all_pairs[p].location;
    let mut extra = 0.0;
    for (al, eff) in elig_of(model, p).into_iter().flatten() {
        if al == primary {
            continue;
        }
        let u = used.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        extra += (line_cap_at(model, loc, al, t) - u).max(0.0) * eff;
    }
    extra
}

fn consume_alt_cap(
    model: &LpModel,
    used: &mut HashMap<(String, String, usize), f64>,
    p: usize,
    primary: &str,
    t: usize,
    spill: f64,
) {
    let loc = &model.all_pairs[p].location;
    let mut rem = spill;
    for (al, eff) in elig_of(model, p).into_iter().flatten() {
        if al == primary || rem <= 0.0 {
            continue;
        }
        let u = used.get(&(loc.clone(), al.clone(), t)).copied().unwrap_or(0.0);
        let rem_al = (line_cap_at(model, loc, al, t) - u).max(0.0);
        let take = rem.min(rem_al * eff);
        if take > 0.0 {
            *used.entry((loc.clone(), al.clone(), t)).or_insert(0.0) += take / eff;
            rem -= take;
        }
    }
}

fn clip_group_qty(
    model: &LpModel,
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    used: &mut HashMap<(String, String, usize), f64>,
    loc: &str,
    line: &str,
    pairs: &[usize],
    cap_for_t: &dyn Fn(usize) -> i64,
) {
    let t_len = model.t_len;
    let has_alt = pairs.iter().any(|&p| elig_of(model, p).is_some());
    for t in 0..t_len {
        let cap_w = cap_for_t(t);
        let ukey = (loc.to_string(), line.to_string(), t);
        let total: i64 = pairs.iter().map(|&p| *prod_raw.get(&(p, t)).unwrap_or(&0)).sum();
        let used_now = used.get(&ukey).copied().unwrap_or(0.0);
        if (total as f64) + used_now <= cap_w as f64 {
            *used.entry(ukey).or_insert(0.0) += total as f64;
            continue;
        }
        let ordered_all = sort_pairs_by_margin(model, prod_raw, pairs, t);
        let fixed_qty: i64 = pairs
            .iter()
            .filter(|&&p| model.protected_p.contains(&(p, t)))
            .map(|&p| *prod_raw.get(&(p, t)).unwrap_or(&0))
            .sum();
        *used.entry(ukey.clone()).or_insert(0.0) += fixed_qty as f64;
        let mut remaining = (cap_w as f64 - used.get(&ukey).copied().unwrap_or(0.0)).max(0.0) as i64;
        for p in ordered_all
            .into_iter()
            .filter(|&p| !model.protected_p.contains(&(p, t)))
        {
            let cur = *prod_raw.get(&(p, t)).unwrap_or(&0);
            if cur == 0 {
                continue;
            }
            let (moq, lot) = lot_info_of(model, p);
            let alt_extra = if has_alt {
                alt_eff_cap(model, used, p, line, t) as i64
            } else {
                0
            };
            let clipped = clip_with_lot_and_moq(cur, remaining + alt_extra, moq, lot);
            prod_raw.insert((p, t), clipped);
            let prim_used = clipped.min(remaining);
            remaining -= prim_used;
            *used.entry(ukey.clone()).or_insert(0.0) += prim_used as f64;
            if clipped > prim_used && has_alt {
                consume_alt_cap(model, used, p, line, t, (clipped - prim_used) as f64);
            }
        }
    }
}

fn clip_time_based_line(
    model: &LpModel,
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    used_line_qty: &mut HashMap<(String, String, usize), f64>,
    loc: &str,
    line: &str,
    pairs: &[usize],
    hours: f64,
) {
    let t_len = model.t_len;
    let mut per_unit: HashMap<usize, f64> = HashMap::new();
    for &p in pairs {
        let k = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
        let info = &model.lookups.sku_production_rate[&k];
        per_unit.insert(p, 1.0 / (info.rate_per_hour * info.yield_rate));
    }
    let has_alt = pairs.iter().any(|&p| elig_of(model, p).is_some());
    for t in 0..t_len {
        let avail = *model
            .calendar
            .hours_t
            .get(&(loc.to_string(), line.to_string(), t))
            .unwrap_or(&hours);
        let ukey = (loc.to_string(), line.to_string(), t);
        let total_hours: f64 = pairs
            .iter()
            .map(|&p| (*prod_raw.get(&(p, t)).unwrap_or(&0) as f64) * per_unit[&p])
            .sum();
        if total_hours <= avail + 1e-9 {
            let q: i64 = pairs.iter().map(|&p| *prod_raw.get(&(p, t)).unwrap_or(&0)).sum();
            *used_line_qty.entry(ukey).or_insert(0.0) += q as f64;
            continue;
        }
        let ordered_all = sort_pairs_by_margin(model, prod_raw, pairs, t);
        let fixed_qty: i64 = pairs
            .iter()
            .filter(|&&p| model.protected_p.contains(&(p, t)))
            .map(|&p| *prod_raw.get(&(p, t)).unwrap_or(&0))
            .sum();
        let fixed_hours: f64 = pairs
            .iter()
            .filter(|&&p| model.protected_p.contains(&(p, t)))
            .map(|&p| (*prod_raw.get(&(p, t)).unwrap_or(&0) as f64) * per_unit[&p])
            .sum();
        *used_line_qty.entry(ukey.clone()).or_insert(0.0) += fixed_qty as f64;
        let mut remaining = avail - fixed_hours;
        for p in ordered_all
            .into_iter()
            .filter(|&p| !model.protected_p.contains(&(p, t)))
        {
            let cur = *prod_raw.get(&(p, t)).unwrap_or(&0);
            if cur == 0 {
                continue;
            }
            let (moq, lot) = lot_info_of(model, p);
            let fits = if remaining > 0.0 {
                ((remaining / per_unit[&p]) + 1e-9).floor() as i64
            } else {
                0
            };
            let alt_extra = if has_alt {
                alt_eff_cap(model, used_line_qty, p, line, t) as i64
            } else {
                0
            };
            let clipped = clip_with_lot_and_moq(cur, fits + alt_extra, moq, lot);
            prod_raw.insert((p, t), clipped);
            let prim_good = clipped.min(fits);
            remaining -= (prim_good as f64) * per_unit[&p];
            *used_line_qty.entry(ukey.clone()).or_insert(0.0) += prim_good as f64;
            if clipped > prim_good && has_alt {
                consume_alt_cap(
                    model,
                    used_line_qty,
                    p,
                    line,
                    t,
                    (clipped - prim_good) as f64,
                );
            }
        }
    }
}

/// Clip rounded production DOWN to respect per-line / per-location capacity (`solver_base._clip_by_capacity`).
///
/// Mirrors openSCM: firmed (protected) cells keep their quantity and consume capacity first,
/// and alternate-line spillover (`line_eligibility`) may absorb the rest of a SKU's production.
pub fn clip_by_capacity(prod_raw: &mut HashMap<PairWeekKey, i64>, model: &LpModel) {
    let mut line_pairs: BTreeMap<(String, String), Vec<usize>> = BTreeMap::new();
    let mut loc_producible: BTreeMap<String, Vec<usize>> = BTreeMap::new();
    let mut loc_has_unassigned: BTreeSet<String> = BTreeSet::new();

    for (p, pair) in model.all_pairs.iter().enumerate() {
        if !pair.can_produce {
            continue;
        }
        let key = (pair.location.clone(), pair.sku.clone());
        loc_producible.entry(pair.location.clone()).or_default().push(p);
        if let Some(line) = model.lookups.sku_to_line.get(&key) {
            line_pairs
                .entry((pair.location.clone(), line.clone()))
                .or_default()
                .push(p);
        } else {
            loc_has_unassigned.insert(pair.location.clone());
        }
    }

    // Primary capacity already consumed on each (loc, line, t), so spillover can see what is left.
    let mut used_line_qty: HashMap<(String, String, usize), f64> = HashMap::new();

    for ((loc, line), pairs) in &line_pairs {
        let lk = (loc.clone(), line.clone());
        let hours = *model.lookups.line_hours.get(&lk).unwrap_or(&0.0);
        let all_have_rate = hours > 0.0
            && pairs.iter().all(|&p| {
                let k = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
                model.lookups.sku_production_rate.contains_key(&k)
            });

        if all_have_rate {
            clip_time_based_line(model, prod_raw, &mut used_line_qty, loc, line, pairs, hours);
        } else if let Some(&cap) = model.lookups.line_capacity.get(&lk) {
            let static_cap = cap as i64;
            clip_group_qty(model, prod_raw, &mut used_line_qty, loc, line, pairs, &|t| {
                model
                    .calendar
                    .line_cap_t
                    .get(&(loc.clone(), line.clone(), t))
                    .map(|&v| v as i64)
                    .unwrap_or(static_cap)
            });
        }
    }

    // Location capacity covers every producible pair of a location that has an unassigned pair.
    for loc in &loc_has_unassigned {
        let pairs = &loc_producible[loc];
        if let Some(&cap) = model.lookups.location_capacity.get(loc) {
            let static_cap = cap as i64;
            clip_group_qty(model, prod_raw, &mut used_line_qty, loc, "", pairs, &|t| {
                model
                    .calendar
                    .loc_cap_t
                    .get(&(loc.clone(), t))
                    .map(|&v| v as i64)
                    .unwrap_or(static_cap)
            });
        }
    }
}

/// PMU-9b: a source cannot ship more than it has (`solver_base._clip_transport_to_supply`).
pub fn clip_transport_to_supply(
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &mut HashMap<PairWeekKey, i64>,
    ship_out: &mut HashMap<PairWeekKey, i64>,
    x: &[f64],
    model: &LpModel,
    warnings: &mut Vec<ModelWarning>,
) {
    // Firmed receipts (fence / `is_fixed` / firm purchase) must never be cut.
    let prot_r = |p: usize, t: usize| -> bool {
        model.protected_r.contains(&(p, t)) || model.firm_purchase.contains_key(&(p, t))
    };
    let t_len = model.t_len;
    let mut order = supplier_to_consumer_order(
        model.n,
        &model.bom_consumers,
        &model.transport_consumers,
    );
    order.reverse();

    let weeks_drawn = |t: usize, lt_raw: i64| -> Vec<usize> {
        let lt = lt_raw.max(0) as usize;
        if t == 0 {
            (0..=lt.min(t_len - 1)).collect()
        } else if t + lt < t_len {
            vec![t + lt]
        } else {
            Vec::new()
        }
    };

    const ZERO_TOL: f64 = 1e-7;
    let lp_val = |p: usize, t: usize, slot: usize| -> f64 {
        let v = x[var_idx(p, t, slot, t_len)];
        if v > ZERO_TOL { v } else { 0.0 }
    };

    for p in order {
        let empty: Vec<(usize, i64, f64)> = Vec::new();
        let drains = model.transport_consumers.get(&p).unwrap_or(&empty);
        let has_bom = model.bom_consumers.get(&p).map_or(false, |v| !v.is_empty());
        if drains.is_empty() && !has_bom {
            continue;
        }
        let key = (
            model.all_pairs[p].location.clone(),
            model.all_pairs[p].sku.clone(),
        );
        let e_lt = *model.lookups.procurement_lt_map.get(&key).unwrap_or(&0);
        let mut cum = 0.0;

        for t in 0..t_len {
            let p_disc = *prod_raw.get(&(p, t)).unwrap_or(&0) as f64;
            let s_disc = *ship_out.get(&(p, t)).unwrap_or(&0) as f64;
            let r_disc = *replen_out.get(&(p, t)).unwrap_or(&0) as f64;

            let mut d_supply =
                (p_disc - lp_val(p, t, SLOT_P)) + (s_disc - lp_val(p, t, SLOT_R));
            d_supply += r_disc - s_disc;
            if (t as i64) - e_lt >= 0 {
                let te = ((t as i64) - e_lt) as usize;
                d_supply -= lp_val(p, te, SLOT_E);
            }

            let mut d_bom = 0.0;
            if let Some(bom_edges) = model.bom_consumers.get(&p) {
                for (k, &(parent_p, bom_qty, prod_lt)) in bom_edges.iter().enumerate() {
                    for tp in weeks_drawn(t, prod_lt) {
                        if !model.bom_windows.active(p, k, tp, prod_lt) {
                            continue;
                        }
                        let parent_disc = *prod_raw.get(&(parent_p, tp)).unwrap_or(&0) as f64;
                        d_bom += bom_qty * (parent_disc - lp_val(parent_p, tp, SLOT_P));
                    }
                }
            }

            let mut legs: Vec<(usize, usize, f64)> = Vec::new();
            for &(dst_p, trans_lt, mult) in drains {
                for td in weeks_drawn(t, trans_lt) {
                    legs.push((dst_p, td, mult));
                }
            }

            let d_out: f64 = legs
                .iter()
                .map(|&(dst_p, td, mult)| {
                    let dst_ship = *ship_out.get(&(dst_p, td)).unwrap_or(&0) as f64;
                    mult * (dst_ship - lp_val(dst_p, td, SLOT_R))
                })
                .sum();

            cum += d_supply - d_bom - d_out;
            let mut deficit = -(lp_val(p, t, SLOT_I) + cum);
            if deficit > 1e-6 {
                let mut sorted_legs = legs.clone();
                sorted_legs.sort_by(|a, b| {
                    let sa = *ship_out.get(&(a.0, a.1)).unwrap_or(&0);
                    let sb = *ship_out.get(&(b.0, b.1)).unwrap_or(&0);
                    sb.cmp(&sa)
                });
                for (dst_p, td, mult) in sorted_legs {
                    if deficit <= 1e-6 {
                        break;
                    }
                    if prot_r(dst_p, td) {
                        continue;
                    }
                    let shipped = *ship_out.get(&(dst_p, td)).unwrap_or(&0);
                    if shipped <= 0 || mult <= 0.0 {
                        continue;
                    }
                    let d_key = (
                        model.all_pairs[dst_p].location.clone(),
                        model.all_pairs[dst_p].sku.clone(),
                    );
                    let (s_min, s_lot) =
                        *model.lookups.shipping_lot_map.get(&d_key).unwrap_or(&(0, 1));
                    let lot = s_lot.max(1);
                    let keep_raw = ((shipped as f64) - deficit / mult).max(0.0);
                    let mut keep = (((keep_raw + 1e-9).floor() as i64) / lot) * lot;
                    if keep > 0 && keep < s_min {
                        keep = 0;
                    }
                    let cut = shipped - keep;
                    ship_out.insert((dst_p, td), keep);
                    if let Some(r_val) = replen_out.get_mut(&(dst_p, td)) {
                        *r_val -= cut;
                    }
                    deficit -= (cut as f64) * mult;
                    cum += (cut as f64) * mult;
                }
                if deficit > 1e-6 {
                    // Cut parent production that draws on this source (never a firmed parent cell).
                    let mut bom_legs: Vec<(usize, usize, f64)> = Vec::new();
                    if let Some(edges) = model.bom_consumers.get(&p) {
                        for (k, &(parent_p, qty, lt)) in edges.iter().enumerate() {
                            for tp in weeks_drawn(t, lt) {
                                if model.bom_windows.active(p, k, tp, lt) {
                                    bom_legs.push((parent_p, tp, qty));
                                }
                            }
                        }
                    }
                    let excess = |pp: usize, tp: usize, prod_raw: &HashMap<PairWeekKey, i64>| -> f64 {
                        *prod_raw.get(&(pp, tp)).unwrap_or(&0) as f64 - lp_val(pp, tp, SLOT_P)
                    };
                    bom_legs.sort_by(|a, b| {
                        excess(b.0, b.1, prod_raw)
                            .partial_cmp(&excess(a.0, a.1, prod_raw))
                            .unwrap_or(std::cmp::Ordering::Equal)
                    });
                    for (parent_p, tp, qty) in bom_legs {
                        if deficit <= 1e-6 {
                            break;
                        }
                        let made = *prod_raw.get(&(parent_p, tp)).unwrap_or(&0);
                        if made <= 0 || qty <= 0.0 || model.protected_p.contains(&(parent_p, tp)) {
                            continue;
                        }
                        let pkey = (
                            model.all_pairs[parent_p].location.clone(),
                            model.all_pairs[parent_p].sku.clone(),
                        );
                        let (moq, lot) = *model.lookups.production_lot_map.get(&pkey).unwrap_or(&(0, 1));
                        let lot = lot.max(1);
                        let keep_raw = ((made as f64) - deficit / qty).max(0.0);
                        let mut keep = (((keep_raw + 1e-9).floor() as i64) / lot) * lot;
                        if keep > 0 && keep < moq {
                            keep = 0;
                        }
                        let cut = made - keep;
                        prod_raw.insert((parent_p, tp), keep);
                        deficit -= (cut as f64) * qty;
                        cum += (cut as f64) * qty;
                    }
                }
                if deficit > 1e-6 {
                    warnings.push(ModelWarning {
                        code: "firm_draw_exceeds_supply".to_string(),
                        location: Some(model.all_pairs[p].location.clone()),
                        sku: Some(model.all_pairs[p].sku.clone()),
                        week: Some(model.weeks[t].clone()),
                        message: format!(
                            "確定済みの引当が供給を {:.1} 超過しています: {}/{} {}",
                            deficit,
                            model.all_pairs[p].location,
                            model.all_pairs[p].sku,
                            model.weeks[t]
                        ),
                    });
                    cum += deficit;
                }
            }
        }
    }
}

/// L-10: shave rounding-induced excess production lot by lot (`solver_base._clip_excess_inventory`).
pub fn clip_excess_inventory(
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    ship_out: &HashMap<PairWeekKey, i64>,
    model: &LpModel,
    default_buffer_ratio: f64,
) {
    let t_len = model.t_len;
    let order = supplier_to_consumer_order(
        model.n,
        &model.bom_consumers,
        &model.transport_consumers,
    );

    for p in order {
        let pair = &model.all_pairs[p];
        if !pair.can_produce {
            continue;
        }
        let key = (pair.location.clone(), pair.sku.clone());
        let (p_moq, p_lot) = *model
            .lookups
            .production_lot_map
            .get(&key)
            .unwrap_or(&(0, 1));
        if p_lot <= 1 {
            continue;
        }
        let pair_ratio = *model
            .lookups
            .buffer_ratio_map
            .get(&key)
            .unwrap_or(&default_buffer_ratio);
        let mut inv = *model.lookups.init_inv_map.get(&key).unwrap_or(&0.0);

        for t in 0..t_len {
            let w = &model.weeks[t];
            let sales = model
                .facts_lookup
                .get(&(pair.location.clone(), pair.sku.clone(), w.clone()))
                .map(|r| r.sales_qty)
                .unwrap_or(0.0);

            let mut transport_out = 0.0;
            if let Some(tr_edges) = model.transport_consumers.get(&p) {
                for &(dst_p, trans_lt, quota) in tr_edges {
                    let lt = trans_lt.max(0) as usize;
                    if t == 0 {
                        for t_dst in 0..=lt.min(t_len - 1) {
                            transport_out +=
                                quota * (*ship_out.get(&(dst_p, t_dst)).unwrap_or(&0) as f64);
                        }
                    } else if t + lt < t_len {
                        transport_out +=
                            quota * (*ship_out.get(&(dst_p, t + lt)).unwrap_or(&0) as f64);
                    }
                }
            }

            let mut bom_out = 0.0;
            if let Some(bom_edges) = model.bom_consumers.get(&p) {
                for (k, &(parent_p, bom_qty, prod_lt)) in bom_edges.iter().enumerate() {
                    let lt = prod_lt.max(0) as usize;
                    if t == 0 {
                        for t_parent in 0..=lt.min(t_len - 1) {
                            if !model.bom_windows.active(p, k, t_parent, prod_lt) {
                                continue;
                            }
                            bom_out +=
                                bom_qty * (*prod_raw.get(&(parent_p, t_parent)).unwrap_or(&0) as f64);
                        }
                    } else if t + lt < t_len && model.bom_windows.active(p, k, t + lt, prod_lt) {
                        bom_out +=
                            bom_qty * (*prod_raw.get(&(parent_p, t + lt)).unwrap_or(&0) as f64);
                    }
                }
            }

            let mut prod = *prod_raw.get(&(p, t)).unwrap_or(&0);
            let is_protected_p = model.protected_p.contains(&(p, t));
            let mut replen = *replen_out.get(&(p, t)).unwrap_or(&0) as f64;
            if let Some(ref rec) = model.receipts {
                replen += rec[p][t];
            }

            let target = model.target_inv[p][t];
            if target > 0.0 && !is_protected_p {
                let ceiling = target * pair_ratio;
                let lot_f = p_lot as f64;
                while prod >= p_lot {
                    let projected =
                        inv + (prod as f64) + replen - sales - transport_out - bom_out;
                    if projected <= ceiling {
                        break;
                    }
                    if projected - lot_f < 0.0 {
                        break;
                    }
                    if prod - p_lot < p_moq {
                        if inv + replen - sales - transport_out - bom_out >= 0.0 {
                            prod = 0;
                        }
                        break;
                    }
                    prod -= p_lot;
                }
            }
            prod_raw.insert((p, t), prod);
            inv = inv + (prod as f64) + replen - sales - transport_out - bom_out;
            if inv < 0.0 {
                inv = 0.0;
            }
        }
    }
}

pub struct PostprocessOutput {
    pub updated_facts: Vec<FactRow>,
    pub edits: Vec<PlanEditRow>,
    pub prod_raw: HashMap<PairWeekKey, i64>,
    pub replen_out: HashMap<PairWeekKey, i64>,
    pub release_out: HashMap<PairWeekKey, i64>,
    pub ship_out: HashMap<PairWeekKey, i64>,
    pub warnings: Vec<ModelWarning>,
}

fn restore_firmed_cells(
    model: &LpModel,
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &mut HashMap<PairWeekKey, i64>,
    release_out: &mut HashMap<PairWeekKey, i64>,
) {
    let row_of = |p: usize, t: usize| {
        model.facts_lookup.get(&(
            model.all_pairs[p].location.clone(),
            model.all_pairs[p].sku.clone(),
            model.weeks[t].clone(),
        ))
    };
    for &(p, t) in &model.protected_p {
        let q = row_of(p, t).map(|r| r.production_qty).unwrap_or(0);
        prod_raw.insert((p, t), q);
    }
    let mut restore_r: Vec<(usize, usize)> = model.protected_r.iter().copied().collect();
    restore_r.extend(model.firm_purchase.keys().copied());
    for (p, t) in restore_r {
        let q = row_of(p, t).map(|r| r.replenishment_qty).unwrap_or(0);
        replen_out.insert((p, t), q);
    }
    for (&(p, t), &a) in &model.firm_purchase {
        let key = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
        let e_lt = model.lookups.procurement_lt_map.get(&key).copied().unwrap_or(0);
        let te = t as i64 - e_lt;
        if te >= 0 {
            release_out.insert((p, te as usize), a.round() as i64);
        }
    }
}

fn build_initial_ship_out(x: &[f64], model: &LpModel) -> HashMap<PairWeekKey, i64> {
    let t_len = model.t_len;
    let mut ship_out: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);
    const ZERO_TOL: f64 = 1e-7;
    for (p, pair) in model.all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let (s_min, s_lot) = *model.lookups.shipping_lot_map.get(&key).unwrap_or(&(0, 1));
        for t in 0..t_len {
            let r_val = x[var_idx(p, t, SLOT_R, t_len)];
            let r_pos = if r_val > ZERO_TOL { r_val } else { 0.0 };
            ship_out.insert((p, t), apply_lot_sizing(r_pos, s_min, s_lot));
        }
    }
    // Firmed receipts: shipping part = committed quantity minus the firm purchase arrival.
    for &(p, t) in model.protected_r.iter().chain(model.firm_purchase.keys()) {
        let q = model
            .facts_lookup
            .get(&(
                model.all_pairs[p].location.clone(),
                model.all_pairs[p].sku.clone(),
                model.weeks[t].clone(),
            ))
            .map(|r| r.replenishment_qty)
            .unwrap_or(0) as f64;
        let a = model.firm_purchase.get(&(p, t)).copied().unwrap_or(0.0);
        ship_out.insert((p, t), (q - a).max(0.0).round() as i64);
    }
    ship_out
}

fn write_back_facts_and_edits(
    model: &LpModel,
    req: &OptimizeRequestPayload,
    prod_raw: &HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    release_out: &HashMap<PairWeekKey, i64>,
) -> (Vec<FactRow>, Vec<PlanEditRow>) {
    let t_len = model.t_len;
    let mut opt_map: HashMap<(String, String, String), (i64, i64, i64)> =
        HashMap::with_capacity(model.n * t_len);
    for (p, pair) in model.all_pairs.iter().enumerate() {
        for (t, w) in model.weeks.iter().enumerate() {
            opt_map.insert(
                (pair.location.clone(), pair.sku.clone(), w.clone()),
                (
                    *prod_raw.get(&(p, t)).unwrap_or(&0),
                    *replen_out.get(&(p, t)).unwrap_or(&0),
                    *release_out.get(&(p, t)).unwrap_or(&0),
                ),
            );
        }
    }

    let req_map: HashMap<(String, String, String), f64> = req
        .request_map
        .iter()
        .map(|e| ((e.location.clone(), e.sku.clone(), e.week_start.clone()), e.qty))
        .collect();
    let req_kind_map: HashMap<(String, String), &str> = req
        .request_kind_map
        .iter()
        .map(|e| ((e.location.clone(), e.sku.clone()), e.kind.as_str()))
        .collect();

    let mut updated_facts = Vec::with_capacity(req.facts.len());
    let mut edits = Vec::new();

    for row in &req.facts {
        let key = (row.location.clone(), row.sku.clone(), row.week_start.clone());
        if let Some(&(prod, replen, release)) = opt_map.get(&key) {
            let mut prod_request = prod;
            let mut replen_request = replen;
            let ls_key = (row.location.clone(), row.sku.clone());
            if let (Some(&kind), Some(&req_val_f)) =
                (req_kind_map.get(&ls_key), req_map.get(&key))
            {
                let rounded = req_val_f.round() as i64;
                if kind == "production_qty" {
                    prod_request = rounded;
                } else {
                    replen_request = rounded;
                }
            }

            let orig_prod = row.production_qty;
            let orig_replen = row.replenishment_qty;
            let orig_release = row.order_release_qty.unwrap_or(0);
            if prod != orig_prod || replen != orig_replen || release != orig_release {
                edits.push(PlanEditRow {
                    location: row.location.clone(),
                    sku: row.sku.clone(),
                    week_start: row.week_start.clone(),
                    production_qty: prod,
                    replenishment_qty: replen,
                    production_request: prod_request,
                    replenishment_request: replen_request,
                    order_release_qty: release,
                });
            }

            let mut new_row = row.clone();
            new_row.production_qty = prod;
            new_row.replenishment_qty = replen;
            new_row.production_request = Some(prod_request);
            new_row.replenishment_request = Some(replen_request);
            new_row.order_release_qty = Some(release);
            updated_facts.push(new_row);
        } else {
            let mut new_row = row.clone();
            if new_row.order_release_qty.is_none() {
                new_row.order_release_qty = Some(0);
            }
            updated_facts.push(new_row);
        }
    }

    (updated_facts, edits)
}

/// Full post-processing pipeline returning intermediate clipped maps for analytics.
pub fn extract_postprocess_output(
    x: &[f64],
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> PostprocessOutput {
    let (mut prod_raw, mut replen_out, mut release_out) = round_lp_solution(x, model);
    restore_firmed_cells(model, &mut prod_raw, &mut replen_out, &mut release_out);
    clip_by_capacity(&mut prod_raw, model);

    let mut ship_out = build_initial_ship_out(x, model);
    let mut pp_warnings: Vec<ModelWarning> = Vec::new();
    clip_transport_to_supply(
        &mut prod_raw,
        &mut replen_out,
        &mut ship_out,
        x,
        model,
        &mut pp_warnings,
    );
    clip_excess_inventory(&mut prod_raw, &replen_out, &ship_out, model, 1.2);

    let (updated_facts, edits) =
        write_back_facts_and_edits(model, req, &prod_raw, &replen_out, &release_out);

    PostprocessOutput {
        updated_facts,
        edits,
        prod_raw,
        replen_out,
        release_out,
        ship_out,
        warnings: pp_warnings,
    }
}

/// Full post-processing pipeline (`solver._extract_results` + `solver._write_back_to_facts`).
pub fn extract_and_write_back(
    x: &[f64],
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> (Vec<FactRow>, Vec<PlanEditRow>) {
    let out = extract_postprocess_output(x, model, req);
    (out.updated_facts, out.edits)
}

