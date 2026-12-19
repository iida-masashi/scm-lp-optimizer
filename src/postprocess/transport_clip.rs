//! PMU-9b: a source cannot ship (or feed a BOM parent) more than it has
//! (`solver_base._clip_transport_to_supply`).

use std::collections::HashMap;

use crate::graph::supplier_to_consumer_order;
use crate::lp_model::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R};
use crate::schema::ModelWarning;

use super::PairWeekKey;

/// Integer plan quantities being clipped, plus the LP solution they were rounded from.
struct ClipState<'a> {
    model: &'a LpModel,
    x: &'a [f64],
    prod_raw: &'a mut HashMap<PairWeekKey, i64>,
    replen_out: &'a mut HashMap<PairWeekKey, i64>,
    ship_out: &'a mut HashMap<PairWeekKey, i64>,
}

impl ClipState<'_> {
    /// A deficit at or below this is solver noise, not a real shortfall (never below openSCM's 1e-6).
    fn deficit_tol(&self) -> f64 {
        self.model.zero_tol.max(1e-6)
    }

    fn lp(&self, p: usize, t: usize, slot: usize) -> f64 {
        self.model.plan_value(self.x[var_idx(p, t, slot, self.model.t_len)])
    }
    fn prod(&self, p: usize, t: usize) -> i64 {
        *self.prod_raw.get(&(p, t)).unwrap_or(&0)
    }
    fn ship(&self, p: usize, t: usize) -> i64 {
        *self.ship_out.get(&(p, t)).unwrap_or(&0)
    }

    /// Firmed receipts (fence / `is_fixed` / firm purchase) must never be cut.
    fn receipt_is_firm(&self, p: usize, t: usize) -> bool {
        self.model.protected_r.contains(&(p, t)) || self.model.firm_purchase.contains_key(&(p, t))
    }

    /// Change in supplier `p`'s week-`t` balance caused by rounding: its own supply minus what
    /// BOM parents and transport destinations draw on it, each relative to the LP solution.
    fn rounding_delta(&self, p: usize, t: usize, legs: &[(usize, usize, f64)]) -> f64 {
        let p_disc = self.prod(p, t) as f64;
        let s_disc = self.ship(p, t) as f64;
        let r_disc = *self.replen_out.get(&(p, t)).unwrap_or(&0) as f64;

        let mut d_supply = (p_disc - self.lp(p, t, SLOT_P)) + (s_disc - self.lp(p, t, SLOT_R));
        d_supply += r_disc - s_disc;
        if let Some(te) = self.model.order_week(p, t) {
            d_supply -= self.lp(p, te, SLOT_E);
        }

        let mut d_bom = 0.0;
        for (parent_p, tp, bom_qty) in self.model.bom_draws(p, t) {
            d_bom += bom_qty * (self.prod(parent_p, tp) as f64 - self.lp(parent_p, tp, SLOT_P));
        }

        let d_out: f64 = legs
            .iter()
            .map(|&(dst_p, td, mult)| mult * (self.ship(dst_p, td) as f64 - self.lp(dst_p, td, SLOT_R)))
            .sum();

        d_supply - d_bom - d_out
    }

    /// Cut shipments drawing on the source, largest first, down to whole shipping lots.
    /// Returns the deficit left and adds what was recovered to `cum`.
    fn cut_shipments(&mut self, legs: &[(usize, usize, f64)], mut deficit: f64, cum: &mut f64) -> f64 {
        let mut sorted_legs = legs.to_vec();
        sorted_legs.sort_by(|a, b| self.ship(b.0, b.1).cmp(&self.ship(a.0, a.1)));
        for (dst_p, td, mult) in sorted_legs {
            if deficit <= self.deficit_tol() {
                break;
            }
            if self.receipt_is_firm(dst_p, td) {
                continue;
            }
            let shipped = self.ship(dst_p, td);
            if shipped <= 0 || mult <= 0.0 {
                continue;
            }
            let (s_min, s_lot) = self.model.shipping_lots(dst_p);
            let keep = round_down_to_lot(shipped as f64 - deficit / mult, s_min, s_lot);
            let cut = shipped - keep;
            self.ship_out.insert((dst_p, td), keep);
            if let Some(r_val) = self.replen_out.get_mut(&(dst_p, td)) {
                *r_val -= cut;
            }
            deficit -= (cut as f64) * mult;
            *cum += (cut as f64) * mult;
        }
        deficit
    }

    /// Cut BOM parents drawing on supplier `p` in week `t` (never a firmed parent cell), those with
    /// the largest rounding excess first. Returns the deficit left and adds the recovery to `cum`.
    fn cut_bom_parents(&mut self, p: usize, t: usize, mut deficit: f64, cum: &mut f64) -> f64 {
        let mut bom_legs = self.model.bom_draws(p, t);
        let excess = |s: &Self, pp: usize, tp: usize| s.prod(pp, tp) as f64 - s.lp(pp, tp, SLOT_P);
        bom_legs.sort_by(|a, b| {
            excess(self, b.0, b.1)
                .partial_cmp(&excess(self, a.0, a.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (parent_p, tp, qty) in bom_legs {
            if deficit <= self.deficit_tol() {
                break;
            }
            let made = self.prod(parent_p, tp);
            if made <= 0 || qty <= 0.0 || self.model.protected_p.contains(&(parent_p, tp)) {
                continue;
            }
            let (moq, lot) = self.model.production_lots(parent_p);
            let keep = round_down_to_lot(made as f64 - deficit / qty, moq, lot);
            let cut = made - keep;
            self.prod_raw.insert((parent_p, tp), keep);
            deficit -= (cut as f64) * qty;
            *cum += (cut as f64) * qty;
        }
        deficit
    }
}

/// `max(0, raw)` rounded down to whole lots; a remainder below the MOQ becomes 0.
fn round_down_to_lot(raw: f64, moq: i64, lot: i64) -> i64 {
    let lot = lot.max(1);
    let mut keep = (((raw.max(0.0) + 1e-9).floor() as i64) / lot) * lot;
    if keep > 0 && keep < moq {
        keep = 0;
    }
    keep
}

/// Walk suppliers before consumers and, wherever rounding made a source's projected inventory
/// negative, cut what it ships (then the BOM parents it feeds) until the balance is non-negative.
/// A deficit that only firmed draws cause is reported as `firm_draw_exceeds_supply`.
pub fn clip_transport_to_supply(
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &mut HashMap<PairWeekKey, i64>,
    ship_out: &mut HashMap<PairWeekKey, i64>,
    x: &[f64],
    model: &LpModel,
    warnings: &mut Vec<ModelWarning>,
) {
    let mut order = supplier_to_consumer_order(model.n, &model.bom_consumers, &model.transport_consumers);
    order.reverse();
    let mut st = ClipState { model, x, prod_raw, replen_out, ship_out };

    for p in order {
        let has_drains = model.transport_consumers.get(&p).map_or(false, |v| !v.is_empty());
        let has_bom = model.bom_consumers.get(&p).map_or(false, |v| !v.is_empty());
        if !has_drains && !has_bom {
            continue;
        }
        let mut cum = 0.0;
        for t in 0..model.t_len {
            let legs = model.transport_draws(p, t);
            cum += st.rounding_delta(p, t, &legs);
            let mut deficit = -(st.lp(p, t, SLOT_I) + cum);
            let tol = st.deficit_tol();
            if deficit <= tol {
                continue;
            }
            deficit = st.cut_shipments(&legs, deficit, &mut cum);
            if deficit > tol {
                deficit = st.cut_bom_parents(p, t, deficit, &mut cum);
            }
            if deficit > tol {
                let pair = &model.all_pairs[p];
                warnings.push(ModelWarning {
                    code: "firm_draw_exceeds_supply".to_string(),
                    location: Some(pair.location.clone()),
                    sku: Some(pair.sku.clone()),
                    week: Some(model.weeks[t].clone()),
                    message: format!(
                        "確定済みの引当が供給を {:.1} 超過しています: {}/{} {}",
                        deficit, pair.location, pair.sku, model.weeks[t]
                    ),
                });
                cum += deficit;
            }
        }
    }
}
