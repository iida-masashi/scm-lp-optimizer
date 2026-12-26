//! Capacity the integer plan uses beyond, or misses to, limits that may be missed at a cost.

use std::collections::HashMap;

use crate::lp_model::soft::{min_usage_at, regular_capacity, units_per_capacity};
use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_P};
use crate::lookups::storage_uom_coeff;
use crate::postprocess::PostprocessOutput;
use crate::schema::{CapacityDeviationRow, DeviationType, SkuPsiDetailRow};

use super::round2;

type LineWeek = (String, String, usize);

pub fn compute_capacity_deviations(
    model: &LpModel,
    lp: &FormulatedLp,
    x: &[f64],
    post: &PostprocessOutput,
    psi: &[SkuPsiDetailRow],
) -> Vec<CapacityDeviationRow> {
    let mut rows = Vec::new();
    let mut push = |kind, loc: &str, line: Option<&str>, t: usize, qty: f64, unit: &str, unit_cost: f64| {
        let qty = round2(qty);
        if qty > 0.0 {
            rows.push(CapacityDeviationRow {
                deviation_type: kind,
                location: loc.to_string(),
                line_id: line.map(str::to_string),
                week_start: model.weeks[t].clone(),
                qty,
                unit: unit.to_string(),
                cost: round2(qty * unit_cost),
            });
        }
    };
    let time_based =
        |loc: &str, line: &str| lp.line_mode.get(&(loc.to_string(), line.to_string())).is_some_and(|m| m.0);
    let line_unit = |loc: &str, line: &str| if time_based(loc, line) { "hours" } else { "quantity" };

    if !model.soft.overtime.is_empty() || !model.soft.min_usage.is_empty() {
        let plan = plan_columns(model, lp, x, post);
        let mut used: Vec<_> = overtime_used(model, lp, x, &plan).into_iter().collect();
        used.sort_by(|a, b| a.0.cmp(&b.0));
        for ((loc, line, t), qty) in used {
            let cost = model.soft.overtime[&(loc.clone(), line.clone())].cost;
            push(DeviationType::Overtime, &loc, Some(&line), t, qty, line_unit(&loc, &line), cost);
        }

        let mut lines: Vec<_> = model.soft.min_usage.iter().collect();
        lines.sort_by(|a, b| a.0.cmp(b.0));
        for (key, m) in lines {
            for t in 0..model.t_len {
                if let Some(&row) = lp.line_row_idx.get(&(key.0.clone(), key.1.clone(), t)) {
                    let min = min_usage_at(model, key, time_based(&key.0, &key.1), t, m);
                    let short = min - row_load(lp, row, &plan.production);
                    push(DeviationType::MinUsageShortfall, &key.0, Some(&key.1), t, short, line_unit(&key.0, &key.1), m.penalty);
                }
            }
        }
    }

    let mut storage: Vec<_> = model.soft.storage.iter().collect();
    storage.sort_by(|a, b| a.0.cmp(b.0));
    for (loc, e) in storage {
        let Some(&cap) = model.lookups.storage_capacity_map.get(loc) else { continue };
        let uom = model.lookups.storage_uom_map.get(loc);
        for t in 0..model.t_len {
            // Rows come pair by pair, week by week.
            let stored: f64 = psi
                .iter()
                .skip(t)
                .step_by(model.t_len)
                .filter(|r| &r.location == loc)
                .map(|r| r.ending_inv * storage_uom_coeff(&r.sku, uom, &model.lookups.uom_factors))
                .sum();
            push(DeviationType::StorageOverflow, loc, None, t, stored - cap, uom.map_or("BASE", |u| u.as_str()), e.cost);
        }
    }
    rows
}

/// The integer plan as values of the columns in the capacity rows (0 for all others).
pub(super) struct PlanColumns {
    /// Production, and its split over alternate lines: the plan has none of its own, so the LP's is
    /// reduced with the final production. What rounding added stays on the primary line up to its
    /// capacity, the rest goes to the alternate lines. With setups, the split is that of the capacity clip.
    pub production: Vec<f64>,
    /// The same with one setup per run (MILP).
    with_setups: Vec<f64>,
}

