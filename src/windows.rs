//! Time decomposition of the MILP: whole lots and setups are decided window by window (relax-and-fix).
//!
//! The whole horizon is planned in fractions first. Each window then decides the whole numbers of its own
//! weeks, a group of items at a time (a stage), in a smaller model: what was decided before is kept, the
//! items near those of the group are planned in fractions, the others stay as planned, and the model ends a
//! week after the window with the stock that the plan has there. After each window, all items and the next
//! weeks are planned anew around the decisions. Stages that do not affect each other run at the same time.
//!
//! With `improve`, the time left goes to deciding the whole numbers of a few items and weeks again, with all
//! others kept, for as long as that makes the plan cheaper (fix-and-optimize).

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ops::Range;
use std::time::Instant;

use crate::lp_model::{FormulatedLp, SparseRow};
use crate::milp::binding_rows;
use crate::run::RunControl;
use crate::schema::{OptimizerError, ReplannedItems, SolverConfig, TimeDecomposition};
use crate::solver_clarabel::{solve_lp_clarabel, SolveResult};
use crate::solver_highs::HighsRun;

/// Whole numbers decided at a time. HiGHS soon needs minutes to find a good plan for several hundred.
const STAGE: usize = 150;
/// Weeks before and after the window that a stage plans anew, in fractions.
const WEEKS_BEFORE: usize = 1;
const WEEKS_AFTER: usize = 1;
/// Weeks after the window that are planned anew when stages have changed the plan.
const WEEKS_REPLANNED: usize = 4;
/// Room in the rows of a stage for the inaccuracy of the quantities kept from earlier ones. With much less,
/// HiGHS takes solvable stages for infeasible.
const INACCURACY: f64 = 1e-3;
/// A stage stopped by its time limit further than this from its bound is halved and solved again.
const POOR_GAP: f64 = 0.3;
/// Whole numbers decided again at a time (`improve`), and the time for it.
const IMPROVED: usize = 80;
const IMPROVE_SECS: f64 = 2.0;
/// Least share of the costs that an improvement saves.
const IMPROVEMENT: f64 = 1e-6;

fn count_cols(groups: &[Vec<usize>]) -> usize {
    groups.iter().map(Vec::len).sum()
}

/// Integer columns to decide next.
#[derive(Clone)]
struct Stage {
    /// Per item, whose columns depend on each other.
    groups: Vec<Vec<usize>>,
    /// Plan all items and weeks up to the window anew, not only those near the ones decided.
    whole_model: bool,
}

impl Stage {
    fn whole(&self) -> Vec<usize> {
        self.groups.concat()
    }

    /// Half of the items; `None` if there is only one.
    fn split(mut self) -> Option<[Self; 2]> {
        let groups = self.groups.split_off(self.groups.len() / 2);
        let second = Self { groups, ..self };
        (!self.groups.is_empty()).then_some([self, second])
    }
}

/// The stages of the window over `weeks`: items that share a limit together, as far as they fit into
/// `size` whole numbers.
fn stages(lp: &FormulatedLp, integer_cols: &[usize], links: &Links, weeks: &Range<usize>, size: usize) -> VecDeque<Stage> {
    let mut groups: BTreeMap<usize, Vec<usize>> = BTreeMap::new();
    for (&j, &(_, group)) in integer_cols.iter().zip(&lp.integer_cells).filter(|(_, c)| weeks.contains(&c.0)) {
        groups.entry(group).or_default().push(j);
    }
    // First pair of those that share a limit; the items without one come last.
    let mut by_limit: BTreeMap<(bool, usize), Vec<Vec<usize>>> = BTreeMap::new();
    for group in groups.into_values() {
        let own = links.pairs_of(&group);
        let sharing = links.limits.around(&own);
        let alone = sharing.len() == own.len();
        by_limit.entry((alone, if alone { 0 } else { sharing.first().copied().unwrap_or(0) })).or_default().push(group);
    }
    let mut out: VecDeque<Stage> = VecDeque::new();
    for groups in by_limit.into_values() {
        let mut stage: Vec<Vec<usize>> = Vec::new();
        for group in groups {
            if !stage.is_empty() && count_cols(&stage) + group.len() > size {
                out.push_back(Stage { groups: std::mem::take(&mut stage), whole_model: false });
            }
            stage.push(group);
        }
        out.push_back(Stage { groups: stage, whole_model: false });
    }
    out
}

