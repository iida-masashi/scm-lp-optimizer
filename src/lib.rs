pub mod analytics;
pub mod cost_items;
pub mod graph;
pub mod lookups;
pub mod lp_model;
pub mod milp;
pub mod postprocess;
pub mod qa;
pub mod report;
pub mod run;
pub mod schema;
pub mod solver_clarabel;
#[cfg(feature = "highs")]
pub mod solver_highs;
#[cfg(not(feature = "highs"))]
#[path = "solver_highs_missing.rs"]
pub mod solver_highs;
pub mod ui;
mod windows;

use std::time::Instant;

use crate::analytics::{compute_line_utilizations, compute_root_causes, compute_transport_flows};
use crate::lp_model::limits::relax_inventory_limits;
use crate::lp_model::{
    apply_relax_firm, build_lp_model, formulate_lp, var_idx, FormulatedLp, LpModel, SparseRow, SLOT_E, SLOT_P, SLOT_R,
};
use crate::run::{Phase, RunControl};
use crate::postprocess::extract_postprocess_output;
use crate::schema::{OptimizeRequestPayload, OptimizeResponsePayload, OptimizerError, SolverConfig, TimeDecomposition};
use crate::solver_clarabel::{solve_lp_clarabel, SolveResult};
use crate::solver_highs::HighsRun;

pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Values of `config.solver` this build can solve with.
pub fn available_solvers() -> &'static [&'static str] {
    if cfg!(feature = "highs") {
        &["lp", "highs", "milp"]
    } else {
        &["lp"]
    }
}

/// Solver backend selected by `config.solver` (case-insensitive).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SolverBackend {
    /// `"lp"` and any unrecognised value: Clarabel interior point, with duals.
    Clarabel,
    /// `"highs"`: HiGHS simplex LP (vertex solutions like openSCM), with duals.
    HighsLp,
    /// `"milp"`: HiGHS branch & cut with lot-size integers and setup binaries.
    HighsMilp,
}

impl SolverBackend {
    pub fn from_config(cfg: &SolverConfig) -> Self {
        if cfg.solver.eq_ignore_ascii_case("milp") {
            Self::HighsMilp
        } else if cfg.solver.eq_ignore_ascii_case("highs") {
            Self::HighsLp
        } else {
            Self::Clarabel
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Clarabel => "lp",
            Self::HighsLp => "highs",
            Self::HighsMilp => "milp",
        }
    }

    /// Load `lp` to solve it once, or several times with other costs and further `<=` rows.
    fn load<'a>(
        self,
        lp: &FormulatedLp,
        integer_cols: &'a [usize],
        cfg: &'a SolverConfig,
        control: &'a RunControl,
    ) -> Result<LoadedModel<'a>, OptimizerError> {
        control.check()?;
        let highs = match self {
            Self::Clarabel => None,
            Self::HighsLp | Self::HighsMilp => Some(HighsRun::new(
                lp,
                integer_cols,
                self == Self::HighsLp,
                cfg.milp_relative_gap,
                cfg.highs_threads,
                control.cancel_flag(),
            )?),
        };
        let windows = cfg.time_decomposition.filter(|_| self == Self::HighsMilp);
        Ok(LoadedModel { highs, control, integer_cols, cfg, windows })
    }

    fn solve(
        self,
        lp: &FormulatedLp,
        integer_cols: &[usize],
        cfg: &SolverConfig,
        control: &RunControl,
    ) -> Result<SolveResult, OptimizerError> {
        self.load(lp, integer_cols, cfg, control)?.solve(lp, cfg.milp_time_limit_secs)
    }
}

/// A model in its solver. HiGHS starts from its last solution; the interior point starts afresh.
struct LoadedModel<'a> {
    highs: Option<HighsRun<'a>>,
    control: &'a RunControl,
    integer_cols: &'a [usize],
    cfg: &'a SolverConfig,
    windows: Option<TimeDecomposition>,
}

