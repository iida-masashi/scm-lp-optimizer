use clarabel::algebra::CscMatrix;
use clarabel::solver::{
    DefaultSettingsBuilder, DefaultSolver, IPSolver, SolverStatus, SupportedConeT,
};

use crate::lp_model::{FormulatedLp, SparseRow};
use crate::schema::{Bottleneck, OptimizerError};

/// Primal solution and dual-based (or binding-row) bottlenecks, from any backend.
pub struct SolveResult {
    pub x: Vec<f64>,
    pub bottlenecks: Vec<Bottleneck>,
    pub status: String,
    /// Stopped by the time limit with the best solution so far.
    pub time_limit_reached: bool,
    /// Relative gap to the best bound (MILP).
    pub mip_gap: Option<f64>,
}

impl SolveResult {
    pub(crate) fn optimal(x: Vec<f64>, bottlenecks: Vec<Bottleneck>) -> Self {
        Self { x, bottlenecks, status: "optimal".to_string(), time_limit_reached: false, mip_gap: None }
    }
}

/// Former name of [`SolveResult`] (kept for API compatibility).
pub type ClarabelSolveResult = SolveResult;

/// Build a CSC matrix from (row, col, val) triplets.
/// Combines duplicate (row, col) entries by summing their values.
fn triplets_to_csc(
    nrows: usize,
    ncols: usize,
    mut triplets: Vec<(usize, usize, f64)>,
) -> CscMatrix<f64> {
    triplets.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let mut colptr = Vec::with_capacity(ncols + 1);
    let mut rowval = Vec::new();
    let mut nzval = Vec::new();

    colptr.push(0);
    let mut current_col = 0;

    for (r, c, v) in triplets {
        if v.abs() < 1e-15 {
            continue;
        }
        while current_col < c {
            colptr.push(rowval.len());
            current_col += 1;
        }
        if let Some(&last_r) = rowval.last() {
            if colptr.len() - 1 == c && rowval.len() > *colptr.last().unwrap() && last_r == r {
                let last_idx = nzval.len() - 1;
                nzval[last_idx] += v;
                continue;
            }
        }
        rowval.push(r);
        nzval.push(v);
    }
    while current_col < ncols {
        colptr.push(rowval.len());
        current_col += 1;
    }

    CscMatrix::new(nrows, ncols, colptr, rowval, nzval)
}

fn infeasible(solver_message: &str) -> OptimizerError {
    OptimizerError::SolverError {
        message: "制約条件を同時に満たす実行可能解が存在しません（Capacity / Fence / 初期在庫の矛盾を確認してください）。".to_string(),
        status: 2,
        solver_message: solver_message.to_string(),
    }
}