/// A stage's model: the columns still open, with the others moved to the right-hand sides.
struct StageLp {
    lp: FormulatedLp,
    integer_cols: Vec<usize>,
    /// Column of the whole model per column.
    cols: Vec<usize>,
}

/// Which items at which locations (pairs) depend on each other.
struct Links {
    /// Pairs that share a capacity or another limit.
    limits: Shared,
    /// Pairs next to each other in the supply chain: a stock, what fills it and what draws on it.
    chain: Shared,
    /// Pairs whose quantities an integer column limits.
    of_integer: HashMap<usize, Vec<usize>>,
}

#[derive(Default)]
struct Shared {
    rows: Vec<Vec<usize>>,
    of_pair: HashMap<usize, Vec<usize>>,
}

impl Shared {
    fn new(rows: BTreeSet<Vec<usize>>) -> Self {
        let mut out = Self { rows: rows.into_iter().filter(|r| r.len() > 1).collect(), ..Self::default() };
        for (i, row) in out.rows.iter().enumerate() {
            row.iter().for_each(|&p| out.of_pair.entry(p).or_default().push(i));
        }
        out
    }

    /// `pairs` and their neighbours.
    fn around(&self, pairs: &BTreeSet<usize>) -> BTreeSet<usize> {
        let rows: BTreeSet<usize> = pairs.iter().filter_map(|p| self.of_pair.get(p)).flatten().copied().collect();
        rows.into_iter().flat_map(|i| &self.rows[i]).chain(pairs).copied().collect()
    }
}

impl Links {
    fn new(lp: &FormulatedLp, integer_cols: &[usize]) -> Self {
        let mut pair_of = vec![None; lp.num_vars];
        let mut stock_of = vec![None; lp.num_vars];
        lp.flow_cells.iter().for_each(|&(j, _, p)| pair_of[j] = Some(p));
        lp.stock_cells.iter().for_each(|&(_, p, cell)| stock_of[cell[0]] = Some(p));
        let mut of_integer: HashMap<usize, Vec<usize>> = integer_cols.iter().map(|&j| (j, Vec::new())).collect();
        let (mut limits, mut chain) = (BTreeSet::new(), BTreeSet::new());
        for (r, balance) in lp.eq_rows.iter().map(|r| (r, true)).chain(lp.ub_rows.iter().map(|r| (r, false))) {
            let mut pairs: Vec<usize> = r.terms.iter().filter_map(|t| pair_of[t.0]).collect();
            let stocks = r.terms.iter().filter_map(|t| stock_of[t.0]);
            if balance {
                pairs.extend(stocks);
            }
            pairs.sort_unstable();
            pairs.dedup();
            for (j, _) in &r.terms {
                if let Some(of) = of_integer.get_mut(j) {
                    of.extend(&pairs);
                }
            }
            if balance { chain.insert(pairs) } else { limits.insert(pairs) };
        }
        Self { limits: Shared::new(limits), chain: Shared::new(chain), of_integer }
    }

    /// Pairs whose quantities the integer columns `whole` decide.
    fn pairs_of(&self, whole: &[usize]) -> BTreeSet<usize> {
        whole.iter().flat_map(|j| &self.of_integer[j]).copied().collect()
    }

    /// Pairs that can make room for or take up what the integer columns `whole` decide.
    fn near(&self, whole: &[usize]) -> BTreeSet<usize> {
        self.chain.around(&self.limits.around(&self.pairs_of(whole)))
    }

