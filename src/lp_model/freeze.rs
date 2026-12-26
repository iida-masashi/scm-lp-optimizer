//! Quantities a run must not change: everything outside `planning_scope`, and production and purchases of
//! a deployment run (`config.plan_mode`). They stay at the values in `facts`, also when those cannot be
//! covered: what they need and nobody supplies is reported instead of changing them.

use std::collections::{HashMap, HashSet};

use chrono::NaiveDate;

use crate::schema::{
    DemandPriority, DeploymentRule, ExternalStock, FixedDemand, ModelWarning, OptimizeRequestPayload, OptimizerError,
    PlanMode, SolverConfig,
};

use super::lp::{FormulatedLp, SparseRow};
use super::objective::ObjectiveCoeffs;
use super::soft::SoftKind;
use super::{var_idx, LpModel, SLOT_I, SLOT_R, SLOT_U, V_SLOTS};

#[derive(Debug, Clone, Default)]
pub struct Freeze {
    pub active: bool,
    /// Cells whose production is fixed.
    pub production: HashSet<(usize, usize)>,
    /// Cells whose receipts (transport and purchases) are fixed.
    pub receipts: HashSet<(usize, usize)>,
    /// Fixed orders by order week, where the transport arrivals of the item stay free.
    pub orders: HashMap<(usize, usize), i64>,
    /// Cells outside the scope: their rows are returned as they came.
    pub outside: HashSet<(usize, usize)>,
    /// Pairs outside the scope in every week.
    pub outside_pairs: HashSet<usize>,
    /// Outside pairs that can give any quantity.
    pub unlimited: HashSet<usize>,
    /// What fixed orders draw on each pair per week.
    pub need: Vec<Vec<f64>>,
    pub hard: bool,
    /// Scarce supply is shared by `config.deployment_rule` instead of by cost.
    pub fair: bool,
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: &str| Err(OptimizerError::InvalidInput(m.to_string()));
    let cfg = &req.config;
    let deployment = cfg.plan_mode == PlanMode::Deployment;
    if cfg.legacy_openscm_parity
        && (deployment || req.planning_scope.is_some() || cfg.deployment_rule != DeploymentRule::default())
    {
        return err("legacy_openscm_parity では、部分計画（planning_scope）とデプロイメント（plan_mode）を使えません。");
    }
    if cfg.deployment_rule != DeploymentRule::Cost {
        if !deployment {
            return err("deployment_rule を使うには plan_mode = \"deployment\" が必要です。");
        }
        if cfg.demand_priority == DemandPriority::Strict {
            return err("deployment_rule と demand_priority = \"strict\" は同時に使えません。");
        }
    }
    let Some(scope) = &req.planning_scope else { return Ok(()) };
    for (what, names, known) in [
        ("locations", &scope.locations, req.facts.iter().map(|f| f.location.as_str()).collect::<HashSet<_>>()),
        ("skus", &scope.skus, req.facts.iter().map(|f| f.sku.as_str()).collect()),
    ] {
        if let Some(n) = names.iter().find(|n| !known.contains(n.as_str())) {
            return err(&format!("planning_scope.{what} の {n} は facts にありません。"));
        }
    }
    let day = |d: &Option<String>| d.as_deref().map(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d"));
    match (day(&scope.week_from), day(&scope.week_to)) {
        (Some(Err(_)), _) | (_, Some(Err(_))) => err("planning_scope の week_from と week_to は YYYY-MM-DD で指定してください。"),
        (Some(Ok(a)), Some(Ok(b))) if a > b => err("planning_scope の week_from は week_to 以前にしてください。"),
        _ => Ok(()),
    }
}

/// Decide what is fixed. Needs the lead times, so it runs before the firm cells are collected.
pub(super) fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    let deployment = req.config.plan_mode == PlanMode::Deployment;
    if !deployment && req.planning_scope.is_none() {
        return;
    }
    let mut f = Freeze { active: true, ..Default::default() };
    let scope = req.planning_scope.clone().unwrap_or_default();
    f.fair = deployment && req.config.deployment_rule != DeploymentRule::Cost;
    f.hard = scope.fixed_demand == FixedDemand::Hard;
    let first = scope.week_from.as_ref().map_or(0, |d| model.weeks.iter().filter(|w| *w < d).count());
    let end = scope.week_to.as_ref().map_or(model.t_len, |d| model.weeks.iter().filter(|w| *w <= d).count());
    let has = |list: &[String], v: &str| list.is_empty() || list.iter().any(|x| x == v);
    let before = |start: i64| first > 0 && start < first as i64;
    let mut ignored = Vec::new();
    for (p, pair) in model.all_pairs.iter().enumerate() {
        let planned = !model.ghost_pairs.contains(&p) && has(&scope.locations, &pair.location) && has(&scope.skus, &pair.sku);
        if !planned {
            f.outside_pairs.insert(p);
            if scope.external_stock == ExternalStock::Ignore {
                f.unlimited.insert(p);
            }
        }
        for t in 0..model.t_len {
            let row = model.fact(p, t);
            let order = |te: usize| row_order(model, p, te);
            if !planned || !(first..end).contains(&t) {
                f.outside.insert((p, t));
                f.production.insert((p, t));
                f.receipts.insert((p, t));
                let lost = |q: i64, possible: bool| q > 0 && !possible;
                if row.is_some_and(|r| {
                    lost(r.production_qty, pair.can_produce) || lost(r.replenishment_qty, pair.can_replenish || pair.can_procure)
                }) {
                    ignored.push((p, t));
                }
                continue;
            }
            // Work that starts before the first planned week is decided as well.
            if deployment || (pair.can_produce && before(model.production_start(p, t))) {
                f.production.insert((p, t));
            }
            if pair.can_replenish && model.edge_index.into[p].iter().any(|&e| before(model.ship_start(e, t))) {
                f.receipts.insert((p, t));
                continue;
            }
            let ordered_before = model.order_week(p, t).is_none_or(|te| before(te as i64));
            if pair.can_procure && (deployment || (first > 0 && ordered_before)) {
                match model.order_week(p, t) {
                    Some(te) if pair.can_replenish => drop(f.orders.insert((p, te), order(te))),
                    None if pair.can_replenish => {}
                    _ => drop(f.receipts.insert((p, t))),
                }
            }
        }
    }
    for (p, t) in ignored {
        let pair = &model.all_pairs[p];
        model.warnings.push(ModelWarning {
            code: "fixed_quantity_without_source".to_string(),
            location: Some(pair.location.clone()),
            sku: Some(pair.sku.clone()),
            week: Some(model.weeks[t].clone()),
            message: "対象外の計画数量に対応する生産・輸送・調達の設定がないため、供給に数えていません。".to_string(),
        });
    }
    model.freeze = f;
}

