//! Lines that keep their setup from week to week (`lines.setup_carryover`, MILP).
//!
//! A run of an item starts with a setup and goes on, also through weeks without production, until it ends or
//! another item is set up. Setup cost, setup time and fixed material count once per run; minimum and
//! integer lots apply to its total. Per item and week:
//!   * `Y` (setup starts), `C` (still set up from the week before), `P <= M (C + Y)`;
//!   * the run ends if `D[t] = C[t] + Y[t] - C[t+1]` is 1, and has then made `F[t]`, which leaves the running
//!     total `Q[t] = Q[t-1] + P[t] - F[t]`.
//!
//! Weekly quantities are integers, so that the plan needs no rounding that could break a lot or a capacity.
//!
//! Firm quantities stay feasible: they need a setup state and pay its cost and material, but take no line
//! time for it. A week with several firm items may start all of them (and then no other). They are not
//! counted in the lots, and a run that contains one needs no minimum. Neither does the run that goes on when the
//! horizon starts (`lines.setup_item`).

use std::collections::{HashMap, HashSet};

use crate::milp::{overtime_ub, production_capacity_ub, setup_time_coeff};
use crate::schema::{ModelWarning, OptimizeRequestPayload, OptimizerError, ProductionLineRow};

use super::discrete::is_milp;
use super::lp::{CarryCols, FormulatedLp};
use super::{var_idx, LpModel, SLOT_P};

#[derive(Debug, Clone, Default)]
pub struct Carryover {
    pub lines: Vec<CarryLine>,
    pairs: HashSet<usize>,
}

#[derive(Debug, Clone)]
pub struct CarryLine {
    pub location: String,
    pub line: String,
    /// Items made on the line.
    pub pairs: Vec<usize>,
    /// The one that the line is set up for when the horizon starts.
    set_up: Option<usize>,
}

/// `(location, item)` made on a line with the setting.
pub(super) fn carried_items(req: &OptimizeRequestPayload) -> HashSet<(&str, &str)> {
    if !is_milp(req) {
        return HashSet::new();
    }
    let lines: HashSet<(&str, &str)> =
        req.lines.iter().filter(|l| l.setup_carryover).map(|l| (l.location.as_str(), l.line_id.as_str())).collect();
    // As for every other use, the last line named in `bom` is the item's line.
    let line_of: HashMap<(&str, &str), &str> = req
        .bom
        .iter()
        .filter_map(|r| Some(((r.target_location.as_str(), r.parent_sku.as_str()), r.line_id.as_deref()?)))
        .filter(|(_, line)| !line.is_empty())
        .collect();
    line_of.into_iter().filter(|(item, line)| lines.contains(&(item.0, *line))).map(|(item, _)| item).collect()
}

/// Item that the line is set up for when the horizon starts.
pub(super) fn setup_item(line: &ProductionLineRow) -> Option<&str> {
    line.setup_item.as_deref().map(str::trim).filter(|s| !s.is_empty())
}

/// Find the lines and their items. Runs before anything asks for the lots of a week.
pub(super) fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    if !is_milp(req) {
        return Ok(());
    }
    let mut out = Carryover::default();
    let mut seen = HashSet::new();
    for l in req.lines.iter().filter(|l| l.setup_carryover && seen.insert((&l.location, &l.line_id))) {
        let on_line = |p: &usize| {
            let pair = &model.all_pairs[*p];
            pair.can_produce && pair.location == l.location && model.lookups.sku_to_line.get(&model.key(*p)) == Some(&l.line_id)
        };
        let pairs: Vec<usize> = (0..model.n).filter(on_line).collect();
        let second = |e: &&super::AltLineEdge| pairs.contains(&e.p) || (e.location == l.location && e.alt_line == l.line_id);
        if let Some(e) = model.alt_line_edges.iter().find(second) {
            return Err(OptimizerError::InvalidInput(format!(
                "段取りを引き継ぐライン（lines.setup_carryover）の品目は、代替ライン（line_eligibility）と併用できません（{}/{}、ライン {}）。",
                e.location, e.sku, l.line_id
            )));
        }
        let item = setup_item(l);
        let set_up = pairs.iter().copied().find(|&p| Some(model.all_pairs[p].sku.as_str()) == item);
        if let (Some(sku), None) = (item, set_up) {
            model.warnings.push(ModelWarning {
                code: "setup_item_not_on_line".to_string(),
                location: Some(l.location.clone()),
                sku: Some(sku.to_string()),
                week: None,
                message: format!("期首の段取り品目（setup_item）はライン {} で生産する品目にありません。どの品目にも最初の段取りを計上しました。", l.line_id),
            });
        }
        out.pairs.extend(&pairs);
        out.lines.push(CarryLine { location: l.location.clone(), line: l.line_id.clone(), pairs, set_up });
    }
    model.carryover = out;
    Ok(())
}

