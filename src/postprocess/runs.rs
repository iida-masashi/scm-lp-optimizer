//! Production runs over several weeks (`lines.setup_carryover`), as set up in the MILP solution.

use std::collections::HashMap;

use crate::lookups::round_down_to_lot;
use crate::lp_model::{FormulatedLp, LpModel};

use super::makers::made;
use super::PairWeekKey;

/// Weeks `first..=last` in which a line is set up for `p` once, or not at all if it already was at the start
/// of the horizon.
#[derive(Debug, Clone)]
struct Run {
    p: usize,
    first: usize,
    last: usize,
    set_up: bool,
}

/// Runs of the solver's solution. Without any, every week with production is a run of its own.
#[derive(Debug, Clone, Default)]
pub struct Runs {
    runs: Vec<Run>,
    /// Run that covers a cell.
    at: HashMap<PairWeekKey, usize>,
}

impl Runs {
    pub(super) fn new(x: &[f64], lp: Option<&FormulatedLp>, model: &LpModel) -> Self {
        let mut out = Self::default();
        for cols in lp.into_iter().flat_map(|lp| &lp.carryover) {
            let set = |col: usize| x[col] > 0.5;
            let mut open: Option<(usize, bool)> = set(cols.carried[0]).then_some((0, false));
            for t in 0..cols.start.len() {
                if set(cols.start[t]) {
                    open = Some((t, true));
                }
                if let Some((first, set_up)) = open.filter(|_| !set(cols.carried[t + 1])) {
                    let i = out.runs.len();
                    out.runs.push(Run { p: cols.p, first, last: t, set_up });
                    out.at.extend((first..=t).map(|t| ((cols.p, t), i)));
                    open = None;
                }
            }
        }
        debug_assert!(out.runs.iter().all(|r| model.carries_setup(r.p, r.last)));
        out
    }

    /// The final plan needs a setup of maker `p` in week `t`: a run starts that makes something, or the week has
    /// production outside of any run.
    pub fn starts(&self, model: &LpModel, prod_raw: &HashMap<PairWeekKey, i64>, p: usize, t: usize) -> bool {
        let made = |t: usize| made(model, prod_raw, p, t) > 0;
        match self.at.get(&(p, t)).map(|&i| &self.runs[i]) {
            Some(r) => r.set_up && r.first == t && (r.first..=r.last).any(made),
            None => made(t),
        }
    }

    /// Whether a run of the solver's solution starts in the cell; `None` where no run covers it.
    pub(super) fn planned_start(&self, p: usize, t: usize) -> Option<bool> {
        self.at.get(&(p, t)).map(|&i| self.runs[i].set_up && self.runs[i].first == t)
    }

    /// Runs that lost quantity go down to whole lots, last week first, or to nothing below the minimum. Firm
    /// quantities stay; they are not part of the lots, and a run with one has no minimum, nor has one that goes
    /// on from before the horizon. Returns whether anything changed.
    pub(super) fn cut_to_lots(&self, model: &LpModel, prod_raw: &mut HashMap<PairWeekKey, i64>) -> bool {
        let mut changed = false;
        for r in &self.runs {
            let made = |prod_raw: &HashMap<PairWeekKey, i64>, t: usize| prod_raw.get(&(r.p, t)).copied().unwrap_or(0);
            let (firm, free): (Vec<usize>, Vec<usize>) =
                (r.first..=r.last).partition(|&t| model.protected_p.contains(&(r.p, t)));
            let has_firm = firm.iter().any(|&t| made(prod_raw, t) > 0);
            let (min, lot) = model.run_lots(r.p, r.last);
            let total: i64 = free.iter().map(|&t| made(prod_raw, t)).sum();
            let mut cut = total - round_down_to_lot(total as f64, if has_firm || !r.set_up { 0 } else { min }, lot, 0.0);
            for &t in free.iter().rev().filter(|_| total > 0) {
                let less = cut.min(made(prod_raw, t));
                if less > 0 {
                    *prod_raw.entry((r.p, t)).or_insert(0) -= less;
                    cut -= less;
                    changed = true;
                }
            }
        }
        changed
    }
}