pub(super) fn plan_columns(model: &LpModel, lp: &FormulatedLp, x: &[f64], post: &PostprocessOutput) -> PlanColumns {
    let t_len = model.t_len;
    let mut production = vec![0.0; lp.num_vars];
    for (&(p, t), &q) in &post.prod_raw {
        let col = if p < model.n { var_idx(p, t, SLOT_P, t_len) } else { model.recipe_col(p, t) };
        production[col] = q as f64;
    }
    if let Some(base) = lp.pa_base {
        for (e, edge) in model.alt_line_edges.iter().enumerate() {
            for t in 0..t_len {
                if let Some(split) = &post.alternate {
                    let (qty, made) = (split.qty.get(&(e, t)).copied().unwrap_or(0.0), split.made[&(edge.p, t)]);
                    if made > 0 {
                        production[base + e * t_len + t] = qty * (standard(model, &production, edge.p, t) / made as f64).min(1.0);
                    }
                    continue;
                }
                let solved = standard(model, x, edge.p, t);
                if solved > model.zero_tol {
                    let col = base + e * t_len + t;
                    production[col] = x[col] * (standard(model, &production, edge.p, t) / solved).min(1.0);
                }
            }
        }
    }
    let mut plan = PlanColumns { with_setups: with_setups(model, lp, post, &production), production };
    move_overload(model, lp, x, &mut plan);
    plan.with_setups = with_setups(model, lp, post, &plan.production);
    plan
}

/// How the final plan uses the lines, besides the quantities per item.
#[derive(Default)]
pub struct LineUse {
    /// Production on alternate lines: `(edge, week) -> qty`, without noise.
    pub alternate: HashMap<(usize, usize), f64>,
    /// Hours of the setup of a maker (`None`), or on the alternate line of an edge, per week.
    pub setup_hours: HashMap<(usize, Option<usize>, usize), f64>,
}

pub fn line_use(model: &LpModel, lp: &FormulatedLp, x: &[f64], post: &PostprocessOutput) -> LineUse {
    let setups = model.setup_times(lp);
    if lp.pa_base.is_none() && setups.is_empty() {
        return LineUse::default();
    }
    let plan = plan_columns(model, lp, x, post);
    let alternate = lp.pa_base.into_iter().flat_map(|base| {
        let cells = (0..model.alt_line_edges.len()).flat_map(|e| (0..model.t_len).map(move |t| (e, t)));
        cells.map(move |(e, t)| ((e, t), base + e * model.t_len + t))
    });
    LineUse {
        alternate: alternate.map(|(cell, col)| (cell, plan.production[col])).filter(|&(_, qty)| qty > 1e-4).collect(),
        setup_hours: setups.iter().filter(|s| plan.with_setups[s.col] > 0.5).map(|s| ((s.maker, s.alternate, s.t), s.hours)).collect(),
    }
}

/// What the standard recipe of `p` makes, given the values of the columns.
fn standard(model: &LpModel, values: &[f64], p: usize, t: usize) -> f64 {
    model.maker_terms(p, t).into_iter().map(|(col, v)| v * values[col]).sum()
}

/// `production` with the setup binaries that it needs.
fn with_setups(model: &LpModel, lp: &FormulatedLp, post: &PostprocessOutput, production: &[f64]) -> Vec<f64> {
    let t_len = model.t_len;
    let mut out = production.to_vec();
    for &(p, t, col) in &lp.setup_cols {
        out[col] = post.runs.starts(model, &post.prod_raw, p, t) as i32 as f64;
    }
    let on_line = |e: usize, t: usize| lp.pa_base.map_or(0.0, |base| production[base + e * t_len + t]);
    for s in &lp.line_setups {
        let qty = match s.alternate {
            Some(e) => on_line(e, s.t),
            None => {
                let edges = model.alt_line_edges.iter().enumerate().filter(|(_, e)| e.p == s.p);
                standard(model, production, s.p, s.t) - edges.map(|(e, _)| on_line(e, s.t)).sum::<f64>()
            }
        };
        out[s.col] = (qty > model.zero_tol) as i32 as f64;
    }
    out
}

