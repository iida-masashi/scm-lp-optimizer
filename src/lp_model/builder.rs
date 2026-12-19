use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::NaiveDate;

use crate::graph::{
    assert_uniform_weekly_axis, bucket_receipts_by_week, compute_safety_stock_target,
    propagate_downstream_demand, BomWindows,
};
use crate::lookups::{
    apply_profit_masters, build_capacity_calendar, build_master_lookups, MasterLookups,
};
use crate::schema::{
    FactRow, ModelWarning, OptimizeRequestPayload, OptimizerError, SolverConfig,
};

use super::cost::{bom_factor, compute_value_added_costs};
use super::{
    cell_protected, compute_projected_lot_expiries, route_unit_cost, AltLineEdge, LpModel,
    PairNode,
};

struct TransportGraph {
    consumers: HashMap<usize, Vec<(usize, i64, f64)>>,
    edges: Vec<(usize, usize, i64, f64)>,
    dynamic_edges: Vec<(usize, usize, i64, f64)>,
    replen_cost_by_dst: HashMap<usize, f64>,
    has_quota_split: bool,
}

struct FirmAndProtected {
    firm_purchase: HashMap<(usize, usize), f64>,
    firm_purchase_rhs: HashMap<(usize, usize), f64>,
    protected_p: HashSet<(usize, usize)>,
    protected_r: HashSet<(usize, usize)>,
    protected_e: HashSet<(usize, usize)>,
    has_firm_cells: bool,
}

/// Build the backend-agnostic LP model (`solver_lp_model._build_lp_model`).
/// Returns `Ok(None)` when `facts` is empty or has no pairs.
pub fn build_lp_model(req: &OptimizeRequestPayload) -> Result<Option<LpModel>, OptimizerError> {
    if req.facts.is_empty() {
        return Ok(None);
    }

    let mut lookups = build_master_lookups(
        &req.lines,
        &req.bom,
        &req.transport_routes,
        &req.item_locations,
        &req.init_inventory,
        &req.locations,
        &req.line_eligibility,
        &req.uom_factors,
    );
    if req.config.profit_maximization {
        apply_profit_masters(&mut lookups);
    }
    apply_init_lot_fallback(&mut lookups, &req.init_lots);

    let (facts_pairs, weeks) = collect_pairs_and_weeks(&req.facts);
    let t_len = weeks.len();
    assert_uniform_weekly_axis(&weeks)?;

    let (all_pairs, pair_idx_map, ghost_pairs, warnings) =
        build_pairs_and_ghosts(&lookups, &facts_pairs);

    let n = all_pairs.len();
    if n == 0 {
        return Ok(None);
    }

    let (bom_consumers, bom_win_map) = build_bom_adjacency(&lookups, &pair_idx_map);
    let tr = build_transport_graph(&lookups, &pair_idx_map, &req.config);
    let (supply_p_lt, supply_r_lt) =
        compute_supply_lead_times(&all_pairs, &lookups, &tr.consumers);

    let (facts_lookup, demand, mut demand_for_target) =
        build_demand_matrices(&req.facts, &all_pairs, &weeks);

    let bom_windows = BomWindows {
        windows: bom_win_map,
        weeks: weeks.clone(),
    };
    propagate_downstream_demand(
        &mut demand_for_target,
        &bom_consumers,
        &tr.consumers,
        n,
        t_len,
        &bom_windows,
    );

    let target_inv = build_target_inventory(
        &all_pairs,
        &weeks,
        &lookups,
        &facts_lookup,
        &demand_for_target,
        req.config.terminal_lookback_weeks,
    );
    let receipts_opt = build_scheduled_receipts(&req.scheduled_receipts, &weeks, &pair_idx_map, n);
    let calendar = build_capacity_calendar(
        &lookups.line_capacity,
        &lookups.location_capacity,
        &lookups.line_hours,
        &req.capacity_overrides,
        &weeks,
    );
    let value_added_map = compute_value_added_costs(&lookups);
    let projected_expiries = build_projected_expiries(
        &req.init_lots,
        &weeks,
        &pair_idx_map,
        &lookups,
        &demand_for_target,
        n,
    );
    let firm = build_firm_and_protected(&all_pairs, &weeks, &lookups, &facts_lookup);
    let alt_line_edges = build_alt_line_edges(&all_pairs, &lookups, &req.config);

    let backorder_sku_set: HashSet<&str> =
        req.backorder_skus.iter().map(|s| s.as_str()).collect();
    let backorder_pairs: HashSet<usize> = all_pairs
        .iter()
        .enumerate()
        .filter(|(_, pair)| backorder_sku_set.contains(pair.sku.as_str()))
        .map(|(p, _)| p)
        .collect();

    Ok(Some(LpModel {
        lookups,
        all_pairs,
        pair_idx_map,
        n,
        t_len,
        weeks,
        facts_lookup,
        demand,
        target_inv,
        receipts: receipts_opt,
        calendar,
        backorder_pairs,
        bom_consumers,
        bom_windows,
        transport_consumers: tr.consumers,
        transport_edges: tr.edges,
        has_quota_split: tr.has_quota_split,
        supply_p_lt,
        supply_r_lt,
        replen_cost_by_dst: tr.replen_cost_by_dst,
        value_added_map,
        ghost_pairs,
        projected_expiries,
        alt_line_edges,
        dynamic_transport_edges: tr.dynamic_edges,
        firm_purchase: firm.firm_purchase,
        firm_purchase_rhs: firm.firm_purchase_rhs,
        protected_p: firm.protected_p,
        protected_r: firm.protected_r,
        protected_e: firm.protected_e,
        has_firm_cells: firm.has_firm_cells,
        relax_firm: false,
        zero_tol: if req.config.legacy_openscm_parity { super::ZERO_TOL } else { super::PLAN_ZERO_TOL },
        warnings,
    }))
}

