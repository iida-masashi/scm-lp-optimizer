//! Puts the linear program together: the bounds of the base columns here, everything else from the modules
//! beside this one.

use std::collections::HashMap;

use crate::schema::{FactRow, SolverConfig};

use super::balance::build_inventory_balance_rows;
use super::capacity::{add_alt_line_vars, add_capacity_rows};
use super::demand::add_demand_columns;
use super::limits::add_limits;
use super::logistics::add_logistics;
use super::lp::FormulatedLp;
use super::recipes;
use super::objective::{add_plan_stability_vars, add_terminal_value_vars, build_objective, unit_costs};
use super::routes::{add_network_design_vars, uses_network_design};
use super::soft::add_soft_limits;
use super::sourcing::add_quota_columns;
use super::tiers::add_tier_columns;
use super::{freeze, shelf_life, substitution, var_idx, LpModel, SLOT_E, SLOT_P, SLOT_R, SLOT_U, V_SLOTS};

/// Formulate the full LP: base columns, objective and rows, then what each module adds. The order of the
/// columns and rows is part of the result: solvers may return another optimal plan for another order.
pub fn formulate_lp(model: &LpModel, cfg: &SolverConfig) -> FormulatedLp {
    let base_vars = model.n * model.t_len * V_SLOTS;
    let use_network_design = uses_network_design(model, cfg);
    let (c, terminal_credit) = build_objective(model, cfg, base_vars);
    let mut lp = FormulatedLp {
        num_vars: base_vars,
        c,
        bounds: build_variable_bounds(model, base_vars, use_network_design),
        eq_rows: build_inventory_balance_rows(model, use_network_design),
        setup_weight: cfg.cost_weights.setup,
        procurement_weight: cfg.cost_weights.procurement,
        ..Default::default()
    };
    let units = unit_costs(model, cfg);
    recipes::add_columns(model, cfg, &mut lp);

    let mut capacity = add_capacity_rows(model, &mut lp);
    add_alt_line_vars(model, cfg, &mut capacity, &mut lp);
    recipes::add_rows(model, &mut lp);
    if use_network_design {
        add_network_design_vars(model, cfg.cost_weights.transport, &mut lp);
    }
    add_limits(model, cfg, &mut lp);
    add_soft_limits(model, cfg, &units, &capacity, &mut lp);
    add_demand_columns(model, cfg, &units, &mut lp);
    add_quota_columns(model, cfg, &units, &mut lp);
    add_tier_columns(model, cfg, &units, &mut lp);
    add_logistics(model, cfg, &mut lp);
    if cfg.plan_stability_lambda > 0.0 {
        add_plan_stability_vars(model, cfg.plan_stability_lambda, &mut lp);
    }
    if !cfg.legacy_openscm_parity {
        add_terminal_value_vars(model, &terminal_credit, &mut lp);
    }
    shelf_life::add_columns(model, cfg, &units, &mut lp);
    substitution::add_columns(model, &units, &mut lp);
    freeze::add_columns(model, cfg, &units, &mut lp);

    lp.line_mode = capacity
        .line_time_based
        .iter()
        .map(|(k, &tb)| {
            let hours = model.lookups.line_hours.get(k).copied().unwrap_or(0.0);
            let max_cap = model.lookups.line_capacity.get(k).copied().unwrap_or(0.0);
            (k.clone(), (tb, hours, max_cap))
        })
        .collect();
    lp.line_row_idx = capacity.line;
    lp.location_row_idx = capacity.location;
    lp
}

fn build_variable_bounds(model: &LpModel, base_vars: usize, per_route: bool) -> Vec<(f64, f64)> {
    let t_len = model.t_len;
    let mut bounds = vec![(0.0, f64::INFINITY); base_vars];

    // Firm purchase pins E at the order week `t - e_lt` (arrival week is protected).
    let mut firm_e_at: HashMap<(usize, usize), f64> = HashMap::new();
    for (&(p, t), &a) in &model.firm_purchase {
        if let Some(te) = model.order_week(p, t) {
            firm_e_at.insert((p, te), a);
        }
    }
    firm_e_at.extend(model.freeze.orders.iter().map(|(&cell, &q)| (cell, q as f64)));

    for p in 0..model.n {
        for t in 0..t_len {
            let row = model.fact(p, t);
            if let Some(b) = production_bound(model, p, t, row) {
                bounds[var_idx(p, t, SLOT_P, t_len)] = b;
            }
            if let Some(b) = replenishment_bound(model, p, t, row, per_route) {
                bounds[var_idx(p, t, SLOT_R, t_len)] = b;
            }
            if let Some(b) = firm_e_at.get(&(p, t)).map(|&a| (a, a)).or_else(|| procurement_bound(model, p, t)) {
                bounds[var_idx(p, t, SLOT_E, t_len)] = b;
            }
            bounds[var_idx(p, t, SLOT_U, t_len)] = (0.0, shortage_upper_bound(model, p, t));
        }
    }

    bounds
}

