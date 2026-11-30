use std::collections::{BTreeMap, BTreeSet, HashMap};

use crate::schema::SolverConfig;

use super::cost::{
    compute_pair_cost, compute_supply_unit_costs, profit_ss_penalty_cap, shortage_cost_at,
    PairCost,
};
use super::{
    cell_protected, var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R, SLOT_SS, SLOT_U, V_SLOTS,
};

/// Sparse linear constraint row: `sum(coeff * x[var_idx]) == rhs` or `<= rhs`.
#[derive(Debug, Clone)]
pub struct SparseRow {
    pub terms: Vec<(usize, f64)>,
    pub rhs: f64,
    /// Optional human-readable description if this inequality constraint is a capacity/storage bottleneck candidate.
    pub bottleneck_desc: Option<String>,
}

/// Complete assembled matrix problem ready for an LP solver.
#[derive(Debug, Clone)]
pub struct FormulatedLp {
    pub num_vars: usize,
    pub c: Vec<f64>,
    /// Variable bounds `(lb, ub)` where `ub = f64::INFINITY` means unbounded above.
    pub bounds: Vec<(f64, f64)>,
    pub eq_rows: Vec<SparseRow>,
    pub ub_rows: Vec<SparseRow>,
    /// First column of the alternate-line `PA` block (`alt_line_edges.len() * t_len` columns).
    pub pa_base: Option<usize>,
    /// `(location, line, week) -> index into ub_rows` of the line capacity row (used by the MILP setup-time term).
    pub line_row_idx: HashMap<(String, String, usize), usize>,
    /// `(location, line) -> (time_based, line_hours, max_qty_capacity)`.
    pub line_mode: HashMap<(String, String), (bool, f64, f64)>,
}

/// openSCM `_highs_apply_relax_firm`: patch an already formulated (strict) LP in place so that
/// protected P/R/E columns get lower bound 0 (upper bound kept) and cost `-firm_reward`.
/// Everything else (incl. Network-Design `TR` pinning) stays exactly as built.
pub fn apply_relax_firm(model: &LpModel, cfg: &SolverConfig, lp: &mut FormulatedLp) {
    let t_len = model.t_len;
    let mut max_shortage = cfg.shortage_penalty;
    for pr in model.lookups.price_map.values() {
        max_shortage = max_shortage.max(*pr);
    }
    if cfg.profit_maximization {
        for pr in model.facts_lookup.values().filter_map(|r| r.unit_price) {
            max_shortage = max_shortage.max(pr);
        }
    }
    let firm_reward = 10.0 * max_shortage;
    let mut patch = |vi: usize| {
        lp.bounds[vi].0 = 0.0;
        lp.c[vi] = -firm_reward;
    };
    for &(p, t) in &model.protected_p {
        patch(var_idx(p, t, SLOT_P, t_len));
    }
    for &(p, t) in &model.protected_r {
        patch(var_idx(p, t, SLOT_R, t_len));
    }
    for &(p, t) in &model.protected_e {
        patch(var_idx(p, t, SLOT_E, t_len));
    }
}

