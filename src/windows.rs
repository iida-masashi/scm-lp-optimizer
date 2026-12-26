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

/// The model of a stage over `weeks`: whole numbers in `whole`, `plan` for what is `decided` and for the other
/// weeks.
fn stage_lp(lp: &FormulatedLp, integer_cols: &[usize], whole: &[usize], decided: &[bool], weeks: Range<usize>, near: Option<&BTreeSet<usize>>, plan: &[f64]) -> StageLp {
    let last = weeks.end;
    let mut state = vec![Col::Open; lp.num_vars];
    let mut later = vec![false; lp.num_vars];
    let mut stock = vec![false; lp.num_vars];
    let mut late_flow = vec![false; lp.num_vars];
    let open = |week: usize, pair: usize| weeks.contains(&week) && near.is_none_or(|n| n.contains(&pair));
    for &(j, week, _) in lp.flow_cells.iter().filter(|f| !open(f.1, f.2)) {
        state[j] = Col::Kept(plan[j].clamp(lp.bounds[j].0, lp.bounds[j].1));
        late_flow[j] = week >= last;
    }
    for &(week, pair, cell) in &lp.stock_cells {
        stock[cell[0]] = true;
        if !open(week, pair) {
            cell.iter().for_each(|&j| (state[j], later[j]) = (Col::Kept(plan[j]), week >= last));
        }
    }
    let mut flow = vec![false; lp.num_vars];
    lp.flow_cells.iter().for_each(|f| flow[f.0] = true);
    let carried: BTreeSet<usize> = lp.carryover.iter().flat_map(|c| &c.start).copied().collect();
    let of_line = integer_cols.iter().zip(&lp.integer_cells).filter(|(j, _)| carried.contains(j));
    let setup_lines: BTreeSet<usize> = of_line.map(|(_, c)| c.1).collect();
    let pairs = lp.stock_cells.last().map_or(0, |c| c.1 + 1);
    for (&j, &(week, group)) in integer_cols.iter().zip(&lp.integer_cells) {
        if decided[j] || week >= last || (group < pairs && near.is_some_and(|n| !n.contains(&group))) {
            // The setup states of the later weeks follow those of the stage.
            let follows = !decided[j] && setup_lines.contains(&group) && !flow[j] && near.is_none_or(|n| n.contains(&group));
            state[j] = if follows { Col::Open } else { Col::Kept(plan[j]) };
        }
    }
    // The model ends where the later weeks begin.
    let applies = |r: &&SparseRow| !r.terms.iter().any(|t| later[t.0]);
    for r in lp.eq_rows.iter().filter(applies).filter(|r| r.terms.iter().any(|t| stock[t.0])) {
        for &(j, _) in r.terms.iter().filter(|t| late_flow[t.0]) {
            if let Col::Kept(x) = state[j] {
                state[j] = Col::Cut(x);
            }
        }
    }

    // A unit less than planned, now or in stock for the later weeks, weighs as a unit short.
    let penalty = lp.stock_cells.iter().map(|(_, _, [_, short, _])| lp.c[*short]).fold(0.0, f64::max);
    let mut out = FormulatedLp::default();
    let (mut cols, mut new) = (Vec::new(), vec![usize::MAX; lp.num_vars]);
    for (j, s) in state.iter().enumerate() {
        let ((lo, hi), cost) = match *s {
            Col::Open => (lp.bounds[j], lp.c[j]),
            Col::Cut(x) if x > INACCURACY => ((0.0, x), penalty),
            _ => continue,
        };
        new[j] = out.add_col(hi, cost);
        out.bounds[new[j]].0 = lo;
        cols.push(j);
    }
    let row = |r: &SparseRow| {
        if !r.terms.iter().any(|t| state[t.0] == Col::Open) {
            return None;
        }
        let room = if r.bottleneck_desc.is_some() { INACCURACY } else { 0.0 };
        let mut out = SparseRow { terms: Vec::with_capacity(r.terms.len()), rhs: r.rhs + room, bottleneck_desc: None };
        for &(j, v) in &r.terms {
            match state[j] {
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
    };
    out.eq_rows = lp.eq_rows.iter().filter(applies).filter_map(row).collect();
    let applied = lp.eq_rows.iter().filter(applies).filter(|r| r.terms.iter().any(|t| state[t.0] == Col::Open));
    let inexact: Vec<bool> = applied.map(|r| r.terms.iter().any(|t| state[t.0] != Col::Open && !decided[t.0])).collect();
    for i in (0..inexact.len()).filter(|&i| inexact[i]) {
        let j = out.add_col(INACCURACY, 0.0);
        out.bounds[j].0 = -INACCURACY;
        out.eq_rows[i].terms.push((j, 1.0));
    }
    out.ub_rows = lp.ub_rows.iter().filter(applies).filter_map(row).collect();
    for &(_, _, [stock, ..]) in lp.stock_cells.iter().filter(|c| c.0 + 1 == last && open(c.0, c.1) && plan[c.2[0]] > 0.0) {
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
    let started = Instant::now();
    let left = || (time_limit_secs - started.elapsed().as_secs_f64()).max(0.0);
    let cost = |x: &[f64]| -> f64 { lp.c.iter().zip(x).map(|(c, v)| c * v).sum() };
    let cores = std::thread::available_parallelism().map_or(1, |n| n.get());
    let threads = if cfg.highs_threads == 0 { cores } else { cfg.highs_threads.min(cores) };
    // The interior point is several times faster than the simplex on large plans.
    let mut plan = solve_lp_clarabel(lp)?.x;
    // No plan in whole numbers can cost less.
    let bound = cost(&plan);
    let first_plan_secs = started.elapsed().as_secs_f64();

    let links = Links::new(lp, integer_cols);
    let mut week_of = vec![0; lp.num_vars];
    integer_cols.iter().zip(&lp.integer_cells).for_each(|(&j, c)| week_of[j] = c.0);
    let mut flow_week = vec![0; lp.num_vars];
    lp.flow_cells.iter().for_each(|&(j, week, _)| flow_week[j] = week);
    let mut decided = vec![false; lp.num_vars];
    let mut time_limit_reached = false;

    // Plan the weeks from `from` anew around the decisions made.
    let replan = |plan: &mut Vec<f64>, decided: &[bool], from: usize, last: usize| -> Result<(), OptimizerError> {
        let s = stage_lp(lp, integer_cols, &[], decided, from..last, None, plan);
        let x = solve_lp_clarabel(&s.lp)?.x;
        s.cols.iter().zip(&x).filter(|(&j, _)| flow_week[j] < last).for_each(|(&j, &v)| plan[j] = v);
        Ok(())
    };

    let count = (weeks - windows.window_weeks).div_ceil(windows.step()) + 1;
    let window = |k: usize| k * windows.step()..if k + 1 == count { weeks } else { k * windows.step() + windows.window_weeks };
    let mut later: usize = (0..count).map(|k| stages(lp, integer_cols, &links, &window(k), STAGE).len()).sum();
    for k in 0..count {
        let Range { start, end } = window(k);
        let from = start.saturating_sub(WEEKS_BEFORE);
        let after = |weeks_after: usize| if end == weeks { usize::MAX } else { end + weeks_after };
        // Weeks that the next window covers again stay open.
        let kept = if end == weeks { weeks } else { start + windows.step() };
        let mut open = stages(lp, integer_cols, &links, &(start..end), STAGE);
        later -= open.len();
        let mut at_once = threads;
        while !open.is_empty() {
            control.check()?;
            let batch = links.independent(&mut open, at_once);
            // A little more than the even share, as some stages need less than theirs, of what planning all items
            // anew leaves: twice per window, in half the time of the first plan.
            let windows_left = (count - k) as f64;
            let replans = (windows_left * first_plan_secs).min(left() / 4.0);
            let share = 1.3 * (left() - replans) * batch.len() as f64 / (open.len() + later + batch.len()) as f64;
            let last = after(WEEKS_AFTER);
            let solve_stage = |stage: &Stage| {
                let whole = stage.whole();
                let near = (!stage.whole_model && windows.replanned_items == ReplannedItems::Near).then(|| links.near(&whole));
                let s = stage_lp(lp, integer_cols, &whole, &decided, if stage.whole_model { 0 } else { from }..last, near.as_ref(), &plan);
                let mut run = HighsRun::new(&s.lp, &s.integer_cols, false, cfg.milp_relative_gap, 1, control.cancel_flag())?;
                let r = run.solve(&s.lp, share)?;
                Ok((s.cols, r))
            };
            let results: Vec<Result<(Vec<usize>, SolveResult), OptimizerError>> = match &batch[..] {
                [stage] => vec![solve_stage(stage)],
                stages => std::thread::scope(|scope| {
                    let runs: Vec<_> = stages.iter().map(|stage| scope.spawn(|| solve_stage(stage))).collect();
                    runs.into_iter().map(|run| run.join().expect("a stage panicked")).collect()
                }),
            };
            let together = results.len() > 1;
            let before = together.then(|| (plan.clone(), decided.clone()));
            let mut done = Vec::new();
            for (stage, result) in batch.into_iter().zip(results) {
                let again = match result {
                    Err(OptimizerError::Cancelled) => return Err(OptimizerError::Cancelled),
                    // The other items and the weeks before may have to give way.
                    Err(OptimizerError::SolverError { status: 2, .. }) if !stage.whole_model => {
                        vec![Stage { whole_model: true, ..stage }]
                    }
                    // The decisions before leave no plan.
                    Err(OptimizerError::SolverError { status: 2, .. }) => return Ok(None),
                    Err(_) if left() > 0.0 => match stage.split() {
                        Some(halves) => halves.into(),
                        None => return Ok(None),
                    },
                    Err(_) => return Ok(None),
                    Ok((_, r)) if r.time_limit_reached && r.mip_gap.is_none_or(|g| g > POOR_GAP) && stage.groups.len() > 1 && left() > 0.0 => {
                        stage.split().expect("several items").into()
                    }
                    Ok((cols, r)) => {
                        time_limit_reached |= r.time_limit_reached;
                        let decides: BTreeSet<usize> = stage.whole().into_iter().filter(|&j| week_of[j] < kept).collect();
                        for (&j, &v) in cols.iter().zip(&r.x) {
                            if decides.contains(&j) {
                                decided[j] = true;
                                plan[j] = v.round();
                            } else if !together && flow_week[j] < last {
                                plan[j] = v;
                            }
                        }
                        done.push(stage);
                        continue;
                    }
                };
                again.into_iter().rev().for_each(|s| open.push_front(s));
            }
            // Each stage has planned its surroundings for itself.
            if together && replan(&mut plan, &decided, from, after(WEEKS_REPLANNED)).is_err() {
                (plan, decided) = before.expect("kept for several stages");
                done.into_iter().rev().for_each(|s| open.push_front(s));
                at_once = 1;
            }
        }
        if end < weeks {
            // If this fails, the plan of the stages stands.
            let _ = replan(&mut plan, &decided, from, after(WEEKS_REPLANNED));
        }
    }
    // The simplex leaves fewer fractions for the rounding of the plan than the interior point.
    let s = stage_lp(lp, integer_cols, &[], &decided, 0..usize::MAX, None, &plan);
    let last_plan = HighsRun::new(&s.lp, &[], true, 0.0, 1, control.cancel_flag())?.solve(&s.lp, left());
    match last_plan {
        Ok(r) if !r.time_limit_reached => s.cols.iter().zip(&r.x).for_each(|(&j, &v)| plan[j] = v),
        Err(OptimizerError::Cancelled) => return Err(OptimizerError::Cancelled),
        _ if replan(&mut plan, &decided, 0, usize::MAX).is_err() => return Ok(None),
        _ => {}
    }
    if windows.improve {
        improve(lp, integer_cols, &links, windows.window_weeks, weeks, &decided, threads, control, &left, &mut plan)?;
    }

    let total = cost(&plan);
    let gap = (total - bound).max(0.0) / total.abs().max(1e-9);
    let status = match (time_limit_reached, gap <= cfg.milp_relative_gap) {
        (true, _) => "time_limit",
        (_, true) => "optimal",
        _ => "feasible",
    };
    let bottlenecks = binding_rows(lp, &plan);
    Ok(Some(SolveResult { x: plan, bottlenecks, status: status.to_string(), time_limit_reached, mip_gap: Some(gap) }))
}

/// Decide the whole numbers of a stage of `plan` again, with all others kept, as long as costs fall and time is
/// left. Several stages are tried at the same time; the best is taken, the others follow from there.
#[allow(clippy::too_many_arguments)]
fn improve(
    lp: &FormulatedLp,
    integer_cols: &[usize],
    links: &Links,
    window: usize,
    weeks: usize,
    decided: &[bool],
    threads: usize,
    control: &RunControl,
    left: &(impl Fn() -> f64 + Sync),
    plan: &mut Vec<f64>,
) -> Result<(), OptimizerError> {
    let cost = |x: &[f64]| -> f64 { lp.c.iter().zip(x).map(|(c, v)| c * v).sum() };
    let least = IMPROVEMENT * cost(plan).abs().max(1.0);
    // Every other pass begins half a window later, so that its windows reach over the borders of the last.
    let pass = |shift: usize| -> VecDeque<Stage> {
        let starts = std::iter::once(0).filter(|_| shift > 0).chain((shift..weeks).step_by(window));
        starts.flat_map(|a| stages(lp, integer_cols, links, &(a..if a < shift { shift } else { a + window }), IMPROVED)).collect()
    };
    let shifts = [0, window / 2];
    let mut open: VecDeque<Stage> = VecDeque::new();
    let (mut passes, mut in_vain, mut all) = (0, 0, 0);
    while left() > 0.0 {
        control.check()?;
        if open.is_empty() {
            // Neither kind of pass has found anything.
            if passes >= 2 && in_vain >= all {
                break;
            }
            open = pass(shifts[passes % 2]);
            all = pass(shifts[0]).len() + pass(shifts[1]).len();
            passes += 1;
        }
        let batch: Vec<Stage> = open.drain(..threads.min(open.len())).collect();
        let try_stage = |stage: &Stage| -> Result<Option<Vec<f64>>, OptimizerError> {
            let whole = stage.whole();
            let mut decided = decided.to_vec();
            whole.iter().for_each(|&j| decided[j] = false);
            let s = stage_lp(lp, integer_cols, &whole, &decided, 0..usize::MAX, None, plan);
            let mut run = HighsRun::new(&s.lp, &s.integer_cols, false, 0.0, 1, control.cancel_flag())?;
            let mut x: Vec<f64> = s.cols.iter().map(|&j| plan[j]).collect();
            x.resize(s.lp.num_vars, 0.0);
            run.start_from(x);
            match run.solve(&s.lp, IMPROVE_SECS.min(left())) {
                Ok(r) => {
                    let mut new = plan.clone();
                    s.cols.iter().zip(&r.x).for_each(|(&j, &v)| new[j] = v);
                    Ok(Some(new))
                }
                Err(OptimizerError::Cancelled) => Err(OptimizerError::Cancelled),
                Err(_) => Ok(None),
            }
        };
        let results: Vec<_> = std::thread::scope(|scope| {
            let runs: Vec<_> = batch.iter().map(|stage| scope.spawn(|| try_stage(stage))).collect();
            runs.into_iter().map(|run| run.join().expect("a stage panicked")).collect()
        });
        let before = cost(plan);
        let mut better: Vec<(f64, Vec<f64>, Stage)> = Vec::new();
        for (stage, result) in batch.into_iter().zip(results) {
            match result?.map(|x| (cost(&x), x)) {
                Some((c, x)) if c < before - least => better.push((c, x, stage)),
                _ => in_vain += 1,
            }
        }
        better.sort_by(|a, b| b.0.total_cmp(&a.0));
        if let Some((_, best, _)) = better.pop() {
            *plan = best;
            in_vain = 0;
        }
        better.into_iter().for_each(|(_, _, stage)| open.push_front(stage));
    }
    Ok(())
}
