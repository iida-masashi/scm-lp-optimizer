//! Total cost and its breakdown by kind (`cost_summary`), for the solver's solution and for the
//! integer plan after post-processing. Both are priced with the same unit costs ([`unit_costs`]:
//! the objective before `config.cost_weights`), so the difference is what rounding and clipping did.

use std::collections::HashMap;

use crate::lp_model::capacity::alt_line_extra_cost;
use crate::lp_model::objective::{unit_costs, ObjectiveCoeffs};
use crate::lp_model::{freeze, shelf_life};
use crate::lp_model::sourcing::{group_penalty, Source};
use crate::lp_model::soft::{plan_change_penalty, prebuild_penalty, excess_inventory_penalty, ratio_surcharge, SoftKind};
use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R, SLOT_SS, SLOT_U};
use crate::postprocess::PostprocessOutput;
use crate::schema::{CostBreakdown, CostSummary, CapacityDeviationRow, DeviationType, HoldingCostBasis, SafetyStockBasis, SkuPsiDetailRow, SolverConfig};

use super::demand::SegmentWeek;
use super::deviations::plan_columns;
use super::logistics::{handled, source_qty, vehicle_usage};

/// Quantities of one `(pair, week)` cell that carry a cost (transport is priced per route).
#[derive(Default)]
struct Cell {
    production: f64,
    order: f64,
    /// Inventory charged with the holding cost.
    held: f64,
    /// Unmet demand; for backorder SKUs the open backlog.
    shortage: f64,
    ss_deficit: f64,
}

/// Inventory of one week charged with the holding cost.
fn held(basis: HoldingCostBasis, opening: f64, ending: f64) -> f64 {
    match basis {
        HoldingCostBasis::Ending => ending,
        HoldingCostBasis::Average => 0.5 * (opening + ending),
    }
}

impl CostBreakdown {
    fn add_cell(&mut self, model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, p: usize, t: usize, q: &Cell) {
        let last = t + 1 == model.t_len;
        self.production += k.pairs[p].prod * q.production;
        self.procurement += k.pairs[p].procure * q.order;
        self.holding += k.pairs[p].hc * q.held;
        self.safety_stock_penalty += k.ss_penalty[p] * q.ss_deficit;
        let backorder = model.backorder_pairs.contains(&p);
        if backorder {
            self.backlog_penalty += k.backlog[p] * q.shortage;
        }
        if !backorder || last {
            self.shortage_penalty += k.shortage(model, cfg, p, t) * q.shortage;
        }
    }

    fn soft_item(&mut self, kind: SoftKind) -> &mut f64 {
        (kind.item().get_mut)(self)
    }
}

/// The integer plan as reported.
pub struct ReportedPlan<'a> {
    pub post: &'a PostprocessOutput,
    /// Pair by pair, week by week.
    pub psi: &'a [SkuPsiDetailRow],
    pub segments: &'a [SegmentWeek],
    pub deviations: &'a [CapacityDeviationRow],
}

/// Cost of the solver's solution and of the final integer plan.
pub fn compute_cost_summary(
    model: &LpModel,
    cfg: &SolverConfig,
    lp: &FormulatedLp,
    x: &[f64],
    plan: &ReportedPlan<'_>,
) -> CostSummary {
    let k = unit_costs(model, cfg);
    CostSummary {
        objective: if cfg.profit_maximization { "profit" } else { "cost" }.to_string(),
        solver_solution: solution_costs(model, cfg, &k, lp, x).finish(),
        final_plan: PlanCosts { model, cfg, k: &k, lp, x, plan }.total().finish(),
    }
}