impl LoadedModel<'_> {
    fn solve(&mut self, lp: &FormulatedLp, time_limit_secs: f64) -> Result<SolveResult, OptimizerError> {
        self.control.check()?;
        let started = Instant::now();
        let result = match (self.solve_in_windows(lp, time_limit_secs)?, &mut self.highs) {
            (Some(result), run) => {
                if let Some(run) = run {
                    run.start_from(result.x.clone());
                }
                result
            }
            (None, None) => solve_lp_clarabel(lp)?,
            (None, Some(run)) => run.solve(lp, (time_limit_secs - started.elapsed().as_secs_f64()).max(0.0))?,
        };
        self.control.check()?;
        self.control.solved(&result);
        Ok(result)
    }

    fn solve_in_windows(&self, lp: &FormulatedLp, time_limit_secs: f64) -> Result<Option<SolveResult>, OptimizerError> {
        let weeks = lp.integer_cells.iter().map(|c| c.0 + 1).max().unwrap_or(0);
        match self.windows.filter(|w| w.window_weeks < weeks) {
            Some(w) => windows::solve(lp, self.integer_cols, w, weeks, self.cfg, self.control, time_limit_secs),
            None => Ok(None),
        }
    }
}

/// Main entry point for the multi-period capacitated LP supply chain optimizer.
pub fn run_optimization(
    req: &OptimizeRequestPayload,
) -> Result<OptimizeResponsePayload, OptimizerError> {
    run_optimization_with(req, &RunControl::default())
}

/// [`run_optimization`] that `control` can watch and cancel.
pub fn run_optimization_with(
    req: &OptimizeRequestPayload,
    control: &RunControl,
) -> Result<OptimizeResponsePayload, OptimizerError> {
    let t0 = Instant::now();
    control.start()?;
    let with_times = lp_model::logistics::with_processing_times(req);
    let req = with_times.as_ref().unwrap_or(req);
    let Some(mut model) = build_lp_model(req)? else {
        return Ok(empty_response(req, t0));
    };

    let backend = SolverBackend::from_config(&req.config);
    let (lp, solved) = solve_with_firm_relaxation(&mut model, backend, &req.config, control)?;
    control.enter(Phase::PostProcessing)?;
    let mut response = assemble_response(req, &model, &lp, solved, t0);
    let stats = control.stats();
    response.elapsed_ms = t0.elapsed().as_millis() as u64;
    response.run_stats = Some(stats);
    Ok(response)
}

/// Formulate and solve. If the strict model is infeasible and has firmed cells, relax them to
/// `[0, qty]` with a large reward and solve once more (openSCM `_highs_apply_relax_firm`).
fn solve_with_firm_relaxation(
    model: &mut LpModel,
    backend: SolverBackend,
    cfg: &SolverConfig,
    control: &RunControl,
) -> Result<(FormulatedLp, SolveResult), OptimizerError> {
    let lp0 = formulate_lp(model, cfg);
    let (mut lp, integer_cols) = match backend {
        SolverBackend::HighsMilp => {
            let m = crate::milp::formulate_milp(model, lp0);
            (m.lp, m.integer_cols)
        }
        _ => (lp0, Vec::new()),
    };
    control.set_size(backend.name(), lp.num_vars, integer_cols.len(), lp.eq_rows.len() + lp.ub_rows.len());
    control.enter(Phase::Solving)?;
    match solve_by_priority(model, &mut lp, &integer_cols, backend, cfg, control) {
        Ok(r) => Ok((lp, r)),
        Err(OptimizerError::SolverError { status: 2, .. }) if model.has_firm_cells => {
            model.relax_firm = true;
            apply_relax_firm(model, cfg, &mut lp);
            match solve_by_priority(model, &mut lp, &integer_cols, backend, cfg, control) {
                Ok(r) => Ok((lp, r)),
                Err(e) => Err(explain_infeasible(model, &lp, &integer_cols, backend, cfg, control, e)),
            }
        }
        Err(e) => Err(explain_infeasible(model, &lp, &integer_cols, backend, cfg, control, e)),
    }
}

