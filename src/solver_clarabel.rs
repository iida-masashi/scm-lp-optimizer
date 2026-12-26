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
    let message = "制約条件を同時に満たす実行可能解が存在しません（Capacity / Fence / 初期在庫の矛盾を確認してください）。";
    solver_error(2, message, solver_message.to_string())
}

fn solver_error(status: i32, message: &str, solver_message: String) -> OptimizerError {
    OptimizerError::SolverError { message: message.to_string(), status, solver_message }
}

/// The LP without the columns that have a single possible value: they move to the right-hand sides, and rows
/// without any other column go.
struct Reduced<'a> {
    formulation: &'a FormulatedLp,
    /// Number among the free columns; `None` for a fixed one.
    column: Vec<Option<usize>>,
    /// The free columns.
    free: Vec<usize>,
    triplets: Vec<(usize, usize, f64)>,
    b: Vec<f64>,
    n_eq: usize,
    /// Row number per row of `formulation.ub_rows`, if it is left.
    ub_row: Vec<Option<usize>>,
}

impl<'a> Reduced<'a> {
    fn new(formulation: &'a FormulatedLp) -> Result<Self, OptimizerError> {
        let mut column = vec![None; formulation.num_vars];
        let mut free: Vec<usize> = Vec::new();
        for (j, &(lb, ub)) in formulation.bounds.iter().enumerate() {
            if (ub - lb).abs() >= 1e-12 || !lb.is_finite() {
                column[j] = Some(free.len());
                free.push(j);
            }
        }
        let mut out = Self { formulation, column, free, triplets: Vec::new(), b: Vec::new(), n_eq: 0, ub_row: Vec::new() };
        // 1. Equality constraints (ZeroConeT)
        for row in &formulation.eq_rows {
            out.add_row(row, true)?;
        }
        out.n_eq = out.b.len();
        // 2. Inequality constraints (NonnegativeConeT)
        for row in &formulation.ub_rows {
            let number = out.add_row(row, false)?;
            out.ub_row.push(number);
        }
        out.add_bounds();
        Ok(out)
    }

    /// Adds a row and returns its number, or `None` for a row without a free column that holds.
    fn add_row(&mut self, row: &SparseRow, equal: bool) -> Result<Option<usize>, OptimizerError> {
        let i = self.b.len();
        let before = self.triplets.len();
        let mut rhs = row.rhs;
        let mut largest = row.rhs.abs().max(1.0);
        for &(j, v) in &row.terms {
            match self.column[j] {
                Some(col) => self.triplets.push((i, col, v)),
                None => {
                    let fixed = v * self.formulation.bounds[j].0;
                    rhs -= fixed;
                    largest = largest.max(fixed.abs());
                }
            }
        }
        if self.triplets.len() == before {
            let tolerance = 1e-6 * largest;
            let violated = rhs < -tolerance || (equal && rhs > tolerance);
            return if violated { Err(infeasible("PrimalInfeasible")) } else { Ok(None) };
        }
        self.b.push(rhs);
        Ok(Some(i))
    }

    fn add_bounds(&mut self) {
        let bounds = &self.formulation.bounds;
        // Variable lower bounds: x_j >= lb_j <=> -x_j + s = -lb_j, s >= 0
        for (col, &j) in self.free.iter().enumerate().filter(|(_, &j)| bounds[j].0.is_finite()) {
            self.triplets.push((self.b.len(), col, -1.0));
            self.b.push(-bounds[j].0);
        }
        // Variable upper bounds: x_j <= ub_j <=> x_j + s = ub_j, s >= 0
        for (col, &j) in self.free.iter().enumerate().filter(|(_, &j)| bounds[j].1.is_finite()) {
            self.triplets.push((self.b.len(), col, 1.0));
            self.b.push(bounds[j].1);
        }
    }

    fn cones(&self) -> Vec<SupportedConeT<f64>> {
        let n_ineq = self.b.len() - self.n_eq;
        let mut cones = Vec::new();
        if self.n_eq > 0 {
            cones.push(SupportedConeT::ZeroConeT(self.n_eq));
        }
        if n_ineq > 0 {
            cones.push(SupportedConeT::NonnegativeConeT(n_ineq));
        }
        cones
    }

    /// Values of all columns, given those of the free ones.
    fn all_columns(&self, x: &[f64]) -> Vec<f64> {
        let mut out: Vec<f64> = self.formulation.bounds.iter().map(|b| b.0).collect();
        self.free.iter().zip(x).for_each(|(&j, &v)| out[j] = v);
        out
    }

    /// Bottlenecks from the dual variables `z` of capacity/storage rows. Clarabel dual z >= 0 corresponds to
    /// -marginals in SciPy HiGHS (d(Obj)/d(b_ub) = -z).
    fn bottlenecks(&self, z: &[f64]) -> Vec<Bottleneck> {
        let rows = self.formulation.ub_rows.iter().zip(&self.ub_row);
        rows.filter_map(|(row, number)| {
            let (description, marginal) = (row.bottleneck_desc.clone()?, -z[(*number)?]);
            let marginal_value = (marginal * 10000.0).round() / 10000.0;
            (marginal.abs() > 1e-4).then_some(Bottleneck { description, marginal_value })
        })
        .collect()
    }
}

/// Solve the formulated LP using Clarabel's interior-point solver.
pub fn solve_lp_clarabel(formulation: &FormulatedLp) -> Result<SolveResult, OptimizerError> {
    let mut lp = Reduced::new(formulation)?;
    let n = lp.free.len();
    if n == 0 {
        return Ok(SolveResult::optimal(lp.all_columns(&[]), Vec::new()));
    }
    let settings = DefaultSettingsBuilder::default()
        .verbose(false)
        .max_step_fraction(0.99)
        .tol_gap_abs(1e-8)
        .tol_gap_rel(1e-8)
        .tol_feas(1e-8)
        .build()
        .map_err(|e| solver_error(-1, "Clarabel settings build failed", format!("{:?}", e)))?;

    let p_mat = CscMatrix::<f64>::zeros((n, n));
    let a_mat = triplets_to_csc(lp.b.len(), n, std::mem::take(&mut lp.triplets));
    let c: Vec<f64> = lp.free.iter().map(|&j| formulation.c[j]).collect();
    let mut solver = DefaultSolver::new(&p_mat, &c, &a_mat, &lp.b, &lp.cones(), settings);
    solver.solve();

    let solution = &solver.solution;
    let reason = format!("{:?}", solution.status);
    match solution.status {
        SolverStatus::Solved | SolverStatus::AlmostSolved => {
            Ok(SolveResult::optimal(lp.all_columns(&solution.x), lp.bottlenecks(&solution.z)))
        }
        SolverStatus::PrimalInfeasible | SolverStatus::AlmostPrimalInfeasible => Err(infeasible(&reason)),
        SolverStatus::DualInfeasible | SolverStatus::AlmostDualInfeasible => {
            Err(solver_error(3, "目的関数が非有界（Unbounded）です。コスト設定を確認してください。", reason))
        }
        _ => Err(solver_error(4, "LP ソルバーが最適解に収束しませんでした。", reason)),
    }
}
