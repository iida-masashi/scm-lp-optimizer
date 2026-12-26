//! Capacity of lines, locations and storage, alternate lines, and the safety-stock floor.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::schema::SolverConfig;

use super::lp::{FormulatedLp, SparseRow};
use super::recipes::merged;
use super::{var_idx, AltLineEdge, LpModel, SLOT_I, SLOT_P, SLOT_SS};

/// Rows of the capacity constraints (index into `ub_rows`), by what they limit.
#[derive(Default)]
pub(super) struct CapacityRows {
    /// `(location, line, week)`.
    pub line: HashMap<(String, String, usize), usize>,
    /// `(location, line)`: the row counts hours instead of units.
    pub line_time_based: HashMap<(String, String), bool>,
    /// `(location, week)`.
    pub location: HashMap<(String, usize), usize>,
    /// `(location, week)`.
    pub storage: HashMap<(String, usize), usize>,
}

/// Add the capacity rows and the safety-stock floor.
pub(super) fn add_capacity_rows(model: &LpModel, lp: &mut FormulatedLp) -> CapacityRows {
    let mut rows = CapacityRows::default();
    if model.production_capacity_on {
        let groups = production_groups(model);
        push_line_capacity_rows(model, &groups, &mut rows, lp);
        push_location_capacity_rows(model, &groups.unassigned_locations, &mut rows, lp);
    }
    push_safety_stock_rows(model, lp);
    push_storage_rows(model, &mut rows, lp);
    rows
}

/// Makers grouped by their line, in `all_pairs` insertion order with the further recipes last.
struct ProductionGroups {
    lines: Vec<((String, String), Vec<usize>)>,
    /// Locations that have at least one producible pair without a line.
    unassigned_locations: Vec<String>,
}

fn production_groups(model: &LpModel) -> ProductionGroups {
    let mut line_order: Vec<(String, String)> = Vec::new();
    let mut line_to_pairs: HashMap<(String, String), Vec<usize>> = HashMap::new();
    let mut unassigned_locations: Vec<String> = Vec::new();
    for p in model.all_makers() {
        let pair = &model.all_pairs[model.maker_pair(p)];
        if let Some(line) = model.maker_line(p) {
            let lk = (pair.location.clone(), line.clone());
            if !line_to_pairs.contains_key(&lk) {
                line_order.push(lk.clone());
            }
            line_to_pairs.entry(lk).or_default().push(p);
        } else if !unassigned_locations.contains(&pair.location) {
            unassigned_locations.push(pair.location.clone());
        }
    }
    let lines = line_order
        .into_iter()
        .map(|lk| {
            let pairs = line_to_pairs.remove(&lk).unwrap_or_default();
            (lk, pairs)
        })
        .collect();
    ProductionGroups { lines, unassigned_locations }
}

/// Per line and week: hours rows (`sum(P / (rate * yield)) <= hours`) when every SKU on the line
/// has a rate, else quantity rows (`sum(P) <= capacity`).
fn push_line_capacity_rows(
    model: &LpModel,
    groups: &ProductionGroups,
    rows: &mut CapacityRows,
    lp: &mut FormulatedLp,
) {
    let t_len = model.t_len;
    for ((loc, line), pairs) in &groups.lines {
        let use_time_based = model.line_is_time_based(loc, line, pairs);
        rows.line_time_based.insert((loc.clone(), line.clone()), use_time_based);
        for t in 0..t_len {
            let w = &model.weeks[t];
            let load = |per_unit: &dyn Fn(usize) -> f64| {
                let of = |&p: &usize| model.maker_terms(p, t).into_iter().map(move |(col, v)| (col, v * per_unit(p)));
                merged(pairs.iter().flat_map(of).collect())
            };
            rows.line.insert((loc.clone(), line.clone(), t), lp.ub_rows.len());
            let row = if use_time_based {
                SparseRow {
                    terms: load(&|p| model.hours_per_unit(p, t).unwrap_or(1.0)),
                    rhs: model.line_hours_at(loc, line, t),
                    bottleneck_desc: Some(format!("Line Time Capacity at {loc} ({line}) in Week {w}")),
                }
            } else {
                SparseRow {
                    terms: load(&|_| 1.0),
                    rhs: model.line_cap_at(loc, line, t),
                    bottleneck_desc: Some(format!("Line Qty Capacity at {loc} ({line}) in Week {w}")),
                }
            };
            lp.ub_rows.push(row);
        }
    }
}

