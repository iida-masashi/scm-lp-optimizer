//! MILP backend (openSCM `solver_highs._highs_add_lot_and_setup_constraints` + `_solve_highs_milp`).
//!
//! The continuous LP built by `formulate_lp` is extended with
//! * `Z` integer lot-count variables (`P = lot * Z`) for production / shipping / procurement lots,
//! * `Y` binary setup / minimum-batch variables (`P <= M*Y`, `P >= min*Y`), with `setup_cost`
//!   charged in the objective and `setup_time_hours` consuming line capacity,
//!
//! and solved with HiGHS (`highs` crate, branch & cut). Duals do not exist for a MILP,
//! so bottlenecks are reported as binding rows with marginal value 1.0 (same as openSCM).
//! Setups that last over several weeks are formulated in [`carryover`].

use std::collections::HashMap;

use crate::graph::supplier_to_consumer_order;
use crate::lp_model::carryover;
use crate::lp_model::{
    var_idx, FormulatedLp, LineSetup, LpModel, SparseRow, SLOT_E, SLOT_I, SLOT_P, SLOT_R, SLOT_SS, SLOT_U,
};
use crate::lp_model::soft::units_per_capacity;
use crate::schema::{Bottleneck, OptimizerError};
use crate::solver_clarabel::SolveResult;
use crate::solver_highs::HighsRun;

/// LP plus the indices of its integer / binary columns.
#[derive(Debug, Clone)]
pub struct MilpFormulation {
    pub lp: FormulatedLp,
    pub integer_cols: Vec<usize>,
    /// Pure LP solved with HiGHS simplex (`solver = "highs"`): vertex solutions like openSCM, with duals.
    pub continuous: bool,
}

/// `_compute_milp_pair_ub`: valid horizon upper bound per pair, propagated upstream along BOM/transport.
pub fn compute_milp_pair_ub(model: &LpModel) -> Vec<f64> {
    let n = model.n;
    let mut ub: Vec<f64> = (0..n)
        .map(|p| {
            model.demand[p].iter().sum::<f64>() + model.target_inv[p].iter().sum::<f64>()
        })
        .collect();
    if let Some(ref ex) = model.projected_expiries {
        for p in 0..n {
            ub[p] += ex[p].iter().sum::<f64>();
        }
    }
    for (&(p, _), min) in &model.limits.receipt_min {
        ub[p] += min;
    }
    // A minimum line usage can call for production beyond demand.
    for (p, pair) in model.all_pairs.iter().enumerate().filter(|(_, pair)| pair.can_produce) {
        let line = |id: &String| model.soft.min_usage.get(&(pair.location.clone(), id.clone()));
        let per_hour = (0..model.t_len).filter_map(|t| model.hours_per_unit(p, t)).map(|h| 1.0 / h).fold(1.0, f64::max);
        let primary = model.lookups.sku_to_line.get(&model.key(p)).and_then(line).map_or(0.0, |m| m.min);
        let alternate: f64 = model
            .alt_line_edges
            .iter()
            .filter(|e| e.p == p)
            .filter_map(|e| line(&e.alt_line).map(|m| m.min * e.efficiency))
            .sum();
        ub[p] += (primary + alternate) * per_hour * model.t_len as f64;
    }
    let has_dyn = !model.dynamic_transport_edges.is_empty();
    // consumers first, so every consumer's bound is final before its suppliers are processed
    // (openSCM bounds only the single-source winner of a dynamic destination)
    let mut transport_consumers = model.transport_consumers.clone();
    if !model.legacy {
        for (&(src, dst, lt, _), r) in model.transport_edges.iter().zip(&model.edge_routes) {
            if r.mult <= 0.0 {
                transport_consumers.entry(src).or_default().push((dst, lt, 0.0));
            }
        }
    }
    let order = supplier_to_consumer_order(n, &model.bom_consumers, &transport_consumers);
    for src in order {
        let mut extra = 0.0;
        if let Some(edges) = model.bom_consumers.get(&src) {
            for &(parent, qty, _) in edges {
                let factor = (0..model.t_len).map(|t| model.yield_factor(parent, t)).fold(1.0, f64::max);
                extra += qty * factor * ub[parent];
            }
            extra += model.bom_fixed.get(&src).map_or(0.0, |f| f.iter().sum::<f64>()) * model.t_len as f64;
        }
        if let Some(edges) = transport_consumers.get(&src) {
            for &(dst, _, mult) in edges {
                let m = if has_dyn { mult.max(1.0) } else { mult };
                extra += m * ub[dst];
            }
        }
        ub[src] += extra + carryover::supply_beyond_need(model, src);
    }
    ub
}