impl LpModel {
    /// Production of `p` in week `t` belongs to a run that can go on over several weeks.
    pub fn carries_setup(&self, p: usize, t: usize) -> bool {
        t < self.discrete.setups && self.carryover.pairs.contains(&p)
    }
}

/// What a plan can make, buy or ship of `p` beyond what is needed: one more lot, and firm quantities. Zero
/// without lines that carry their setup over, where [`crate::milp::compute_milp_pair_ub`] is used per week only.
pub fn supply_beyond_need(model: &LpModel, p: usize) -> f64 {
    if model.carryover.lines.is_empty() {
        return 0.0;
    }
    let key = model.key(p);
    let of = |map: &HashMap<(String, String), (i64, i64)>| map.get(&key).copied().unwrap_or((0, 1));
    let lk = &model.lookups;
    let mut lots = vec![of(&lk.production_lot_map), of(&lk.shipping_lot_map), of(&lk.procurement_lot_map)];
    lots.extend(model.edge_index.into[p].iter().map(|&e| model.edge_routes[e].lots));
    let lots: i64 = lots.into_iter().map(|(min, lot)| min.max(lot).max(1) + lot.max(1)).sum();
    let firm: i64 = (0..model.t_len)
        .filter_map(|t| model.fact(p, t).map(|r| (t, r)))
        .map(|(t, r)| {
            let made = if model.protected_p.contains(&(p, t)) { r.production_qty } else { 0 };
            made + if model.is_protected(p, t, true) { r.replenishment_qty } else { 0 }
        })
        .sum();
    lots as f64 + firm as f64
}

/// A cell of an item on the line.
#[derive(Clone, Copy, PartialEq)]
enum Cell {
    /// Nothing can be made.
    Closed,
    Firm,
    Free,
}

/// Add the setup states of all lines with the setting. Returns `(week, group, column)` of the integer columns;
/// a line is one group, named after its first item.
pub fn add_columns(model: &LpModel, lp: &mut FormulatedLp, horizon_ub: &[f64]) -> Vec<(usize, usize, usize)> {
    let weeks = model.t_len.min(model.discrete.setups);
    let mut integers = Vec::new();
    if weeks == 0 {
        return integers;
    }
    for line in &model.carryover.lines {
        let cells: Vec<Vec<Cell>> = line.pairs.iter().map(|&p| (0..weeks).map(|t| cell(model, lp, p, t)).collect()).collect();
        let first = lp.carryover.len();
        for (&p, cells) in line.pairs.iter().zip(&cells) {
            let cols = add_states(model, lp, p, cells, weeks, line.set_up == Some(p));
            let ended = add_run(model, lp, &cols, cells, horizon_ub[p].max(1.0), line.set_up == Some(p));
            let made = (0..weeks).map(|t| (t, var_idx(p, t, SLOT_P, model.t_len)));
            let states = cols.start.iter().copied().enumerate().chain(cols.carried.iter().copied().enumerate());
            // Whether a run ends in a week depends on the state of the next one.
            let ended = ended.into_iter().map(|(t, z)| (t + 1, z));
            integers.extend(states.chain(made).chain(ended).map(|(t, j)| (t.min(weeks - 1), line.pairs[0], j)));
            add_setup_time(model, lp, line, &cols, cells);
            lp.carryover.push(cols);
        }
        let items = lp.carryover[first..].to_vec();
        for t in 0..weeks {
            let firm: Vec<bool> = cells.iter().map(|c| c[t] == Cell::Firm).collect();
            add_line_rows(lp, &items, &firm, t);
        }
    }
    integers
}

