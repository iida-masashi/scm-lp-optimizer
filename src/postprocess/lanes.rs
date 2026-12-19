//! Who supplies a destination's arrivals: the legs a supplier ships on.
//!
//! Single-source and quota destinations take a fixed share of their arrivals from each source
//! (`transport_consumers` multipliers). Dynamic-sourcing destinations let the LP split arrivals
//! over all routes (Network-Design `TR` columns), so their integer shipments are kept per route
//! ("lane") and every draw, clip and report reads them from here.

use std::collections::{HashMap, HashSet};

use crate::graph::supplier_to_consumer_order;
use crate::lp_model::{drawn_weeks, FormulatedLp, LpModel, SLOT_R};

use super::PairWeekKey;

/// Integer shipments per lane of dynamic-sourcing destinations.
#[derive(Debug, Clone, Default)]
pub struct Lanes {
    /// `(transport_edges index, arrival week) -> qty`.
    pub ship: HashMap<(usize, usize), i64>,
    /// Destinations whose arrivals are split per lane.
    pub dynamic_dsts: HashSet<usize>,
    /// First `TR` column (lanes exist only when the LP has them).
    tr_base: usize,
}

/// One draw of a supplier on a destination's arrivals in week `td`.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Leg {
    pub dst: usize,
    pub td: usize,
    pub kind: LegKind,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum LegKind {
    /// A fixed share of the destination's arrivals.
    Share(f64),
    /// A whole lane (index into `transport_edges`).
    Lane(usize),
}

impl Lanes {
    /// Split each dynamic destination's rounded arrivals over its lanes by the LP's `TR` flows
    /// (the single-source winner when the LP moved nothing). Empty in `legacy_openscm_parity`
    /// mode or without `TR` columns, which keeps the winner-only behaviour.
    pub fn build(x: &[f64], lp: Option<&FormulatedLp>, model: &LpModel, legacy: bool, ship_out: &HashMap<PairWeekKey, i64>) -> Self {
        let Some(tr_base) = lp.and_then(|lp| lp.tr_base) else {
            return Self::default();
        };
        if legacy || model.dynamic_transport_edges.is_empty() {
            return Self::default();
        }
        let dynamic_dsts: HashSet<usize> = model.dynamic_transport_edges.iter().map(|e| e.1).collect();
        let mut ship = HashMap::new();
        for &dst in &dynamic_dsts {
            let edges: Vec<usize> = model
                .transport_edges
                .iter()
                .enumerate()
                .filter(|(_, e)| e.1 == dst)
                .map(|(i, _)| i)
                .collect();
            for td in 0..model.t_len {
                let total = *ship_out.get(&(dst, td)).unwrap_or(&0);
                let flows: Vec<f64> = edges
                    .iter()
                    .map(|&e| model.plan_value(x[tr_base + e * model.t_len + td]))
                    .collect();
                let weights = if flows.iter().sum::<f64>() > 0.0 {
                    flows
                } else {
                    edges.iter().map(|&e| winner_mult(model, e)).collect()
                };
                for (&e, q) in edges.iter().zip(split_by_weight(total, &weights)) {
                    ship.insert((e, td), q);
                }
            }
        }
        Self { ship, dynamic_dsts, tr_base }
    }

    /// The legs supplier `p` ships on that are drawn from its balance in week `t`, in a fixed order:
    /// share legs (`transport_consumers` order), then lanes (`transport_edges` order).
    pub(crate) fn legs(&self, model: &LpModel, p: usize, t: usize) -> Vec<Leg> {
        let mut out = Vec::new();
        if let Some(edges) = model.transport_consumers.get(&p) {
            for &(dst, lt, mult) in edges {
                if self.dynamic_dsts.contains(&dst) {
                    continue;
                }
                for td in drawn_weeks(t, lt, model.t_len) {
                    out.push(Leg { dst, td, kind: LegKind::Share(mult) });
                }
            }
        }
        if !self.dynamic_dsts.is_empty() {
            for (e, &(src, dst, lt, _)) in model.transport_edges.iter().enumerate() {
                if src != p || !self.dynamic_dsts.contains(&dst) {
                    continue;
                }
                for td in drawn_weeks(t, lt, model.t_len) {
                    out.push(Leg { dst, td, kind: LegKind::Lane(e) });
                }
            }
        }
        out
    }