/// Solve, with strict demand priorities one level after the other: each level's shortage cost is
/// minimized and then kept while the next level, and finally the real objective, is optimized. The MILP
/// time limit is shared by these runs.
fn solve_by_priority(
    model: &LpModel,
    lp: &mut FormulatedLp,
    integer_cols: &[usize],
    backend: SolverBackend,
    cfg: &SolverConfig,
    control: &RunControl,
) -> Result<SolveResult, OptimizerError> {
    if lp.priority_levels.is_empty() {
        return backend.solve(lp, integer_cols, cfg, control);
    }
    /// Share of the real costs in a level's objective: it only settles what the level leaves open.
    const TIE_BREAK: f64 = 1e-4;
    // What a later level may give up of an earlier one, relative and absolute: only the solver's inaccuracy.
    // More would move whole units after rounding where a level weighs a unit at 0.1.
    let (relative, absolute) = if backend == SolverBackend::Clarabel { (1e-6, 1e-3) } else { (1e-9, 1e-7) };
    let time_limit = cfg.milp_time_limit_secs / (lp.priority_levels.len() + 1) as f64;
    let rows = lp.ub_rows.len();
    let costs = lp.c.clone();
    let run = |lp: &mut FormulatedLp| -> Result<SolveResult, OptimizerError> {
        let mut loaded = backend.load(lp, integer_cols, cfg, control)?;
        for level in lp.priority_levels.clone() {
            lp.c = costs.iter().map(|c| TIE_BREAK * c).collect();
            if model.relax_firm {
                // Firm quantities come before any demand.
                for (cells, slot) in [(&model.protected_p, SLOT_P), (&model.protected_r, SLOT_R), (&model.protected_e, SLOT_E)] {
                    for &(p, t) in cells {
                        let col = var_idx(p, t, slot, model.t_len);
                        lp.c[col] = costs[col];
                    }
                }
            }
            for &(col, cost) in &level {
                lp.c[col] += cost;
            }
            let r = loaded.solve(lp, time_limit)?;
            let best: f64 = level.iter().map(|&(col, cost)| cost * r.x[col].max(0.0)).sum();
            lp.ub_rows.push(SparseRow { terms: level, rhs: best + relative * best + absolute, bottleneck_desc: None });
        }
        lp.c.copy_from_slice(&costs);
        loaded.solve(lp, time_limit)
    };
    let result = run(lp);
    lp.c = costs.clone();
    if result.is_err() {
        lp.ub_rows.truncate(rows);
    }
    result
}

/// If the inventory limits are what makes the model infeasible, name the cells and how far the stock
/// can go down; otherwise return the solver's error.
fn explain_infeasible(
    model: &LpModel,
    lp: &FormulatedLp,
    integer_cols: &[usize],
    backend: SolverBackend,
    cfg: &SolverConfig,
    control: &RunControl,
    error: OptimizerError,
) -> OptimizerError {
    let error = match error {
        OptimizerError::SolverError { status: 2, .. } if model.freeze.active && model.limits.inventory.is_empty() => {
            return OptimizerError::InvalidInput(
                "変更しない数量（planning_scope の対象外、または deployment の生産・調達）を守れる計画がありません。保管能力・輸送能力と確定数量を確認してください。".to_string(),
            );
        }
        e => e,
    };
    if model.limits.inventory.is_empty() || !matches!(error, OptimizerError::SolverError { status: 2 | 3, .. }) {
        return error;
    }
    let (relaxed, cols) = relax_inventory_limits(model, lp);
    let Ok(r) = backend.solve(&relaxed, integer_cols, cfg, control) else {
        return error;
    };
    let cells: Vec<String> = cols
        .iter()
        .filter(|&&(_, col)| r.x[col] > model.zero_tol)
        .map(|&((p, t), col)| {
            let (pair, max) = (&model.all_pairs[p], model.limits.inventory[&(p, t)]);
            let low = ((max + r.x[col]) * 10.0).round() / 10.0;
            format!("{}/{} {}: 上限 {max}、減らせるのは {low} まで", pair.location, pair.sku, model.weeks[t])
        })
        .collect();
    if cells.is_empty() {
        return error;
    }
    OptimizerError::InvalidInput(format!(
        "在庫の上限を守れる計画がありません（期首在庫・入荷予定・確定数量を確認してください）。{}",
        cells.join("; ")
    ))
}