/// Formulate the full LP (variables, bounds, objective, equality and inequality constraints,
/// Network Design `TR` edges, and plan-stability `D` variables).
pub fn formulate_lp(model: &LpModel, cfg: &SolverConfig) -> FormulatedLp {
    let n = model.n;
    let t_len = model.t_len;
    let base_vars = n * t_len * V_SLOTS;

    let mut bounds = build_variable_bounds(model, base_vars);
    let mut c = build_objective(model, cfg, base_vars);

    let use_network_design =
        cfg.formulation_mode != "glop" && !model.has_quota_split && !model.transport_edges.is_empty();

    let mut eq_rows = build_inventory_balance_rows(model, use_network_design);
    let (mut ub_rows, mut line_row_idx, line_time_based) =
        build_inequality_rows(model);

    let mut num_vars = base_vars;
    let pa_base = add_alt_line_vars(
        model,
        cfg,
        &mut num_vars,
        &mut bounds,
        &mut c,
        &mut ub_rows,
        &mut line_row_idx,
        &line_time_based,
    );

    if use_network_design {
        add_network_design_vars(
            model,
            &mut num_vars,
            &mut bounds,
            &mut c,
            &mut eq_rows,
        );
    }

    if cfg.plan_stability_lambda > 0.0 {
        add_plan_stability_vars(
            model,
            cfg.plan_stability_lambda,
            &mut num_vars,
            &mut bounds,
            &mut c,
            &mut ub_rows,
        );
    }

    let line_mode: HashMap<(String, String), (bool, f64, f64)> = line_time_based
        .iter()
        .map(|(k, &tb)| {
            let hours = model.lookups.line_hours.get(k).copied().unwrap_or(0.0);
            let max_cap = model.lookups.line_capacity.get(k).copied().unwrap_or(0.0);
            (k.clone(), (tb, hours, max_cap))
        })
        .collect();

    FormulatedLp {
        num_vars,
        c,
        bounds,
        eq_rows,
        ub_rows,
        pa_base,
        line_row_idx,
        line_mode,
    }
}

fn build_variable_bounds(model: &LpModel, base_vars: usize) -> Vec<(f64, f64)> {
    let t_len = model.t_len;
    let mut bounds = vec![(0.0, f64::INFINITY); base_vars];

    // Firm purchase pins E at the order week `t - e_lt` (arrival week is protected).
    let mut firm_e_at: HashMap<(usize, usize), f64> = HashMap::new();
    for (&(p, t), &a) in &model.firm_purchase {
        let key = (model.all_pairs[p].location.clone(), model.all_pairs[p].sku.clone());
        let e_lt = model.lookups.procurement_lt_map.get(&key).copied().unwrap_or(0);
        let te = t as i64 - e_lt;
        if te >= 0 {
            firm_e_at.insert((p, te as usize), a);
        }
    }

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let pcap = model.lookups.procurement_capacity_map.get(&key).copied();
        let e_lt = if pair.can_procure {
            *model.lookups.procurement_lt_map.get(&key).unwrap_or(&0)
        } else {
            0
        };
        let p_lt_val = *model.supply_p_lt.get(&p).unwrap_or(&0);
        let r_lt_val = *model.supply_r_lt.get(&p).unwrap_or(&0);

        for t in 0..t_len {
            let t_i64 = t as i64;
            let row = model
                .facts_lookup
                .get(&(pair.location.clone(), pair.sku.clone(), model.weeks[t].clone()));

            if !pair.can_produce {
                bounds[var_idx(p, t, SLOT_P, t_len)] = (0.0, 0.0);
            } else if cell_protected(row, t, false) {
                let p_qty = row.map(|r| r.production_qty as f64).unwrap_or(0.0);
                bounds[var_idx(p, t, SLOT_P, t_len)] = (p_qty, p_qty);
            } else if t_i64 < p_lt_val {
                bounds[var_idx(p, t, SLOT_P, t_len)] = (0.0, 0.0);
            }

            if !pair.can_replenish {
                bounds[var_idx(p, t, SLOT_R, t_len)] = (0.0, 0.0);
            } else if cell_protected(row, t, true) {
                let fp = model.firm_purchase.get(&(p, t)).copied().unwrap_or(0.0);
                let r_qty = (row.map(|r| r.replenishment_qty as f64).unwrap_or(0.0) - fp).max(0.0);
                bounds[var_idx(p, t, SLOT_R, t_len)] = (r_qty, r_qty);
            } else if t_i64 < r_lt_val {
                bounds[var_idx(p, t, SLOT_R, t_len)] = (0.0, 0.0);
            }

            if !pair.can_procure {
                bounds[var_idx(p, t, SLOT_E, t_len)] = (0.0, 0.0);
            } else if e_lt > 0 && (t_i64 + e_lt) > (t_len as i64 - 1) {
                bounds[var_idx(p, t, SLOT_E, t_len)] = (0.0, 0.0);
            } else if let Some(cap) = pcap {
                bounds[var_idx(p, t, SLOT_E, t_len)] = (0.0, cap);
            }

            if let Some(&a) = firm_e_at.get(&(p, t)) {
                bounds[var_idx(p, t, SLOT_E, t_len)] = (a, a);
            }

            let u_ub = if model.backorder_pairs.contains(&p) {
                model.demand[p][0..=t].iter().sum()
            } else {
                model.demand[p][t]
            };
            bounds[var_idx(p, t, SLOT_U, t_len)] = (0.0, u_ub);
        }
    }

    bounds
}

