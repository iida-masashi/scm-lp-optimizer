//! Limits and targets that may be missed at a cost: capacity extension of lines (overtime) and
//! storage, minimum line usage, maximum inventory, and the safety-stock settings per item.
//!
//! Each adds a column for the amount missed to the row it relaxes. Limits that must hold are in
//! [`super::limits`].

use std::collections::{BTreeMap, HashMap};

use crate::cost_items::{item, CostItem};
use crate::graph::compute_safety_stock_target;
use crate::schema::{CostWeights, ModelWarning, OptimizeRequestPayload, OptimizerError, SafetyStockBasis, SolverConfig};

use super::capacity::CapacityRows;
use super::limits::firm_receipts;
use super::lp::FormulatedLp;
use super::objective::ObjectiveCoeffs;
use super::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R, SLOT_SS};

/// `safety_stock_basis: ratio`: the penalty per unit rises by [`RATIO_STEP`] of itself each time the
/// shortfall passes another [`RATIO_SHARE`] of the target, so items share a shortage in proportion to
/// their targets. A penalty proportional to `shortfall / target` would do the opposite: every
/// missing unit of an item with a large target would be cheaper, and that item would carry it all.
const RATIO_SHARE: f64 = 0.2;
const RATIO_STEP: f64 = 0.2;
const RATIO_BREAKS: usize = 4;

/// Capacity that can be added at a cost per unit.
#[derive(Debug, Clone, Copy)]
pub struct Extension {
    pub max: f64,
    pub cost: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct MinUsage {
    pub min: f64,
    pub penalty: f64,
}

#[derive(Debug, Clone, Copy)]
pub struct MaxInventory {
    pub max: f64,
    /// `None`: derived from `config.ss_violation_penalty`.
    pub penalty: Option<f64>,
}

/// Stock that `item_locations.prebuild_max_weeks` allows.
#[derive(Debug, Clone)]
pub struct Prebuild {
    pub weeks: i64,
    /// Most stock at the end of each week.
    pub max: Vec<f64>,
}

impl Prebuild {
    /// Stock above the limit in week `t`; quantities are whole units, so less than one is rounding.
    pub fn excess(&self, t: usize, stock: f64) -> f64 {
        Some(stock - self.max[t]).filter(|&over| over >= 1.0).unwrap_or(0.0)
    }
}

#[derive(Debug, Clone, Default)]
pub struct SoftLimits {
    /// Per `(location, line)`, in the unit of the line's capacity row (hours or quantity).
    pub overtime: HashMap<(String, String), Extension>,
    /// Same unit as `overtime`.
    pub min_usage: HashMap<(String, String), MinUsage>,
    /// Per location, in its storage unit.
    pub storage: HashMap<String, Extension>,
    pub max_inventory: HashMap<usize, MaxInventory>,
    pub prebuild: BTreeMap<usize, Prebuild>,
    /// Safety-stock penalty per pair, instead of the derived one.
    pub ss_penalty: HashMap<usize, f64>,
}

/// What a cost column of this module stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftKind {
    Overtime,
    StorageOverflow,
    MinUsage,
    ExcessInventory,
    /// Stock above what `prebuild_max_weeks` allows.
    Prebuild,
    /// Surcharge on large safety-stock shortfalls (ratio basis).
    SafetyStock,
    /// Surcharge of a demand class on the shortage and on the backlog.
    ClassShortage,
    ClassBacklog,
    /// Demand given up after the maximum delay.
    LostDemand,
    /// Plan below the minimum that `plan_change_limits` allows.
    PlanChange,
    /// Distance from a source's share.
    Quota,
    Vehicle,
    Handling,
    /// Stock scrapped or kept beyond its shelf life.
    ShelfLife,
    /// Need of fixed orders that nothing covers.
    FixedDemand,
    /// Difference between a tier's unit cost and the one below it.
    TierProduction,
    TierTransport,
    TierProcurement,
}