struct Builder<'a> {
    lp: &'a mut FormulatedLp,
    integer_cols: Vec<usize>,
    /// Week and pair that the columns being added decide.
    cell: (usize, usize),
}

impl Builder<'_> {
    fn add_var(&mut self, lo: f64, hi: f64, cost: f64) -> usize {
        let j = self.lp.num_vars;
        self.lp.num_vars += 1;
        self.lp.bounds.push((lo, hi));
        self.lp.c.push(cost);
        self.integer_cols.push(j);
        self.lp.integer_cells.push(self.cell);
        j
    }
    fn eq(&mut self, terms: Vec<(usize, f64)>, rhs: f64) {
        self.lp.eq_rows.push(SparseRow { terms, rhs, bottleneck_desc: None });
    }
    fn le(&mut self, terms: Vec<(usize, f64)>, rhs: f64) {
        self.lp.ub_rows.push(SparseRow { terms, rhs, bottleneck_desc: None });
    }

    /// `x = lot * Z` with integer `Z`, bounded by the cell bound `hi` and the horizon bound.
    fn add_lot(&mut self, vi: usize, hi: f64, horizon_ub: f64, lot: i64) {
        let lot = lot as f64;
        let cap = if hi.is_finite() { hi.min(horizon_ub.max(lot)) } else { horizon_ub.max(lot) };
        let z_ub = ((cap / lot).ceil() + 1.0).min(1.0e9);
        let z = self.add_var(0.0, z_ub, 0.0);
        self.eq(vec![(vi, 1.0), (z, -lot)], 0.0);
    }

    /// Binary `Y` with `x <= M * Y` (`M = max(ub, min, lot, 1)`) and, if `min > 0`, `x >= min * Y`.
    /// `cost` is charged once per active `Y` (setup cost).
    fn add_min_batch(&mut self, vi: usize, ub: f64, min: i64, lot: i64, cost: f64) -> usize {
        let big_m = ub.max(min as f64).max(lot as f64).max(1.0);
        let y = self.add_var(0.0, 1.0, cost);
        self.le(vec![(vi, 1.0), (y, -big_m)], 0.0);
        if min > 0 {
            self.le(vec![(vi, -1.0), (y, min as f64)], 0.0);
        }
        y
    }

    /// Lot and minimum-quantity structure for a shipping or purchase cell.
    fn add_lot_and_min(&mut self, vi: usize, horizon_ub: f64, min: i64, lot: i64) {
        let hi = self.lp.bounds[vi].1;
        if lot > 1 {
            self.add_lot(vi, hi, horizon_ub, lot);
        }
        if min > 0 {
            let ub = if hi.is_finite() { hi } else { horizon_ub };
            self.add_min_batch(vi, ub.min(horizon_ub), min, lot, 0.0);
        }
    }

    /// The cell is free to choose: not firmed and with a non-degenerate bound range.
    fn is_free(&self, vi: usize) -> bool {
        let (lo, hi) = self.lp.bounds[vi];
        hi > 0.0 && lo < hi
    }
}

