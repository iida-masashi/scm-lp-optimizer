//! HiGHS backend: simplex for `solver = "highs"`, branch & cut for `"milp"`.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};

use highs::{Col, HighsModelStatus, Model, RowProblem, Sense, SolvedModel};

use crate::lp_model::FormulatedLp;
use crate::milp::binding_rows;
use crate::schema::{Bottleneck, OptimizerError};
use crate::solver_clarabel::SolveResult;

fn merge_terms(terms: &[(usize, f64)]) -> Vec<(usize, f64)> {
    let mut m: HashMap<usize, f64> = HashMap::new();
    for &(j, v) in terms {
        *m.entry(j).or_insert(0.0) += v;
    }
    let mut out: Vec<(usize, f64)> = m.into_iter().filter(|(_, v)| v.abs() > 1e-15).collect();
    out.sort_by_key(|e| e.0);
    out
}

/// HiGHS keeps one worker pool per calling thread and rejects a different `threads` afterwards, so a
/// parallel solve starts with a fresh pool and leaves none behind.
struct ThreadScheduler;

impl ThreadScheduler {
    fn start() -> Self {
        Self::reset();
        Self
    }
    fn reset() {
        // SAFETY: joins and frees the pool of this thread only; no solve is running on it.
        unsafe { highs_sys::Highs_resetGlobalScheduler(1) }
    }
}

impl Drop for ThreadScheduler {
    fn drop(&mut self) {
        Self::reset();
    }
}

/// Have HiGHS stop at its next check once `cancel` is set.
fn stop_when_cancelled(model: &mut highs::Model, cancel: &AtomicBool) {
    use std::ffi::{c_char, c_int, c_void};
    unsafe extern "C" fn check(
        _kind: c_int,
        _message: *const c_char,
        _out: *const highs_sys::HighsCallbackDataOut,
        input: *mut highs_sys::HighsCallbackDataIn,
        cancel: *mut c_void,
    ) {
        // SAFETY: `cancel` is the flag below, which outlives the run.
        if !input.is_null() && unsafe { &*(cancel as *const AtomicBool) }.load(Ordering::Relaxed) {
            unsafe { (*input).user_interrupt = 1 };
        }
    }
    /// Interrupt checks of the simplex, the interior point and the branch & cut solver.
    const INTERRUPTS: [highs_sys::HighsInt; 3] = [1, 2, 6];
    // SAFETY: the callback only runs inside `solve`, while the run still borrows `cancel`.
    unsafe {
        let highs = model.as_mut_ptr();
        highs_sys::Highs_setCallback(highs, Some(check), cancel as *const AtomicBool as *mut c_void);
        for kind in INTERRUPTS {
            highs_sys::Highs_startCallback(highs, kind);
        }
    }
}

/// A formulation loaded into HiGHS. It can be solved again after its costs changed and `<=` rows were
/// appended, starting from the last basis (LP) or the last solution (MILP).
pub struct HighsRun<'a> {
    // Dropped before the scheduler it runs on.
    model: Option<Model>,
    _scheduler: Option<ThreadScheduler>,
    cols: Vec<Col>,
    /// `<=` rows of the formulation HiGHS already has.
    ub_rows: usize,
    integer_cols: &'a [usize],
    continuous: bool,
    cancel: &'a AtomicBool,
    last: Option<Vec<f64>>,
}

impl<'a> HighsRun<'a> {
    pub fn new(
        lp: &FormulatedLp,
        integer_cols: &'a [usize],
        continuous: bool,
        rel_gap: f64,
        threads: usize,
        cancel: &'a AtomicBool,
    ) -> Result<Self, OptimizerError> {
        let int_set: HashSet<usize> = integer_cols.iter().copied().collect();
        let mut pb = RowProblem::default();
        let cols: Vec<Col> = (0..lp.num_vars)
            .map(|j| {
                let (lo, hi) = lp.bounds[j];
                if int_set.contains(&j) {
                    pb.add_integer_column(lp.c[j], lo..hi)
                } else {
                    pb.add_column(lp.c[j], lo..hi)
                }
            })
            .collect();
        for row in &lp.eq_rows {
            pb.add_row(row.rhs..=row.rhs, row_terms(&cols, &row.terms));
        }
        for row in &lp.ub_rows {
            pb.add_row(..=row.rhs, row_terms(&cols, &row.terms));
        }
        let mut model = pb.optimise(Sense::Minimise);
        model.set_option("output_flag", false);
        // One thread by default: with workers left behind by an earlier solve, solves issued from
        // short-lived threads could spin forever inside winpthreads (MinGW build) before branch & bound,
        // where `time_limit` is never checked. `ThreadScheduler` joins the workers after each run.
        let threads = threads.min(std::thread::available_parallelism().map_or(1, |n| n.get()));
        let scheduler = (threads != 1).then(ThreadScheduler::start);
        model.set_option("threads", threads as i32);
        if threads != 1 {
            model.set_option("parallel", "on");
        }
        model.set_option("mip_rel_gap", rel_gap);
        stop_when_cancelled(&mut model, cancel);
        Ok(Self {
            model: Some(model),
            _scheduler: scheduler,
            cols,
            ub_rows: lp.ub_rows.len(),
            integer_cols,
            continuous,
            cancel,
            last: None,
        })
    }