/// Move what exceeds a primary line's capacity to the item's alternate lines, as far as they have room.
fn move_overload(model: &LpModel, lp: &FormulatedLp, x: &[f64], plan: &mut PlanColumns) {
    let Some(base) = lp.pa_base else { return };
    let t_len = model.t_len;
    let setups: HashMap<(usize, usize), usize> = lp.line_setups.iter().filter_map(|s| Some(((s.alternate?, s.t), s.col))).collect();
    // Capacity left in a line row, with all the overtime the plan may use.
    let room = |plan: &PlanColumns, key: &LineWeek, row: usize| {
        let overtime = lp.soft.overtime.get(key).filter(|&&c| x[c] > model.zero_tol).map_or(0.0, |&c| lp.bounds[c].1);
        lp.ub_rows[row].rhs + overtime - row_load(lp, row, &plan.with_setups)
    };
    for (e, edge) in model.alt_line_edges.iter().enumerate() {
        let Some(primary) = model.lookups.sku_to_line.get(&(edge.location.clone(), edge.sku.clone())) else {
            continue;
        };
        let siblings: Vec<usize> = (0..model.alt_line_edges.len()).filter(|&i| model.alt_line_edges[i].p == edge.p).collect();
        for t in 0..t_len {
            let from = (edge.location.clone(), primary.clone(), t);
            let to = (edge.location.clone(), edge.alt_line.clone(), t);
            let (Some(&from_row), Some(&to_row)) = (lp.line_row_idx.get(&from), lp.line_row_idx.get(&to)) else {
                continue;
            };
            let col = base + e * t_len + t;
            // Capacity one unit of a column takes on the row, or frees on it.
            let takes_of = |row: usize, col: usize| {
                lp.ub_rows[row].terms.iter().filter(|&&(j, _)| j == col).map(|&(_, v)| v).sum::<f64>().abs()
            };
            let per_unit = |row: usize| takes_of(row, col);
            let over = -room(plan, &from, from_row);
            let (frees, takes) = (per_unit(from_row), per_unit(to_row));
            if over <= model.zero_tol || frees <= 0.0 || takes <= 0.0 {
                continue;
            }
            let moved: f64 = siblings.iter().map(|&i| plan.production[base + i * t_len + t]).sum();
            let on_primary = standard(model, &plan.production, edge.p, t) - moved;
            // The first units need a setup there.
            let new_setup = setups.get(&(e, t)).copied().filter(|&s| plan.with_setups[s] < 0.5);
            let left = room(plan, &to, to_row) - new_setup.map_or(0.0, |s| takes_of(to_row, s));
            let qty = (over / frees).min(on_primary).min(left / takes).max(0.0);
            if let Some(s) = new_setup.filter(|_| qty > model.zero_tol) {
                plan.with_setups[s] = 1.0;
            }
            plan.production[col] += qty;
            plan.with_setups[col] += qty;
        }
    }
}

fn row_load(lp: &FormulatedLp, row: usize, values: &[f64]) -> f64 {
    lp.ub_rows[row].terms.iter().map(|&(col, v)| v * values[col]).sum()
}

/// Overtime per line and week in the line's unit. Only where the LP uses some: elsewhere the plan was
/// kept within the regular capacity.
fn overtime_used(model: &LpModel, lp: &FormulatedLp, x: &[f64], plan: &PlanColumns) -> HashMap<LineWeek, f64> {
    let mut used: HashMap<LineWeek, f64> = HashMap::new();
    let mut open: Vec<(&LineWeek, f64)> =
        lp.soft.overtime.iter().filter(|&(_, &col)| x[col] > model.zero_tol).map(|(k, &col)| (k, lp.bounds[col].1)).collect();
    let line_of = |k: &LineWeek| (k.0.clone(), k.1.clone());
    let units = |k: &LineWeek| {
        let line = line_of(k);
        units_per_capacity(model, &line, lp.line_mode.get(&line).is_some_and(|m| m.0))
    };
    for &(k, max) in &open {
        if let Some(&row) = lp.line_row_idx.get(k) {
            let line = line_of(k);
            let time_based = lp.line_mode.get(&line).is_some_and(|m| m.0);
            let over = row_load(lp, row, &plan.with_setups) - regular_capacity(model, &line, time_based, k.2);
            used.insert(k.clone(), over.clamp(0.0, max));
        }
    }
    // What the location's capacity needs beyond that comes from the cheapest line.
    let cost = |k: &LineWeek| model.soft.overtime[&line_of(k)].cost / units(k).max(1e-9);
    open.sort_by(|a, b| cost(a.0).total_cmp(&cost(b.0)).then_with(|| a.0.cmp(b.0)));
    for ((loc, t), &row) in &lp.location_row_idx {
        let here = open.iter().filter(|(k, _)| &k.0 == loc && k.2 == *t);
        let added: f64 = here.clone().map(|(k, _)| used.get(*k).copied().unwrap_or(0.0) * units(k)).sum();
        let mut over = row_load(lp, row, &plan.production) - lp.ub_rows[row].rhs - added;
        for &(k, max) in here {
            if over <= 0.0 {
                break;
            }
            let has = used.entry(k.clone()).or_insert(0.0);
            let take = (over / units(k).max(1e-9)).min(max - *has).max(0.0);
            *has += take;
            over -= take * units(k);
        }
    }
    used
}