    /// Stages that can be solved at the same time: no item of one shares a limit with an item of another,
    /// supplies it or draws on it. Takes up to `count` of them out of `open`.
    fn independent(&self, open: &mut VecDeque<Stage>, count: usize) -> Vec<Stage> {
        let mut taken: Vec<Stage> = Vec::new();
        let mut reach: BTreeSet<usize> = BTreeSet::new();
        let mut rest = VecDeque::new();
        for stage in open.drain(..) {
            let own = self.pairs_of(&stage.whole());
            let alone = stage.whole_model || taken.iter().any(|s| s.whole_model);
            if taken.is_empty() || (taken.len() < count && !alone && own.is_disjoint(&reach)) {
                reach.extend(self.limits.around(&own));
                reach.extend(self.chain.around(&own));
                taken.push(stage);
            } else {
                rest.push_back(stage);
            }
        }
        *open = rest;
        taken
    }
}

/// What a stage does with a column of the whole model.
#[derive(Clone, Copy, PartialEq)]
enum Col {
    Open,
    Kept(f64),
    /// A later quantity that draws on the stock of the stage's weeks: as planned, less a cut at a penalty.
    Cut(f64),
}

/// The weeks and pairs that a stage plans anew.
struct Scope<'a> {
    weeks: Range<usize>,
    /// All if `None`.
    near: Option<&'a BTreeSet<usize>>,
}

impl Scope<'_> {
    fn has_pair(&self, pair: usize) -> bool {
        self.near.is_none_or(|n| n.contains(&pair))
    }

    fn opens(&self, week: usize, pair: usize) -> bool {
        self.weeks.contains(&week) && self.has_pair(pair)
    }
}

/// What a stage does with each column of the whole model.
struct StageCols {
    state: Vec<Col>,
    /// Stocks of the weeks after the stage.
    later: Vec<bool>,
}

impl StageCols {
    fn new(lp: &FormulatedLp, integer_cols: &[usize], decided: &[bool], scope: &Scope<'_>, plan: &[f64]) -> Self {
        let last = scope.weeks.end;
        let mut state = vec![Col::Open; lp.num_vars];
        let mut later = vec![false; lp.num_vars];
        let mut stock = vec![false; lp.num_vars];
        let mut late_flow = vec![false; lp.num_vars];
        for &(j, week, _) in lp.flow_cells.iter().filter(|f| !scope.opens(f.1, f.2)) {
            state[j] = Col::Kept(plan[j].clamp(lp.bounds[j].0, lp.bounds[j].1));
            late_flow[j] = week >= last;
        }
        for &(week, pair, cell) in &lp.stock_cells {
            stock[cell[0]] = true;
            if !scope.opens(week, pair) {
                cell.iter().for_each(|&j| (state[j], later[j]) = (Col::Kept(plan[j]), week >= last));
            }
        }
        let mut out = Self { state, later };
        out.keep_integers(lp, integer_cols, decided, scope, plan);
        for r in lp.eq_rows.iter().filter(|r| r.terms.iter().any(|t| stock[t.0])) {
            if !out.applies(r) {
                continue;
            }
            for &(j, _) in r.terms.iter().filter(|t| late_flow[t.0]) {
                if let Col::Kept(x) = out.state[j] {
                    out.state[j] = Col::Cut(x);
                }
            }
        }
        out
    }

    fn keep_integers(&mut self, lp: &FormulatedLp, integer_cols: &[usize], decided: &[bool], scope: &Scope<'_>, plan: &[f64]) {
        let mut flow = vec![false; lp.num_vars];
        lp.flow_cells.iter().for_each(|f| flow[f.0] = true);
        let carried: BTreeSet<usize> = lp.carryover.iter().flat_map(|c| &c.start).copied().collect();
        let of_line = integer_cols.iter().zip(&lp.integer_cells).filter(|(j, _)| carried.contains(j));
        let setup_lines: BTreeSet<usize> = of_line.map(|(_, c)| c.1).collect();
        let pairs = lp.stock_cells.last().map_or(0, |c| c.1 + 1);
        for (&j, &(week, group)) in integer_cols.iter().zip(&lp.integer_cells) {
            if decided[j] || week >= scope.weeks.end || (group < pairs && !scope.has_pair(group)) {
                // The setup states of the later weeks follow those of the stage.
                let follows = !decided[j] && setup_lines.contains(&group) && !flow[j] && scope.has_pair(group);
                self.state[j] = if follows { Col::Open } else { Col::Kept(plan[j]) };
            }
        }
    }

