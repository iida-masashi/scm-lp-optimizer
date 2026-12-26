//! Who supplies a destination's arrivals: the legs a supplier ships on.
//!
//! A single-source destination takes all its arrivals from one source (`transport_consumers`).
//! Where several routes ship to a destination, the integer shipments are kept per route ("lane")
//! and every draw, clip and report reads them from here: dynamic-sourcing destinations (the LP
//! splits arrivals over all routes, Network-Design `TR` columns) and quota destinations with a
//! shipping lot, minimum or limit. Other quota destinations draw fixed shares of the arrivals.

use std::collections::{HashMap, HashSet};

use crate::graph::supplier_to_consumer_order;
use crate::lookups::{apply_lot_sizing, round_down_to_lot};
use crate::lp_model::{FormulatedLp, LpModel, SLOT_R};

use super::PairWeekKey;

/// Integer shipments per lane of the destinations that are planned per route.
#[derive(Debug, Clone, Default)]
pub struct Lanes {
    /// `(transport_edges index, arrival week) -> qty`.
    pub ship: HashMap<(usize, usize), i64>,
    /// Destinations whose arrivals are split per lane.
    pub lane_dsts: HashSet<usize>,
    /// First `TR` column, if the LP has them.
    tr_base: Option<usize>,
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
    /// Split each lane destination's arrivals over its lanes in whole shipping lots of each route
    /// and update the destination totals (`ship_out`, `replen_out`) to the sum of the lanes. Firmed
    /// receipts keep their committed total. Empty in `legacy_openscm_parity` mode, which keeps the
    /// winner-only behaviour.
    pub(super) fn build(
        x: &[f64],
        lp: Option<&FormulatedLp>,
        model: &LpModel,
        ship_out: &mut HashMap<PairWeekKey, i64>,
        replen_out: &mut HashMap<PairWeekKey, i64>,
    ) -> Self {
        if model.legacy {
            return Self::default();
        }
        let tr_base = lp.and_then(|lp| lp.tr_base);
        let mut lane_dsts: HashSet<usize> =
            model
            .quota_dsts
            .iter()
            .copied()
            .filter(|&d| model.has_route_lots(d) || model.limits.on_routes_into(model, d))
            .collect();
        if tr_base.is_some() {
            lane_dsts.extend(model.dynamic_transport_edges.iter().map(|e| e.1));
        }
        let mut lanes = Self { ship: HashMap::new(), lane_dsts, tr_base };
        for &dst in &lanes.lane_dsts {
            let edges = &model.edge_index.into[dst];
            let has_lots = model.has_route_lots(dst);
            let mut owed = vec![0.0; edges.len()];
            for td in 0..model.t_len {
                let total = *ship_out.get(&(dst, td)).unwrap_or(&0);
                let flows: Vec<f64> = edges.iter().map(|&e| lanes.lp_flow(e, td, x, model)).collect();
                let firm = model.protected_r.contains(&(dst, td)) || model.firm_purchase.contains_key(&(dst, td));
                let qtys = if has_lots && !firm {
                    let lots: Vec<(i64, i64)> = edges.iter().map(|&e| model.route_lots(e, td)).collect();
                    round_parts_to_lots(&flows, &lots, &owed, model.zero_tol)
                } else if flows.iter().sum::<f64>() > 0.0 {
                    split_by_weight(total, &flows)
                } else {
                    let shares: Vec<f64> = edges.iter().map(|&e| model.edge_routes[e].mult).collect();
                    split_by_weight(total, &shares)
                };
                let change = qtys.iter().sum::<i64>() - total;
                if change != 0 {
                    *ship_out.entry((dst, td)).or_insert(0) += change;
                    *replen_out.entry((dst, td)).or_insert(0) += change;
                }
                for (o, (f, &q)) in owed.iter_mut().zip(flows.iter().zip(&qtys)) {
                    *o += f - q as f64;
                }
                for (&e, q) in edges.iter().zip(qtys) {
                    lanes.ship.insert((e, td), q);
                }
            }
        }
        lanes
    }