    /// Pass the costs and the new rows of `lp` on to HiGHS.
    fn update(&mut self, model: &mut Model, lp: &FormulatedLp) {
        // SAFETY: `lp.c` has one cost per column of the model.
        unsafe {
            highs_sys::Highs_changeColsCostByRange(
                model.as_mut_ptr(),
                0,
                lp.num_vars as highs_sys::HighsInt - 1,
                lp.c.as_ptr(),
            );
        }
        for row in &lp.ub_rows[self.ub_rows..] {
            model.add_row(..=row.rhs, row_terms(&self.cols, &row.terms));
        }
        self.ub_rows = lp.ub_rows.len();
        if let (false, Some(last)) = (self.continuous, &self.last) {
            model.set_solution(Some(last), None, None, None);
        }
    }

    /// Solve; `time_limit_secs` bounds the search and the best solution so far is returned.
    pub fn solve(&mut self, lp: &FormulatedLp, time_limit_secs: f64) -> Result<SolveResult, OptimizerError> {
        if lp.num_vars == 0 {
            return Ok(SolveResult::optimal(Vec::new(), Vec::new()));
        }
        let mut model = self.model.take().expect("a failed run is not solved again");
        self.update(&mut model, lp);
        // The clock of the simplex adds up over the solves of one model, branch & cut starts at zero.
        // SAFETY: only reads the clock.
        let used = if self.continuous { unsafe { highs_sys::Highs_getRunTime(model.as_ptr()) } } else { 0.0 };
        model.set_option("time_limit", used + time_limit_secs);
        let solved = model.try_solve();
        if self.cancel.load(Ordering::Relaxed) {
            return Err(OptimizerError::Cancelled);
        }
        let solved = solved.map_err(|e| OptimizerError::SolverError {
            message: "ソルバーがこの問題を解けませんでした。制限時間（milp_time_limit_secs）を長くすると解けることがあります。".into(),
            status: 4,
            solver_message: format!("HiGHS {e:?}"),
        })?;
        let result = read_solution(&solved, lp, self.integer_cols, self.continuous)?;
        self.last = Some(result.x.clone());
        self.model = Some(solved.into());
        Ok(result)
    }

    /// Let the next MILP solve start from `x`.
    pub fn start_from(&mut self, x: Vec<f64>) {
        self.last = Some(x);
    }
}

fn row_terms(cols: &[Col], terms: &[(usize, f64)]) -> Vec<(Col, f64)> {
    merge_terms(terms).into_iter().map(|(j, v)| (cols[j], v)).collect()
}

/// Whether HiGHS holds values that meet all rows and bounds, optimal or not.
fn has_feasible_solution(solved: &SolvedModel) -> bool {
    let mut value: highs_sys::HighsInt = 0;
    // SAFETY: only reads the named value of the last run.
    unsafe { highs_sys::Highs_getIntInfoValue(solved.as_ptr(), c"primal_solution_status".as_ptr(), &mut value) };
    value == highs_sys::SOLUTION_STATUS_FEASIBLE
}

fn read_solution(
    solved: &SolvedModel,
    lp: &FormulatedLp,
    integer_cols: &[usize],
    continuous: bool,
) -> Result<SolveResult, OptimizerError> {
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
    let time_limit_reached = status == HighsModelStatus::ReachedTimeLimit;
    let status_name = match status {
        HighsModelStatus::Optimal => "optimal".to_string(),
        HighsModelStatus::ReachedTimeLimit => "time_limit".to_string(),
        other => format!("{other:?}"),
    };
    let mut x: Vec<f64> = solved.get_solution().columns().to_vec();
    // A run cut off before it found a feasible solution still has `n` columns: zeros, or an infeasible basis.
    if x.len() != lp.num_vars || (status != HighsModelStatus::Optimal && !has_feasible_solution(solved)) {
        return Err(OptimizerError::SolverError {
            message: format!("実行可能解が見つかる前に計算が終わりました（{status:?}）。制限時間（milp_time_limit_secs）を長くしてください。"),
            status: 4,
            solver_message: format!("HiGHS {status:?}"),
        });
    }
    for &j in integer_cols {
        x[j] = x[j].round();
    }

    if continuous {
        let mut bottlenecks = Vec::new();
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
        return Ok(SolveResult { status: status_name, time_limit_reached, ..SolveResult::optimal(x, bottlenecks) });
    }
    let bottlenecks = binding_rows(lp, &x);
    let gap = solved.mip_gap();
    let mip_gap = (gap.is_finite() && gap >= 0.0).then_some(gap);
    Ok(SolveResult { x, bottlenecks, status: status_name, time_limit_reached, mip_gap })
}