fn assemble_response(
    req: &OptimizeRequestPayload,
    model: &LpModel,
    lp: &FormulatedLp,
    solved: SolveResult,
    t0: Instant,
) -> OptimizeResponsePayload {
    let x = &solved.x;
    let mut warnings = model.warnings.clone();
    warnings.extend(lp_model::profit_warnings(model, &req.config));
    warnings.extend(lp_model::shortage_penalty_warnings(model, &req.config));
    warnings.extend(lp_model::cost::cheaper_source_warnings(model, &req.config));
    warnings.extend(lp_model::tiers::warnings(model, &req.config, &lp_model::objective::unit_costs(model, &req.config)));
    if model.relax_firm {
        warnings.extend(report::firm_shortfall_warnings(model, x));
    }
    let alt_line_usage = report::alt_line_usage_rows(model, lp, x);
    let post = extract_postprocess_output(x, Some(lp), model, req);
    let recipe_production = report::recipe_production_rows(model, &post.prod_raw);
    warnings.extend(report::persistence_warnings(model, &alt_line_usage, !recipe_production.is_empty()));
    warnings.extend(post.warnings.iter().cloned());

    let alternate = analytics::alternate_production(model, lp, x, &post);
    let line_utilizations = compute_line_utilizations(&post.prod_raw, &alternate, &post.runs, model, req, &solved.bottlenecks);
    let transport_flows = compute_transport_flows(&post.ship_out, &post.lanes, x, lp, model, req);
    let plan = analytics::PlanView::new(model, lp, x, &post);
    let (sku_psi_details, segments) = analytics::compute_psi_and_segments(&plan, req);
    let capacity_deviations = analytics::compute_capacity_deviations(model, lp, x, &post, &sku_psi_details);
    let reported = analytics::ReportedPlan {
        post: &post,
        psi: &sku_psi_details,
        segments: &segments,
        deviations: &capacity_deviations,
    };
    warnings.extend(report::manual_source_warnings(model, req, &sku_psi_details));
    warnings.extend(report::prebuild_warnings(model, &sku_psi_details));
    let cost_summary = analytics::compute_cost_summary(model, &req.config, lp, x, &reported);
    let root_causes = compute_root_causes(&sku_psi_details, &line_utilizations, model, req);

    let handling_loads = analytics::handling_loads(model, &sku_psi_details);
    let vehicle_usage = analytics::vehicle_usage(model, &post);
    let sourcing_shares = analytics::sourcing_shares(model, &post);

    OptimizeResponsePayload {
        status: "optimal".to_string(),
        elapsed_ms: t0.elapsed().as_millis() as u64,
        facts: post.updated_facts,
        edits: post.edits,
        bottlenecks: solved.bottlenecks,
        line_utilizations,
        capacity_deviations,
        transport_flows,
        demand_fulfillment: analytics::demand_fulfillment(model, &segments),
        handling_loads,
        vehicle_usage,
        sourcing_shares,
        substitution_flows: analytics::substitution_flows(model, &post.substitution),
        sku_psi_details,
        root_causes,
        warnings,
        alt_line_usage,
        recipe_production,
        cost_summary: Some(cost_summary),
        run_stats: None,
    }
}