    /// The model ends where the later weeks begin.
    fn applies(&self, r: &SparseRow) -> bool {
        !r.terms.iter().any(|t| self.later[t.0])
    }

    fn has_open(&self, r: &SparseRow) -> bool {
        r.terms.iter().any(|t| self.state[t.0] == Col::Open)
    }

    /// `r` over the columns `new` of the stage's model, if it limits an open one.
    fn row(&self, r: &SparseRow, new: &[usize]) -> Option<SparseRow> {
        if !self.applies(r) || !self.has_open(r) {
            return None;
        }
        let room = if r.bottleneck_desc.is_some() { INACCURACY } else { 0.0 };
        let mut out = SparseRow { terms: Vec::with_capacity(r.terms.len()), rhs: r.rhs + room, bottleneck_desc: None };
        for &(j, v) in &r.terms {
            match self.state[j] {
                Col::Open => out.terms.push((new[j], v)),
                Col::Kept(x) => out.rhs -= v * x,
                Col::Cut(x) => {
                    out.rhs -= v * x;
                    if x > INACCURACY {
                        out.terms.push((new[j], -v));
                    }
                }
            }
        }
        Some(out)
    }
}

/// The model of a stage over the weeks and pairs of `scope`: whole numbers in `whole`, `plan` for what is
/// `decided` and for the rest.
fn stage_lp(lp: &FormulatedLp, integer_cols: &[usize], whole: &[usize], decided: &[bool], scope: &Scope<'_>, plan: &[f64]) -> StageLp {
    let of = StageCols::new(lp, integer_cols, decided, scope, plan);
    // A unit less than planned, now or in stock for the later weeks, weighs as a unit short.
    let penalty = lp.stock_cells.iter().map(|(_, _, [_, short, _])| lp.c[*short]).fold(0.0, f64::max);
    let mut out = FormulatedLp::default();
    let (mut cols, mut new) = (Vec::new(), vec![usize::MAX; lp.num_vars]);
    for (j, s) in of.state.iter().enumerate() {
        let ((lo, hi), cost) = match *s {
            Col::Open => (lp.bounds[j], lp.c[j]),
            Col::Cut(x) if x > INACCURACY => ((0.0, x), penalty),
            _ => continue,
        };
        new[j] = out.add_col(hi, cost);
        out.bounds[new[j]].0 = lo;
        cols.push(j);
    }
    for r in &lp.eq_rows {
        let Some(mut row) = of.row(r, &new) else { continue };
        if r.terms.iter().any(|t| of.state[t.0] != Col::Open && !decided[t.0]) {
            let j = out.add_col(INACCURACY, 0.0);
            out.bounds[j].0 = -INACCURACY;
            row.terms.push((j, 1.0));
        }
        out.eq_rows.push(row);
    }
    out.ub_rows = lp.ub_rows.iter().filter_map(|r| of.row(r, &new)).collect();
    let ends = |c: &&(usize, usize, [usize; 3])| c.0 + 1 == scope.weeks.end && scope.opens(c.0, c.1) && plan[c.2[0]] > 0.0;
    for &(_, _, [stock, ..]) in lp.stock_cells.iter().filter(ends) {
        let missing = out.add_col(f64::INFINITY, penalty);
        out.add_ub_row(vec![(new[stock], -1.0), (missing, -1.0)], -plan[stock]);
    }
    StageLp { lp: out, integer_cols: whole.iter().map(|&j| new[j]).collect(), cols }
}

