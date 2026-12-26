//! The limits as column bounds and rows of the LP.

use crate::schema::SolverConfig;

use super::super::lp::FormulatedLp;
use super::super::objective::objective_coeffs;
use super::super::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R};
use super::edge_flow;

/// Weekly limits (`model.limits`): bounds on single quantities, rows on totals, and a penalized
/// shortfall column per minimum receipt.
pub(in crate::lp_model) fn add_limits(model: &LpModel, cfg: &SolverConfig, lp: &mut FormulatedLp) {
    let limits = &model.limits;
    if limits.is_empty() {
        return;
    }
    let (t_len, tr_base) = (model.t_len, lp.tr_base);
    // Pinned columns keep their value: a limit below a firm quantity has been raised to it.
    let mut cap = |col: usize, limit: f64| {
        let (lo, hi) = lp.bounds[col];
        if lo < hi {
            lp.bounds[col].1 = hi.min(limit);
        }
    };
    for (slot, cells) in [(SLOT_P, &limits.production), (SLOT_E, &limits.order), (SLOT_I, &limits.inventory)] {
        for (&(p, t), &limit) in cells {
            cap(var_idx(p, t, slot, t_len), limit);
        }
    }
    let flow = |e: usize, td: usize| edge_flow(model, tr_base, e, td);
    for (&(e, td), &limit) in &limits.edge {
        let (col, share) = flow(e, td);
        if share > 0.0 {
            cap(col, limit / share);
        }
    }

    for s in &limits.shared {
        for (ship, w) in model.weeks.iter().enumerate() {
            let Some(rhs) = s.cap[ship] else { continue };
            let terms: Vec<(usize, f64)> = s
                .edges
                .iter()
                .filter_map(|&(e, coeff)| Some((e, model.arrival_week(e, ship)?, coeff)))
                .map(|(e, td, coeff)| {
                    let (col, share) = flow(e, td);
                    (col, coeff * share)
                })
                .collect();
            if !terms.is_empty() {
                lp.add_capacity_row(terms, rhs, format!("{} in Week {w}", s.name));
            }
        }
    }

    let receipts = |p: usize, t: usize, sign: f64| {
        let mut terms = vec![(var_idx(p, t, SLOT_P, t_len), sign), (var_idx(p, t, SLOT_R, t_len), sign)];
        if let Some(te) = model.order_week(p, t) {
            terms.push((var_idx(p, te, SLOT_E, t_len), sign));
        }
        terms
    };
    for (p, pair) in model.all_pairs.iter().enumerate() {
        for (t, w) in model.weeks.iter().enumerate() {
            if let Some(max) = limits.receipt.get(&(p, t)) {
                lp.add_capacity_row(
                    receipts(p, t, 1.0),
                    max - model.fixed_receipts(p, t),
                    format!("Receipt Limit at {} ({}) in Week {w}", pair.location, pair.sku),
                );
            }
        }
    }
    if limits.receipt_min.is_empty() {
        return;
    }
    let penalty = objective_coeffs(model, cfg).ss_penalty;
    for (p, &penalty) in penalty.iter().enumerate() {
        for t in 0..t_len {
            let Some(min) = limits.receipt_min.get(&(p, t)) else { continue };
            let mut terms = receipts(p, t, -1.0);
            terms.push((lp.add_col(f64::INFINITY, penalty), -1.0));
            lp.add_ub_row(terms, model.fixed_receipts(p, t) - min);
        }
    }
}

/// `((pair, week), column)`.
type CellCol = ((usize, usize), usize);

/// `lp` with every inventory limit made breakable at a cost of 1 per unit and no other cost: its
/// solution shows which limits cannot be met. Returns the added `((pair, week), column)`.
pub fn relax_inventory_limits(model: &LpModel, lp: &FormulatedLp) -> (FormulatedLp, Vec<CellCol>) {
    let mut lp = lp.clone();
    lp.c.iter_mut().for_each(|c| *c = 0.0);
    let mut cells: Vec<(usize, usize)> = model.limits.inventory.keys().copied().collect();
    cells.sort_unstable();
    let mut cols = Vec::new();
    for (p, t) in cells {
        let inv = var_idx(p, t, SLOT_I, model.t_len);
        lp.bounds[inv].1 = f64::INFINITY;
        let over = lp.add_col(f64::INFINITY, 1.0);
        lp.add_ub_row(vec![(inv, 1.0), (over, -1.0)], model.limits.inventory[&(p, t)]);
        cols.push(((p, t), over));
    }
    (lp, cols)
}