impl SoftKind {
    /// Where the cost goes in `cost_summary`.
    pub fn item(self) -> &'static CostItem {
        match self {
            SoftKind::Overtime => &item::overtime,
            SoftKind::StorageOverflow => &item::storage_overflow,
            SoftKind::MinUsage => &item::min_usage_penalty,
            SoftKind::ExcessInventory | SoftKind::Prebuild => &item::excess_inventory_penalty,
            SoftKind::SafetyStock => &item::safety_stock_penalty,
            SoftKind::ClassShortage | SoftKind::LostDemand => &item::shortage_penalty,
            SoftKind::ClassBacklog => &item::backlog_penalty,
            SoftKind::PlanChange => &item::plan_stability_penalty,
            SoftKind::Quota => &item::quota_penalty,
            SoftKind::ShelfLife => &item::shelf_life_penalty,
            SoftKind::FixedDemand => &item::fixed_demand_penalty,
            SoftKind::Vehicle => &item::transport_fixed,
            SoftKind::Handling => &item::handling,
            SoftKind::TierProduction => &item::production,
            SoftKind::TierTransport => &item::transport,
            SoftKind::TierProcurement => &item::procurement,
        }
    }

    pub fn weight(self, w: &CostWeights) -> f64 {
        (self.item().weight)(w)
    }
}

/// A column added by this module, with its cost before `config.cost_weights`.
#[derive(Debug, Clone, Copy)]
pub struct SoftCol {
    pub kind: SoftKind,
    pub col: usize,
    pub cost: f64,
}

/// Columns of the formulated LP that belong to this module.
#[derive(Debug, Clone, Default)]
pub struct SoftCols {
    pub cols: Vec<SoftCol>,
    /// `(location, line, week) -> column` of the overtime; its upper bound is the week's maximum.
    pub overtime: HashMap<(String, String, usize), usize>,
    /// `(pair, week) -> columns` of the demand given up in the week.
    pub lost: HashMap<(usize, usize), Vec<usize>>,
    /// `(index in model.vehicles, ship week) -> column` per vehicle type.
    pub vehicles: BTreeMap<(usize, usize), Vec<usize>>,
    /// `(pair, week) -> column` of the stock scrapped.
    pub disposed: BTreeMap<(usize, usize), usize>,
    /// `(index in model.substitution.edges, week) -> column` of the demand covered.
    pub substituted: BTreeMap<(usize, usize), usize>,
    /// `(pair, week) -> column` of the uncovered need of fixed orders.
    pub uncovered: BTreeMap<(usize, usize), usize>,
    /// 0/1 columns of the MILP.
    pub binaries: Vec<(usize, usize)>,
}

/// Reject entries that cannot be meant, before anything is planned.
pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    // `(field, value)` pairs of one row, then `(field, value, field it needs, value of that)`.
    type Fields<'a> = Vec<(&'a str, Option<f64>)>;
    type Needs<'a> = Vec<(&'a str, Option<f64>, &'a str, Option<f64>)>;
    let mut rows: Vec<(&str, String, Fields, Needs)> = Vec::new();
    for l in &req.lines {
        rows.push((
            "lines",
            format!("{}/{}", l.location, l.line_id),
            vec![
                ("overtime_cost", l.overtime_cost),
                ("max_overtime", l.max_overtime),
                ("min_usage", l.min_usage),
                ("min_usage_penalty", l.min_usage_penalty),
            ],
            vec![
                ("max_overtime", l.max_overtime, "overtime_cost", l.overtime_cost),
                ("min_usage", l.min_usage, "min_usage_penalty", l.min_usage_penalty),
            ],
        ));
    }
    for l in &req.locations {
        rows.push((
            "locations",
            l.location.clone(),
            vec![("storage_overflow_cost", l.storage_overflow_cost), ("max_storage_overflow", l.max_storage_overflow)],
            vec![("max_storage_overflow", l.max_storage_overflow, "storage_overflow_cost", l.storage_overflow_cost)],
        ));
    }
    for i in &req.item_locations {
        rows.push((
            "item_locations",
            format!("{}/{}", i.location, i.sku),
            vec![
                ("max_inventory_qty", i.max_inventory_qty),
                ("excess_inventory_penalty", i.excess_inventory_penalty),
                ("safety_stock_qty", i.safety_stock_qty),
                ("safety_stock_penalty", i.safety_stock_penalty),
            ],
            Vec::new(),
        ));
    }

    let mut used = req.config.safety_stock_basis != SafetyStockBasis::default();
    for (table, at, fields, needs) in &rows {
        for (name, value) in fields {
            used |= value.is_some();
            if value.is_some_and(|v| !v.is_finite() || v < 0.0) {
                return err(format!("{table}.{name} には 0 以上の値を指定してください（{at}）。"));
            }
        }
        for (name, value, needed, other) in needs {
            if value.is_some() && other.is_none() {
                return err(format!("{table}.{name} を使うには {needed} が必要です（{at}）。"));
            }
        }
    }
    if used && req.config.legacy_openscm_parity {
        return err(
            "legacy_openscm_parity では、能力の拡張・最低稼働・最大在庫・安全在庫の数量指定と評価方法を使えません。".into()
        );
    }
    Ok(())
}

