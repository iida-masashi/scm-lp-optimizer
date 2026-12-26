//! PMU-9b: a source cannot ship (or feed a BOM parent) more than it has
//! (`solver_base._clip_transport_to_supply`).

use std::cmp::Reverse;
use std::collections::HashMap;

use crate::lookups::round_down_to_lot;
use crate::lp_model::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R, ZERO_TOL};
use crate::schema::ModelWarning;

use super::lanes::{Leg, LegKind, Lanes};
use super::makers::{made, set_made};
use super::{PairWeekKey, Runs};

/// Integer plan quantities being clipped, plus the LP solution they were rounded from.
struct ClipState<'a> {
    model: &'a LpModel,
    x: &'a [f64],
    prod_raw: &'a mut HashMap<PairWeekKey, i64>,
    replen_out: &'a mut HashMap<PairWeekKey, i64>,
    ship_out: &'a mut HashMap<PairWeekKey, i64>,
    lanes: &'a mut Lanes,
    runs: &'a Runs,
    /// `config.deployment_rule` shares out what is scarce.
    fair: bool,
}

impl ClipState<'_> {
    /// A deficit at or below this is solver noise, not a real shortfall (never below openSCM's 1e-6).
    fn deficit_tol(&self) -> f64 {
        self.model.zero_tol.max(1e-6)
    }

    /// Slack when flooring the quantity to keep, so a deficit that exceeds whole units only by
    /// noise (1.0000002) costs one unit, not two (openSCM's 1e-9 in legacy mode).
    fn floor_slack(&self) -> f64 {
        if self.model.zero_tol > ZERO_TOL {
            self.model.zero_tol
        } else {
            1e-9
        }
    }

    fn lp(&self, p: usize, t: usize, slot: usize) -> f64 {
        self.model.plan_value(self.x[var_idx(p, t, slot, self.model.t_len)])
    }
    fn prod(&self, p: usize, t: usize) -> i64 {
        *self.prod_raw.get(&(p, t)).unwrap_or(&0)
    }
    /// Quantity of maker `m`, and in the LP solution.
    fn made(&self, m: usize, t: usize) -> i64 {
        made(self.model, self.prod_raw, m, t)
    }
    fn lp_made(&self, m: usize, t: usize) -> f64 {
        self.model.maker_value(self.x, m, t)
    }
    fn ship(&self, p: usize, t: usize) -> i64 {
        *self.ship_out.get(&(p, t)).unwrap_or(&0)
    }

    /// Integer quantity on the leg: the destination's arrivals for a share leg, the lane for a lane.
    fn leg_shipped(&self, leg: &Leg) -> i64 {
        match leg.kind {
            LegKind::Share(_) => self.ship(leg.dst, leg.td),
            LegKind::Lane(e) => self.lanes.lane_qty(e, leg.td).unwrap_or(0),
        }
    }

    /// Firmed receipts (fence / `is_fixed` / firm purchase) must never be cut.
    fn receipt_is_firm(&self, p: usize, t: usize) -> bool {
        self.model.protected_r.contains(&(p, t)) || self.model.firm_purchase.contains_key(&(p, t))
    }

    /// Change in supplier `p`'s week-`t` balance caused by rounding: its own supply minus what
    /// BOM parents and transport destinations draw on it, each relative to the LP solution.
    fn rounding_delta(&self, p: usize, t: usize, legs: &[Leg]) -> f64 {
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
            d_bom += bom_qty * (self.made(parent_p, tp) as f64 - self.lp_made(parent_p, tp));
        }
        for (parent_p, tp, qty) in self.model.bom_fixed_draws(p, t) {
            let used = |runs: bool| if runs { qty } else { 0.0 };
            let planned = self.runs.planned_start(parent_p, tp).unwrap_or_else(|| self.lp_made(parent_p, tp) > 0.0);
            d_bom += used(self.runs.starts(self.model, self.prod_raw, parent_p, tp)) - used(planned);
        }

        let d_out: f64 = legs.iter().map(|leg| self.lanes.delta(leg, self.ship_out, self.x, self.model)).sum();

        d_supply - d_bom - d_out
    }

    /// Cut shipments drawing on the source, largest first, down to whole shipping lots. With demand
    /// classes the largest rounding excess comes first, so that the LP's priorities survive.
    /// Returns the deficit left and adds what was recovered to `cum`.
    fn cut_shipments(&mut self, legs: &[Leg], mut deficit: f64, cum: &mut f64) -> f64 {
        let mut sorted_legs = legs.to_vec();
        if self.model.demand_model.segments.is_empty() && !self.fair {
            sorted_legs.sort_by_key(|leg| Reverse(self.leg_shipped(leg)));
        } else {
            let excess = |leg: &Leg| self.lanes.delta(leg, self.ship_out, self.x, self.model);
            sorted_legs.sort_by(|a, b| excess(b).total_cmp(&excess(a)));
        }
        // With a sharing rule, first take back only what rounding added to each destination.
        let passes = if self.fair { vec![true, false] } else { vec![false] };
        for (only_rounding, leg) in passes.into_iter().flat_map(|r| sorted_legs.iter().map(move |&l| (r, l))) {
            if deficit <= self.deficit_tol() {
                break;
            }
            let (dst_p, td) = (leg.dst, leg.td);
            if self.receipt_is_firm(dst_p, td) {
                continue;
            }
            let shipped = self.leg_shipped(&leg);
            let mult = match leg.kind {
                LegKind::Share(m) => m,
                LegKind::Lane(_) => 1.0,
            };
            if shipped <= 0 || mult <= 0.0 {
                continue;
            }
            let (s_min, s_lot) = match leg.kind {
                LegKind::Share(_) => self.model.shipping_lots(dst_p, td),
                LegKind::Lane(e) => self.model.route_lots(e, td),
            };
            let mut target = shipped as f64 - deficit / mult;
            if only_rounding {
                let planned = shipped as f64 - self.lanes.delta(&leg, self.ship_out, self.x, self.model) / mult;
                target = target.max(planned);
            }
            let keep = round_down_to_lot(target, s_min, s_lot, self.floor_slack()).min(shipped);
            let cut = shipped - keep;
            match leg.kind {
                LegKind::Share(_) => {
                    self.ship_out.insert((dst_p, td), keep);
                }
                LegKind::Lane(e) => {
                    self.lanes.ship.insert((e, td), keep);
                    *self.ship_out.entry((dst_p, td)).or_insert(0) -= cut;
                }
            }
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
        let excess = |s: &Self, pp: usize, tp: usize| s.made(pp, tp) as f64 - s.lp_made(pp, tp);
        bom_legs.sort_by(|a, b| {
            excess(self, b.0, b.1)
                .partial_cmp(&excess(self, a.0, a.1))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        for (parent_p, tp, qty) in bom_legs {
            if deficit <= self.deficit_tol() {
                break;
            }
            let made = self.made(parent_p, tp);
            if made <= 0 || qty <= 0.0 || self.model.production_is_firm(parent_p, tp) {
                continue;
            }
            let (moq, lot) = self.model.production_lots(parent_p, tp);
            let keep = round_down_to_lot(made as f64 - deficit / qty, moq, lot, self.floor_slack());
            let cut = made - keep;
            let mut fixed = self.model.bom_fixed_draws(p, t);
            fixed.retain(|f| f.0 == parent_p && self.runs.starts(self.model, self.prod_raw, f.0, f.1));
            set_made(self.model, self.prod_raw, parent_p, tp, keep);
            fixed.retain(|f| !self.runs.starts(self.model, self.prod_raw, f.0, f.1));
            let mut freed = (cut as f64) * qty;
            if keep == 0 {
                freed += fixed.iter().map(|f| f.2).sum::<f64>();
            }
            deficit -= freed;
            *cum += freed;
        }
        deficit
    }
}

/// Walk suppliers before consumers and, wherever rounding made a source's projected inventory
/// negative, cut what it ships (then the BOM parents it feeds) until the balance is non-negative.
/// A deficit that only firmed draws cause is reported as `firm_draw_exceeds_supply`.
#[allow(clippy::too_many_arguments)]
pub fn clip_transport_to_supply(
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &mut HashMap<PairWeekKey, i64>,
    ship_out: &mut HashMap<PairWeekKey, i64>,
    lanes: &mut Lanes,
    runs: &Runs,
    x: &[f64],
    model: &LpModel,
    warnings: &mut Vec<ModelWarning>,
) {
    let mut order = lanes.consumer_first_order(model);
    order.reverse();
    let fair = model.freeze.fair;
    let mut st = ClipState { model, x, prod_raw, replen_out, ship_out, lanes, runs, fair };

    for p in order {
        let has_drains = st.lanes.supplies(model, p);
        let has_bom = model.bom_consumers.get(&p).is_some_and(|v| !v.is_empty()) || model.recipe_uses(p).next().is_some();
        if (!has_drains && !has_bom) || model.freeze.unlimited.contains(&p) {
            continue;
        }
        let mut cum = 0.0;
        for t in 0..model.t_len {
            let legs = st.lanes.legs(model, p, t);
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