fn cell(model: &LpModel, lp: &FormulatedLp, p: usize, t: usize) -> Cell {
    let (lo, hi) = lp.bounds[var_idx(p, t, SLOT_P, model.t_len)];
    if hi <= 0.0 {
        Cell::Closed
    } else if model.protected_p.contains(&(p, t)) || lo >= hi {
        Cell::Firm
    } else {
        Cell::Free
    }
}

/// `Y` and `C` of one item, and `0 <= D <= 1`.
fn add_states(model: &LpModel, lp: &mut FormulatedLp, p: usize, cells: &[Cell], weeks: usize, set_up: bool) -> CarryCols {
    let cost = model.setup_cost(p) * lp.setup_weight;
    let start: Vec<usize> =
        cells.iter().map(|&c| lp.add_col(if c == Cell::Closed { 0.0 } else { 1.0 }, cost)).collect();
    // The state ends with the weeks that are planned with setups.
    let carried: Vec<usize> =
        (0..=weeks).map(|t| lp.add_col(if t == 0 || t == weeks { 0.0 } else { 1.0 }, 0.0)).collect();
    if set_up {
        lp.bounds[carried[0]] = (1.0, 1.0);
    }
    for t in 0..weeks {
        lp.setup_cols.push((p, t, start[t]));
        lp.add_ub_row(vec![(carried[t + 1], 1.0), (carried[t], -1.0), (start[t], -1.0)], 0.0);
        // Nobody sets up what is set up; this also keeps two runs of an item out of one week.
        lp.add_ub_row(vec![(carried[t], 1.0), (start[t], 1.0)], 1.0);
    }
    CarryCols { p, start, carried }
}

/// Production needs a setup state, and the quantity of a run its lots. Returns the integer columns
/// with the week that a run ends in.
fn add_run(model: &LpModel, lp: &mut FormulatedLp, cols: &CarryCols, cells: &[Cell], horizon_ub: f64, set_up: bool) -> Vec<(usize, usize)> {
    let p = cols.p;
    let weeks = cells.len();
    let made = |t: usize| var_idx(p, t, SLOT_P, model.t_len);
    let mut most = Vec::with_capacity(weeks);
    for (t, &cell) in cells.iter().enumerate() {
        let hi = lp.bounds[made(t)].1;
        let week = match cell {
            Cell::Closed => 0.0,
            Cell::Firm => hi,
            Cell::Free => {
                let cap = production_capacity_ub(model, &lp.line_mode, p, t).map(|cap| cap + overtime_ub(model, lp, p, t));
                hi.min(horizon_ub).min(cap.unwrap_or(f64::INFINITY))
            }
        };
        if cell != Cell::Closed {
            lp.add_ub_row(vec![(made(t), 1.0), (cols.carried[t], -week), (cols.start[t], -week)], 0.0);
        }
        most.push(if cell == Cell::Free { week } else { 0.0 });
    }

    let material = model.bom_fixed.iter().any(|(c, f)| f.iter().zip(&model.bom_consumers[c]).any(|(&q, e)| q > 0.0 && e.0 == p));
    let lots = |t: usize| model.run_lots(p, t);
    let mut integers = Vec::new();
    if (0..weeks).all(|t| lots(t).0 <= 1 && lots(t).1 <= 1) && !material {
        return integers;
    }
    // Free quantity of the run that is still open at the end of the week before.
    let mut open: Option<usize> = None;
    let mut total: f64 = 0.0;
    // First week in which a setup needs the minimum, once there is a run without: one with a firm quantity, or
    // the one going on when the horizon starts, as what it has made before is not known.
    let mut minimum_from = set_up.then_some(0);
    for t in 0..weeks {
        total += most[t];
        // Most a run can have made; firm quantities are not in it.
        let run = total.min(horizon_ub);
        if cells[t] == Cell::Firm {
            minimum_from = Some(t + 1);
        }
        let (min, lot) = lots(t);
        // Quantity of the run that ends this week: whole lots, else any.
        let (ended, unit) = if lot > 1 {
            let z = lp.add_col((run / lot as f64).floor(), 0.0);
            integers.push((t, z));
            (z, lot as f64)
        } else {
            (lp.add_col(run, 0.0), 1.0)
        };
        let (c, y, next) = (cols.carried[t], cols.start[t], cols.carried[t + 1]);
        lp.add_ub_row(vec![(ended, unit), (c, -run), (y, -run), (next, run)], 0.0);
        // No run without production, which would only throw material away.
        let min = min.max(1) as f64;
        let mut at_least = |extra: Option<usize>| {
            let mut terms = vec![(ended, -unit), (c, min), (y, min), (next, -min)];
            terms.extend(extra.map(|s| (cols.start[s], min)));
            lp.add_ub_row(terms, if extra.is_some() { min } else { 0.0 });
        };
        match minimum_from {
            None => at_least(None),
            Some(from) => (from..=t).for_each(|s| at_least(Some(s))),
        }
        let left = lp.add_col(run, 0.0);
        let mut terms = vec![(left, 1.0), (made(t), -1.0), (ended, unit)];
        if cells[t] == Cell::Firm {
            terms.remove(1);
        }
        terms.extend(open.map(|q| (q, -1.0)));
        lp.add_eq_row(terms, 0.0);
        lp.add_ub_row(vec![(left, 1.0), (next, -run)], 0.0);
        open = Some(left);
    }
    integers
}