/// Solve `lp`, whose integer columns reach over `weeks` weeks, window by window. `None` if a stage found no
/// plan, because the time ran out or because the decisions before it leave none.
pub fn solve(
    lp: &FormulatedLp,
    integer_cols: &[usize],
    windows: TimeDecomposition,
    weeks: usize,
    cfg: &SolverConfig,
    control: &RunControl,
    time_limit_secs: f64,
) -> Result<Option<SolveResult>, OptimizerError> {
    let mut d = Decomposition::new(lp, integer_cols, windows, weeks, cfg, control, time_limit_secs)?;
    // No plan in whole numbers can cost less.
    let bound = d.cost(&d.plan);
    let all: Vec<Window> = d.all_windows();
    let mut later: usize = all.iter().map(|w| d.stages(&w.weeks, STAGE).len()).sum();
    for (k, window) in all.iter().enumerate() {
        let open = d.stages(&window.weeks, STAGE);
        later -= open.len();
        if !d.decide(window, open, later, all.len() - k)? {
            return Ok(None);
        }
    }
    if !d.plan_quantities()? {
        return Ok(None);
    }
    if windows.improve {
        d.improve()?;
    }
    Ok(Some(d.result(bound)))
}

/// One window of the horizon.
struct Window {
    weeks: Range<usize>,
    /// First week planned anew.
    from: usize,
    /// Weeks whose decisions stay; the next window covers the others again.
    kept: usize,
    ends_horizon: bool,
}

impl Window {
    /// End of the weeks planned anew when they reach `weeks_after` weeks past the window.
    fn end_after(&self, weeks_after: usize) -> usize {
        if self.ends_horizon { usize::MAX } else { self.weeks.end + weeks_after }
    }
}

/// What the result of a stage leads to.
enum Outcome {
    Decided(Stage),
    Retry(Vec<Stage>),
    NoPlan,
}

type StageResult = Result<(Vec<usize>, SolveResult), OptimizerError>;

/// The plan as it is being decided.
struct Decomposition<'a> {
    lp: &'a FormulatedLp,
    integer_cols: &'a [usize],
    windows: TimeDecomposition,
    weeks: usize,
    cfg: &'a SolverConfig,
    control: &'a RunControl,
    started: Instant,
    time_limit_secs: f64,
    first_plan_secs: f64,
    threads: usize,
    links: Links,
    /// Week per integer column.
    week_of: Vec<usize>,
    /// Week per quantity column; 0 for the others.
    flow_week: Vec<usize>,
    plan: Vec<f64>,
    decided: Vec<bool>,
    time_limit_reached: bool,
}

impl<'a> Decomposition<'a> {
    /// Starts from the plan in fractions.
    fn new(
        lp: &'a FormulatedLp,
        integer_cols: &'a [usize],
        windows: TimeDecomposition,
        weeks: usize,
        cfg: &'a SolverConfig,
        control: &'a RunControl,
        time_limit_secs: f64,
    ) -> Result<Self, OptimizerError> {
        let started = Instant::now();
        let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
        // The interior point is several times faster than the simplex on large plans.
        let plan = solve_lp_clarabel(lp)?.x;
        let first_plan_secs = started.elapsed().as_secs_f64();
        let mut week_of = vec![0; lp.num_vars];
        integer_cols.iter().zip(&lp.integer_cells).for_each(|(&j, c)| week_of[j] = c.0);
        let mut flow_week = vec![0; lp.num_vars];
        lp.flow_cells.iter().for_each(|&(j, week, _)| flow_week[j] = week);
        Ok(Self {
            lp,
            integer_cols,
            windows,
            weeks,
            cfg,
            control,
            started,
            time_limit_secs,
            first_plan_secs,
            threads: if cfg.highs_threads == 0 { cores } else { cfg.highs_threads.min(cores) },
            links: Links::new(lp, integer_cols),
            week_of,
            flow_week,
            plan,
            decided: vec![false; lp.num_vars],
            time_limit_reached: false,
        })
    }