fn build_objective(model: &LpModel, cfg: &SolverConfig, base_vars: usize) -> Vec<f64> {
    let n = model.n;
    let t_len = model.t_len;
    let mut c = vec![0.0; base_vars];
    let max_prio = model
        .lookups
        .allocation_priority_map
        .values()
        .copied()
        .max()
        .unwrap_or(0);
    let pair_costs: Vec<PairCost> = (0..n)
        .map(|p| compute_pair_cost(model, p, cfg, max_prio))
        .collect();
    let supply_unit_cost = compute_supply_unit_costs(model, &pair_costs);
    let kappa = cfg.terminal_inventory_value_ratio.clamp(0.0, 0.99);
    let ss_cap = profit_ss_penalty_cap(model, cfg, &pair_costs, &supply_unit_cost);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let pc = pair_costs[p];
        let v = supply_unit_cost[p];
        let mut ss_pen = cfg.ss_violation_penalty;
        if v > 0.0 {
            ss_pen = ss_pen.max((cfg.ss_penalty_cost_ratio * v).min(0.5 * pc.shortage));
        }
        ss_pen = ss_pen.min(ss_cap);

        for t in 0..t_len {
            c[var_idx(p, t, SLOT_I, t_len)] = pc.hc;
            let shortage = shortage_cost_at(model, p, t, cfg, pc.shortage);
            if model.backorder_pairs.contains(&p) {
                c[var_idx(p, t, SLOT_U, t_len)] = cfg.backlog_penalty_per_week
                    + if t == t_len - 1 { shortage } else { 0.0 };
            } else {
                c[var_idx(p, t, SLOT_U, t_len)] = shortage;
            }
            c[var_idx(p, t, SLOT_E, t_len)] = pc.procure;
            c[var_idx(p, t, SLOT_SS, t_len)] = ss_pen;
            if pair.can_produce {
                c[var_idx(p, t, SLOT_P, t_len)] = pc.prod;
            }
            if pair.can_replenish {
                c[var_idx(p, t, SLOT_R, t_len)] = pc.replen;
            }
        }
        if v > 0.0 {
            // Terminal inventory valuation: ending stock is worth kappa * v, or the master value in
            // profit maximization (capped below v so that stocking up can never pay for itself).
            let key = (pair.location.clone(), pair.sku.clone());
            let credit = match model.lookups.terminal_value_map.get(&key) {
                Some(&tv) if cfg.profit_maximization => tv.min(0.99 * v),
                _ => kappa * v,
            };
            c[var_idx(p, t_len - 1, SLOT_I, t_len)] = pc.hc - credit;
        }
    }

    c
}