/// Per-unit production upper bound in week `t` from the primary line / location capacity, used
/// to tighten big-M. Skipped for SKUs with alternate lines (their output is not capped by one line).
pub(crate) fn production_capacity_ub(model: &LpModel, lp_line_mode: &HashMap<(String, String), (bool, f64, f64)>, p: usize, t: usize) -> Option<f64> {
    let pair = &model.all_pairs[p];
    let key = model.key(p);
    let lk = &model.lookups;
    match lk.sku_to_line.get(&key) {
        Some(line) => {
            let &(tb, hrs, max_cap) = lp_line_mode.get(&(pair.location.clone(), line.clone()))?;
            if tb {
                let per_unit = model.hours_per_unit(p, t)?;
                let h = model
                    .calendar
                    .hours_t
                    .get(&(pair.location.clone(), line.clone(), t))
                    .copied()
                    .unwrap_or(hrs);
                Some(h / per_unit)
            } else {
                Some(
                    model
                        .calendar
                        .line_cap_t
                        .get(&(pair.location.clone(), line.clone(), t))
                        .copied()
                        .unwrap_or(max_cap),
                )
            }
        }
        None if !model.production_capacity_on => None,
        None => lk.location_capacity.get(&pair.location).map(|&lc| {
            model.calendar.loc_cap_t.get(&(pair.location.clone(), t)).copied().unwrap_or(lc)
        }),
    }
}

/// Units of `p` that overtime can add in week `t`: its line's, or all lines' of the location when
/// `p` has no line.
pub(crate) fn overtime_ub(model: &LpModel, lp: &FormulatedLp, p: usize, t: usize) -> f64 {
    let loc = &model.all_pairs[p].location;
    let line = model.lookups.sku_to_line.get(&model.key(p));
    lp.soft
        .overtime
        .iter()
        .filter(|((l, ln, w), _)| l == loc && *w == t && line.is_none_or(|x| x == ln))
        .map(|((l, ln, _), &col)| {
            let time_based = lp.line_mode.get(&(l.clone(), ln.clone())).is_some_and(|m| m.0);
            let units = match line {
                Some(_) if time_based => model.hours_per_unit(p, t).map_or(1.0, |h| 1.0 / h),
                Some(_) => 1.0,
                None => units_per_capacity(model, &(l.clone(), ln.clone()), time_based),
            };
            lp.bounds[col].1 * units
        })
        .sum()
}

/// Setup time (hours) of one run expressed in the line row's unit: hours on an hours-mode line,
/// `capacity / hours * setup_time` units on a quantity-mode line.
pub(crate) fn setup_time_coeff(line_mode: Option<(bool, f64, f64)>, s_time: f64) -> f64 {
    let (tb, hrs, max_cap) = line_mode.unwrap_or((false, 0.0, 0.0));
    if tb {
        s_time
    } else if hrs > 0.0 && max_cap > 0.0 {
        (max_cap / hrs) * s_time
    } else {
        0.0
    }
}

/// Dynamic-sourcing destination with `TR` columns: lots apply to each route instead of the total.
fn ships_per_route(model: &LpModel, b: &Builder<'_>, dst: usize) -> bool {
    !model.legacy && b.lp.tr_base.is_some() && model.dynamic_transport_edges.iter().any(|e| e.1 == dst)
}