/// openSCM `location_capacity_groups`: the location row covers every producible pair of a
/// location that has at least one pair without a line.
fn push_location_capacity_rows(
    model: &LpModel,
    locations: &[String],
    rows: &mut CapacityRows,
    lp: &mut FormulatedLp,
) {
    let t_len = model.t_len;
    for loc in locations {
        let pairs: Vec<usize> = model
            .all_pairs
            .iter()
            .enumerate()
            .filter(|(_, pair)| pair.can_produce && &pair.location == loc)
            .map(|(p, _)| p)
            .collect();
        for t in 0..t_len {
            let w = &model.weeks[t];
            rows.location.insert((loc.clone(), t), lp.ub_rows.len());
            lp.ub_rows.push(SparseRow {
                terms: pairs.iter().map(|&p| (var_idx(p, t, SLOT_P, t_len), 1.0)).collect(),
                rhs: model.loc_cap_at(loc, t),
                bottleneck_desc: Some(format!("Location Capacity at {loc} in Week {w}")),
            });
        }
    }
}

/// Safety-stock floor: `-I[t] - SS[t] <= -target_inv[t]`.
fn push_safety_stock_rows(model: &LpModel, lp: &mut FormulatedLp) {
    let t_len = model.t_len;
    for p in 0..model.n {
        for t in 0..t_len {
            let target = model.target_inv[p][t];
            if target > 0.0 {
                lp.add_ub_row(vec![
                        (var_idx(p, t, SLOT_I, t_len), -1.0),
                        (var_idx(p, t, SLOT_SS, t_len), -1.0),
                    ], -target);
            }
        }
    }
}

/// Storage capacity: `sum(I * uom_coeff) <= max_storage_capacity` per location and week.
fn push_storage_rows(model: &LpModel, rows: &mut CapacityRows, lp: &mut FormulatedLp) {
    if model.lookups.storage_capacity_map.is_empty() {
        return;
    }
    let t_len = model.t_len;
    let mut loc_order: Vec<String> = Vec::new();
    let mut loc_to_pairs: HashMap<String, Vec<usize>> = HashMap::new();
    for (p, pair) in model.all_pairs.iter().enumerate() {
        if !loc_to_pairs.contains_key(&pair.location) {
            loc_order.push(pair.location.clone());
        }
        loc_to_pairs.entry(pair.location.clone()).or_default().push(p);
    }
    for loc in loc_order {
        let Some(&max_cap) = model.lookups.storage_capacity_map.get(&loc) else {
            continue;
        };
        let pairs = &loc_to_pairs[&loc];
        let suom = model.lookups.storage_uom_map.get(&loc);
        let coeffs: Vec<f64> = pairs
            .iter()
            .map(|&p| {
                crate::lookups::storage_uom_coeff(&model.all_pairs[p].sku, suom, &model.lookups.uom_factors)
            })
            .collect();
        for t in 0..t_len {
            let w = &model.weeks[t];
            rows.storage.insert((loc.clone(), t), lp.ub_rows.len());
            lp.ub_rows.push(SparseRow {
                terms: pairs
                    .iter()
                    .zip(&coeffs)
                    .map(|(&p, &coeff)| (var_idx(p, t, SLOT_I, t_len), coeff))
                    .collect(),
                rhs: max_cap,
                bottleneck_desc: Some(format!("Storage Capacity at {loc} in Week {w}")),
            });
        }
    }
}

/// Extra cost of one unit made on alternate line `e` instead of the primary line.
pub fn alt_line_extra_cost(model: &LpModel, cfg: &SolverConfig, e: &AltLineEdge) -> f64 {
    let key = (e.location.clone(), e.sku.clone());
    let base_cost = model.lookups.cost_map.get(&key).copied().unwrap_or(cfg.production_cost);
    (e.alt_cost - base_cost).max(0.01)
}