/// Opening inventory defaults to the sum of initial lots when no `init_inventory` row exists.
fn apply_init_lot_fallback(
    lookups: &mut MasterLookups,
    init_lots: &[crate::schema::InitLotRow],
) {
    let mut lot_sum: HashMap<(String, String), f64> = HashMap::new();
    for l in init_lots {
        if l.qty > 0.0 {
            *lot_sum
                .entry((l.location.clone(), l.sku.clone()))
                .or_insert(0.0) += l.qty;
        }
    }
    for (k, q) in lot_sum {
        lookups.init_inv_map.entry(k).or_insert(q);
    }
}

fn collect_pairs_and_weeks(facts: &[FactRow]) -> (BTreeSet<(String, String)>, Vec<String>) {
    let mut ls_pairs_set: BTreeSet<(String, String)> = BTreeSet::new();
    let mut weeks_set: BTreeSet<String> = BTreeSet::new();
    for f in facts {
        ls_pairs_set.insert((f.location.clone(), f.sku.clone()));
        weeks_set.insert(f.week_start.clone());
    }
    (ls_pairs_set, weeks_set.into_iter().collect())
}

fn build_pairs_and_ghosts(
    lookups: &MasterLookups,
    facts_pairs: &BTreeSet<(String, String)>,
) -> (
    Vec<PairNode>,
    HashMap<(String, String), usize>,
    HashSet<usize>,
    Vec<ModelWarning>,
) {
    let manufactured_skus: HashSet<String> = lookups
        .bom_list
        .iter()
        .map(|r| r.parent_sku.clone())
        .collect();

    let mut all_pairs = Vec::with_capacity(facts_pairs.len());
    let mut pair_idx_map = HashMap::with_capacity(facts_pairs.len());
    for (loc, sku) in facts_pairs {
        let key = (loc.clone(), sku.clone());
        let can_produce =
            lookups.location_capacity.contains_key(loc) && lookups.bom_keys.contains(&key);
        let can_replenish = lookups.transport_keys.contains(&key);
        let can_procure = match lookups.can_procure_override_map.get(&key) {
            Some(&cp) => cp,
            None => !can_produce && !can_replenish && !manufactured_skus.contains(sku),
        };
        let p_idx = all_pairs.len();
        pair_idx_map.insert(key, p_idx);
        all_pairs.push(PairNode {
            location: loc.clone(),
            sku: sku.clone(),
            can_produce,
            can_replenish,
            can_procure,
        });
    }

    // Ghost suppliers: pairs that feed a facts pair via transport/BOM but have no facts rows.
    let mut ghost_needed: BTreeSet<(String, String)> = BTreeSet::new();
    for r in &lookups.transport_list {
        if facts_pairs.contains(&(r.to_location.clone(), r.sku.clone())) {
            ghost_needed.insert((r.from_location.clone(), r.sku.clone()));
        }
    }
    for r in &lookups.bom_list {
        if facts_pairs.contains(&(r.target_location.clone(), r.parent_sku.clone())) {
            ghost_needed.insert((r.source_location.clone(), r.child_sku.clone()));
        }
    }
    let mut ghost_pairs: HashSet<usize> = HashSet::new();
    let mut warnings: Vec<ModelWarning> = Vec::new();
    for (loc, sku) in ghost_needed.difference(facts_pairs) {
        let p_idx = all_pairs.len();
        ghost_pairs.insert(p_idx);
        pair_idx_map.insert((loc.clone(), sku.clone()), p_idx);
        all_pairs.push(PairNode {
            location: loc.clone(),
            sku: sku.clone(),
            can_produce: false,
            can_replenish: false,
            can_procure: false,
        });
        warnings.push(ModelWarning {
            code: "supplier_pair_missing_in_facts".to_string(),
            location: Some(loc.clone()),
            sku: Some(sku.clone()),
            week: None,
            message: "供給元の計画行が無いため、期首在庫と入荷予定だけを供給として扱いました。"
                .to_string(),
        });
    }

    (all_pairs, pair_idx_map, ghost_pairs, warnings)
}