/// `c * x` by kind (for the weights in `k`), plus the holding cost of the opening stock on the
/// average basis, which is constant. Excludes the artificial reward of relaxed firm cells: those are priced like
/// any other quantity.
fn solution_costs(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &FormulatedLp, x: &[f64]) -> CostBreakdown {
    let t_len = model.t_len;
    let at = |p, t, slot| x[var_idx(p, t, slot, t_len)];
    let mut b = CostBreakdown::default();
    for p in 0..model.n {
        let init = model.lookups.init_inv_map.get(&model.key(p)).copied().unwrap_or(0.0);
        for t in 0..t_len {
            let opening = if t > 0 { at(p, t - 1, SLOT_I) } else { init };
            let cell = Cell {
                production: at(p, t, SLOT_P),
                order: at(p, t, SLOT_E),
                held: held(model.options[p].holding_cost_basis, opening, at(p, t, SLOT_I)),
                shortage: at(p, t, SLOT_U),
                ss_deficit: at(p, t, SLOT_SS),
            };
            b.add_cell(model, cfg, k, p, t, &cell);
            if lp.tr_base.is_none() || model.quota_dsts.contains(&p) {
                b.transport += k.pairs[p].replen * at(p, t, SLOT_R);
            }
        }
    }
    if let Some(base) = lp.tr_base {
        for (e, &(_, dst, _, cost)) in model.transport_edges.iter().enumerate() {
            if !model.quota_dsts.contains(&dst) {
                b.transport += k.weights.transport * cost * x[base + e * t_len..base + (e + 1) * t_len].iter().sum::<f64>();
            }
        }
    }
    if let Some(base) = lp.pa_base {
        for (e, edge) in model.alt_line_edges.iter().enumerate() {
            let used: f64 = x[base + e * t_len..base + (e + 1) * t_len].iter().sum();
            b.alternate_line += k.weights.production * alt_line_extra_cost(model, cfg, edge) * used;
        }
    }
    for m in model.n..model.maker_count() {
        let used: f64 = (0..t_len).map(|t| x[model.recipe_col(m, t)]).sum();
        b.production += k.weights.production * model.recipe_extra(m) * used;
    }
    if let Some(base) = lp.stability_base {
        b.plan_stability_penalty = cfg.plan_stability_lambda * x[base..base + 2 * model.n * t_len].iter().sum::<f64>();
    }
    if model.legacy {
        for p in 0..model.n {
            b.terminal_inventory_credit -= k.terminal_credit[p] * at(p, t_len - 1, SLOT_I);
        }
    } else {
        for &(p, col) in &lp.terminal_cols {
            b.terminal_inventory_credit -= k.terminal_credit[p] * x[col];
        }
    }
    b.setup = lp.setup_cols.iter().map(|&(p, _, col)| k.setup[p] * x[col]).sum();
    b.procurement_fixed =
        lp.order_cols.iter().map(|&(p, _, col)| k.weights.procurement * model.fixed_order_cost[&p] * x[col]).sum();
    for s in &lp.soft.cols {
        *b.soft_item(s.kind) += s.cost * s.kind.weight(&k.weights) * x[s.col];
    }
    b
}

/// Prices the integer plan as reported in `sku_psi_details` and `transport_flows`.
struct PlanCosts<'a> {
    model: &'a LpModel,
    cfg: &'a SolverConfig,
    k: &'a ObjectiveCoeffs,
    lp: &'a FormulatedLp,
    x: &'a [f64],
    plan: &'a ReportedPlan<'a>,
}

fn qty(plan: &HashMap<(usize, usize), i64>, p: usize, t: usize) -> f64 {
    *plan.get(&(p, t)).unwrap_or(&0) as f64
}

