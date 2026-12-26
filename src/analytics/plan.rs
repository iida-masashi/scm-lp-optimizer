//! The quantities of the final plan per pair and week, and what they leave in stock or short.

use std::collections::HashMap;

use crate::lp_model::freeze::receipt_is_fixed;
use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_I, SLOT_U};
use crate::postprocess::{made, bom_out_qty, transport_out_qty, Lanes, PairWeekKey, PostprocessOutput, Runs};

use super::round2;

/// The integer plan, with the solver's solution it comes from.
pub struct PlanView<'a> {
    pub model: &'a LpModel,
    pub lp: Option<&'a FormulatedLp>,
    pub x: &'a [f64],
    pub prod_raw: &'a HashMap<PairWeekKey, i64>,
    pub replen_out: &'a HashMap<PairWeekKey, i64>,
    pub release_out: &'a HashMap<PairWeekKey, i64>,
    pub ship_out: &'a HashMap<PairWeekKey, i64>,
    pub lanes: &'a Lanes,
    pub runs: &'a Runs,
    /// Demand covered per edge of `model.substitution` and week.
    pub substitution: &'a [Vec<f64>],
}

/// What enters and leaves the stock of one pair in one week.
pub(super) struct Flows {
    pub produced: i64,
    /// Purchases and transport arrivals.
    pub replenished: i64,
    pub purchased: i64,
    pub scheduled: f64,
    pub expired: f64,
    /// Demand that other items cover.
    pub substituted: f64,
    /// Used to cover the demand of other items.
    pub used_for_others: f64,
    /// Supplied from outside the cells that are planned.
    pub external: f64,
    pub sales: f64,
    /// Used by production.
    pub components: f64,
    pub shipped: f64,
}

impl Flows {
    pub fn received(&self) -> f64 {
        (self.produced as f64) + (self.replenished as f64) + self.scheduled
    }

    pub fn transport_in(&self) -> i64 {
        (self.replenished - self.purchased).max(0)
    }

    /// Same balance as the LP row: expiries leave stock, and a backorder SKU must also serve the backlog
    /// carried in; what stays unmet is carried on (backorder) or lost.
    pub fn net_balance(&self, opening_inv: f64, backlog_in: f64) -> f64 {
        let supply = opening_inv + self.received() - self.expired + self.substituted + self.external;
        let demand = self.sales + self.components + self.shipped + backlog_in + self.used_for_others;
        supply - demand
    }
}

impl<'a> PlanView<'a> {
    pub fn new(model: &'a LpModel, lp: &'a FormulatedLp, x: &'a [f64], post: &'a PostprocessOutput) -> Self {
        Self {
            model,
            lp: Some(lp),
            x,
            prod_raw: &post.prod_raw,
            replen_out: &post.replen_out,
            release_out: &post.release_out,
            ship_out: &post.ship_out,
            lanes: &post.lanes,
            runs: &post.runs,
            substitution: &post.substitution,
        }
    }

    pub(super) fn qty(quantities: &HashMap<PairWeekKey, i64>, p: usize, t: usize) -> i64 {
        *quantities.get(&(p, t)).unwrap_or(&0)
    }

    pub(super) fn flows(&self, p: usize, t: usize) -> Flows {
        let model = self.model;
        let (mut substituted, mut used_for_others) = (0.0, 0.0);
        for (e, f) in model.substitution.edges.iter().zip(self.substitution) {
            substituted += if e.demand == p { f[t] } else { 0.0 };
            used_for_others += if e.used == p { e.ratio * f[t] } else { 0.0 };
        }
        Flows {
            produced: Self::qty(self.prod_raw, p, t),
            replenished: Self::qty(self.replen_out, p, t),
            purchased: self.purchased(p, t),
            scheduled: model.receipts.as_ref().map_or(0.0, |r| r[p][t]),
            expired: model.projected_expiries.as_ref().map_or(0.0, |e| e[p][t]),
            substituted,
            used_for_others,
            external: if model.freeze.unlimited.contains(&p) { self.scope_draws(p, t) } else { 0.0 },
            sales: model.fact(p, t).map_or(0.0, |f| f.sales_qty),
            components: bom_out_qty(model, self.prod_raw, self.runs, p, t),
            shipped: transport_out_qty(model, self.lanes, self.ship_out, p, t),
        }
    }