fn build_bom_adjacency(
    lookups: &MasterLookups,
    pair_idx_map: &HashMap<(String, String), usize>,
) -> (
    HashMap<usize, Vec<(usize, f64, i64)>>,
    HashMap<usize, Vec<(Option<String>, Option<String>)>>,
) {
    let mut bom_consumers: HashMap<usize, Vec<(usize, f64, i64)>> = HashMap::new();
    let mut bom_win_map: HashMap<usize, Vec<(Option<String>, Option<String>)>> = HashMap::new();
    for r in &lookups.bom_list {
        let src = (r.source_location.clone(), r.child_sku.clone());
        let parent = (r.target_location.clone(), r.parent_sku.clone());
        if let (Some(&src_p), Some(&parent_p)) = (pair_idx_map.get(&src), pair_idx_map.get(&parent))
        {
            let prod_lt = *lookups.prod_lt_map.get(&parent).unwrap_or(&0);
            let yr = *lookups.yield_map.get(&parent).unwrap_or(&1.0);
            let effective_qty = bom_factor(r.quantity, r.scrap_rate, yr);
            bom_consumers
                .entry(src_p)
                .or_default()
                .push((parent_p, effective_qty, prod_lt));
            bom_win_map
                .entry(src_p)
                .or_default()
                .push((r.valid_from.clone(), r.valid_to.clone()));
        }
    }
    (bom_consumers, bom_win_map)
}

