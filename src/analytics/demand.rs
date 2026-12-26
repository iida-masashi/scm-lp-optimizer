//! Which part of the demand the final plan serves, per segment of [`crate::lp_model::demand`].

use crate::lp_model::cost::shortage_cost_at;
use crate::lp_model::objective::ObjectiveCoeffs;
use crate::lp_model::LpModel;
use crate::schema::{DemandFulfillmentRow, SolverConfig};

use super::round2;

/// One segment of a pair's demand in one week.
#[derive(Debug, Clone, Copy)]
pub struct SegmentWeek {
    pub p: usize,
    pub t: usize,
    /// Index in `demand_model.segments[p]`.
    pub segment: usize,
    pub demand: f64,
    /// Delivered this week, including demand of earlier weeks.
    pub delivered: f64,
    /// Not delivered by week end; backorder items carry it on.
    pub open: f64,
    /// Given up this week because the maximum delay has passed.
    pub lost: f64,
}

/// Open demand of one pair, week by week.
pub(super) struct OpenDemand<'a> {
    model: &'a LpModel,
    k: &'a ObjectiveCoeffs,
    cfg: &'a SolverConfig,
    p: usize,
    /// `(segment, demand week, qty)`.
    open: Vec<(usize, usize, f64)>,
}

impl<'a> OpenDemand<'a> {
    pub fn new(model: &'a LpModel, cfg: &'a SolverConfig, k: &'a ObjectiveCoeffs, p: usize) -> Option<Self> {
        model.demand_model.segments.contains_key(&p).then_some(Self { model, k, cfg, p, open: Vec::new() })
    }

    fn lapses(&self, week: usize, t: usize) -> bool {
        self.model.demand_model.max_delay.get(&self.p).is_some_and(|d| week + d <= t)
    }

    /// Cost of not delivering a unit in week `t`.
    fn cost_of_waiting(&self, segment: usize, week: usize, t: usize) -> f64 {
        let factor = self.model.demand_model.segments[&self.p][segment].factor;
        let waits = self.model.backorder_pairs.contains(&self.p) && !self.lapses(week, t) && t + 1 < self.model.t_len;
        factor * if waits { self.k.backlog[self.p] } else { shortage_cost_at(self.model, self.p, week, self.cfg, self.k.pairs[self.p].shortage) }
    }

    /// Serve week `t` when `unmet` units of the open demand cannot be delivered: strict priorities
    /// first, then whatever is dearest to leave waiting, then the oldest.
    pub fn serve(&mut self, t: usize, unmet: f64, out: &mut Vec<SegmentWeek>) -> (f64, f64) {
        let dm = &self.model.demand_model;
        let segments = &dm.segments[&self.p];
        let first = out.len();
        for (i, s) in segments.iter().enumerate() {
            out.push(SegmentWeek { p: self.p, t, segment: i, demand: s.qty[t], delivered: 0.0, open: 0.0, lost: 0.0 });
            if s.qty[t] > 0.0 {
                self.open.push((i, t, s.qty[t]));
            }
        }
        let mut open = std::mem::take(&mut self.open);
        let rank = |&(i, _, _): &(usize, usize, f64)| if dm.strict { segments[i].priority } else { 0 };
        open.sort_by(|a, b| {
            let cost = |x: &(usize, usize, f64)| self.cost_of_waiting(x.0, x.1, t);
            rank(a).cmp(&rank(b)).then(cost(b).total_cmp(&cost(a))).then(a.1.cmp(&b.1))
        });
        let mut left = (open.iter().map(|o| o.2).sum::<f64>() - unmet).max(0.0);
        let backorder = self.model.backorder_pairs.contains(&self.p);
        for (i, week, qty) in open {
            let served = qty.min(left);
            left -= served;
            let row = &mut out[first + i];
            row.delivered += served;
            let rest = qty - served;
            if rest <= 1e-9 {
                continue;
            }
            if self.lapses(week, t) {
                row.lost += rest;
            } else {
                row.open += rest;
                if backorder {
                    self.open.push((i, week, rest));
                }
            }
        }
        let rows = &out[first..];
        (rows.iter().map(|r| r.open).sum(), rows.iter().map(|r| r.lost).sum())
    }
}

/// The rows of `demand_fulfillment`.
pub fn demand_fulfillment(model: &LpModel, weeks: &[SegmentWeek]) -> Vec<DemandFulfillmentRow> {
    weeks
        .iter()
        .filter(|w| w.demand > 0.0 || w.delivered > 0.0 || w.open > 0.0 || w.lost > 0.0)
        .map(|w| {
            let s = &model.demand_model.segments[&w.p][w.segment];
            let pair = &model.all_pairs[w.p];
            DemandFulfillmentRow {
                location: pair.location.clone(),
                sku: pair.sku.clone(),
                week_start: model.weeks[w.t].clone(),
                demand_class: s.class.clone(),
                above_qty: s.above_qty,
                demand_qty: round2(w.demand),
                delivered_qty: round2(w.delivered),
                shortage_qty: round2(w.open),
                lost_qty: round2(w.lost),
            }
        })
        .collect()
}