impl PlanCosts<'_> {
    fn total(&self) -> CostBreakdown {
        let mut b = CostBreakdown::default();
        for (i, row) in self.plan.psi.iter().enumerate() {
            self.add_row(&mut b, i / self.model.t_len, i % self.model.t_len, row);
        }
        for (&(e, _), &q) in &self.plan.post.lanes.ship {
            b.transport += self.model.transport_edges[e].3 * q as f64;
        }
        self.add_segments(&mut b);
        self.add_sources(&mut b);
        b.transport_fixed = vehicle_usage(self.model, self.plan.post).iter().map(|v| v.fixed_cost).sum();
        self.add_handling(&mut b);
        self.add_plan_changes(&mut b);
        self.add_deviations(&mut b);
        self.add_alternate_lines(&mut b);
        b
    }

    /// One pair in one week. Every production run (week with production, or a run over several weeks on a line
    /// that keeps its setup) pays its setup cost, also when the solver (LP) ignored setups.
    fn add_row(&self, b: &mut CostBreakdown, p: usize, t: usize, row: &SkuPsiDetailRow) {
        let made = row.production_qty as f64;
        let ordered = qty(&self.plan.post.release_out, p, t);
        let cell = Cell {
            production: made,
            order: ordered,
            held: held(self.model.options[p].holding_cost_basis, row.opening_inv, row.ending_inv),
            shortage: row.shortage_qty,
            ss_deficit: row.safety_stock_deficit,
        };
        b.add_cell(self.model, self.cfg, self.k, p, t, &cell);
        if let Some(m) = self.model.soft.max_inventory.get(&p) {
            b.excess_inventory_penalty += excess_inventory_penalty(self.cfg, self.k, p, m) * row.excess_inventory_qty;
        }
        if let Some(l) = self.model.soft.prebuild.get(&p) {
            b.excess_inventory_penalty += prebuild_penalty(self.k) * l.excess(t, row.ending_inv);
        }
        if self.model.options[p].safety_stock_basis == SafetyStockBasis::Ratio {
            b.safety_stock_penalty +=
                self.k.ss_penalty[p] * ratio_surcharge(row.safety_stock_deficit, row.safety_stock_target);
        }
        if let Some(s) = self.model.shelf_life.get(&p) {
            // Losses of the opening lots are not a decision.
            let lots = self.model.projected_expiries.as_ref().map_or(0.0, |e| e[p][t]);
            b.shelf_life_penalty += shelf_life::penalty(self.k, p, s) * ((row.expired_qty - lots).max(0.0) + row.over_age_qty);
        }
        b.fixed_demand_penalty += freeze::uncovered_cost(self.model, self.k, p, row.uncovered_fixed_qty);
        let prod_raw = &self.plan.post.prod_raw;
        for m in self.model.makers(p) {
            if self.plan.post.runs.starts(self.model, prod_raw, m, t) {
                b.setup += self.k.setup[m];
            }
            b.production += self.model.recipe_extra(m) * qty(prod_raw, m, t);
        }

        if ordered > 0.0 {
            b.procurement_fixed += self.model.fixed_order_cost.get(&p).copied().unwrap_or(0.0);
        }

        let shipped = qty(&self.plan.post.ship_out, p, t);
        if !self.plan.post.lanes.lane_dsts.contains(&p) {
            b.transport += self.k.pairs[p].replen * shipped;
        }
        if self.lp.stability_base.is_some() {
            b.plan_stability_penalty += self.cfg.plan_stability_lambda * self.moved(p, t, made, shipped);
        }
        if t + 1 == self.model.t_len {
            let valued = if self.model.legacy { row.ending_inv } else { row.ending_inv.min(self.model.target_inv[p][t]) };
            b.terminal_inventory_credit -= self.k.terminal_credit[p] * valued;
        }
    }

    /// Production and replenishment that differ from the plan before.
    fn moved(&self, p: usize, t: usize, made: f64, shipped: f64) -> f64 {
        let prev = |f: fn(&crate::schema::FactRow) -> i64| self.model.fact(p, t).map_or(0.0, |r| f(r) as f64);
        let pair = &self.model.all_pairs[p];
        let mut moved = 0.0;
        if pair.can_produce {
            moved += (made - prev(|r| r.production_qty)).abs();
        }
        if pair.can_replenish {
            moved += (shipped - prev(|r| r.replenishment_qty)).abs();
        }
        moved
    }

    /// Demand segments with their own factor: the rows carry every shortage at the item's own cost.
    fn add_segments(&self, b: &mut CostBreakdown) {
        for s in self.plan.segments {
            let factor = self.model.demand_model.segments[&s.p][s.segment].factor;
            let backorder = self.model.backorder_pairs.contains(&s.p);
            if backorder {
                b.backlog_penalty += self.k.backlog[s.p] * (factor - 1.0) * s.open;
            }
            if !backorder || s.t + 1 == self.model.t_len {
                b.shortage_penalty += self.k.shortage(self.model, self.cfg, s.p, s.t) * (factor - 1.0) * s.open;
            }
            if s.lost > 0.0 {
                let week = s.t - self.model.demand_model.max_delay[&s.p];
                b.shortage_penalty += self.k.shortage(self.model, self.cfg, s.p, week) * factor * s.lost;
            }
        }
    }

    /// Sourcing quotas and cost tiers.
    fn add_sources(&self, b: &mut CostBreakdown) {
        for g in &self.model.quotas {
            b.quota_penalty += group_penalty(self.cfg, self.k, g, |s, t| source_qty(self.model, self.plan.post, g.p, s, t));
        }
        for tiers in &self.model.cost_tiers {
            for t in 0..self.model.t_len {
                let amount = match tiers.source {
                    Source::Purchase => qty(&self.plan.post.release_out, tiers.p, t),
                    other => source_qty(self.model, self.plan.post, tiers.p, other, t),
                };
                *b.soft_item(tiers.kind()) += tiers.surcharge(self.model, self.k, amount);
            }
        }
    }

    fn add_handling(&self, b: &mut CostBreakdown) {
        for h in self.model.handling.iter().filter(|h| h.in_cost > 0.0 || h.out_cost > 0.0) {
            for &(p, _) in &h.pairs {
                for t in 0..self.model.t_len {
                    let i = p * self.model.t_len + t;
                    let (inbound, outbound) = handled(&self.plan.psi[i], (t > 0).then(|| &self.plan.psi[i - 1]));
                    b.handling += h.in_cost * inbound + h.out_cost * outbound;
                }
            }
        }
    }

    /// Quantities below the minimums of `plan_change_limits`.
    fn add_plan_changes(&self, b: &mut CostBreakdown) {
        let (l, post) = (&self.model.limits, self.plan.post);
        for (cells, plan) in
            [(&l.production_min, &post.prod_raw), (&l.order_min, &post.release_out), (&l.replenishment_min, &post.replen_out)]
        {
            for (&(p, t), min) in cells {
                b.plan_stability_penalty += plan_change_penalty(self.k) * (min - qty(plan, p, t)).max(0.0);
            }
        }
    }

    /// Overtime, storage overflow and usage below the minimum.
    fn add_deviations(&self, b: &mut CostBreakdown) {
        for d in self.plan.deviations {
            let kind = match d.deviation_type {
                DeviationType::Overtime => SoftKind::Overtime,
                DeviationType::StorageOverflow => SoftKind::StorageOverflow,
                DeviationType::MinUsageShortfall => SoftKind::MinUsage,
            };
            *b.soft_item(kind) += d.cost;
        }
    }

    fn add_alternate_lines(&self, b: &mut CostBreakdown) {
        if let Some(base) = self.lp.pa_base {
            let plan = plan_columns(self.model, self.lp, self.x, self.plan.post);
            for (e, edge) in self.model.alt_line_edges.iter().enumerate() {
                let used: f64 = plan.production[base + e * self.model.t_len..base + (e + 1) * self.model.t_len].iter().sum();
                b.alternate_line += alt_line_extra_cost(self.model, self.cfg, edge) * used;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cost_items::{CostGroup, COST_ITEMS};
    use crate::lp_model::objective::objective_coeffs;
    use crate::lp_model::{build_lp_model, formulate_lp};
    use crate::schema::OptimizeRequestPayload;
    use serde_json::json;

    /// The breakdown is exactly the objective function split by kind: for any column values its
    /// items sum to `c * x`, in every mode that shapes the objective.
    #[test]
    fn breakdown_is_the_objective_split_by_kind() {
        let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
        let mut base: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let clone = |v: &mut serde_json::Value, table: &str, field: &str| {
            let mut c: Vec<_> = v[table].as_array().unwrap().iter().filter(|r| r[field] == "PLANT-A").cloned().collect();
            c.iter_mut().for_each(|r| r[field] = json!("PLANT-B"));
            v[table].as_array_mut().unwrap().extend(c);
        };
        for (table, field) in [("facts", "location"), ("lines", "location"), ("item_locations", "location"), ("bom", "target_location")] {
            clone(&mut base, table, field);
        }
        let mut second = base["transport_routes"][0].clone();
        second["from_location"] = json!("PLANT-B");
        second["transport_cost_per_unit"] = json!(0.9);
        base["transport_routes"].as_array_mut().unwrap().push(second);
        base["lines"].as_array_mut().unwrap().push(json!({"location": "PLANT-A", "line_id": "ALT", "max_capacity": 50.0}));
        base["line_eligibility"] = json!([
            {"location": "PLANT-A", "sku": "FG-1", "line_id": "LINE-FG", "efficiency_rate": 1.0},
            {"location": "PLANT-A", "sku": "FG-1", "line_id": "ALT", "efficiency_rate": 0.5}]);
        base["item_locations"][1]["setup_cost"] = json!(7.0);
        base["config"]["plan_stability_lambda"] = json!(0.25);
        base["config"]["cost_weights"] = json!({"production": 0.5, "setup": 3.0, "procurement": 1.5, "transport": 0.25,
            "holding": 0.75, "shortage": 2.0, "backlog": 4.0, "safety_stock": 0.1});

        for case in 0..2048 {
            let bit = |i: usize| case >> i & 1 == 1;
            let mut v = base.clone();
            v["config"]["profit_maximization"] = json!(bit(0));
            v["config"]["legacy_openscm_parity"] = json!(bit(1));
            v["config"]["dynamic_sourcing"] = json!(bit(2));
            v["config"]["formulation_mode"] = json!(if bit(3) { "glop" } else { "scipy" });
            if bit(4) {
                v["transport_routes"].as_array_mut().unwrap().iter_mut().for_each(|r| r["quota_pct"] = json!(50.0));
            }
            if bit(5) {
                v["backorder_skus"] = json!(["FG-1"]);
            }
            if bit(7) {
                v["config"].as_object_mut().unwrap().remove("cost_weights");
            }
            if bit(8) {
                v["config"]["holding_cost_basis"] = json!("average");
            }
            if bit(9) && !bit(1) {
                v["item_locations"][0]["fixed_procurement_cost"] = json!(13.0);
                v["config"]["safety_stock_basis"] = json!("ratio");
                v["lines"][0]["overtime_cost"] = json!(11.0);
                v["lines"][0]["min_usage"] = json!(5.0);
                v["lines"][0]["min_usage_penalty"] = json!(3.0);
                v["locations"][1]["storage_overflow_cost"] = json!(0.7);
                v["item_locations"][2]["max_inventory_qty"] = json!(90.0);
                v["item_locations"][2]["safety_stock_penalty"] = json!(17.0);
            }
            if bit(9) && !bit(1) {
                v["transport_vehicles"] = json!([{"from_location": "PLANT-A", "to_location": "DC-EAST", "capacity": 30.0, "fixed_cost": 40.0}]);
                v["locations"][1]["inbound_handling_cost"] = json!(0.3);
                v["locations"][1]["outbound_handling_cost"] = json!(0.4);
                v["handling_capacities"] = json!([{"location": "PLANT-A", "max_capacity": 500.0}]);
                if !bit(3) {
                    v["sourcing_quotas"] = json!([
                        {"type": "transport", "location": "DC-EAST", "sku": "FG-1", "from_location": "PLANT-A", "share_pct": 30.0, "over_penalty": 6.0},
                        {"type": "transport", "location": "DC-EAST", "sku": "FG-1", "from_location": "PLANT-B", "share_pct": 70.0}]);
                }
            }
            if bit(7) && !bit(1) {
                v["cost_tiers"] = json!([
                    {"type": "production", "location": "PLANT-A", "sku": "FG-1", "above_qty": 20.0, "unit_cost": 99.0},
                    {"type": "transport", "location": "DC-EAST", "sku": "FG-1", "from_location": "PLANT-A", "above_qty": 15.0, "unit_cost": 3.0},
                    {"type": "transport", "location": "DC-EAST", "sku": "FG-1", "from_location": "PLANT-A", "above_qty": 30.0, "unit_cost": 1.0},
                    {"type": "procurement", "location": "PLANT-A", "sku": "RAW-1", "above_qty": 10.0, "unit_cost": 0.1}]);
            }
            if bit(10) && !bit(1) {
                v["demand_classes"] = json!([
                    {"demand_class": "ORDER", "shortage_penalty_factor": 3.0},
                    {"demand_class": "ORDER", "above_qty": 20.0, "shortage_penalty_factor": 0.5}]);
                let sale = v["facts"].as_array().unwrap().iter().find(|f| f["sales_qty"].as_f64() > Some(30.0)).unwrap().clone();
                v["demand_details"] = json!([{"location": sale["location"], "sku": sale["sku"],
                    "week_start": sale["week_start"], "demand_class": "ORDER", "qty": 30.0}]);
                v["plan_change_limits"] = json!([{"type": "production", "max_change_pct": 10.0}]);
                v["facts"].as_array_mut().unwrap().iter_mut().for_each(|f| f["production_qty"] = json!(40));
                if bit(5) {
                    v["item_locations"][2]["max_delay_weeks"] = json!(1);
                    v["item_locations"][2]["backlog_penalty_per_week"] = json!(8.0);
                }
            }
            let req: OptimizeRequestPayload = serde_json::from_value(v).unwrap();
            let model = build_lp_model(&req).unwrap().unwrap();
            let mut lp = formulate_lp(&model, &req.config);
            assert!(lp.pa_base.is_some() && lp.stability_base.is_some());
            assert!(!lp.soft.cols.is_empty() || !(bit(9) || bit(10)) || bit(1));
            if bit(6) {
                lp = crate::milp::formulate_milp(&model, lp).lp;
                assert!(!lp.setup_cols.is_empty());
            }
            // Arbitrary values; columns fixed to 0 stay 0.
            let x: Vec<f64> = (0..lp.num_vars)
                .map(|j| if lp.bounds[j].1 <= 0.0 { 0.0 } else { 1.0 + ((j * 7919) % 101) as f64 / 7.0 })
                .collect();
            let mut objective: f64 = lp.c.iter().zip(&x).map(|(c, x)| c * x).sum();
            let k = objective_coeffs(&model, &req.config);
            if bit(8) {
                let opening = |p| model.lookups.init_inv_map.get(&model.key(p)).copied().unwrap_or(0.0);
                objective += (0..model.n).map(|p| 0.5 * k.pairs[p].hc * opening(p)).sum::<f64>();
            }
            let b = solution_costs(&model, &req.config, &k, &lp, &x);
            let total: f64 = COST_ITEMS.iter().map(|i| (i.get)(&b)).sum();
            assert!((total - objective).abs() <= 1e-9 * objective.abs().max(1.0), "case {case:010b}: {total} != {objective}");
            // The weights of the list are those of the objective. The inventory value has a cap of its own.
            let unweighted = solution_costs(&model, &req.config, &unit_costs(&model, &req.config), &lp, &x);
            for i in COST_ITEMS.iter().filter(|i| i.group != CostGroup::InventoryValue) {
                let (weighted, unit) = ((i.get)(&b), (i.get)(&unweighted));
                let expected = (i.weight)(&req.config.cost_weights) * unit;
                assert!((weighted - expected).abs() <= 1e-9 * expected.abs().max(1.0), "case {case:010b}: {}", i.name);
            }
        }
    }
}