    /// Seconds left.
    fn left(&self) -> f64 {
        (self.time_limit_secs - self.started.elapsed().as_secs_f64()).max(0.0)
    }

    fn cost(&self, x: &[f64]) -> f64 {
        self.lp.c.iter().zip(x).map(|(c, v)| c * v).sum()
    }

    fn all_windows(&self) -> Vec<Window> {
        let (step, length) = (self.windows.step(), self.windows.window_weeks);
        let count = (self.weeks - length).div_ceil(step) + 1;
        let window = |k: usize| {
            let start = k * step;
            let end = if k + 1 == count { self.weeks } else { start + length };
            let ends_horizon = end == self.weeks;
            let kept = if ends_horizon { self.weeks } else { start + step };
            Window { weeks: start..end, from: start.saturating_sub(WEEKS_BEFORE), kept, ends_horizon }
        };
        (0..count).map(window).collect()
    }

    fn stages(&self, weeks: &Range<usize>, size: usize) -> VecDeque<Stage> {
        stages(self.lp, self.integer_cols, &self.links, weeks, size)
    }

    fn stage_lp(&self, whole: &[usize], decided: &[bool], scope: &Scope<'_>) -> StageLp {
        stage_lp(self.lp, self.integer_cols, whole, decided, scope, &self.plan)
    }

    /// Plan `weeks` anew around the decisions made.
    fn replan(&mut self, weeks: Range<usize>) -> Result<(), OptimizerError> {
        let last = weeks.end;
        let s = self.stage_lp(&[], &self.decided, &Scope { weeks, near: None });
        let x = solve_lp_clarabel(&s.lp)?.x;
        for (&j, &v) in s.cols.iter().zip(&x) {
            if self.flow_week[j] < last {
                self.plan[j] = v;
            }
        }
        Ok(())
    }

    /// Decide the stages `open` of a window; `later` more follow in the `windows_left` windows from this one
    /// on. False if they leave no plan.
    fn decide(&mut self, window: &Window, mut open: VecDeque<Stage>, later: usize, windows_left: usize) -> Result<bool, OptimizerError> {
        let mut at_once = self.threads;
        while !open.is_empty() {
            self.control.check()?;
            let batch = self.links.independent(&mut open, at_once);
            // A little more than the even share, as some stages need less than theirs, of what planning all items
            // anew leaves: twice per window, in half the time of the first plan.
            let replans = (windows_left as f64 * self.first_plan_secs).min(self.left() / 4.0);
            let share = 1.3 * (self.left() - replans) * batch.len() as f64 / (open.len() + later + batch.len()) as f64;
            let results = self.solve_stages(&batch, window, share);
            let together = results.len() > 1;
            let before = together.then(|| (self.plan.clone(), self.decided.clone()));
            let mut done = Vec::new();
            for (stage, result) in batch.into_iter().zip(results) {
                match self.take(stage, result, window, together)? {
                    Outcome::Decided(stage) => done.push(stage),
                    Outcome::Retry(stages) => stages.into_iter().rev().for_each(|s| open.push_front(s)),
                    Outcome::NoPlan => return Ok(false),
                }
            }
            // Each stage has planned its surroundings for itself.
            if together && self.replan(window.from..window.end_after(WEEKS_REPLANNED)).is_err() {
                (self.plan, self.decided) = before.expect("kept for several stages");
                done.into_iter().rev().for_each(|s| open.push_front(s));
                at_once = 1;
            }
        }
        if !window.ends_horizon {
            // If this fails, the plan of the stages stands.
            let _ = self.replan(window.from..window.end_after(WEEKS_REPLANNED));
        }
        Ok(true)
    }

