//! Stands in for `solver_highs` in builds without the `highs` feature.

use std::sync::atomic::AtomicBool;

use crate::lp_model::FormulatedLp;
use crate::schema::OptimizerError;
use crate::solver_clarabel::SolveResult;

pub struct HighsRun<'a>(std::marker::PhantomData<&'a ()>);

impl<'a> HighsRun<'a> {
    pub fn new(
        _lp: &FormulatedLp,
        _integer_cols: &'a [usize],
        _continuous: bool,
        _rel_gap: f64,
        _threads: usize,
        _cancel: &'a AtomicBool,
    ) -> Result<Self, OptimizerError> {
        Err(OptimizerError::SolverError {
            message: "このビルドには HiGHS が含まれていません（`highs` feature を有効にして再ビルドするか、solver=\"lp\" を使用してください）。".to_string(),
            status: 5,
            solver_message: "highs feature disabled".to_string(),
        })
    }

    pub fn start_from(&mut self, _x: Vec<f64>) {}

    pub fn solve(&mut self, _lp: &FormulatedLp, _time_limit_secs: f64) -> Result<SolveResult, OptimizerError> {
        unreachable!("`new` never succeeds")
    }
}