/// Extend the continuous LP with lot (`Z`) and setup (`Y`) variables.
pub fn formulate_milp(model: &LpModel, mut lp: FormulatedLp) -> MilpFormulation {
    let setup_weight = lp.setup_weight;
    let pair_ub = compute_milp_pair_ub(model);
    let line_row_idx = lp.line_row_idx.clone();
    let line_mode = lp.line_mode.clone();
    let mut b = Builder { lp: &mut lp, integer_cols: Vec::new(), cell: (0, 0) };

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let horizon_ub = pair_ub[p].max(1.0);
        if pair.can_produce {
            add_production_structure(model, &mut b, p, horizon_ub, &line_row_idx, &line_mode, setup_weight);
        }
        if pair.can_replenish && ships_per_route(model, &b, p) {
            for &e in &model.edge_index.into[p] {
                for t in 0..model.t_len {
                    b.cell = (t, p);
                    let (s_min, s_lot) = model.route_lots(e, t);
                    let vi = b.lp.tr_base.unwrap_or(0) + e * model.t_len + t;
                    if !model.protected_r.contains(&(p, t)) && b.is_free(vi) {
                        b.add_lot_and_min(vi, horizon_ub, s_min, s_lot);
                    }
                }
            }
        } else if pair.can_replenish {
            for t in 0..model.t_len {
                b.cell = (t, p);
                let (s_min, s_lot) = model.shipping_lots(p, t);
                let vi = var_idx(p, t, SLOT_R, model.t_len);
                if !model.protected_r.contains(&(p, t)) && b.is_free(vi) {
                    b.add_lot_and_min(vi, horizon_ub, s_min, s_lot);
                }
            }
        }
        if pair.can_procure {
            let order_cost = model.fixed_order_cost.get(&p).map(|c| c * b.lp.procurement_weight);
            for t in 0..model.t_len {
                b.cell = (t, p);
                let (pr_min, pr_lot) = model.procurement_lots(p, t);
                let vi = var_idx(p, t, SLOT_E, model.t_len);
                if !b.is_free(vi) || model.protected_e.contains(&(p, t)) {
                    continue;
                }
                match order_cost.filter(|_| t < model.discrete.procurement) {
                    None => b.add_lot_and_min(vi, horizon_ub, pr_min, pr_lot),
                    Some(cost) => {
                        let hi = b.lp.bounds[vi].1;
                        if pr_lot > 1 {
                            b.add_lot(vi, hi, horizon_ub, pr_lot);
                        }
                        let y = b.add_min_batch(vi, hi.min(horizon_ub), pr_min, pr_lot, cost);
                        b.lp.order_cols.push((p, t, y));
                    }
                }
            }
        }
    }

    // Whole vehicles, like whole lots, in the discrete weeks, and the price steps.
    let others: Vec<(usize, usize)> = b
        .lp
        .soft
        .vehicles
        .iter()
        .filter(|((_, ship), _)| *ship < model.discrete.shipping)
        .flat_map(|((_, ship), cols)| cols.iter().map(|&col| (*ship, col)))
        .chain(b.lp.soft.binaries.iter().copied())
        .collect();
    for (week, col) in others {
        b.integer_cols.push(col);
        b.lp.integer_cells.push((week, model.n + col));
    }
    for (week, group, col) in carryover::add_columns(model, b.lp, &pair_ub) {
        b.integer_cols.push(col);
        b.lp.integer_cells.push((week, group));
    }
    b.lp.flow_cells = flow_cells(model, b.lp);
    let stock = |p: usize, t: usize| (t, p, [SLOT_I, SLOT_U, SLOT_SS].map(|slot| var_idx(p, t, slot, model.t_len)));
    b.lp.stock_cells = (0..model.n).flat_map(|p| (0..model.t_len).map(move |t| stock(p, t))).collect();
    add_fixed_material(model, b.lp);
    let integer_cols = b.integer_cols;
    MilpFormulation { lp, integer_cols, continuous: false }
}

fn flow_cells(model: &LpModel, lp: &FormulatedLp) -> Vec<(usize, usize, usize)> {
    let t_len = model.t_len;
    let own = (0..model.n).flat_map(|p| [SLOT_P, SLOT_R, SLOT_E].map(|slot| (var_idx(p, 0, slot, t_len), var_idx(p, 1, slot, t_len), p)));
    let block = |base: Option<usize>, pairs: Vec<usize>| {
        base.into_iter().flat_map(move |b| pairs.clone().into_iter().enumerate().map(move |(e, p)| (b + e * t_len, b + e * t_len + 1, p)))
    };
    let alternates = block(lp.pa_base, model.alt_line_edges.iter().map(|e| e.p).collect());
    let routes = block(lp.tr_base, model.transport_edges.iter().map(|e| e.1).collect());
    own.chain(alternates).chain(routes).flat_map(|(first, second, p)| (0..t_len).map(move |t| (first + t * (second - first), t, p))).collect()
}