/// Read the request's settings into `model.soft` and adjust the safety-stock targets: the larger of
/// the weeks of supply and the quantity, but never more than the maximum inventory. `need`: demand per pair
/// and week, with that of the pairs further down.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload, need: &[Vec<f64>]) {
    let mut s = SoftLimits::default();
    for l in &req.lines {
        let key = (l.location.clone(), l.line_id.clone());
        if let Some(cost) = l.overtime_cost {
            s.overtime.insert(key.clone(), Extension { max: l.max_overtime.unwrap_or(f64::INFINITY), cost });
        }
        if let (Some(min), Some(penalty)) = (l.min_usage, l.min_usage_penalty) {
            s.min_usage.insert(key, MinUsage { min, penalty });
        }
    }
    for l in &req.locations {
        if let Some(cost) = l.storage_overflow_cost {
            s.storage.insert(l.location.clone(), Extension { max: l.max_storage_overflow.unwrap_or(f64::INFINITY), cost });
        }
    }
    for i in &req.item_locations {
        let Some(&p) = model.pair_idx_map.get(&(i.location.clone(), i.sku.clone())) else { continue };
        if let Some(q) = i.safety_stock_qty {
            model.target_inv[p].iter_mut().for_each(|t| *t = t.max(q));
        }
        if let Some(pen) = i.safety_stock_penalty {
            s.ss_penalty.insert(p, pen);
        }
        if let Some(max) = i.max_inventory_qty {
            s.max_inventory.insert(p, MaxInventory { max, penalty: i.excess_inventory_penalty });
            if model.target_inv[p].iter().any(|&t| t > max) {
                model.target_inv[p].iter_mut().for_each(|t| *t = t.min(max));
                model.warnings.push(ModelWarning {
                    code: "safety_stock_capped".to_string(),
                    location: Some(i.location.clone()),
                    sku: Some(i.sku.clone()),
                    week: None,
                    message: format!("安全在庫の目標が最大在庫 {max} を超えるため、最大在庫まで下げました。"),
                });
            }
        }
        if let Some(weeks) = i.prebuild_max_weeks {
            let max = prebuild_limits(model, p, weeks, &need[p], req.config.terminal_lookback_weeks);
            s.prebuild.insert(p, Prebuild { weeks, max });
        }
    }
    model.soft = s;
}

/// Most stock of `p` per week: the demand of the next `weeks` weeks and the safety stock, plus a whole lot, so
/// that lots can still be made and drawn. What the opening stock and fixed receipts leave over is not prebuilt:
/// only the item's own sales are sure to take from it. Counting on production or shipments that use it would
/// make the plan do them just to get below the limit.
fn prebuild_limits(model: &LpModel, p: usize, weeks: i64, need: &[f64], lookback: Option<usize>) -> Vec<f64> {
    let over = |(moq, lot): (i64, i64)| (moq.max(lot) - 1).max(0) as f64;
    let ahead = compute_safety_stock_target(need, weeks as f64, lookback);
    let replaced = model.substitution.edges.iter().any(|e| e.demand == p);
    let mut left = model.lookups.init_inv_map.get(&model.key(p)).copied().unwrap_or(0.0);
    (0..model.t_len)
        .map(|t| {
            let node = &model.all_pairs[p];
            let mut own: f64 = 0.0;
            if node.can_produce {
                own = model.makers(p).map(|m| over(model.run_lots(m, t))).fold(own, f64::max);
            }
            if node.can_procure {
                own = own.max(over(model.procurement_lots(p, t)));
            }
            own = model.edge_index.into[p].iter().map(|&e| over(model.route_lots(e, t))).fold(own, f64::max);
            let shipped: f64 = model.edge_index.from[p].iter().map(|&e| over(model.route_lots(e, t))).sum();
            let parents = model.bom_consumers.get(&p).into_iter().flatten();
            let consumed: f64 = parents.map(|&(parent, qty, _)| qty * over(model.run_lots(parent, t))).sum();
            let consumed = consumed + model.recipe_uses(p).map(|(m, qty, _)| qty * over(model.run_lots(m, t))).sum::<f64>();
            left = (left + firm_receipts(model, p, t) - if replaced { 0.0 } else { model.demand[p][t] }).max(0.0);
            (ahead[t] + model.target_inv[p][t] + own + shipped + consumed).max(left)
        })
        .collect()
}

