//! MILP backend (openSCM `solver_highs._highs_add_lot_and_setup_constraints` + `_solve_highs_milp`).
//!
//! The continuous LP built by `formulate_lp` is extended with
//!   * `Z` integer lot-count variables (`P = lot * Z`) for production / shipping / procurement lots,
//!   * `Y` binary setup / minimum-batch variables (`P <= M*Y`, `P >= min*Y`), with `setup_cost`
//!     charged in the objective and `setup_time_hours` consuming line capacity,
//! and solved with HiGHS (`highs` crate, branch & cut). Duals do not exist for a MILP,
//! so bottlenecks are reported as binding rows with marginal value 1.0 (same as openSCM).

use std::collections::HashMap;
#[cfg(feature = "highs")]
use std::collections::HashSet;

use crate::graph::supplier_to_consumer_order;
use crate::lp_model::{
    var_idx, FormulatedLp, LpModel, SparseRow, SLOT_E, SLOT_P, SLOT_R,
};
#[cfg(feature = "highs")]
use crate::schema::Bottleneck;
use crate::schema::OptimizerError;
use crate::solver_clarabel::SolveResult;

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
    let has_dyn = !model.dynamic_transport_edges.is_empty();
    // consumers first, so every consumer's bound is final before its suppliers are processed
    let order = supplier_to_consumer_order(n, &model.bom_consumers, &model.transport_consumers);
    for src in order {
        let mut extra = 0.0;
        if let Some(edges) = model.bom_consumers.get(&src) {
            for &(parent, qty, _) in edges {
                extra += qty * ub[parent];
            }
        }
        if let Some(edges) = model.transport_consumers.get(&src) {
            for &(dst, _, mult) in edges {
                let m = if has_dyn { mult.max(1.0) } else { mult };
                extra += m * ub[dst];
            }
        }
        ub[src] += extra;
    }
    ub
}

struct Builder<'a> {
    lp: &'a mut FormulatedLp,
    integer_cols: Vec<usize>,
}