/// `PA[e, t]`: production of an item on an alternate line instead of its primary one.
pub(super) fn add_alt_line_vars(model: &LpModel, cfg: &SolverConfig, rows: &mut CapacityRows, lp: &mut FormulatedLp) {
    // Without capacity limits there is no reason to leave the primary line.
    if model.alt_line_edges.is_empty() || !model.production_capacity_on {
        return;
    }

    let t_len = model.t_len;
    let base = lp.add_block(model.alt_line_edges.len() * t_len);
    lp.pa_base = Some(base);

    for (e_idx, e) in model.alt_line_edges.iter().enumerate() {
        let extra = cfg.cost_weights.production * alt_line_extra_cost(model, cfg, e);
        for t in 0..t_len {
            if model.is_protected(e.p, t, false) || model.maker_blocked(e.p, t) {
                lp.bounds[base + e_idx * t_len + t] = (0.0, 0.0);
            }
            lp.c[base + e_idx * t_len + t] = extra;
        }
    }

    // Alternate lines without primary SKUs still need a capacity row.
    let mut alt_lines_needed: BTreeSet<(String, String)> = BTreeSet::new();
    for e in &model.alt_line_edges {
        alt_lines_needed.insert((e.location.clone(), e.alt_line.clone()));
    }
    for (loc_a, ln_a) in &alt_lines_needed {
        if rows.line.contains_key(&(loc_a.clone(), ln_a.clone(), 0)) {
            continue;
        }
        for t in 0..t_len {
            rows.line.insert((loc_a.clone(), ln_a.clone(), t), lp.ub_rows.len());
            lp.ub_rows.push(SparseRow {
                terms: Vec::new(),
                rhs: model.line_cap_at(loc_a, ln_a, t),
                bottleneck_desc: Some(format!(
                    "Line Qty Capacity at {loc_a} ({ln_a}) in Week {}",
                    model.weeks[t]
                )),
            });
        }
    }

    // PA cannot exceed the SKU's own production: -P + sum(PA) <= 0
    let mut p_to_edges: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (e_idx, e) in model.alt_line_edges.iter().enumerate() {
        p_to_edges.entry(e.p).or_default().push(e_idx);
    }
    for (p_idx, edges) in &p_to_edges {
        for t in 0..t_len {
            let mut terms = vec![(var_idx(*p_idx, t, SLOT_P, t_len), -1.0)];
            for &e_idx in edges {
                terms.push((base + e_idx * t_len + t, 1.0));
            }
            lp.add_ub_row(terms, 0.0);
        }
    }

    // Capacity consumption on primary and alternate lines.
    for (e_idx, e) in model.alt_line_edges.iter().enumerate() {
        let key = (e.location.clone(), e.sku.clone());
        let prim_line = model.lookups.sku_to_line.get(&key);
        let prim_time = prim_line
            .and_then(|l| rows.line_time_based.get(&(e.location.clone(), l.clone())))
            .copied()
            .unwrap_or(false);
        let alt_time = rows
            .line_time_based
            .get(&(e.location.clone(), e.alt_line.clone()))
            .copied()
            .unwrap_or(false);
        for t in 0..t_len {
            let hours = model.hours_per_unit(e.p, t);
            let pa_v = base + e_idx * t_len + t;
            if let Some(pl) = prim_line {
                if let Some(&r) = rows.line.get(&(e.location.clone(), pl.clone(), t)) {
                    let coeff = match (prim_time, hours) {
                        (true, Some(h)) => h,
                        _ => 1.0,
                    };
                    lp.ub_rows[r].terms.push((pa_v, -coeff));
                }
            }
            if let Some(&r) = rows.line.get(&(e.location.clone(), e.alt_line.clone(), t)) {
                let coeff = match (alt_time, hours) {
                    (true, Some(h)) => h / e.efficiency,
                    _ => 1.0 / e.efficiency,
                };
                lp.ub_rows[r].terms.push((pa_v, coeff));
            }
        }
    }
}