/// Nothing to plan (no facts rows): echo the facts back.
fn empty_response(req: &OptimizeRequestPayload, t0: Instant) -> OptimizeResponsePayload {
    OptimizeResponsePayload {
        status: "optimal".to_string(),
        elapsed_ms: t0.elapsed().as_millis() as u64,
        facts: req.facts.clone(),
        edits: Vec::new(),
        bottlenecks: Vec::new(),
        line_utilizations: Vec::new(),
        capacity_deviations: Vec::new(),
        transport_flows: Vec::new(),
        sku_psi_details: Vec::new(),
        demand_fulfillment: Vec::new(),
        handling_loads: Vec::new(),
        vehicle_usage: Vec::new(),
        sourcing_shares: Vec::new(),
        substitution_flows: Vec::new(),
        root_causes: Vec::new(),
        warnings: Vec::new(),
        alt_line_usage: Vec::new(),
        recipe_production: Vec::new(),
        cost_summary: None,
        run_stats: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Six items on one line that makes two thirds of the demand. The class to serve first is the cheapest
    /// to leave unserved.
    fn shared_line(solver: &str) -> OptimizeRequestPayload {
        let weeks = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26", "2026-02-02"];
        let (mut facts, mut details, mut bom) = (Vec::new(), Vec::new(), Vec::new());
        for i in 0..6 {
            let sku = format!("I{i}");
            bom.push(json!({"target_location": "P", "parent_sku": sku, "child_sku": "M", "quantity": 1.0, "line_id": "L"}));
            for (t, w) in weeks.iter().enumerate() {
                let qty = (30 + (i * 17 + t * 11) % 23) as f64;
                facts.push(json!({"location": "P", "sku": sku, "week_start": w, "sales_qty": qty, "safety_stock_weeks": 0.5}));
                for class in ["first", "second", "third"] {
                    details.push(json!({"location": "P", "sku": sku, "week_start": w, "demand_class": class, "qty": qty / 3.0}));
                }
            }
        }
        facts.extend(weeks.map(|w| json!({"location": "P", "sku": "M", "week_start": w, "safety_stock_weeks": 0.0})));
        serde_json::from_value(json!({
            "config": {"solver": solver, "demand_priority": "strict", "milp_relative_gap": 0.0},
            "facts": facts, "bom": bom, "demand_details": details,
            "lines": [{"location": "P", "line_id": "L", "max_capacity": 160.0}],
            "item_locations": [{"location": "P", "sku": "M", "can_procure": true, "procurement_lt_weeks": 0}],
            "demand_classes": [
                {"demand_class": "first", "priority": 1, "shortage_penalty_factor": 0.5},
                {"demand_class": "second", "priority": 2},
                {"demand_class": "third", "priority": 3, "shortage_penalty_factor": 2.0}],
        }))
        .unwrap()
    }

    /// Every level is as good as when it is solved from scratch, and so is the final objective.
    #[test]
    fn solving_levels_in_one_loaded_model_loses_nothing() {
        for solver in available_solvers() {
            let req = shared_line(solver);
            let (backend, control) = (SolverBackend::from_config(&req.config), RunControl::default());
            let model = build_lp_model(&req).unwrap().unwrap();
            let formulated = formulate_lp(&model, &req.config);
            let (mut lp, ints) = if backend == SolverBackend::HighsMilp {
                let m = crate::milp::formulate_milp(&model, formulated);
                (m.lp, m.integer_cols)
            } else {
                (formulated, Vec::new())
            };
            let (rows, levels) = (lp.ub_rows.len(), lp.priority_levels.clone());
            let solved = solve_by_priority(&model, &mut lp, &ints, backend, &req.config, &control).unwrap();
            assert_eq!(lp.ub_rows.len(), rows + levels.len());
            let optimum = |lp: &FormulatedLp| -> f64 {
                let r = backend.solve(lp, &ints, &req.config, &control).unwrap();
                lp.c.iter().zip(&r.x).map(|(c, x)| c * x).sum()
            };
            let mut unserved = 0.0;
            for (k, level) in levels.iter().enumerate() {
                let mut alone = lp.clone();
                alone.ub_rows.truncate(rows + k);
                alone.c.fill(0.0);
                level.iter().for_each(|&(col, cost)| alone.c[col] = cost);
                let (kept, best) = (lp.ub_rows[rows + k].rhs, optimum(&alone));
                assert!((kept - best).abs() <= 1e-3 * best + 0.1, "{solver} level {k}: {kept} instead of {best}");
                unserved += best;
            }
            assert!(unserved > 1000.0, "{solver}: the line is too large to test priorities");
            let (total, best): (f64, f64) = (lp.c.iter().zip(&solved.x).map(|(c, x)| c * x).sum(), optimum(&lp));
            assert!((total - best).abs() <= 1e-6 * best.abs() + 1e-2, "{solver}: {total} instead of {best}");
        }
    }
}
