pub mod analytics;
pub mod graph;
pub mod lookups;
pub mod lp_model;
pub mod milp;
pub mod postprocess;
pub mod qa;
pub mod report;
pub mod schema;
pub mod solver_clarabel;

use std::time::Instant;

use crate::analytics::{
    compute_line_utilizations, compute_root_causes, compute_sku_psi_details,
    compute_transport_flows,
};
use crate::lp_model::{apply_relax_firm, build_lp_model, formulate_lp, FormulatedLp, LpModel};
use crate::postprocess::extract_postprocess_output;
use crate::schema::{OptimizeRequestPayload, OptimizeResponsePayload, OptimizerError, SolverConfig};
use crate::solver_clarabel::{solve_lp_clarabel, SolveResult};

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

    fn solve(self, lp: &FormulatedLp, integer_cols: &[usize], cfg: &SolverConfig) -> Result<SolveResult, OptimizerError> {
        match self {
            Self::Clarabel => solve_lp_clarabel(lp),
            Self::HighsLp | Self::HighsMilp => crate::milp::solve_highs(
                lp,
                integer_cols,
                self == Self::HighsLp,
                cfg.milp_time_limit_secs,
                cfg.milp_relative_gap,
            ),
        }
    }
}

/// Main entry point for the multi-period capacitated LP supply chain optimizer.
pub fn run_optimization(
    req: &OptimizeRequestPayload,
) -> Result<OptimizeResponsePayload, OptimizerError> {
    let t0 = Instant::now();
    let Some(mut model) = build_lp_model(req)? else {
        return Ok(empty_response(req, t0));
    };

    let backend = SolverBackend::from_config(&req.config);
    let (lp, solved) = solve_with_firm_relaxation(&mut model, backend, &req.config)?;
    Ok(assemble_response(req, &model, &lp, solved, t0))
}

/// Formulate and solve. If the strict model is infeasible and has firmed cells, relax them to
/// `[0, qty]` with a large reward and solve once more (openSCM `_highs_apply_relax_firm`).
fn solve_with_firm_relaxation(
    model: &mut LpModel,
    backend: SolverBackend,
    cfg: &SolverConfig,
) -> Result<(FormulatedLp, SolveResult), OptimizerError> {
    let lp0 = formulate_lp(model, cfg);
    let (mut lp, integer_cols) = match backend {
        SolverBackend::HighsMilp => {
            let m = crate::milp::formulate_milp(model, lp0);
            (m.lp, m.integer_cols)
        }
        _ => (lp0, Vec::new()),
    };
    match backend.solve(&lp, &integer_cols, cfg) {
        Ok(r) => Ok((lp, r)),
        Err(OptimizerError::SolverError { status: 2, .. }) if model.has_firm_cells => {
            model.relax_firm = true;
            apply_relax_firm(model, cfg, &mut lp);
            let r = backend.solve(&lp, &integer_cols, cfg)?;
            Ok((lp, r))
        }
        Err(e) => Err(e),
    }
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
    if model.relax_firm {
        warnings.extend(report::firm_shortfall_warnings(model, x));
    }
    let alt_line_usage = report::alt_line_usage_rows(model, lp, x);
    warnings.extend(report::persistence_warnings(model, &alt_line_usage));

    let post = extract_postprocess_output(x, Some(lp), model, req);
    warnings.extend(post.warnings.iter().cloned());

    let line_utilizations = compute_line_utilizations(&post.prod_raw, model, req, &solved.bottlenecks);
    let transport_flows = compute_transport_flows(&post.ship_out, &post.lanes, x, lp, model, req);
    let sku_psi_details = compute_sku_psi_details(
        &post.prod_raw,
        &post.replen_out,
        &post.release_out,
        &post.ship_out,
        &post.lanes,
        x,
        model,
        req,
    );
    let root_causes = compute_root_causes(&sku_psi_details, &line_utilizations, model, req);

    OptimizeResponsePayload {
        status: "optimal".to_string(),
        elapsed_ms: t0.elapsed().as_millis() as u64,
        facts: post.updated_facts,
        edits: post.edits,
        bottlenecks: solved.bottlenecks,
        line_utilizations,
        transport_flows,
        sku_psi_details,
        root_causes,
        warnings,
        alt_line_usage,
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
        transport_flows: Vec::new(),
        sku_psi_details: Vec::new(),
        root_causes: Vec::new(),
        warnings: Vec::new(),
        alt_line_usage: Vec::new(),
    }
}
