//! Shelf life of what is made or received during the horizon (`item_locations.shelf_life_weeks`).
//!
//! No lots are tracked. The oldest stock leaves first, so stock at the end of a week can only consist of
//! receipts recent enough to be usable next week: `I[t] <= receipts of the last L-1 weeks + opening stock
//! that is still usable`. What exceeds this is scrapped (`expired_stock: dispose`) or kept at a penalty
//! (`continue`). Shipping or consuming goods starts a new shelf life at the destination or parent item.

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate};

use crate::schema::{ExpiredStock, OptimizeRequestPayload, OptimizerError, SolverConfig};

use super::lp::{FormulatedLp, SparseRow};
use super::objective::ObjectiveCoeffs;
use super::soft::SoftKind;
use super::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R};

#[derive(Debug, Clone)]
pub struct ShelfLife {
    /// Weeks in which a receipt can be used, its own week included.
    pub weeks: usize,
    /// Opening stock that may still be there at the end of each week.
    pub opening: Vec<f64>,
    pub penalty: Option<f64>,
}

impl ShelfLife {
    /// Weeks whose receipts may still be in stock at the end of week `t`.
    pub fn receipt_weeks(&self, t: usize) -> std::ops::Range<usize> {
        (t + 2).saturating_sub(self.weeks)..t + 1
    }

    /// Part of `stock` at the end of week `t` that is too old, given all receipts per week up to `t`.
    pub fn too_old(&self, t: usize, stock: f64, receipts: &[f64]) -> f64 {
        let usable: f64 = self.receipt_weeks(t).map(|r| receipts[r]).sum();
        (stock - usable - self.opening[t]).max(0.0)
    }
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let mut used = req.config.expired_stock != ExpiredStock::default();
    for i in &req.item_locations {
        let at = format!("{}/{}", i.location, i.sku);
        used |= i.shelf_life_weeks.is_some() || i.expired_stock_penalty.is_some();
        if let Some(w) = i.shelf_life_weeks {
            if w < 1 || w <= i.min_remaining_shelf_life_weeks.unwrap_or(0) {
                return err(format!(
                    "item_locations.shelf_life_weeks には、1 以上で min_remaining_shelf_life_weeks より大きい値を指定してください（{at}）。"
                ));
            }
        } else if i.expired_stock_penalty.is_some() {
            return err(format!("item_locations.expired_stock_penalty を使うには shelf_life_weeks が必要です（{at}）。"));
        }
        if i.expired_stock_penalty.is_some_and(|v| !v.is_finite() || v < 0.0) {
            return err(format!("item_locations.expired_stock_penalty には 0 以上の値を指定してください（{at}）。"));
        }
    }
    if used && req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では、計画期間中の有効期限（shelf_life_weeks）を使えません。".into());
    }
    Ok(())
}

/// Read the request's settings into `model.shelf_life`.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    if !req.config.constraints.shelf_life {
        return;
    }
    let date = |s: &str| s.get(..10).and_then(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").ok());
    let mut out = BTreeMap::new();
    for i in &req.item_locations {
        let Some(life) = i.shelf_life_weeks else { continue };
        let key = (i.location.clone(), i.sku.clone());
        let Some(&p) = model.pair_idx_map.get(&key) else { continue };
        let margin = i.min_remaining_shelf_life_weeks.unwrap_or(0).max(0);
        let weeks = (life - margin) as usize;
        let lots: Vec<(NaiveDate, f64)> = req
            .init_lots
            .iter()
            .filter(|l| l.qty > 0.0 && l.location == i.location && l.sku == i.sku)
            .filter_map(|l| Some((date(l.expiry_week.as_deref()?)?, l.qty)))
            .collect();
        let dated: f64 = lots.iter().map(|l| l.1).sum();
        let undated = (model.lookups.init_inv_map.get(&key).copied().unwrap_or(0.0) - dated).max(0.0);
        let opening = (0..model.t_len)
            .map(|t| {
                // Dated lots leave through the FEFO projection in the week they expire.
                let cutoff = date(&model.weeks[t]).map(|w| w + Duration::weeks(margin));
                let usable = lots.iter().filter(|l| cutoff.is_none_or(|c| l.0 > c)).map(|l| l.1).sum::<f64>();
                usable + if t + 2 <= weeks { undated } else { 0.0 }
            })
            .collect();
        out.insert(p, ShelfLife { weeks, opening, penalty: i.expired_stock_penalty });
    }
    model.shelf_life = out;
}

/// Penalty per unit scrapped, or per unit and week kept too long.
pub fn penalty(k: &ObjectiveCoeffs, p: usize, s: &ShelfLife) -> f64 {
    s.penalty.unwrap_or_else(|| if k.supply[p] > 0.0 { k.supply[p] } else { 1.0 }.min(k.ss_cap))
}

/// Receipts of week `r` that the solver decides, as terms of a `<=` row.
fn receipt_cols(model: &LpModel, p: usize, r: usize) -> impl Iterator<Item = (usize, f64)> {
    let t_len = model.t_len;
    let bought = model.order_week(p, r).map(|te| var_idx(p, te, SLOT_E, t_len));
    [var_idx(p, r, SLOT_P, t_len), var_idx(p, r, SLOT_R, t_len)].into_iter().chain(bought).map(|c| (c, -1.0))
}

pub(super) fn add_columns(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    let t_len = model.t_len;
    for (&p, s) in &model.shelf_life {
        let opening = model.lookups.init_inv_map.get(&model.key(p)).copied().unwrap_or(0.0);
        let mut scrapped: Vec<(usize, f64)> = Vec::new();
        let mut lots_expired = 0.0;
        for t in 0..t_len {
            let col = lp.add_soft_col(SoftKind::ShelfLife, f64::INFINITY, penalty(k, p, s), &cfg.cost_weights);
            let mut terms = vec![(var_idx(p, t, SLOT_I, t_len), 1.0)];
            match model.options[p].expired_stock {
                ExpiredStock::Continue => terms.push((col, -1.0)),
                ExpiredStock::Dispose => {
                    lp.eq_rows[p * t_len + t].terms.push((col, -1.0));
                    lp.soft.disposed.insert((p, t), col);
                    // No more is scrapped than has reached its age, so usable stock is not scrapped to
                    // save holding cost.
                    lots_expired += model.projected_expiries.as_ref().map_or(0.0, |e| e[p][t]);
                    scrapped.push((col, 1.0));
                    let mut old = scrapped.clone();
                    let mut rhs = (opening - s.opening[t] - lots_expired).max(0.0);
                    for r in 0..s.receipt_weeks(t).start {
                        rhs += model.fixed_receipts(p, r);
                        old.extend(receipt_cols(model, p, r));
                    }
                    lp.ub_rows.push(SparseRow { terms: old, rhs, bottleneck_desc: None });
                }
            }
            let mut rhs = s.opening[t];
            for r in s.receipt_weeks(t) {
                rhs += model.fixed_receipts(p, r);
                terms.extend(receipt_cols(model, p, r));
            }
            lp.ub_rows.push(SparseRow { terms, rhs, bottleneck_desc: None });
        }
    }
}