/// Penalty per unit and week above the maximum inventory of `p`. The default is the general
/// safety-stock penalty, at most half the cost of a shortage.
pub fn excess_inventory_penalty(cfg: &SolverConfig, k: &ObjectiveCoeffs, p: usize, m: &MaxInventory) -> f64 {
    m.penalty.unwrap_or_else(|| cfg.ss_violation_penalty.min(0.5 * k.pairs[p].shortage).min(k.ss_cap))
}

/// Penalty per unit below a minimum of `plan_change_limits`: above every shortage, so that the plan only
/// goes below it where supply leaves no choice.
pub fn plan_change_penalty(k: &ObjectiveCoeffs) -> f64 {
    10.0 * k.pairs.iter().map(|c| c.shortage).fold(1.0, f64::max)
}

/// Penalty per unit and week above [`Prebuild::max`]: above every shortage, so that the limit is only
/// passed where the plan has no choice.
pub fn prebuild_penalty(k: &ObjectiveCoeffs) -> f64 {
    plan_change_penalty(k)
}

/// Surcharge of the ratio basis on a safety-stock shortfall, in units of the basic penalty.
pub fn ratio_surcharge(shortfall: f64, target: f64) -> f64 {
    (1..=RATIO_BREAKS).map(|b| RATIO_STEP * (shortfall - b as f64 * RATIO_SHARE * target).max(0.0)).sum()
}

/// Units of the location's production per unit of the line's capacity.
pub fn units_per_capacity(model: &LpModel, line: &(String, String), time_based: bool) -> f64 {
    let get = |m: &HashMap<(String, String), f64>| m.get(line).copied().unwrap_or(0.0);
    let hours = get(&model.lookups.line_hours);
    if time_based && hours > 0.0 {
        get(&model.lookups.line_capacity) / hours
    } else {
        1.0
    }
}

/// Capacity of a line in week `t`, in the unit of its row.
pub fn regular_capacity(model: &LpModel, line: &(String, String), time_based: bool, t: usize) -> f64 {
    if time_based {
        model.line_hours_at(&line.0, &line.1, t)
    } else {
        model.line_cap_at(&line.0, &line.1, t)
    }
}

/// Minimum usage of a line in week `t`: no more than it can do.
pub fn min_usage_at(model: &LpModel, line: &(String, String), time_based: bool, t: usize, m: &MinUsage) -> f64 {
    m.min.min(regular_capacity(model, line, time_based, t))
}

/// Add the columns and rows of `model.soft` to a formulated LP. Lines are taken in sorted order so
/// that the column order does not depend on hashing.
pub(super) fn add_soft_limits(
    model: &LpModel,
    cfg: &SolverConfig,
    k: &ObjectiveCoeffs,
    rows: &CapacityRows,
    lp: &mut FormulatedLp,
) {
    // Before overtime joins the line rows: usage counts all production of the line.
    add_min_usage(model, &cfg.cost_weights, rows, lp);
    add_overtime(model, &cfg.cost_weights, rows, lp);
    add_storage_overflow(model, &cfg.cost_weights, rows, lp);
    add_max_inventory(model, cfg, k, lp);
    add_prebuild_limits(model, &cfg.cost_weights, k, lp);
    add_ratio_surcharges(model, &cfg.cost_weights, k, lp);
    add_plan_change_minimums(model, &cfg.cost_weights, k, lp);
}

impl CapacityRows {
    fn time_based(&self, line: &(String, String)) -> bool {
        self.line_time_based.get(line).copied().unwrap_or(false)
    }
}

fn add_min_usage(model: &LpModel, w: &CostWeights, rows: &CapacityRows, lp: &mut FormulatedLp) {
    let mut min_usage: Vec<_> = model.soft.min_usage.iter().collect();
    min_usage.sort_by(|a, b| a.0.cmp(b.0));
    for (line, m) in min_usage {
        for t in 0..model.t_len {
            let min = min_usage_at(model, line, rows.time_based(line), t, m);
            let Some(&row) = rows.line.get(&(line.0.clone(), line.1.clone(), t)).filter(|_| min > 0.0) else {
                continue;
            };
            let mut terms: Vec<(usize, f64)> = lp.ub_rows[row].terms.iter().map(|&(j, v)| (j, -v)).collect();
            terms.push((lp.add_soft_col(SoftKind::MinUsage, f64::INFINITY, m.penalty, w), -1.0));
            lp.add_ub_row(terms, -min);
        }
    }
}