    /// Solve independent stages at the same time, each within `secs` seconds.
    fn solve_stages(&self, batch: &[Stage], window: &Window, secs: f64) -> Vec<StageResult> {
        let last = window.end_after(WEEKS_AFTER);
        let solve = |stage: &Stage| {
            let whole = stage.whole();
            let near_only = !stage.whole_model && self.windows.replanned_items == ReplannedItems::Near;
            let near = near_only.then(|| self.links.near(&whole));
            let from = if stage.whole_model { 0 } else { window.from };
            let s = self.stage_lp(&whole, &self.decided, &Scope { weeks: from..last, near: near.as_ref() });
            let mut run = HighsRun::new(&s.lp, &s.integer_cols, false, self.cfg.milp_relative_gap, 1, self.control.cancel_flag())?;
            let r = run.solve(&s.lp, secs)?;
            Ok((s.cols, r))
        };
        match batch {
            [stage] => vec![solve(stage)],
            stages => at_the_same_time(stages, solve),
        }
    }

    /// Put the decisions of a stage into the plan, or say how to go on without them.
    fn take(&mut self, stage: Stage, result: StageResult, window: &Window, together: bool) -> Result<Outcome, OptimizerError> {
        let (cols, r) = match result {
            Err(OptimizerError::Cancelled) => return Err(OptimizerError::Cancelled),
            // The other items and the weeks before may have to give way.
            Err(OptimizerError::SolverError { status: 2, .. }) if !stage.whole_model => {
                return Ok(Outcome::Retry(vec![Stage { whole_model: true, ..stage }]));
            }
            // The decisions before leave no plan.
            Err(OptimizerError::SolverError { status: 2, .. }) => return Ok(Outcome::NoPlan),
            Err(_) if self.left() > 0.0 => {
                return Ok(stage.split().map_or(Outcome::NoPlan, |halves| Outcome::Retry(halves.into())));
            }
            Err(_) => return Ok(Outcome::NoPlan),
            Ok(solved) => solved,
        };
        let poor = r.time_limit_reached && r.mip_gap.is_none_or(|g| g > POOR_GAP);
        if poor && stage.groups.len() > 1 && self.left() > 0.0 {
            return Ok(Outcome::Retry(stage.split().expect("several items").into()));
        }
        self.time_limit_reached |= r.time_limit_reached;
        let last = window.end_after(WEEKS_AFTER);
        let decides: BTreeSet<usize> = stage.whole().into_iter().filter(|&j| self.week_of[j] < window.kept).collect();
        for (&j, &v) in cols.iter().zip(&r.x) {
            if decides.contains(&j) {
                self.decided[j] = true;
                self.plan[j] = v.round();
            } else if !together && self.flow_week[j] < last {
                self.plan[j] = v;
            }
        }
        Ok(Outcome::Decided(stage))
    }

    /// Plan the quantities of all weeks around the decisions. False if they leave no plan.
    fn plan_quantities(&mut self) -> Result<bool, OptimizerError> {
        // The simplex leaves fewer fractions for the rounding of the plan than the interior point.
        let s = self.stage_lp(&[], &self.decided, &Scope { weeks: 0..usize::MAX, near: None });
        match HighsRun::new(&s.lp, &[], true, 0.0, 1, self.control.cancel_flag())?.solve(&s.lp, self.left()) {
            Ok(r) if !r.time_limit_reached => s.cols.iter().zip(&r.x).for_each(|(&j, &v)| self.plan[j] = v),
            Err(OptimizerError::Cancelled) => return Err(OptimizerError::Cancelled),
            _ => return Ok(self.replan(0..usize::MAX).is_ok()),
        }
        Ok(true)
    }