impl Builder<'_> {
    fn add_var(&mut self, lo: f64, hi: f64, cost: f64) -> usize {
        let j = self.lp.num_vars;
        self.lp.num_vars += 1;
        self.lp.bounds.push((lo, hi));
        self.lp.c.push(cost);
        self.integer_cols.push(j);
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
fn production_capacity_ub(model: &LpModel, lp_line_mode: &HashMap<(String, String), (bool, f64, f64)>, p: usize, t: usize) -> Option<f64> {
    let pair = &model.all_pairs[p];
    let key = model.key(p);
    let lk = &model.lookups;
    match lk.sku_to_line.get(&key) {
        Some(line) => {
            let &(tb, hrs, max_cap) = lp_line_mode.get(&(pair.location.clone(), line.clone()))?;
            if tb {
                let ri = lk.sku_production_rate.get(&key)?;
                let h = model
                    .calendar
                    .hours_t
                    .get(&(pair.location.clone(), line.clone(), t))
                    .copied()
                    .unwrap_or(hrs);
                Some(h * ri.rate_per_hour * ri.yield_rate)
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
        None => lk.location_capacity.get(&pair.location).map(|&lc| {
            model.calendar.loc_cap_t.get(&(pair.location.clone(), t)).copied().unwrap_or(lc)
        }),
    }
}

/// Setup time (hours) of one run expressed in the line row's unit: hours on an hours-mode line,
/// `capacity / hours * setup_time` units on a quantity-mode line.
fn setup_time_coeff(line_mode: Option<(bool, f64, f64)>, s_time: f64) -> f64 {
    let (tb, hrs, max_cap) = line_mode.unwrap_or((false, 0.0, 0.0));
    if tb {
        s_time
    } else if hrs > 0.0 && max_cap > 0.0 {
        (max_cap / hrs) * s_time
    } else {
        0.0
    }
}

/// Extend the continuous LP with lot (`Z`) and setup (`Y`) variables.
pub fn formulate_milp(model: &LpModel, mut lp: FormulatedLp) -> MilpFormulation {
    let pair_ub = compute_milp_pair_ub(model);
    let line_row_idx = lp.line_row_idx.clone();
    let line_mode = lp.line_mode.clone();
    let mut b = Builder { lp: &mut lp, integer_cols: Vec::new() };

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let horizon_ub = pair_ub[p].max(1.0);
        if pair.can_produce {
            add_production_structure(model, &mut b, p, horizon_ub, &line_row_idx, &line_mode);
        }
        if pair.can_replenish {
            let (s_min, s_lot) = model.shipping_lots(p);
            if s_min > 0 || s_lot > 1 {
                for t in 0..model.t_len {
                    let vi = var_idx(p, t, SLOT_R, model.t_len);
                    if !model.protected_r.contains(&(p, t)) && b.is_free(vi) {
                        b.add_lot_and_min(vi, horizon_ub, s_min, s_lot);
                    }
                }
            }
        }
        if pair.can_procure {
            let (pr_min, pr_lot) = model.procurement_lots(p);
            if pr_min > 0 || pr_lot > 1 {
                for t in 0..model.t_len {
                    let vi = var_idx(p, t, SLOT_E, model.t_len);
                    if b.is_free(vi) && !model.protected_e.contains(&(p, t)) {
                        b.add_lot_and_min(vi, horizon_ub, pr_min, pr_lot);
                    }
                }
            }
        }
    }

    let integer_cols = b.integer_cols;
    MilpFormulation { lp, integer_cols, continuous: false }
}

/// Production lots, minimum batch and setup (cost on `Y`, setup time on the primary line row).
fn add_production_structure(
    model: &LpModel,
    b: &mut Builder<'_>,
    p: usize,
    horizon_ub: f64,
    line_row_idx: &HashMap<(String, String, usize), usize>,
    line_mode: &HashMap<(String, String), (bool, f64, f64)>,
) {
    let t_len = model.t_len;
    let key = model.key(p);
    let lk = &model.lookups;
    let (p_min, p_lot) = model.production_lots(p);
    let s_cost = lk.setup_cost_map.get(&key).copied().unwrap_or(0.0);
    let s_time = lk.setup_time_map.get(&key).copied().unwrap_or(0.0);
    if !(p_min > 0 || p_lot > 1 || s_cost > 0.0 || s_time > 0.0) {
        return;
    }
    let has_alt = model.alt_line_edges.iter().any(|e| e.p == p);
    let prim_line = lk.sku_to_line.get(&key);
    for t in 0..t_len {
        let vi = var_idx(p, t, SLOT_P, t_len);
        if model.protected_p.contains(&(p, t)) || !b.is_free(vi) {
            continue;
        }
        let hi = b.lp.bounds[vi].1;
        if p_lot > 1 {
            b.add_lot(vi, hi, horizon_ub, p_lot);
        }
        if p_min > 0 || s_cost > 0.0 || s_time > 0.0 {
            let mut ub = horizon_ub;
            if hi.is_finite() {
                ub = ub.min(hi);
            }
            if !has_alt {
                if let Some(cap) = production_capacity_ub(model, line_mode, p, t) {
                    ub = ub.min(cap);
                }
            }
            let y = b.add_min_batch(vi, ub, p_min, p_lot, if s_cost > 0.0 { s_cost } else { 0.0 });
            if s_time > 0.0 {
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

#[cfg(feature = "highs")]
fn merge_terms(terms: &[(usize, f64)]) -> Vec<(usize, f64)> {
    let mut m: HashMap<usize, f64> = HashMap::new();
    for &(j, v) in terms {
        *m.entry(j).or_insert(0.0) += v;
    }
    let mut out: Vec<(usize, f64)> = m.into_iter().filter(|(_, v)| v.abs() > 1e-15).collect();
    out.sort_by_key(|e| e.0);
    out
}

#[cfg(not(feature = "highs"))]
pub fn solve_highs(
    _lp: &FormulatedLp,
    _integer_cols: &[usize],
    _continuous: bool,
    _time_limit_secs: f64,
    _rel_gap: f64,
) -> Result<SolveResult, OptimizerError> {
    Err(OptimizerError::SolverError {
        message: "このビルドには HiGHS が含まれていません（`highs` feature を有効にして再ビルドするか、solver=\"lp\" を使用してください）。".to_string(),
        status: 5,
        solver_message: "highs feature disabled".to_string(),
    })
}

/// Solve with HiGHS (branch & cut). `time_limit_secs` bounds the search; the incumbent is returned.
#[cfg(feature = "highs")]
pub fn solve_highs(
    lp: &FormulatedLp,
    integer_cols: &[usize],
    continuous: bool,
    time_limit_secs: f64,
    rel_gap: f64,
) -> Result<SolveResult, OptimizerError> {
    use highs::{HighsModelStatus, RowProblem, Sense};

    let n = lp.num_vars;
    if n == 0 {
        return Ok(SolveResult { x: Vec::new(), bottlenecks: Vec::new() });
    }
    let int_set: HashSet<usize> = integer_cols.iter().copied().collect();
    let mut pb = RowProblem::default();
    let mut cols = Vec::with_capacity(n);
    for j in 0..n {
        let (lo, hi) = lp.bounds[j];
        let col = if int_set.contains(&j) {
            pb.add_integer_column(lp.c[j], lo..hi)
        } else {
            pb.add_column(lp.c[j], lo..hi)
        };
        cols.push(col);
    }
    for row in &lp.eq_rows {
        let t: Vec<_> = merge_terms(&row.terms).into_iter().map(|(j, v)| (cols[j], v)).collect();
        pb.add_row(row.rhs..=row.rhs, t);
    }
    for row in &lp.ub_rows {
        let t: Vec<_> = merge_terms(&row.terms).into_iter().map(|(j, v)| (cols[j], v)).collect();
        pb.add_row(..=row.rhs, t);
    }

    let mut model = pb.optimise(Sense::Minimise);
    model.set_option("output_flag", false);
    // No HiGHS worker threads: with them, solves issued from short-lived threads could spin forever
    // inside winpthreads (MinGW build) before branch & bound, where `time_limit` is never checked.
    model.set_option("threads", 1);
    model.set_option("time_limit", time_limit_secs);
    model.set_option("mip_rel_gap", rel_gap);
    let solved = model.solve();
    let status = solved.status();
    match status {
        HighsModelStatus::Infeasible => {
            return Err(OptimizerError::SolverError {
                message: "制約条件を同時に満たす実行可能解が存在しません（ロット・Capacity / Fence / 初期在庫の矛盾を確認してください）。".to_string(),
                status: 2,
                solver_message: format!("HiGHS {status:?}"),
            })
        }
        HighsModelStatus::Unbounded | HighsModelStatus::UnboundedOrInfeasible => {
            return Err(OptimizerError::SolverError {
                message: "目的関数が非有界（Unbounded）または実行不能です。コスト設定を確認してください。".to_string(),
                status: 3,
                solver_message: format!("HiGHS {status:?}"),
            })
        }
        _ => {}
    }
    let mut x: Vec<f64> = solved.get_solution().columns().to_vec();
    // A MILP cut off before finding any incumbent still has `n` (zero) columns, with an infinite objective.
    if x.len() != n || (!continuous && !solved.objective_value().is_finite()) {
        return Err(OptimizerError::SolverError {
            message: format!("MILP が解を返しませんでした（{status:?}）。時間制限内に実行可能解が見つからなかった可能性があります。"),
            status: 4,
            solver_message: format!("HiGHS {status:?}"),
        });
    }
    for &j in integer_cols {
        x[j] = x[j].round();
    }

    let mut bottlenecks = Vec::new();
    if continuous {
        // LP duals (HiGHS row duals: equality rows first, then the <= rows).
        let duals = solved.get_solution().dual_rows().to_vec();
        let n_eq = lp.eq_rows.len();
        for (i, row) in lp.ub_rows.iter().enumerate() {
            if let (Some(desc), Some(&d)) = (&row.bottleneck_desc, duals.get(n_eq + i)) {
                if d.abs() > 1e-4 {
                    bottlenecks.push(Bottleneck {
                        description: desc.clone(),
                        marginal_value: (d * 10000.0).round() / 10000.0,
                    });
                }
            }
        }
        return Ok(SolveResult { x, bottlenecks });
    }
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
    Ok(SolveResult { x, bottlenecks })
}

/// Solve a [`MilpFormulation`] with HiGHS (see [`solve_highs`]).
pub fn solve_milp(mf: &MilpFormulation, time_limit_secs: f64, rel_gap: f64) -> Result<SolveResult, OptimizerError> {
    solve_highs(&mf.lp, &mf.integer_cols, mf.continuous, time_limit_secs, rel_gap)
}