/// Component quantities per run: `-fixed * Y` in the component's balance row.
fn add_fixed_material(model: &LpModel, lp: &mut FormulatedLp) {
    if model.bom_fixed.is_empty() {
        return;
    }
    let runs: HashMap<(usize, usize), usize> = lp.setup_cols.iter().map(|&(p, t, y)| ((p, t), y)).collect();
    for p in 0..model.n {
        for t in 0..model.t_len {
            for (parent, tp, qty) in model.bom_fixed_draws(p, t) {
                if let Some(&y) = runs.get(&(parent, tp)) {
                    lp.eq_rows[p * model.t_len + t].terms.push((y, -qty));
                }
            }
        }
    }
}

/// Setup time of an item that also runs on alternate lines: a binary per line, so that each line in
/// use loses the time and the others do not.
fn add_line_setups(
    model: &LpModel,
    b: &mut Builder<'_>,
    p: usize,
    t: usize,
    ub: f64,
    line_row_idx: &HashMap<(String, String, usize), usize>,
    line_mode: &HashMap<(String, String), (bool, f64, f64)>,
) {
    let Some(base) = b.lp.pa_base else { return };
    let s_time = model.lookups.setup_time_map.get(&model.key(p)).copied().unwrap_or(0.0);
    let loc = &model.all_pairs[p].location;
    let own: Vec<usize> = (0..model.alt_line_edges.len()).filter(|&e| model.alt_line_edges[e].p == p).collect();
    let alt_col = |e: usize| base + e * model.t_len + t;
    let primary = model.lookups.sku_to_line.get(&model.key(p)).map(|line| (None, line));
    let alternates = own.iter().map(|&e| (Some(e), &model.alt_line_edges[e].alt_line));
    for (alternate, line) in primary.into_iter().chain(alternates) {
        let key = (loc.clone(), line.clone());
        let Some(&row) = line_row_idx.get(&(key.0.clone(), key.1.clone(), t)) else { continue };
        // Lines without items of their own are planned in quantity and have no mode entry.
        let of = |m: &HashMap<(String, String), f64>| m.get(&key).copied().unwrap_or(0.0);
        let mode = line_mode
            .get(&key)
            .copied()
            .unwrap_or_else(|| (false, of(&model.lookups.line_hours), of(&model.lookups.line_capacity)));
        let coeff = setup_time_coeff(Some(mode), s_time);
        if coeff <= 0.0 {
            continue;
        }
        let mut made = match alternate {
            Some(e) => vec![(alt_col(e), 1.0)],
            None => {
                let mut terms = vec![(var_idx(p, t, SLOT_P, model.t_len), 1.0)];
                terms.extend(own.iter().map(|&e| (alt_col(e), -1.0)));
                terms
            }
        };
        let y = b.add_var(0.0, 1.0, 0.0);
        made.push((y, -ub));
        b.le(made, 0.0);
        b.lp.ub_rows[row].terms.push((y, coeff));
        b.lp.line_setups.push(LineSetup { p, alternate, t, col: y });
    }
}