    /// Decide the whole numbers of a stage of the plan again, with all others kept, as long as costs fall and
    /// time is left. Several stages are tried at the same time; the best is taken, the others follow from there.
    fn improve(&mut self) -> Result<(), OptimizerError> {
        let least = IMPROVEMENT * self.cost(&self.plan).abs().max(1.0);
        let shifts = [0, self.windows.window_weeks / 2];
        let mut open: VecDeque<Stage> = VecDeque::new();
        let (mut passes, mut in_vain, mut all) = (0, 0, 0);
        while self.left() > 0.0 {
            self.control.check()?;
            if open.is_empty() {
                // Neither kind of pass has found anything.
                if passes >= 2 && in_vain >= all {
                    break;
                }
                open = self.improvement_pass(shifts[passes % 2]);
                all = self.improvement_pass(shifts[0]).len() + self.improvement_pass(shifts[1]).len();
                passes += 1;
            }
            let batch: Vec<Stage> = open.drain(..self.threads.min(open.len())).collect();
            let results = at_the_same_time(&batch, |stage| self.decide_again(stage));
            let before = self.cost(&self.plan);
            let mut better: Vec<(f64, Vec<f64>, Stage)> = Vec::new();
            for (stage, result) in batch.into_iter().zip(results) {
                match result?.map(|x| (self.cost(&x), x)) {
                    Some((c, x)) if c < before - least => better.push((c, x, stage)),
                    _ => in_vain += 1,
                }
            }
            better.sort_by(|a, b| b.0.total_cmp(&a.0));
            if let Some((_, best, _)) = better.pop() {
                self.plan = best;
                in_vain = 0;
            }
            better.into_iter().for_each(|(_, _, stage)| open.push_front(stage));
        }
        Ok(())
    }

    /// The stages of the whole horizon. Every other pass begins half a window (`shift`) later, so that its
    /// windows reach over the borders of the last.
    fn improvement_pass(&self, shift: usize) -> VecDeque<Stage> {
        let window = self.windows.window_weeks;
        let starts = std::iter::once(0).filter(|_| shift > 0).chain((shift..self.weeks).step_by(window));
        starts.flat_map(|a| self.stages(&(a..if a < shift { shift } else { a + window }), IMPROVED)).collect()
    }

    /// The plan with the whole numbers of `stage` decided again; `None` if the solver found none.
    fn decide_again(&self, stage: &Stage) -> Result<Option<Vec<f64>>, OptimizerError> {
        let whole = stage.whole();
        let mut decided = self.decided.clone();
        whole.iter().for_each(|&j| decided[j] = false);
        let s = self.stage_lp(&whole, &decided, &Scope { weeks: 0..usize::MAX, near: None });
        let mut run = HighsRun::new(&s.lp, &s.integer_cols, false, 0.0, 1, self.control.cancel_flag())?;
        let mut x: Vec<f64> = s.cols.iter().map(|&j| self.plan[j]).collect();
        x.resize(s.lp.num_vars, 0.0);
        run.start_from(x);
        match run.solve(&s.lp, IMPROVE_SECS.min(self.left())) {
            Ok(r) => {
                let mut new = self.plan.clone();
                s.cols.iter().zip(&r.x).for_each(|(&j, &v)| new[j] = v);
                Ok(Some(new))
            }
            Err(OptimizerError::Cancelled) => Err(OptimizerError::Cancelled),
            Err(_) => Ok(None),
        }
    }

    fn result(self, bound: f64) -> SolveResult {
        let total = self.cost(&self.plan);
        let gap = (total - bound).max(0.0) / total.abs().max(1e-9);
        let status = match (self.time_limit_reached, gap <= self.cfg.milp_relative_gap) {
            (true, _) => "time_limit",
            (_, true) => "optimal",
            _ => "feasible",
        };
        SolveResult {
            bottlenecks: binding_rows(self.lp, &self.plan),
            x: self.plan,
            status: status.to_string(),
            time_limit_reached: self.time_limit_reached,
            mip_gap: Some(gap),
        }
    }
}

/// `f` of each stage, each on a thread of its own.
fn at_the_same_time<T: Send>(stages: &[Stage], f: impl Fn(&Stage) -> T + Sync) -> Vec<T> {
    std::thread::scope(|scope| {
        let runs: Vec<_> = stages.iter().map(|stage| scope.spawn(|| f(stage))).collect();
        runs.into_iter().map(|run| run.join().expect("a stage panicked")).collect()
    })
}