fn build_inventory_balance_rows(model: &LpModel, use_network_design: bool) -> Vec<SparseRow> {
    let n = model.n;
    let t_len = model.t_len;
    let mut eq_rows: Vec<SparseRow> = Vec::with_capacity(n * t_len);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let init_i = *model.lookups.init_inv_map.get(&key).unwrap_or(&0.0);
        let e_lt = if pair.can_procure {
            *model.lookups.procurement_lt_map.get(&key).unwrap_or(&0)
        } else {
            0
        };
        for t in 0..t_len {
            let mut coeff_map: HashMap<usize, f64> = HashMap::new();
            let mut rhs = model.demand[p][t] - if t == 0 { init_i } else { 0.0 };
            if let Some(ref rec) = model.receipts {
                rhs -= rec[p][t];
            }
            if let Some(&a) = model.firm_purchase_rhs.get(&(p, t)) {
                rhs -= a;
            }
            if let Some(ref ex) = model.projected_expiries {
                rhs += ex[p][t];
            }

            if t > 0 {
                coeff_map.insert(var_idx(p, t - 1, SLOT_I, t_len), 1.0);
            }
            if pair.can_produce {
                coeff_map.insert(var_idx(p, t, SLOT_P, t_len), 1.0);
            }
            if pair.can_replenish {
                coeff_map.insert(var_idx(p, t, SLOT_R, t_len), 1.0);
            }
            if pair.can_procure && (t as i64) - e_lt >= 0 {
                let t_order = ((t as i64) - e_lt) as usize;
                coeff_map.insert(var_idx(p, t_order, SLOT_E, t_len), 1.0);
            }
            coeff_map.insert(var_idx(p, t, SLOT_U, t_len), 1.0);
            if model.backorder_pairs.contains(&p) && t > 0 {
                coeff_map.insert(var_idx(p, t - 1, SLOT_U, t_len), -1.0);
            }
            coeff_map.insert(var_idx(p, t, SLOT_I, t_len), -1.0);

            if let Some(bom_edges) = model.bom_consumers.get(&p) {
                for (k, &(parent_p, bom_qty, prod_lt)) in bom_edges.iter().enumerate() {
                    let lt_u = prod_lt.max(0) as usize;
                    if t == 0 {
                        let max_tp = lt_u.min(t_len - 1);
                        for t_parent in 0..=max_tp {
                            if !model.bom_windows.active(p, k, t_parent, prod_lt) {
                                continue;
                            }
                            *coeff_map
                                .entry(var_idx(parent_p, t_parent, SLOT_P, t_len))
                                .or_insert(0.0) -= bom_qty;
                        }
                    } else {
                        let t_parent = t + lt_u;
                        if t_parent < t_len && model.bom_windows.active(p, k, t_parent, prod_lt) {
                            *coeff_map
                                .entry(var_idx(parent_p, t_parent, SLOT_P, t_len))
                                .or_insert(0.0) -= bom_qty;
                        }
                    }
                }
            }

            if !use_network_design {
                if let Some(tr_edges) = model.transport_consumers.get(&p) {
                    for &(dst_p, trans_lt, mult) in tr_edges {
                        let lt_u = trans_lt.max(0) as usize;
                        if t == 0 {
                            let max_td = lt_u.min(t_len - 1);
                            for t_downstream in 0..=max_td {
                                *coeff_map
                                    .entry(var_idx(dst_p, t_downstream, SLOT_R, t_len))
                                    .or_insert(0.0) -= mult;
                            }
                        } else {
                            let t_downstream = t + lt_u;
                            if t_downstream < t_len {
                                *coeff_map
                                    .entry(var_idx(dst_p, t_downstream, SLOT_R, t_len))
                                    .or_insert(0.0) -= mult;
                            }
                        }
                    }
                }
            }

            let mut terms: Vec<(usize, f64)> = coeff_map
                .into_iter()
                .filter(|&(_, v)| v.abs() > 1e-15)
                .collect();
            terms.sort_by_key(|&(col, _)| col);
            eq_rows.push(SparseRow {
                terms,
                rhs,
                bottleneck_desc: None,
            });
        }
    }

    eq_rows
}