    /// Purchases arriving in week `t`: orders released `procurement_lt` earlier, or firmed purchases ordered
    /// before the horizon (part of the committed `replenishment_qty`).
    fn purchased(&self, p: usize, t: usize) -> i64 {
        match self.model.order_week(p, t) {
            Some(t_order) if self.model.all_pairs[p].can_procure => Self::qty(self.release_out, p, t_order),
            _ => self.model.firm_purchase_rhs.get(&(p, t)).map_or(0, |a| a.round() as i64),
        }
    }

    /// What cells that are planned draw on supplier `p` in week `t`.
    fn scope_draws(&self, p: usize, t: usize) -> f64 {
        let model = self.model;
        let planned = |parent: usize, tp: usize| !model.production_is_firm(parent, tp);
        let made = |parent: usize, tp: usize| made(model, self.prod_raw, parent, tp) as f64;
        let components: f64 =
            model.bom_draws(p, t).into_iter().filter(|d| planned(d.0, d.1)).map(|(parent, tp, qty)| qty * made(parent, tp)).sum();
        let per_run: f64 = model
            .bom_fixed_draws(p, t)
            .into_iter()
            .filter(|d| planned(d.0, d.1) && self.runs.starts(model, self.prod_raw, d.0, d.1))
            .map(|d| d.2)
            .sum();
        let shipped: f64 = self
            .lanes
            .legs(model, p, t)
            .iter()
            .filter(|leg| !receipt_is_fixed(model, leg.dst, leg.td))
            .map(|leg| self.lanes.qty(leg, self.ship_out))
            .sum();
        components + per_run + shipped
    }

    /// Of what is missing, sales demand (`deliverable`) can only be short by itself; the rest is the uncovered
    /// need of fixed orders.
    pub(super) fn uncovered(&self, p: usize, t: usize, net_balance: f64, deliverable: f64) -> f64 {
        let need = self.model.freeze.need.get(p).map_or(0.0, |n| n[t]);
        if need <= 0.0 || net_balance >= 0.0 {
            return 0.0;
        }
        let missing = -net_balance;
        let col = self.lp.and_then(|lp| lp.soft.uncovered.get(&(p, t)));
        let solver = col.map_or(0.0, |&c| self.model.plan_value(self.x[c]));
        solver.max(missing - deliverable).min(missing).min(need)
    }

    /// Stock and shortage at the end of the week.
    pub(super) fn stock_and_shortage(&self, p: usize, t: usize, net_balance: f64, by_segment: bool) -> (f64, f64) {
        let withheld = self.withheld(p, t, net_balance, by_segment);
        if withheld > 0.0 {
            (round2(net_balance.max(0.0) + withheld), round2((-net_balance).max(0.0) + withheld))
        } else if net_balance >= 0.0 {
            (round2(net_balance), 0.0)
        } else {
            (0.0, round2(-net_balance))
        }
    }

    /// Stock that the plan keeps although demand is open. With demand classes (`by_segment`) the solver may
    /// leave a less important demand open to keep stock for a more important one later.
    fn withheld(&self, p: usize, t: usize, net_balance: f64, by_segment: bool) -> f64 {
        let model = self.model;
        let handling_limited = model.handling.iter().any(|h| h.cap[t].is_some() && h.pairs.iter().any(|x| x.0 == p));
        if handling_limited {
            // The solver's deliveries are what the location can handle.
            let open = self.lp_value(p, t, SLOT_U).max(0.0) + self.lp_lost(p, t);
            model.plan_value(open - (-net_balance).max(0.0))
        } else if by_segment {
            let held = model.plan_value(self.lp_value(p, t, SLOT_I) - net_balance.max(0.0));
            held.min(model.plan_value(self.lp_value(p, t, SLOT_U) + self.lp_lost(p, t) - (-net_balance).max(0.0)))
        } else {
            0.0
        }
    }

    /// The shortage in the solver's solution.
    pub(super) fn lp_shortage(&self, p: usize, t: usize) -> f64 {
        let short = self.lp_value(p, t, SLOT_U) + self.lp_lost(p, t);
        if short > 1e-5 {
            round2(short)
        } else {
            0.0
        }
    }

    fn lp_value(&self, p: usize, t: usize, slot: usize) -> f64 {
        self.x[var_idx(p, t, slot, self.model.t_len)]
    }

    /// Demand given up in the solver's solution.
    fn lp_lost(&self, p: usize, t: usize) -> f64 {
        let cols = self.lp.and_then(|lp| lp.soft.lost.get(&(p, t)));
        cols.into_iter().flatten().map(|&col| self.x[col].max(0.0)).sum()
    }
}