fn build_transport_graph(
    lookups: &MasterLookups,
    pair_idx_map: &HashMap<(String, String), usize>,
    cfg: &SolverConfig,
) -> TransportGraph {
    let mut quota_groups: HashMap<(String, String), Vec<(usize, Option<f64>)>> = HashMap::new();
    for (r_idx, r) in lookups.transport_list.iter().enumerate() {
        let dst_key = (r.to_location.clone(), r.sku.clone());
        quota_groups
            .entry(dst_key)
            .or_default()
            .push((r_idx, r.quota_pct));
    }

    let mut route_multiplier: Vec<f64> = vec![1.0; lookups.transport_list.len()];
    let mut has_quota_split = false;
    let mut dynamic_dsts: HashSet<(String, String)> = HashSet::new();
    for (dst_key, entries) in &quota_groups {
        if entries.len() >= 2 && entries.iter().all(|(_, p)| p.is_some()) {
            let total: f64 = entries.iter().filter_map(|(_, p)| *p).sum();
            let denom = if total > 0.0 { total } else { 1.0 };
            for &(r_idx, p_opt) in entries {
                route_multiplier[r_idx] = p_opt.unwrap_or(0.0) / denom;
            }
            has_quota_split = true;
        } else {
            if cfg.dynamic_sourcing && entries.len() >= 2 {
                dynamic_dsts.insert(dst_key.clone());
            }
            // Winner by (transport_lt, transport_cost_per_unit) ascending; tie-broken by first index
            let winner_idx = entries
                .iter()
                .min_by(|&&(idx_a, _), &&(idx_b, _)| {
                    let ra = &lookups.transport_list[idx_a];
                    let rb = &lookups.transport_list[idx_b];
                    let lt_a = ra.transport_lt.unwrap_or(0);
                    let lt_b = rb.transport_lt.unwrap_or(0);
                    let cost_a = ra.transport_cost_per_unit.unwrap_or(0.0);
                    let cost_b = rb.transport_cost_per_unit.unwrap_or(0.0);
                    lt_a.cmp(&lt_b)
                        .then_with(|| {
                            cost_a
                                .partial_cmp(&cost_b)
                                .unwrap_or(std::cmp::Ordering::Equal)
                        })
                        .then_with(|| idx_a.cmp(&idx_b))
                })
                .map(|&(idx, _)| idx)
                .unwrap();
            for &(r_idx, _) in entries {
                route_multiplier[r_idx] = if r_idx == winner_idx { 1.0 } else { 0.0 };
            }
        }
    }

    let mut consumers: HashMap<usize, Vec<(usize, i64, f64)>> = HashMap::new();
    let mut edges: Vec<(usize, usize, i64, f64)> = Vec::new();
    let mut replen_cost_by_dst: HashMap<usize, f64> = HashMap::new();
    let mut dynamic_edges: Vec<(usize, usize, i64, f64)> = Vec::new();
    for (r_idx, r) in lookups.transport_list.iter().enumerate() {
        let src = (r.from_location.clone(), r.sku.clone());
        let dst = (r.to_location.clone(), r.sku.clone());
        if let (Some(&src_p), Some(&dst_p)) = (pair_idx_map.get(&src), pair_idx_map.get(&dst)) {
            let trans_lt = r.transport_lt.unwrap_or(0);
            let cost = route_unit_cost(r.transport_cost_per_unit, cfg);
            let mult = route_multiplier[r_idx];
            if mult > 0.0 {
                *replen_cost_by_dst.entry(dst_p).or_insert(0.0) += mult * cost;
            }
            let is_dynamic = dynamic_dsts.contains(&dst);
            if is_dynamic {
                edges.push((src_p, dst_p, trans_lt, cost));
                dynamic_edges.push((src_p, dst_p, trans_lt, cost));
            }
            if mult <= 0.0 {
                continue;
            }
            if !is_dynamic {
                edges.push((src_p, dst_p, trans_lt, cost));
            }
            consumers
                .entry(src_p)
                .or_default()
                .push((dst_p, trans_lt, mult));
        }
    }

    TransportGraph {
        consumers,
        edges,
        dynamic_edges,
        replen_cost_by_dst,
        has_quota_split,
    }
}

fn compute_supply_lead_times(
    all_pairs: &[PairNode],
    lookups: &MasterLookups,
    transport_consumers: &HashMap<usize, Vec<(usize, i64, f64)>>,
) -> (HashMap<usize, i64>, HashMap<usize, i64>) {
    let mut supply_p_lt: HashMap<usize, i64> = HashMap::new();
    for (p, pair) in all_pairs.iter().enumerate() {
        if pair.can_produce {
            let key = (pair.location.clone(), pair.sku.clone());
            let lt = *lookups
                .prod_block_lt_map
                .get(&key)
                .or_else(|| lookups.prod_lt_map.get(&key))
                .unwrap_or(&0);
            supply_p_lt.insert(p, lt);
        }
    }
    let mut supply_r_lt: HashMap<usize, i64> = HashMap::new();
    for consumers in transport_consumers.values() {
        for &(dst_p, trans_lt, _) in consumers {
            let entry = supply_r_lt.entry(dst_p).or_insert(0);
            if trans_lt > *entry {
                *entry = trans_lt;
            }
        }
    }
    (supply_p_lt, supply_r_lt)
}

fn build_demand_matrices(
    facts: &[FactRow],
    all_pairs: &[PairNode],
    weeks: &[String],
) -> (
    HashMap<(String, String, String), FactRow>,
    Vec<Vec<f64>>,
    Vec<Vec<f64>>,
) {
    let n = all_pairs.len();
    let t_len = weeks.len();
    let mut demand = vec![vec![0.0; t_len]; n];
    let mut demand_for_target = vec![vec![0.0; t_len]; n];
    let mut facts_lookup: HashMap<(String, String, String), FactRow> =
        HashMap::with_capacity(facts.len());
    for f in facts {
        facts_lookup.insert(
            (f.location.clone(), f.sku.clone(), f.week_start.clone()),
            f.clone(),
        );
    }
    for (p, pair) in all_pairs.iter().enumerate() {
        for (t, w) in weeks.iter().enumerate() {
            if let Some(row) =
                facts_lookup.get(&(pair.location.clone(), pair.sku.clone(), w.clone()))
            {
                demand[p][t] = row.sales_qty;
                demand_for_target[p][t] = row.sales_qty;
            }
        }
    }
    (facts_lookup, demand, demand_for_target)
}