fn build_inequality_rows(
    model: &LpModel,
) -> (
    Vec<SparseRow>,
    HashMap<(String, String, usize), usize>,
    HashMap<(String, String), bool>,
) {
    let n = model.n;
    let t_len = model.t_len;
    let mut ub_rows: Vec<SparseRow> = Vec::new();

    // Preserve deterministic iteration order matching `all_pairs` insertion order
    let mut line_order: Vec<(String, String)> = Vec::new();
    let mut line_to_pairs: HashMap<(String, String), Vec<usize>> = HashMap::new();
    let mut unassigned_order: Vec<String> = Vec::new();
    let mut unassigned_pairs: HashMap<String, Vec<usize>> = HashMap::new();

    for (p, pair) in model.all_pairs.iter().enumerate() {
        if pair.can_produce {
            let key = (pair.location.clone(), pair.sku.clone());
            if let Some(line) = model.lookups.sku_to_line.get(&key) {
                let lk = (pair.location.clone(), line.clone());
                if !line_to_pairs.contains_key(&lk) {
                    line_order.push(lk.clone());
                }
                line_to_pairs.entry(lk).or_default().push(p);
            } else {
                if !unassigned_pairs.contains_key(&pair.location) {
                    unassigned_order.push(pair.location.clone());
                }
                unassigned_pairs
                    .entry(pair.location.clone())
                    .or_default()
                    .push(p);
            }
        }
    }

    let mut line_row_idx: HashMap<(String, String, usize), usize> = HashMap::new();
    let mut line_time_based: HashMap<(String, String), bool> = HashMap::new();
    for (loc, line) in line_order {
        let pairs = &line_to_pairs[&(loc.clone(), line.clone())];
        let lk = (loc.clone(), line.clone());
        let hours = *model.lookups.line_hours.get(&lk).unwrap_or(&0.0);
        let max_cap = *model.lookups.line_capacity.get(&lk).unwrap_or(&0.0);
        let use_time_based = hours > 0.0
            && pairs.iter().all(|&p| {
                let k = (
                    model.all_pairs[p].location.clone(),
                    model.all_pairs[p].sku.clone(),
                );
                model.lookups.sku_production_rate.contains_key(&k)
            });

        line_time_based.insert((loc.clone(), line.clone()), use_time_based);
        for t in 0..t_len {
            let w = &model.weeks[t];
            line_row_idx.insert((loc.clone(), line.clone(), t), ub_rows.len());
            if use_time_based {
                let terms: Vec<(usize, f64)> = pairs
                    .iter()
                    .map(|&p| {
                        let k = (
                            model.all_pairs[p].location.clone(),
                            model.all_pairs[p].sku.clone(),
                        );
                        let rate_info = &model.lookups.sku_production_rate[&k];
                        let coeff = 1.0 / (rate_info.rate_per_hour * rate_info.yield_rate);
                        (var_idx(p, t, SLOT_P, t_len), coeff)
                    })
                    .collect();
                let rhs = *model
                    .calendar
                    .hours_t
                    .get(&(loc.clone(), line.clone(), t))
                    .unwrap_or(&hours);
                ub_rows.push(SparseRow {
                    terms,
                    rhs,
                    bottleneck_desc: Some(format!(
                        "Line Time Capacity at {loc} ({line}) in Week {w}"
                    )),
                });
            } else {
                let terms: Vec<(usize, f64)> = pairs
                    .iter()
                    .map(|&p| (var_idx(p, t, SLOT_P, t_len), 1.0))
                    .collect();
                let rhs = *model
                    .calendar
                    .line_cap_t
                    .get(&(loc.clone(), line.clone(), t))
                    .unwrap_or(&max_cap);
                ub_rows.push(SparseRow {
                    terms,
                    rhs,
                    bottleneck_desc: Some(format!(
                        "Line Qty Capacity at {loc} ({line}) in Week {w}"
                    )),
                });
            }
        }
    }

    // openSCM `location_capacity_groups`: the location row covers every producible pair of a
    // location that has at least one pair without a line.
    let mut loc_producible: HashMap<String, Vec<usize>> = HashMap::new();
    for (p, pair) in model.all_pairs.iter().enumerate() {
        if pair.can_produce {
            loc_producible.entry(pair.location.clone()).or_default().push(p);
        }
    }
    for loc in unassigned_order {
        let pairs = &loc_producible[&loc];
        let max_cap = *model.lookups.location_capacity.get(&loc).unwrap_or(&0.0);
        for t in 0..t_len {
            let w = &model.weeks[t];
            let terms: Vec<(usize, f64)> = pairs
                .iter()
                .map(|&p| (var_idx(p, t, SLOT_P, t_len), 1.0))
                .collect();
            let rhs = *model
                .calendar
                .loc_cap_t
                .get(&(loc.clone(), t))
                .unwrap_or(&max_cap);
            ub_rows.push(SparseRow {
                terms,
                rhs,
                bottleneck_desc: Some(format!("Location Capacity at {loc} in Week {w}")),
            });
        }
    }

    // Safety-stock floor: -I[t] - SS[t] <= -target_inv[t]
    for p in 0..n {
        for t in 0..t_len {
            let target = model.target_inv[p][t];
            if target > 0.0 {
                ub_rows.push(SparseRow {
                    terms: vec![
                        (var_idx(p, t, SLOT_I, t_len), -1.0),
                        (var_idx(p, t, SLOT_SS, t_len), -1.0),
                    ],
                    rhs: -target,
                    bottleneck_desc: None,
                });
            }
        }
    }

    // Storage capacity
    if !model.lookups.storage_capacity_map.is_empty() {
        let mut loc_order: Vec<String> = Vec::new();
        let mut loc_to_pairs: HashMap<String, Vec<usize>> = HashMap::new();
        for (p, pair) in model.all_pairs.iter().enumerate() {
            if !loc_to_pairs.contains_key(&pair.location) {
                loc_order.push(pair.location.clone());
            }
            loc_to_pairs.entry(pair.location.clone()).or_default().push(p);
        }
        for loc in loc_order {
            if let Some(&max_cap) = model.lookups.storage_capacity_map.get(&loc) {
                let pairs = &loc_to_pairs[&loc];
                for t in 0..t_len {
                    let w = &model.weeks[t];
                    let suom = model.lookups.storage_uom_map.get(&loc);
                    let terms: Vec<(usize, f64)> = pairs
                        .iter()
                        .map(|&p| {
                            let coeff = crate::lookups::storage_uom_coeff(
                                &model.all_pairs[p].sku,
                                suom,
                                &model.lookups.uom_factors,
                            );
                            (var_idx(p, t, SLOT_I, t_len), coeff)
                        })
                        .collect();
                    ub_rows.push(SparseRow {
                        terms,
                        rhs: max_cap,
                        bottleneck_desc: Some(format!("Storage Capacity at {loc} in Week {w}")),
                    });
                }
            }
        }
    }

    (ub_rows, line_row_idx, line_time_based)
}