/// Production lots, minimum batch and setup (cost on `Y`, setup time on the primary line row).
fn add_production_structure(
    model: &LpModel,
    b: &mut Builder<'_>,
    p: usize,
    horizon_ub: f64,
    line_row_idx: &HashMap<(String, String, usize), usize>,
    line_mode: &HashMap<(String, String), (bool, f64, f64)>,
    setup_weight: f64,
) {
    let t_len = model.t_len;
    let key = model.key(p);
    let lk = &model.lookups;
    let s_cost = model.setup_cost(p);
    let y_cost = s_cost * setup_weight;
    let s_time = lk.setup_time_map.get(&key).copied().unwrap_or(0.0);
    let fixed_material =
        model.bom_fixed.iter().any(|(c, f)| f.iter().zip(&model.bom_consumers[c]).any(|(&q, e)| q > 0.0 && e.0 == p));
    let has_alt = model.alt_line_edges.iter().any(|e| e.p == p);
    let prim_line = lk.sku_to_line.get(&key);
    // Weeks in which a run can go on have their own columns, see `carryover`.
    for t in (0..t_len).filter(|&t| !model.carries_setup(p, t)) {
        b.cell = (t, p);
        let vi = var_idx(p, t, SLOT_P, t_len);
        let hi = b.lp.bounds[vi].1;
        let (mut p_min, p_lot) = model.production_lots(p, t);
        let setups = t < model.discrete.setups;
        if model.protected_p.contains(&(p, t)) || !b.is_free(vi) {
            // A committed run consumes its fixed material (and none if it has to be given up).
            if fixed_material && setups && hi > 0.0 && hi.is_finite() {
                let y = b.add_var(0.0, 1.0, y_cost);
                b.le(vec![(vi, 1.0), (y, -hi)], 0.0);
                b.lp.setup_cols.push((p, t, y));
            }
            continue;
        }
        if fixed_material && setups {
            // No run without production, which would only throw material away.
            p_min = p_min.max(1);
        }
        if p_lot > 1 {
            b.add_lot(vi, hi, horizon_ub, p_lot);
        }
        let per_line = has_alt && !model.legacy;
        if setups && s_time > 0.0 && per_line {
            let ub = if hi.is_finite() { hi.min(horizon_ub) } else { horizon_ub };
            add_line_setups(model, b, p, t, ub, line_row_idx, line_mode);
        }
        if setups && (p_min > 0 || s_cost > 0.0 || (s_time > 0.0 && !per_line)) {
            let mut ub = horizon_ub;
            if hi.is_finite() {
                ub = ub.min(hi);
            }
            if !has_alt {
                if let Some(cap) = production_capacity_ub(model, line_mode, p, t) {
                    ub = ub.min(cap + overtime_ub(model, b.lp, p, t));
                }
            }
            let y = b.add_min_batch(vi, ub, p_min, p_lot, y_cost);
            b.lp.setup_cols.push((p, t, y));
            if s_time > 0.0 && !per_line {
                if let Some(line) = prim_line {
                    let lkey = (model.all_pairs[p].location.clone(), line.clone());
                    if let Some(&row) = line_row_idx.get(&(lkey.0.clone(), lkey.1.clone(), t)) {
                        let coeff = setup_time_coeff(line_mode.get(&lkey).copied(), s_time);
                        if coeff > 0.0 {
                            b.lp.ub_rows[row].terms.push((y, coeff));
                        }
                    }
                }
            }
        }
    }
}

/// Limits that `x` uses up. A MILP has no duals, so each is reported with the marginal value 1.
pub(crate) fn binding_rows(lp: &FormulatedLp, x: &[f64]) -> Vec<Bottleneck> {
    let mut bottlenecks = Vec::new();
    for row in &lp.ub_rows {
        if let Some(ref desc) = row.bottleneck_desc {
            if row.rhs <= 0.0 || row.rhs >= 1e15 {
                continue;
            }
            let act: f64 = row.terms.iter().map(|&(j, v)| v * x[j]).sum();
            if act >= row.rhs - 1e-4 {
                bottlenecks.push(Bottleneck { description: desc.clone(), marginal_value: 1.0 });
            }
        }
    }
    bottlenecks
}

/// Solve a [`MilpFormulation`] with HiGHS (see [`HighsRun`]).
pub fn solve_milp(mf: &MilpFormulation, time_limit_secs: f64, rel_gap: f64) -> Result<SolveResult, OptimizerError> {
    let cancel = Default::default();
    HighsRun::new(&mf.lp, &mf.integer_cols, mf.continuous, rel_gap, 1, &cancel)?.solve(&mf.lp, time_limit_secs)
}