fn row_order(model: &LpModel, p: usize, te: usize) -> i64 {
    model.fact(p, te).and_then(|r| r.order_release_qty).unwrap_or(0).max(0)
}

/// What the fixed orders draw on each pair; needs the firm cells and the routes.
pub(super) fn set_need(model: &mut LpModel) {
    if !model.freeze.active {
        return;
    }
    let mut need = vec![vec![0.0; model.t_len]; model.n];
    let made = |maker: usize, t: usize| model.firm_made(maker, t) as f64;
    for (p, row) in need.iter_mut().enumerate() {
        for (t, q) in row.iter_mut().enumerate() {
            for (parent, tp, qty) in model.bom_draws(p, t) {
                if model.production_is_firm(parent, tp) {
                    *q += qty * made(parent, tp);
                }
            }
            for (parent, tp, qty) in model.bom_fixed_draws(p, t) {
                if model.production_is_firm(parent, tp) && made(parent, tp) > 0.0 {
                    *q += qty;
                }
            }
            for &e in &model.edge_index.from[p] {
                let (src, dst, lt, _) = model.transport_edges[e];
                // Where the solver chooses between routes, each of them may carry everything.
                let free = model.dynamic_transport_edges.iter().any(|d| d.1 == dst);
                let share = if free { 1.0 } else { model.edge_routes[e].mult };
                for td in model.arrivals_shipped(src, dst, lt, t) {
                    if model.protected_r.contains(&(dst, td)) {
                        let bought = model.firm_purchase.get(&(dst, td)).copied().unwrap_or(0.0);
                        let arrives = model.fact(dst, td).map_or(0.0, |r| r.replenishment_qty as f64);
                        *q += share * (arrives - bought).max(0.0);
                    }
                }
            }
        }
    }
    model.freeze.need = need;
}