    /// Arrivals on lane `e` in week `td` in the LP solution.
    pub(super) fn lp_flow(&self, e: usize, td: usize, x: &[f64], model: &LpModel) -> f64 {
        let dst = model.transport_edges[e].1;
        match self.tr_base {
            Some(base) if !model.quota_dsts.contains(&dst) => model.plan_value(x[base + e * model.t_len + td]),
            _ => {
                let r = model.plan_value(x[crate::lp_model::var_idx(dst, td, SLOT_R, model.t_len)]);
                model.edge_routes[e].mult * r
            }
        }
    }

    /// The legs supplier `p` ships on that are drawn from its balance in week `t`, in a fixed order:
    /// share legs (`transport_consumers` order), then lanes (`transport_edges` order).
    pub(crate) fn legs(&self, model: &LpModel, p: usize, t: usize) -> Vec<Leg> {
        let mut out = Vec::new();
        if let Some(edges) = model.transport_consumers.get(&p) {
            for &(dst, lt, mult) in edges {
                if self.lane_dsts.contains(&dst) {
                    continue;
                }
                for td in model.arrivals_shipped(p, dst, lt, t) {
                    out.push(Leg { dst, td, kind: LegKind::Share(mult) });
                }
            }
        }
        if !self.lane_dsts.is_empty() {
            for &e in &model.edge_index.from[p] {
                let (src, dst, lt, _) = model.transport_edges[e];
                if !self.lane_dsts.contains(&dst) {
                    continue;
                }
                for td in model.arrivals_shipped(src, dst, lt, t) {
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
        match leg.kind {
            LegKind::Share(m) => {
                m * model.plan_value(x[crate::lp_model::var_idx(leg.dst, leg.td, SLOT_R, model.t_len)])
            }
            LegKind::Lane(e) => self.lp_flow(e, leg.td, x, model),
        }
    }

    /// Supplier-to-consumer order (suppliers after consumers, as `supplier_to_consumer_order`)
    /// that also links every lane's source to its destination.
    pub(crate) fn consumer_first_order(&self, model: &LpModel) -> Vec<usize> {
        if self.lane_dsts.is_empty() {
            return supplier_to_consumer_order(model.n, &model.all_bom_consumers(), &model.transport_consumers);
        }
        let mut consumers = model.transport_consumers.clone();
        for &(src, dst, lt, _) in &model.transport_edges {
            if self.lane_dsts.contains(&dst) {
                let v = consumers.entry(src).or_default();
                if !v.iter().any(|&(d, _, _)| d == dst) {
                    v.push((dst, lt, 0.0));
                }
            }
        }
        supplier_to_consumer_order(model.n, &model.all_bom_consumers(), &consumers)
    }

    /// Supplier `p` ships on at least one leg.
    pub(crate) fn supplies(&self, model: &LpModel, p: usize) -> bool {
        model.transport_consumers.get(&p).is_some_and(|v| !v.is_empty())
            || model.edge_index.from[p].iter().any(|&e| self.lane_dsts.contains(&model.transport_edges[e].1))
    }

    /// Lane quantity of route `e` arriving in week `t`, if `e` is a lane.
    pub fn lane_qty(&self, e: usize, t: usize) -> Option<i64> {
        self.ship.get(&(e, t)).copied()
    }
}

/// Whole-lot shipments per lane (or production per recipe) that together cover the LP quantity: every lane is rounded down,
/// then lanes with a remainder are rounded up until the total is covered, the one furthest behind
/// its LP quantity first. `owed` is what each lane fell behind in earlier weeks, so that shares
/// smaller than a lot alternate between the routes instead of always using the same one.
pub(super) fn round_parts_to_lots(flows: &[f64], lots: &[(i64, i64)], owed: &[f64], tol: f64) -> Vec<i64> {
    let need: f64 = flows.iter().sum();
    let mut out: Vec<i64> =
        flows.iter().zip(lots).map(|(&f, &(moq, lot))| round_down_to_lot(f, moq, lot, tol)).collect();
    while need - out.iter().sum::<i64>() as f64 > tol {
        let short = |i: usize| flows[i] - out[i] as f64;
        let Some(i) = (0..flows.len())
            .filter(|&i| short(i) > tol)
            .max_by(|&a, &b| (short(a) + owed[a]).total_cmp(&(short(b) + owed[b])).then(b.cmp(&a)))
        else {
            break;
        };
        out[i] = apply_lot_sizing(flows[i], lots[i].0, lots[i].1);
    }
    out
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