/// Solve the formulated LP using Clarabel's interior-point solver.
pub fn solve_lp_clarabel(formulation: &FormulatedLp) -> Result<SolveResult, OptimizerError> {
    let n = formulation.num_vars;
    if n == 0 {
        return Ok(SolveResult::optimal(Vec::new(), Vec::new()));
    }

    // Columns with a single possible value move to the right-hand sides, and rows without any other go.
    let mut column = vec![None; n];
    let mut free: Vec<usize> = Vec::new();
    for (j, &(lb, ub)) in formulation.bounds.iter().enumerate() {
        if (ub - lb).abs() >= 1e-12 || !lb.is_finite() {
            column[j] = Some(free.len());
            free.push(j);
        }
    }
    let value = |j: usize| formulation.bounds[j].0;

    let mut triplets: Vec<(usize, usize, f64)> = Vec::new();
    let mut b: Vec<f64> = Vec::new();
    // Adds a row and returns its number, or `None` for a row without a free column that holds.
    let mut add_row = |row: &SparseRow, equal: bool| -> Result<Option<usize>, OptimizerError> {
        let i = b.len();
        let before = triplets.len();
        let mut rhs = row.rhs;
        let mut largest = row.rhs.abs().max(1.0);
        for &(j, v) in &row.terms {
            match column[j] {
                Some(col) => triplets.push((i, col, v)),
                None => {
                    rhs -= v * value(j);
                    largest = largest.max((v * value(j)).abs());
                }
            }
        }
        if triplets.len() == before {
            let tolerance = 1e-6 * largest;
            let violated = rhs < -tolerance || (equal && rhs > tolerance);
            return if violated { Err(infeasible("PrimalInfeasible")) } else { Ok(None) };
        }
        b.push(rhs);
        Ok(Some(i))
    };

    // 1. Equality constraints (ZeroConeT)
    let mut n_eq = 0usize;
    for row in &formulation.eq_rows {
        n_eq += usize::from(add_row(row, true)?.is_some());
    }
    // 2. Inequality constraints (NonnegativeConeT)
    let mut ub_row = Vec::with_capacity(formulation.ub_rows.len());
    for row in &formulation.ub_rows {
        ub_row.push(add_row(row, false)?);
    }
    if free.is_empty() {
        return Ok(SolveResult::optimal((0..n).map(value).collect(), Vec::new()));
    }

    // Variable lower bounds: x_j >= lb_j <=> -x_j + s = -lb_j, s >= 0
    for (col, &j) in free.iter().enumerate() {
        let lb = formulation.bounds[j].0;
        if lb.is_finite() {
            triplets.push((b.len(), col, -1.0));
            b.push(-lb);
        }
    }
    // Variable upper bounds: x_j <= ub_j <=> x_j + s = ub_j, s >= 0
    for (col, &j) in free.iter().enumerate() {
        let ub = formulation.bounds[j].1;
        if ub.is_finite() {
            triplets.push((b.len(), col, 1.0));
            b.push(ub);
        }
    }
    let n_ineq = b.len() - n_eq;
    let m = b.len();
    let p_mat = CscMatrix::<f64>::zeros((free.len(), free.len()));
    let a_mat = triplets_to_csc(m, free.len(), triplets);

    let mut cones = Vec::new();
    if n_eq > 0 {
        cones.push(SupportedConeT::ZeroConeT(n_eq));
    }
    if n_ineq > 0 {
        cones.push(SupportedConeT::NonnegativeConeT(n_ineq));
    }

    let settings = DefaultSettingsBuilder::default()
        .verbose(false)
        .max_step_fraction(0.99)
        .tol_gap_abs(1e-8)
        .tol_gap_rel(1e-8)
        .tol_feas(1e-8)
        .build()
        .map_err(|e| OptimizerError::SolverError {
            message: "Clarabel settings build failed".to_string(),
            status: -1,
            solver_message: format!("{:?}", e),
        })?;

    let c: Vec<f64> = free.iter().map(|&j| formulation.c[j]).collect();
    let mut solver = DefaultSolver::new(&p_mat, &c, &a_mat, &b, &cones, settings);
    solver.solve();

    let status = solver.solution.status;
    match status {
        SolverStatus::Solved | SolverStatus::AlmostSolved => {
            let mut x: Vec<f64> = (0..n).map(value).collect();
            free.iter().zip(&solver.solution.x).for_each(|(&j, &v)| x[j] = v);
            let z = &solver.solution.z;

            // Extract bottlenecks from dual variables of capacity/storage rows.
            // Clarabel dual z >= 0 corresponds to -marginals in SciPy HiGHS (d(Obj)/d(b_ub) = -z).
            let mut bottlenecks = Vec::new();
            for (idx, row) in formulation.ub_rows.iter().enumerate() {
                if let Some(ref desc) = row.bottleneck_desc {
                    if let Some(global_row) = ub_row[idx] {
                        let marginal = -z[global_row];
                        if marginal.abs() > 1e-4 {
                            bottlenecks.push(Bottleneck {
                                description: desc.clone(),
                                marginal_value: (marginal * 10000.0).round() / 10000.0,
                            });
                        }
                    }
                }
            }

            Ok(SolveResult::optimal(x, bottlenecks))
        }
        SolverStatus::PrimalInfeasible | SolverStatus::AlmostPrimalInfeasible => {
            Err(infeasible(&format!("{:?}", status)))
        }
        SolverStatus::DualInfeasible | SolverStatus::AlmostDualInfeasible => {
            Err(OptimizerError::SolverError {
                message: "目的関数が非有界（Unbounded）です。コスト設定を確認してください。".to_string(),
                status: 3,
                solver_message: format!("{:?}", status),
            })
        }
        other => Err(OptimizerError::SolverError {
            message: "LP ソルバーが最適解に収束しませんでした。".to_string(),
            status: 4,
            solver_message: format!("{:?}", other),
        }),
    }
}