/// Penalty per unit of a fixed order's need that nothing covers.
fn uncovered_penalty(model: &LpModel, k: &ObjectiveCoeffs, p: usize) -> f64 {
    if model.freeze.hard {
        100.0 * k.pairs.iter().map(|c| c.shortage).fold(1.0, f64::max)
    } else {
        k.pairs[p].shortage
    }
}

/// Cost of the uncovered need in the final plan.
pub fn uncovered_cost(model: &LpModel, k: &ObjectiveCoeffs, p: usize, qty: f64) -> f64 {
    if qty > 0.0 { uncovered_penalty(model, k, p) * qty } else { 0.0 }
}

pub(super) fn add_columns(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    let (f, t_len) = (&model.freeze, model.t_len);
    if !f.active {
        return;
    }
    for p in 0..model.n {
        for t in 0..t_len {
            if f.need[p][t] > 0.0 {
                let col = lp.add_soft_col(SoftKind::FixedDemand, f.need[p][t], uncovered_penalty(model, k, p), &cfg.cost_weights);
                lp.eq_rows[p * t_len + t].terms.push((col, 1.0));
                lp.soft.uncovered.insert((p, t), col);
            }
        }
    }
    let base = model.n * t_len * V_SLOTS;
    let recipe_cols = base..base + model.recipes.list.len() * t_len;
    for &p in &f.unlimited {
        for t in 0..t_len {
            let mut free: HashSet<usize> = model
                .bom_draws(p, t)
                .into_iter()
                .filter(|&(parent, tp, _)| !model.production_is_firm(parent, tp))
                .flat_map(|(parent, tp, _)| model.maker_terms(parent, tp).into_iter().map(|term| term.0))
                .collect();
            for &e in &model.edge_index.from[p] {
                let (src, dst, lt, _) = model.transport_edges[e];
                for td in model.arrivals_shipped(src, dst, lt, t) {
                    if !receipt_is_fixed(model, dst, td) {
                        free.insert(match lp.tr_base {
                            Some(base) if !model.quota_dsts.contains(&dst) => base + e * t_len + td,
                            _ => var_idx(dst, td, SLOT_R, t_len),
                        });
                    }
                }
            }
            lp.eq_rows[p * t_len + t].terms.retain(|&(col, v)| !free.contains(&col) || (v > 0.0 && !recipe_cols.contains(&col)));
        }
    }
    allow_fixed_plan(model, lp);
    if cfg.plan_mode == PlanMode::Deployment && cfg.deployment_rule != DeploymentRule::Cost {
        add_fair_shares(model, cfg.deployment_rule, lp);
    }
}

pub fn receipt_is_fixed(model: &LpModel, p: usize, t: usize) -> bool {
    model.protected_r.contains(&(p, t)) || model.firm_purchase.contains_key(&(p, t))
}

/// The fixed plan may exceed a capacity; the rest of the plan then gets nothing of it.
fn allow_fixed_plan(model: &LpModel, lp: &mut FormulatedLp) {
    let t_len = model.t_len;
    // Most stock an outside pair can have: its fixed plan without draws of the scope.
    let mut stock: HashMap<usize, f64> = HashMap::new();
    for &p in &model.freeze.outside_pairs {
        let mut inv = model.lookups.init_inv_map.get(&model.key(p)).copied().unwrap_or(0.0);
        for t in 0..t_len {
            let made = model.fact(p, t).map_or(0.0, |r| (r.production_qty + r.replenishment_qty) as f64);
            let expired = model.projected_expiries.as_ref().map_or(0.0, |e| e[p][t]);
            let received = made + model.receipts.as_ref().map_or(0.0, |r| r[p][t]);
            inv = (inv + received - expired - model.demand[p][t] - model.freeze.need[p][t]).max(0.0);
            let col = var_idx(p, t, SLOT_I, t_len);
            stock.insert(col, inv);
            lp.bounds[col].1 = f64::INFINITY;
        }
    }
    let bounds = &lp.bounds;
    for row in &mut lp.ub_rows {
        let least: f64 = row
            .terms
            .iter()
            .map(|&(col, v)| match (stock.get(&col), v > 0.0) {
                (Some(q), true) => v * q,
                (None, true) => v * bounds[col].0,
                (_, false) => v * bounds[col].1,
            })
            .sum();
        if least.is_finite() && least > row.rhs {
            row.rhs = least;
        }
    }
}