fn build_target_inventory(
    all_pairs: &[PairNode],
    weeks: &[String],
    lookups: &MasterLookups,
    facts_lookup: &HashMap<(String, String, String), FactRow>,
    demand_for_target: &[Vec<f64>],
    terminal_lookback_weeks: Option<usize>,
) -> Vec<Vec<f64>> {
    let n = all_pairs.len();
    let t_len = weeks.len();
    let mut target_inv = vec![vec![0.0; t_len]; n];
    for (p, pair) in all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let ss_weeks = lookups
            .ss_weeks_map
            .get(&key)
            .copied()
            .or_else(|| {
                weeks.first().and_then(|w0| {
                    facts_lookup
                        .get(&(pair.location.clone(), pair.sku.clone(), w0.clone()))
                        .and_then(|f| f.safety_stock_weeks)
                })
            })
            .unwrap_or(0.0);
        if ss_weeks > 0.0 {
            target_inv[p] = compute_safety_stock_target(
                &demand_for_target[p],
                ss_weeks,
                terminal_lookback_weeks,
            );
        }
    }
    target_inv
}

fn build_scheduled_receipts(
    scheduled_receipts: &[crate::schema::ScheduledReceiptRow],
    weeks: &[String],
    pair_idx_map: &HashMap<(String, String), usize>,
    n: usize,
) -> Option<Vec<Vec<f64>>> {
    if scheduled_receipts.is_empty() {
        return None;
    }
    let receipts_map = bucket_receipts_by_week(scheduled_receipts, weeks);
    if receipts_map.is_empty() {
        return None;
    }
    let t_len = weeks.len();
    let mut r_mat = vec![vec![0.0; t_len]; n];
    let week_idx: HashMap<&str, usize> = weeks
        .iter()
        .enumerate()
        .map(|(t, w)| (w.as_str(), t))
        .collect();
    for ((loc, sku), weekmap) in receipts_map {
        if let Some(&p) = pair_idx_map.get(&(loc, sku)) {
            for (w, qty) in weekmap {
                if let Some(&t) = week_idx.get(w.as_str()) {
                    r_mat[p][t] += qty;
                }
            }
        }
    }
    Some(r_mat)
}

fn build_projected_expiries(
    init_lots: &[crate::schema::InitLotRow],
    weeks: &[String],
    pair_idx_map: &HashMap<(String, String), usize>,
    lookups: &MasterLookups,
    demand_for_target: &[Vec<f64>],
    n: usize,
) -> Option<Vec<Vec<f64>>> {
    if init_lots.is_empty() {
        return None;
    }
    let week_dates: Vec<NaiveDate> = weeks
        .iter()
        .filter_map(|w| NaiveDate::parse_from_str(w, "%Y-%m-%d").ok())
        .collect();
    if week_dates.len() != weeks.len() {
        return None;
    }
    let t_len = weeks.len();
    let mut by_pair: HashMap<(String, String), Vec<(f64, NaiveDate)>> = HashMap::new();
    for l in init_lots {
        if l.qty <= 0.0 {
            continue;
        }
        let Some(exp) = l.expiry_week.as_deref() else {
            continue;
        };
        let exp10: String = exp.chars().take(10).collect();
        let Ok(d) = NaiveDate::parse_from_str(&exp10, "%Y-%m-%d") else {
            continue;
        };
        by_pair
            .entry((l.location.clone(), l.sku.clone()))
            .or_default()
            .push((l.qty, d));
    }
    let mut projected_expiries: Option<Vec<Vec<f64>>> = None;
    for (key, lots) in by_pair {
        let Some(&p) = pair_idx_map.get(&key) else {
            continue;
        };
        let min_rem = lookups.min_rem_shelf_map.get(&key).copied().unwrap_or(0);
        let exp = compute_projected_lot_expiries(&lots, &demand_for_target[p], &week_dates, min_rem);
        if !exp.is_empty() {
            let m = projected_expiries.get_or_insert_with(|| vec![vec![0.0; t_len]; n]);
            for (t, q) in exp {
                m[p][t] += q;
            }
        }
    }
    projected_expiries
}