fn add_overtime(model: &LpModel, w: &CostWeights, rows: &CapacityRows, lp: &mut FormulatedLp) {
    let mut overtime: Vec<_> = model.soft.overtime.iter().collect();
    overtime.sort_by(|a, b| a.0.cmp(b.0));
    for (line, e) in overtime {
        let tb = rows.time_based(line);
        for t in 0..model.t_len {
            let key = (line.0.clone(), line.1.clone(), t);
            let line_row = rows.line.get(&key);
            let loc_row = rows.location.get(&(line.0.clone(), t));
            // A line that is shut down has no overtime either.
            if (line_row.is_none() && loc_row.is_none()) || regular_capacity(model, line, tb, t) <= 0.0 {
                continue;
            }
            let col = lp.add_soft_col(SoftKind::Overtime, e.max, e.cost, w);
            if let Some(&r) = line_row {
                lp.ub_rows[r].terms.push((col, -1.0));
            }
            if let Some(&r) = loc_row {
                lp.ub_rows[r].terms.push((col, -units_per_capacity(model, line, tb)));
            }
            lp.soft.overtime.insert(key, col);
        }
    }
}

fn add_storage_overflow(model: &LpModel, w: &CostWeights, rows: &CapacityRows, lp: &mut FormulatedLp) {
    let mut storage: Vec<_> = model.soft.storage.iter().collect();
    storage.sort_by(|a, b| a.0.cmp(b.0));
    for (loc, e) in storage {
        for t in 0..model.t_len {
            if let Some(&r) = rows.storage.get(&(loc.clone(), t)) {
                let col = lp.add_soft_col(SoftKind::StorageOverflow, e.max, e.cost, w);
                lp.ub_rows[r].terms.push((col, -1.0));
            }
        }
    }
}

fn add_max_inventory(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    for p in 0..model.n {
        let Some(m) = model.soft.max_inventory.get(&p) else { continue };
        let penalty = excess_inventory_penalty(cfg, k, p, m);
        for t in 0..model.t_len {
            let col = lp.add_soft_col(SoftKind::ExcessInventory, f64::INFINITY, penalty, &cfg.cost_weights);
            lp.add_ub_row(vec![(var_idx(p, t, SLOT_I, model.t_len), 1.0), (col, -1.0)], m.max);
        }
    }
}

fn add_prebuild_limits(model: &LpModel, w: &CostWeights, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    for (&p, limit) in &model.soft.prebuild {
        for (t, &max) in limit.max.iter().enumerate() {
            let col = lp.add_soft_col(SoftKind::Prebuild, f64::INFINITY, prebuild_penalty(k), w);
            lp.add_ub_row(vec![(var_idx(p, t, SLOT_I, model.t_len), 1.0), (col, -1.0)], max);
        }
    }
}

/// Safety stock priced by its ratio: a surcharge that rises in steps with the share that is missing.
fn add_ratio_surcharges(model: &LpModel, w: &CostWeights, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    for p in (0..model.n).filter(|&p| model.options[p].safety_stock_basis == SafetyStockBasis::Ratio) {
        for t in 0..model.t_len {
            let target = model.target_inv[p][t];
            if target <= 0.0 {
                continue;
            }
            for b in 1..=RATIO_BREAKS {
                let col = lp.add_soft_col(SoftKind::SafetyStock, f64::INFINITY, RATIO_STEP * k.ss_penalty[p], w);
                lp.add_ub_row(vec![(var_idx(p, t, SLOT_SS, model.t_len), 1.0), (col, -1.0)], b as f64 * RATIO_SHARE * target);
            }
        }
    }
}

/// Quantities below the minimums of `plan_change_limits`.
fn add_plan_change_minimums(model: &LpModel, w: &CostWeights, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    let l = &model.limits;
    let penalty = plan_change_penalty(k);
    for (kind, cells) in [(SLOT_P, &l.production_min), (SLOT_E, &l.order_min), (SLOT_R, &l.replenishment_min)] {
        for (&(p, t), &min) in cells {
            let mut terms = vec![(var_idx(p, t, kind, model.t_len), -1.0)];
            let mut rhs = -min;
            if kind == SLOT_R {
                match model.order_week(p, t) {
                    Some(te) => terms.push((var_idx(p, te, SLOT_E, model.t_len), -1.0)),
                    None => rhs += model.firm_purchase_rhs.get(&(p, t)).copied().unwrap_or(0.0),
                }
            }
            terms.push((lp.add_soft_col(SoftKind::PlanChange, f64::INFINITY, penalty, w), -1.0));
            lp.add_ub_row(terms, rhs);
        }
    }
}