/// Share scarce supply of each item between the locations that are connected by routes. Solved before
/// the costs: first as little shortage as possible, early weeks first, then the same share of the demand
/// short everywhere (`proportional`), or one priority after the other (`priority`).
fn add_fair_shares(model: &LpModel, rule: DeploymentRule, lp: &mut FormulatedLp) {
    /// Beyond each tenth of the demand, a further unit short weighs more. This shares out what the
    /// largest share alone leaves open.
    const STEPS: usize = 10;
    const STEP_WEIGHT: f64 = 0.1;
    /// Outweighs any gain in fairness, so that supply is never held back for a later week.
    const WEEK_WEIGHT: f64 = 3.0;
    let t_len = model.t_len;
    let mut group: Vec<usize> = (0..model.n).collect();
    loop {
        let mut changed = false;
        for &(a, b, _, _) in &model.transport_edges {
            let low = group[a].min(group[b]);
            changed |= group[a] != low || group[b] != low;
            (group[a], group[b]) = (low, low);
        }
        if !changed {
            break;
        }
    }
    let priority = |p: usize| match rule {
        DeploymentRule::Priority => {
            model.lookups.allocation_priority_map.get(&model.all_pairs[p].location).copied().unwrap_or(i64::MAX)
        }
        _ => 0,
    };
    let mut levels: std::collections::BTreeMap<i64, Vec<(usize, f64)>> = Default::default();
    let mut members: std::collections::BTreeMap<(i64, usize, usize), Vec<(usize, f64)>> = Default::default();
    for p in (0..model.n).filter(|p| !model.freeze.outside_pairs.contains(p)) {
        for t in 0..t_len {
            let demand = if model.backorder_pairs.contains(&p) {
                model.demand[p][..=t].iter().sum::<f64>()
            } else {
                model.demand[p][t]
            };
            if demand <= 0.0 {
                continue;
            }
            let short = var_idx(p, t, SLOT_U, t_len);
            let level = levels.entry(priority(p)).or_default();
            level.push((short, WEEK_WEIGHT * (t_len - t) as f64));
            level.extend(lp.soft.lost.get(&(p, t)).into_iter().flatten().map(|&c| (c, WEEK_WEIGHT * (t_len - t) as f64)));
            for s in 1..STEPS {
                let col = lp.add_col(f64::INFINITY, 0.0);
                lp.ub_rows.push(SparseRow {
                    terms: vec![(short, 1.0), (col, -1.0)],
                    rhs: demand * s as f64 / STEPS as f64,
                    bottleneck_desc: None,
                });
                level.push((col, STEP_WEIGHT));
            }
            // A location nothing can reach yet would hide the others.
            let open = !model.all_pairs[p].can_replenish
                || (!model.arrivals_blocked(p, t, lp.tr_base.is_some()) && !receipt_is_fixed(model, p, t));
            if open {
                members.entry((priority(p), group[p], t)).or_default().push((short, demand));
            }
        }
    }
    for ((prio, _, _), cells) in members.into_iter().filter(|m| m.1.len() > 1) {
        let largest = lp.add_col(1.0, 0.0);
        // A unit weighs at most 1 here, whatever the demand: less than a week.
        let weight = cells.iter().map(|c| c.1).fold(f64::INFINITY, f64::min);
        levels.entry(prio).or_default().push((largest, weight));
        for (short, demand) in cells {
            lp.ub_rows.push(SparseRow { terms: vec![(short, 1.0), (largest, -demand)], rhs: 0.0, bottleneck_desc: None });
        }
    }
    lp.priority_levels.extend(levels.into_values());
}