fn build_firm_and_protected(
    all_pairs: &[PairNode],
    weeks: &[String],
    lookups: &MasterLookups,
    facts_lookup: &HashMap<(String, String, String), FactRow>,
) -> FirmAndProtected {
    let t_len = weeks.len();
    let mut firm_purchase: HashMap<(usize, usize), f64> = HashMap::new();
    for (p, pair) in all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let e_lt = lookups.procurement_lt_map.get(&key).copied().unwrap_or(0);
        for t in 0..t_len {
            let row = facts_lookup.get(&(key.0.clone(), key.1.clone(), weeks[t].clone()));
            if !cell_protected(row, t, true) {
                continue;
            }
            let r_qty = row.map(|r| r.replenishment_qty as f64).unwrap_or(0.0);
            let a = if !pair.can_procure {
                0.0
            } else if !pair.can_replenish {
                r_qty
            } else {
                let te = t as i64 - e_lt;
                if te >= 0 {
                    let rel = facts_lookup
                        .get(&(key.0.clone(), key.1.clone(), weeks[te as usize].clone()))
                        .and_then(|r| r.order_release_qty)
                        .unwrap_or(0) as f64;
                    r_qty.min(rel)
                } else {
                    0.0
                }
            };
            firm_purchase.insert((p, t), a);
        }
    }

    let mut firm_purchase_rhs: HashMap<(usize, usize), f64> = HashMap::new();
    let mut protected_p: HashSet<(usize, usize)> = HashSet::new();
    let mut protected_r: HashSet<(usize, usize)> = HashSet::new();
    let mut protected_e: HashSet<(usize, usize)> = HashSet::new();
    for (&(p, t), &a) in &firm_purchase {
        let key = (all_pairs[p].location.clone(), all_pairs[p].sku.clone());
        let e_lt = lookups.procurement_lt_map.get(&key).copied().unwrap_or(0);
        let te = t as i64 - e_lt;
        if te < 0 {
            firm_purchase_rhs.insert((p, t), a);
        } else {
            protected_e.insert((p, te as usize));
        }
    }
    for (p, pair) in all_pairs.iter().enumerate() {
        for t in 0..t_len {
            let row = facts_lookup.get(&(pair.location.clone(), pair.sku.clone(), weeks[t].clone()));
            if pair.can_produce && cell_protected(row, t, false) {
                protected_p.insert((p, t));
            }
            if pair.can_replenish && cell_protected(row, t, true) {
                protected_r.insert((p, t));
            }
        }
    }
    let has_firm_cells =
        !(protected_p.is_empty() && protected_r.is_empty() && protected_e.is_empty());

    FirmAndProtected {
        firm_purchase,
        firm_purchase_rhs,
        protected_p,
        protected_r,
        protected_e,
        has_firm_cells,
    }
}

fn build_alt_line_edges(
    all_pairs: &[PairNode],
    lookups: &MasterLookups,
    cfg: &SolverConfig,
) -> Vec<AltLineEdge> {
    let mut alt_line_edges: Vec<AltLineEdge> = Vec::new();
    for (p, pair) in all_pairs.iter().enumerate() {
        if !pair.can_produce {
            continue;
        }
        let key = (pair.location.clone(), pair.sku.clone());
        let Some(elig) = lookups.line_eligibility_map.get(&key) else {
            continue;
        };
        let prim_line = lookups.sku_to_line.get(&key);
        let base_cost = lookups
            .cost_map
            .get(&key)
            .copied()
            .unwrap_or(cfg.production_cost);
        for (rank_i, (alt_line, eff)) in elig.iter().enumerate() {
            if Some(alt_line) == prim_line {
                continue;
            }
            let eff_val = eff.max(0.01);
            alt_line_edges.push(AltLineEdge {
                p,
                location: pair.location.clone(),
                sku: pair.sku.clone(),
                alt_line: alt_line.clone(),
                efficiency: eff_val,
                alt_cost: base_cost / eff_val + 0.01 * (rank_i as f64 + 1.0),
            });
        }
    }
    alt_line_edges
}