    /// Quantity the leg draws from its supplier in the integer plan.
    pub(crate) fn qty(&self, leg: &Leg, ship_out: &HashMap<PairWeekKey, i64>) -> f64 {
        match leg.kind {
            LegKind::Share(m) => m * (*ship_out.get(&(leg.dst, leg.td)).unwrap_or(&0) as f64),
            LegKind::Lane(e) => *self.ship.get(&(e, leg.td)).unwrap_or(&0) as f64,
        }
    }

    /// Rounding change of the leg's draw: integer plan minus LP solution.
    pub(crate) fn delta(&self, leg: &Leg, ship_out: &HashMap<PairWeekKey, i64>, x: &[f64], model: &LpModel) -> f64 {
        match leg.kind {
            LegKind::Share(m) => {
                let ship = *ship_out.get(&(leg.dst, leg.td)).unwrap_or(&0) as f64;
                m * (ship - model.plan_value(x[crate::lp_model::var_idx(leg.dst, leg.td, SLOT_R, model.t_len)]))
            }
            LegKind::Lane(_) => self.qty(leg, ship_out) - self.lp_qty(leg, x, model),
        }
    }

    /// Quantity the leg draws from its supplier in the LP solution.
    pub(crate) fn lp_qty(&self, leg: &Leg, x: &[f64], model: &LpModel) -> f64 {
        let t_len = model.t_len;
        match leg.kind {
            LegKind::Share(m) => m * model.plan_value(x[crate::lp_model::var_idx(leg.dst, leg.td, SLOT_R, t_len)]),
            LegKind::Lane(e) => model.plan_value(x[self.tr_base + e * t_len + leg.td]),
        }
    }

    /// Supplier-to-consumer order (suppliers after consumers, as `supplier_to_consumer_order`)
    /// that also links every lane's source to its destination.
    pub(crate) fn consumer_first_order(&self, model: &LpModel) -> Vec<usize> {
        if self.dynamic_dsts.is_empty() {
            return supplier_to_consumer_order(model.n, &model.bom_consumers, &model.transport_consumers);
        }
        let mut consumers = model.transport_consumers.clone();
        for &(src, dst, lt, _) in &model.transport_edges {
            if self.dynamic_dsts.contains(&dst) {
                let v = consumers.entry(src).or_default();
                if !v.iter().any(|&(d, _, _)| d == dst) {
                    v.push((dst, lt, 0.0));
                }
            }
        }
        supplier_to_consumer_order(model.n, &model.bom_consumers, &consumers)
    }

    /// Supplier `p` ships on at least one leg.
    pub(crate) fn supplies(&self, model: &LpModel, p: usize) -> bool {
        model.transport_consumers.get(&p).map_or(false, |v| !v.is_empty())
            || model
                .transport_edges
                .iter()
                .any(|&(s, d, _, _)| s == p && self.dynamic_dsts.contains(&d))
    }

    /// Lane quantity of route `e` arriving in week `t`, if `e` is a lane.
    pub fn lane_qty(&self, e: usize, t: usize) -> Option<i64> {
        self.ship.get(&(e, t)).copied()
    }
}

/// Multiplier of edge `e` in `transport_consumers` (1 for the single-source winner, else 0).
fn winner_mult(model: &LpModel, e: usize) -> f64 {
    let (src, dst, lt, _) = model.transport_edges[e];
    model
        .transport_consumers
        .get(&src)
        .and_then(|v| v.iter().find(|&&(d, l, _)| d == dst && l == lt))
        .map_or(0.0, |&(_, _, m)| m)
}

/// Split an integer total by non-negative weights; the last weighted part takes the rounding
/// remainder so the parts add up to `total`. All weights 0 -> equal split.
pub(crate) fn split_by_weight(total: i64, weights: &[f64]) -> Vec<i64> {
    let n = weights.len();
    let sum: f64 = weights.iter().sum();
    let w: Vec<f64> = if sum > 1e-9 { weights.to_vec() } else { vec![1.0; n] };
    let sum: f64 = w.iter().sum();
    let last = w.iter().rposition(|&v| v > 0.0).unwrap_or(n.saturating_sub(1));
    let mut out = vec![0i64; n];
    let mut allocated = 0i64;
    for i in 0..n {
        if i == last {
            out[i] = (total - allocated).max(0);
        } else if w[i] > 0.0 {
            out[i] = ((total as f64) * w[i] / sum).round() as i64;
            allocated += out[i];
        }
    }
    out
}