/// `P` is 0 where the pair cannot produce or inside the production lead time, and pinned to the
/// committed quantity in a protected cell. `None` keeps the default `[0, inf)`.
fn production_bound(model: &LpModel, p: usize, t: usize, row: Option<&FactRow>) -> Option<(f64, f64)> {
    if !model.all_pairs[p].can_produce {
        return Some((0.0, 0.0));
    }
    if model.is_protected(p, t, false) {
        let q = row.map(|r| r.production_qty as f64).unwrap_or(0.0);
        return Some((q, q));
    }
    model.production_blocked(p, t).then_some((0.0, 0.0))
}

/// `R` (transport arrivals) is 0 where the pair has no route or inside the longest transport lead
/// time, and pinned to the committed quantity less the firm purchase in a protected cell.
fn replenishment_bound(model: &LpModel, p: usize, t: usize, row: Option<&FactRow>, per_route: bool) -> Option<(f64, f64)> {
    if !model.all_pairs[p].can_replenish {
        return Some((0.0, 0.0));
    }
    if model.is_protected(p, t, true) {
        let fp = model.firm_purchase.get(&(p, t)).copied().unwrap_or(0.0);
        let q = (row.map(|r| r.replenishment_qty as f64).unwrap_or(0.0) - fp).max(0.0);
        return Some((q, q));
    }
    model.arrivals_blocked(p, t, per_route).then_some((0.0, 0.0))
}

/// `E` (purchase orders, indexed by order week) is 0 where the pair cannot procure or the order
/// would arrive after the horizon, and capped by the weekly procurement capacity.
fn procurement_bound(model: &LpModel, p: usize, t: usize) -> Option<(f64, f64)> {
    if !model.all_pairs[p].can_procure {
        return Some((0.0, 0.0));
    }
    if model.order_arrival(p, t).is_none_or(|ta| model.substitution.supply_blocked(p, ta)) {
        return Some((0.0, 0.0));
    }
    model
        .lookups
        .procurement_capacity_map
        .get(&model.key(p))
        .map(|&cap| (0.0, cap))
}

/// Shortage `U` is bounded by the week's demand, or by cumulative demand for backorder SKUs
/// (where `U` is the open backlog).
fn shortage_upper_bound(model: &LpModel, p: usize, t: usize) -> f64 {
    if model.backorder_pairs.contains(&p) {
        model.demand[p][0..=t].iter().sum()
    } else {
        model.demand[p][t]
    }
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
        for pr in model.facts.iter().flatten().filter_map(|r| r.unit_price) {
            max_shortage = max_shortage.max(pr);
        }
    }
    for penalty in model.lookups.shortage_penalty_map.values() {
        max_shortage = max_shortage.max(*penalty);
    }
    for col in &lp.soft.cols {
        max_shortage = max_shortage.max(col.cost);
    }
    // Stay above every cost, however it is weighted.
    let max_weight = cfg.cost_weights.values().into_iter().fold(1.0, f64::max);
    let firm_reward = 10.0 * max_shortage * max_weight;
    let mut patch = |vi: usize| {
        lp.bounds[vi].0 = 0.0;
        lp.c[vi] = -firm_reward;
    };
    // Quantities the run must not change stay as they are.
    let f = &model.freeze;
    for &(p, t) in model.protected_p.iter().filter(|c| !f.production.contains(c)) {
        patch(var_idx(p, t, SLOT_P, t_len));
    }
    for &(p, t) in model.protected_r.iter().filter(|c| !f.receipts.contains(c)) {
        patch(var_idx(p, t, SLOT_R, t_len));
    }
    for &(p, t) in &model.protected_e {
        let frozen = |p, te| model.order_arrival(p, te).is_some_and(|t| f.receipts.contains(&(p, t)));
        if f.orders.contains_key(&(p, t)) || frozen(p, t) {
            continue;
        }
        patch(var_idx(p, t, SLOT_E, t_len));
    }
    for m in model.n..model.maker_count() {
        for t in (0..t_len).filter(|&t| model.production_is_firm(m, t) && !f.production.contains(&(model.maker_pair(m), t))) {
            lp.bounds[model.recipe_col(m, t)].0 = 0.0;
        }
    }
}