#[allow(clippy::too_many_arguments)]
fn add_alt_line_vars(
    model: &LpModel,
    cfg: &SolverConfig,
    num_vars: &mut usize,
    bounds: &mut Vec<(f64, f64)>,
    c: &mut Vec<f64>,
    ub_rows: &mut Vec<SparseRow>,
    line_row_idx: &mut HashMap<(String, String, usize), usize>,
    line_time_based: &HashMap<(String, String), bool>,
) -> Option<usize> {
    if model.alt_line_edges.is_empty() {
        return None;
    }

    let t_len = model.t_len;
    let base = *num_vars;
    let n_pa = model.alt_line_edges.len() * t_len;
    bounds.resize(base + n_pa, (0.0, f64::INFINITY));
    c.resize(base + n_pa, 0.0);

    for (e_idx, e) in model.alt_line_edges.iter().enumerate() {
        let key = (e.location.clone(), e.sku.clone());
        let base_cost = model
            .lookups
            .cost_map
            .get(&key)
            .copied()
            .unwrap_or(cfg.production_cost);
        let extra = (e.alt_cost - base_cost).max(0.01);
        let p_lt = *model.supply_p_lt.get(&e.p).unwrap_or(&0);
        for t in 0..t_len {
            let row = model
                .facts_lookup
                .get(&(e.location.clone(), e.sku.clone(), model.weeks[t].clone()));
            if cell_protected(row, t, false) || (t as i64) < p_lt {
                bounds[base + e_idx * t_len + t] = (0.0, 0.0);
            }
            c[base + e_idx * t_len + t] = extra;
        }
    }

    // Alternate lines without primary SKUs still need a capacity row.
    let mut alt_lines_needed: BTreeSet<(String, String)> = BTreeSet::new();
    for e in &model.alt_line_edges {
        alt_lines_needed.insert((e.location.clone(), e.alt_line.clone()));
    }
    for (loc_a, ln_a) in &alt_lines_needed {
        if line_row_idx.contains_key(&(loc_a.clone(), ln_a.clone(), 0)) {
            continue;
        }
        let max_c = model
            .lookups
            .line_capacity
            .get(&(loc_a.clone(), ln_a.clone()))
            .copied()
            .unwrap_or(0.0);
        for t in 0..t_len {
            line_row_idx.insert((loc_a.clone(), ln_a.clone(), t), ub_rows.len());
            let rhs = *model
                .calendar
                .line_cap_t
                .get(&(loc_a.clone(), ln_a.clone(), t))
                .unwrap_or(&max_c);
            ub_rows.push(SparseRow {
                terms: Vec::new(),
                rhs,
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
            ub_rows.push(SparseRow {
                terms,
                rhs: 0.0,
                bottleneck_desc: None,
            });
        }
    }

    // Capacity consumption on primary and alternate lines.
    for (e_idx, e) in model.alt_line_edges.iter().enumerate() {
        let key = (e.location.clone(), e.sku.clone());
        let prim_line = model.lookups.sku_to_line.get(&key);
        let prim_time = prim_line
            .and_then(|l| line_time_based.get(&(e.location.clone(), l.clone())))
            .copied()
            .unwrap_or(false);
        let alt_time = line_time_based
            .get(&(e.location.clone(), e.alt_line.clone()))
            .copied()
            .unwrap_or(false);
        let rate = model.lookups.sku_production_rate.get(&key);
        for t in 0..t_len {
            let pa_v = base + e_idx * t_len + t;
            if let Some(pl) = prim_line {
                if let Some(&r) = line_row_idx.get(&(e.location.clone(), pl.clone(), t)) {
                    let coeff = match (prim_time, rate) {
                        (true, Some(ri)) => 1.0 / (ri.rate_per_hour * ri.yield_rate),
                        _ => 1.0,
                    };
                    ub_rows[r].terms.push((pa_v, -coeff));
                }
            }
            if let Some(&r) = line_row_idx.get(&(e.location.clone(), e.alt_line.clone(), t)) {
                let coeff = match (alt_time, rate) {
                    (true, Some(ri)) => 1.0 / (ri.rate_per_hour * ri.yield_rate * e.efficiency),
                    _ => 1.0 / e.efficiency,
                };
                ub_rows[r].terms.push((pa_v, coeff));
            }
        }
    }

    *num_vars += n_pa;
    Some(base)
}

fn add_network_design_vars(
    model: &LpModel,
    num_vars: &mut usize,
    bounds: &mut Vec<(f64, f64)>,
    c: &mut Vec<f64>,
    eq_rows: &mut Vec<SparseRow>,
) {
    let n = model.n;
    let t_len = model.t_len;
    let tr_base = *num_vars;
    let n_tr = model.transport_edges.len() * t_len;
    bounds.resize(tr_base + n_tr, (0.0, f64::INFINITY));
    c.resize(tr_base + n_tr, 0.0);

    for (e_idx, &(src_p, dst_p, trans_lt, cost)) in model.transport_edges.iter().enumerate() {
        let lt_u = trans_lt.max(0) as usize;
        for t in 0..lt_u.min(t_len) {
            if bounds[var_idx(dst_p, t, SLOT_R, t_len)].0 <= 0.0 {
                bounds[tr_base + e_idx * t_len + t] = (0.0, 0.0);
            }
        }
        for t in 0..t_len {
            let tr_var_idx = tr_base + e_idx * t_len + t;
            c[tr_var_idx] = cost;
            let row_idx = if t >= lt_u {
                src_p * t_len + (t - lt_u)
            } else {
                src_p * t_len
            };
            eq_rows[row_idx].terms.push((tr_var_idx, -1.0));
        }
    }

    // Move R costs to TR
    for p in 0..n {
        for t in 0..t_len {
            c[var_idx(p, t, SLOT_R, t_len)] = 0.0;
        }
    }

    // R[dst_p, t] - sum(TR[src_p, dst_p, t]) == 0
    let mut dst_set: BTreeSet<usize> = BTreeSet::new();
    for &(_, dst_p, _, _) in &model.transport_edges {
        dst_set.insert(dst_p);
    }
    for p in dst_set {
        for t in 0..t_len {
            let mut terms = vec![(var_idx(p, t, SLOT_R, t_len), 1.0)];
            for (e_idx, &(_, dst_p, _, _)) in model.transport_edges.iter().enumerate() {
                if dst_p == p {
                    terms.push((tr_base + e_idx * t_len + t, -1.0));
                }
            }
            eq_rows.push(SparseRow {
                terms,
                rhs: 0.0,
                bottleneck_desc: None,
            });
        }
    }

    *num_vars += n_tr;
}

fn add_plan_stability_vars(
    model: &LpModel,
    lam: f64,
    num_vars: &mut usize,
    bounds: &mut Vec<(f64, f64)>,
    c: &mut Vec<f64>,
    ub_rows: &mut Vec<SparseRow>,
) {
    let n = model.n;
    let t_len = model.t_len;
    let d_base = *num_vars;
    let n_d = n * t_len * 2;
    bounds.resize(d_base + n_d, (0.0, f64::INFINITY));
    c.resize(d_base + n_d, 0.0);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        for t in 0..t_len {
            let row = model.facts_lookup.get(&(
                pair.location.clone(),
                pair.sku.clone(),
                model.weeks[t].clone(),
            ));
            let d_p = d_base + p * t_len + t;
            let d_r = d_base + n * t_len + p * t_len + t;
            if pair.can_produce {
                c[d_p] = lam;
                let prev = row.map(|r| r.production_qty as f64).unwrap_or(0.0);
                let x_var = var_idx(p, t, SLOT_P, t_len);
                ub_rows.push(SparseRow {
                    terms: vec![(x_var, 1.0), (d_p, -1.0)],
                    rhs: prev,
                    bottleneck_desc: None,
                });
                ub_rows.push(SparseRow {
                    terms: vec![(x_var, -1.0), (d_p, -1.0)],
                    rhs: -prev,
                    bottleneck_desc: None,
                });
            } else {
                bounds[d_p] = (0.0, 0.0);
            }
            if pair.can_replenish {
                c[d_r] = lam;
                let prev = row.map(|r| r.replenishment_qty as f64).unwrap_or(0.0);
                let x_var = var_idx(p, t, SLOT_R, t_len);
                ub_rows.push(SparseRow {
                    terms: vec![(x_var, 1.0), (d_r, -1.0)],
                    rhs: prev,
                    bottleneck_desc: None,
                });
                ub_rows.push(SparseRow {
                    terms: vec![(x_var, -1.0), (d_r, -1.0)],
                    rhs: -prev,
                    bottleneck_desc: None,
                });
            } else {
                bounds[d_r] = (0.0, 0.0);
            }
        }
    }

    *num_vars += n_d;
}