/// Capacity one setup of `p` takes from its line, in the unit of the line's capacity row.
pub(crate) fn setup_capacity(model: &LpModel, line_mode: &HashMap<(String, String), (bool, f64, f64)>, line: &CarryLine, p: usize) -> f64 {
    let time = model.lookups.setup_time_map.get(&model.key(p)).copied().unwrap_or(0.0);
    setup_time_coeff(line_mode.get(&(line.location.clone(), line.line.clone())).copied(), time)
}

fn add_setup_time(model: &LpModel, lp: &mut FormulatedLp, line: &CarryLine, cols: &CarryCols, cells: &[Cell]) {
    let takes = setup_capacity(model, &lp.line_mode, line, cols.p);
    for t in (0..cells.len()).filter(|&t| takes > 0.0 && cells[t] == Cell::Free) {
        if let Some(&row) = lp.line_row_idx.get(&(line.location.clone(), line.line.clone(), t)) {
            lp.ub_rows[row].terms.push((cols.start[t], takes));
        }
    }
}

/// One setup per week, and one item that the line is set up for at its end.
fn add_line_rows(lp: &mut FormulatedLp, items: &[CarryCols], firm: &[bool], t: usize) {
    if items.len() < 2 {
        return;
    }
    let starts = |of: &dyn Fn(usize) -> bool| -> Vec<(usize, f64)> {
        items.iter().enumerate().filter(|(i, _)| of(*i)).map(|(_, x)| (x.start[t], 1.0)).collect()
    };
    let firm_items: Vec<usize> = (0..items.len()).filter(|&i| firm[i]).collect();
    if firm_items.len() < 2 {
        lp.add_ub_row(starts(&|_| true), 1.0);
    } else {
        for &f in &firm_items {
            lp.add_ub_row(starts(&|i| i == f || !firm[i]), 1.0);
        }
    }
    lp.add_ub_row(items.iter().map(|x| (x.carried[t + 1], 1.0)).collect(), 1.0);
    for (i, x) in items.iter().enumerate() {
        if firm_items.len() < 2 {
            let mut terms = starts(&|q| q != i);
            terms.push((x.carried[t + 1], 1.0));
            lp.add_ub_row(terms, 1.0);
        } else {
            // Of several items set up in the week, the last one can stay.
            for other in items.iter().enumerate().filter(|(q, _)| *q != i).map(|(_, o)| o) {
                lp.add_ub_row(vec![(x.carried[t + 1], 1.0), (other.start[t], 1.0), (x.start[t], -1.0)], 1.0);
            }
        }
    }
}
