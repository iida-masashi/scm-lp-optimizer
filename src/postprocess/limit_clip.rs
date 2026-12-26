//! Make the integer plan respect the weekly limits (`model.limits`) that the LP solution respected
//! before lot rounding.

use std::collections::HashMap;

use crate::lookups::round_down_to_lot;
use crate::lp_model::limits::SharedLimit;
use crate::lp_model::logistics::{Handling, VehicleLane};
use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_E, SLOT_R, SLOT_U};
use crate::schema::ModelWarning;

use super::lanes::{Lanes, LegKind};
use super::makers::{made, set_made};
use super::{bom_out_qty, clip_transport_to_supply, transport_out_qty, PairWeekKey, Runs};

/// Integer plan being cut, plus the LP solution it was rounded from.
pub(super) struct Plan<'a> {
    pub model: &'a LpModel,
    pub x: &'a [f64],
    pub prod_raw: &'a mut HashMap<PairWeekKey, i64>,
    pub replen_out: &'a mut HashMap<PairWeekKey, i64>,
    pub release_out: &'a mut HashMap<PairWeekKey, i64>,
    pub ship_out: &'a mut HashMap<PairWeekKey, i64>,
    pub lanes: &'a mut Lanes,
    pub runs: &'a Runs,
    pub lp: Option<&'a FormulatedLp>,
    /// What the vehicles chosen by the MILP can carry ([`planned_vehicles`]).
    pub loaded: Vec<SharedLimit>,
    pub extra_out: &'a [Vec<f64>],
}

/// Capacity of the vehicles in the MILP solution: rounding up must not call for another one.
pub(super) fn planned_vehicles(x: &[f64], lp: Option<&FormulatedLp>, model: &LpModel) -> Vec<SharedLimit> {
    let Some(lp) = lp else { return Vec::new() };
    let lane_limit = |(i, lane): (usize, &VehicleLane)| SharedLimit {
        name: format!("Vehicles at {} -> {}", lane.from, lane.to),
        location: lane.to.clone(),
        sku: None,
        edges: lane.edges.clone(),
        cap: (0..model.t_len)
            .map(|ship| {
                let cols = lp.soft.vehicles.get(&(i, ship)).filter(|_| ship < model.discrete.shipping)?;
                Some(cols.iter().zip(&lane.vehicles).map(|(&col, v)| x[col].round() * v.capacity).sum())
            })
            .collect(),
    };
    model.vehicles.iter().enumerate().map(lane_limit).collect()
}

/// One quantity that can be cut on its own, in whole lots.
#[derive(Clone, Copy)]
enum Cell {
    /// `(maker, week)`.
    Production(usize, usize),
    /// All transport arrivals of a destination without lanes.
    Arrival(usize, usize),
    /// `(route, arrival week)`.
    Lane(usize, usize),
    /// `(pair, order week)`.
    Order(usize, usize),
}

/// Cut quantities, never a firm one, until every limit holds and no source gives more than it has.
///
/// A cut can break another limit (shipping less leaves more stock at the source) or leave a consumer
/// without supply, so the steps repeat until nothing changes; quantities only ever go down.
/// `supply_warnings` are those of the last supply check.
pub(super) fn fit_to_limits(plan: &mut Plan<'_>, supply_warnings: &mut Vec<ModelWarning>, warnings: &mut Vec<ModelWarning>) {
    let order = plan.lanes.consumer_first_order(plan.model);
    loop {
        let before = plan.total();
        plan.cut_single_limits();
        plan.cut_shared_limits();
        plan.cut_handling();
        plan.cut_receipts();
        plan.runs.cut_to_lots(plan.model, plan.prod_raw);
        supply_warnings.clear();
        clip_transport_to_supply(
            plan.prod_raw,
            plan.replen_out,
            plan.ship_out,
            plan.lanes,
            plan.runs,
            plan.x,
            plan.model,
            supply_warnings,
        );
        for &p in &order {
            plan.cut_inventory(p);
        }
        if plan.total() == before {
            break;
        }
    }
    plan.report_unmet(warnings);
}

impl Plan<'_> {
    fn total(&self) -> i64 {
        [&*self.prod_raw, &*self.replen_out, &*self.release_out].iter().map(|m| m.values().sum::<i64>()).sum()
    }

    fn qty(&self, cell: Cell) -> i64 {
        let get = |m: &HashMap<PairWeekKey, i64>, k| m.get(&k).copied().unwrap_or(0);
        match cell {
            Cell::Production(m, t) => made(self.model, self.prod_raw, m, t),
            Cell::Arrival(p, t) => get(self.ship_out, (p, t)),
            Cell::Lane(e, t) => get(&self.lanes.ship, (e, t)),
            Cell::Order(p, te) => get(self.release_out, (p, te)),
        }
    }

    /// How much rounding added to the LP quantity.
    fn excess(&self, cell: Cell) -> f64 {
        let lp = |p, t, slot| self.model.plan_value(self.x[var_idx(p, t, slot, self.model.t_len)]);
        let planned = match cell {
            Cell::Production(m, t) => self.model.maker_value(self.x, m, t),
            Cell::Arrival(p, t) => lp(p, t, SLOT_R),
            Cell::Lane(e, t) => self.lanes.lp_flow(e, t, self.x, self.model),
            Cell::Order(p, te) => lp(p, te, SLOT_E),
        };
        self.qty(cell) as f64 - planned
    }

    /// Lower the cell to the largest whole-lot quantity `<= max`. Returns the quantity cut.
    fn lower_to(&mut self, cell: Cell, max: f64) -> i64 {
        let m = self.model;
        let (moq, lot) = match cell {
            Cell::Production(p, t) => m.production_lots(p, t),
            Cell::Arrival(p, t) => m.shipping_lots(p, t),
            Cell::Lane(e, t) => m.route_lots(e, t),
            Cell::Order(p, te) => m.procurement_lots(p, te),
        };
        let qty = self.qty(cell);
        let keep = round_down_to_lot(max, moq, lot, m.zero_tol);
        if keep >= qty {
            return 0;
        }
        let cut = qty - keep;
        let sub = |map: &mut HashMap<PairWeekKey, i64>, k| *map.entry(k).or_insert(0) -= cut;
        match cell {
            Cell::Production(p, t) => set_made(m, self.prod_raw, p, t, keep),
            Cell::Arrival(p, t) => {
                sub(self.ship_out, (p, t));
                sub(self.replen_out, (p, t));
            }
            Cell::Lane(e, t) => {
                let dst = m.transport_edges[e].1;
                sub(&mut self.lanes.ship, (e, t));
                sub(self.ship_out, (dst, t));
                sub(self.replen_out, (dst, t));
            }
            Cell::Order(p, te) => {
                sub(self.release_out, (p, te));
                if let Some(arrival) = m.order_arrival(p, te) {
                    sub(self.replen_out, (p, arrival));
                }
            }
        }
        cut
    }

    /// Cut `need` units of capacity from the cells (`(cell, units of capacity per piece)`): first what
    /// rounding added, largest first, then whatever is still needed.
    fn cut_together(&mut self, mut cells: Vec<(Cell, f64)>, mut need: f64) {
        cells.sort_by(|a, b| (self.excess(b.0) * b.1).total_cmp(&(self.excess(a.0) * a.1)));
        for only_rounding in [true, false] {
            for &(cell, per_piece) in &cells {
                if need <= self.model.zero_tol {
                    return;
                }
                let mut pieces = need / per_piece;
                if only_rounding {
                    let excess = self.excess(cell);
                    if excess <= self.model.zero_tol {
                        continue;
                    }
                    pieces = pieces.min(excess);
                }
                let cut = self.lower_to(cell, self.qty(cell) as f64 - pieces);
                need -= cut as f64 * per_piece;
            }
        }
    }

    fn arrival_is_firm(&self, p: usize, t: usize) -> bool {
        self.model.protected_r.contains(&(p, t)) || self.model.firm_purchase.contains_key(&(p, t))
    }

    /// The cell that holds route `e`'s shipments, if it carries any, and whether it may be cut.
    fn route_cell(&self, e: usize, t: usize) -> Option<(Cell, bool)> {
        let dst = self.model.transport_edges[e].1;
        let free = !self.arrival_is_firm(dst, t);
        if self.lanes.lane_dsts.contains(&dst) {
            Some((Cell::Lane(e, t), free))
        } else {
            // Limited quota routes are lanes, so this is the route all arrivals come from.
            (self.model.edge_routes[e].mult > 0.0).then_some((Cell::Arrival(dst, t), free))
        }
    }

    fn cut_single_limits(&mut self) {
        let m = self.model;
        for (&(p, t), &max) in &m.limits.production {
            if m.protected_p.contains(&(p, t)) {
                continue;
            }
            if m.recipes_of(p).is_empty() {
                self.lower_to(Cell::Production(p, t), max);
            } else {
                let over = self.prod_raw.get(&(p, t)).copied().unwrap_or(0) as f64 - max;
                self.cut_together(m.makers(p).map(|maker| (Cell::Production(maker, t), 1.0)).collect(), over);
            }
        }
        for (&(p, te), &max) in &m.limits.order {
            if !m.protected_e.contains(&(p, te)) {
                self.lower_to(Cell::Order(p, te), max);
            }
        }
        for (&(e, t), &max) in &m.limits.edge {
            if let Some((cell, true)) = self.route_cell(e, t) {
                self.lower_to(cell, max);
            }
        }
    }

    /// The route cells that share a limit in week `ship`: `(cell, units per piece, may be cut)`.
    fn shared_cells(&self, s: &SharedLimit, ship: usize) -> Vec<(Cell, f64, bool)> {
        s.edges
            .iter()
            .filter_map(|&(e, coeff)| Some((e, self.model.arrival_week(e, ship)?, coeff)))
            .filter_map(|(e, t, coeff)| self.route_cell(e, t).map(|(cell, free)| (cell, coeff, free)))
            .collect()
    }

    fn shared_load(&self, s: &SharedLimit, ship: usize) -> f64 {
        self.shared_cells(s, ship).iter().map(|&(cell, coeff, _)| coeff * self.qty(cell) as f64).sum()
    }

    fn cut_shared_limits(&mut self) {
        let m = self.model;
        let loaded = std::mem::take(&mut self.loaded);
        for s in m.limits.shared.iter().chain(&loaded) {
            for ship in 0..m.t_len {
                let Some(cap) = s.cap[ship] else { continue };
                let over = self.shared_load(s, ship) - cap;
                if over > m.zero_tol {
                    let free =
                        self.shared_cells(s, ship).into_iter().filter(|c| c.2).map(|(cell, coeff, _)| (cell, coeff));
                    self.cut_together(free.collect(), over);
                }
            }
        }
        self.loaded = loaded;
    }

    /// Deliveries of demand of `p` in week `t` in the LP solution; the plan delivers no more where
    /// handling is limited.
    fn delivered(&self, p: usize, t: usize) -> f64 {
        let m = self.model;
        let lp = |t: usize| self.x[var_idx(p, t, SLOT_U, m.t_len)].max(0.0);
        let before = if t > 0 && m.backorder_pairs.contains(&p) { lp(t - 1) } else { 0.0 };
        let lost = self.lp.and_then(|lp| lp.soft.lost.get(&(p, t))).into_iter().flatten().map(|&c| self.x[c].max(0.0));
        (m.demand[p][t] + before - lp(t) - lost.sum::<f64>()).max(0.0)
    }

    /// Load of a location in week `t`, and the cells that make it up (`(cell, units per piece)`).
    fn handling_cells(&self, h: &Handling, t: usize) -> (f64, Vec<(Cell, f64)>) {
        let m = self.model;
        let (mut load, mut cells) = (0.0, Vec::new());
        for &(p, uom) in &h.pairs {
            let arrivals = self.replen_out.get(&(p, t)).copied().unwrap_or(0) as f64
                + m.receipts.as_ref().map_or(0.0, |r| r[p][t]);
            load += uom * (arrivals + transport_out_qty(m, self.lanes, self.ship_out, p, t) + self.delivered(p, t));
            cells.extend(self.free_receipts(p, t).into_iter().filter(|c| !matches!(c.0, Cell::Production(..))).map(|c| (c.0, uom)));
            for leg in self.lanes.legs(m, p, t) {
                let (cell, per_piece) = match leg.kind {
                    LegKind::Share(mult) => (Cell::Arrival(leg.dst, leg.td), mult * uom),
                    LegKind::Lane(e) => (Cell::Lane(e, leg.td), uom),
                };
                if !self.arrival_is_firm(leg.dst, leg.td) && self.qty(cell) > 0 && per_piece > 0.0 {
                    cells.push((cell, per_piece));
                }
            }
        }
        (load, cells)
    }

    fn cut_handling(&mut self) {
        let m = self.model;
        for h in &m.handling {
            for t in 0..m.t_len {
                let Some(cap) = h.cap[t] else { continue };
                let (load, cells) = self.handling_cells(h, t);
                if load - cap > m.zero_tol {
                    self.cut_together(cells, load - cap);
                }
            }
        }
    }

    /// Everything that adds to the stock of `p` in week `t` and may be cut.
    fn free_receipts(&self, p: usize, t: usize) -> Vec<(Cell, f64)> {
        let m = self.model;
        let mut cells = Vec::new();
        if !m.protected_p.contains(&(p, t)) {
            cells.extend(m.makers(p).map(|maker| Cell::Production(maker, t)));
        }
        if !self.arrival_is_firm(p, t) {
            if self.lanes.lane_dsts.contains(&p) {
                cells.extend(m.edge_index.into[p].iter().map(|&e| Cell::Lane(e, t)));
            } else {
                cells.push(Cell::Arrival(p, t));
            }
        }
        if let Some(te) = m.order_week(p, t).filter(|&te| !m.protected_e.contains(&(p, te))) {
            cells.push(Cell::Order(p, te));
        }
        cells.into_iter().filter(|&c| self.qty(c) > 0).map(|c| (c, 1.0)).collect()
    }

    fn receipts(&self, p: usize, t: usize) -> f64 {
        let planned = self.prod_raw.get(&(p, t)).unwrap_or(&0) + self.replen_out.get(&(p, t)).unwrap_or(&0);
        planned as f64 + self.model.receipts.as_ref().map_or(0.0, |r| r[p][t])
    }

    fn cut_receipts(&mut self) {
        let m = self.model;
        for (&(p, t), max) in &m.limits.receipt {
            let over = self.receipts(p, t) - max;
            if over > m.zero_tol {
                self.cut_together(self.free_receipts(p, t), over);
            }
        }
    }

    /// Week-end stock of `p` in the integer plan (the balance reported in `sku_psi_details`), given
    /// what leaves it per week.
    fn stock(&self, p: usize, out: &[f64]) -> Vec<f64> {
        let mut inv = self.model.lookups.init_inv_map.get(&self.model.key(p)).copied().unwrap_or(0.0);
        let mut backlog = 0.0;
        out.iter()
            .enumerate()
            .map(|(t, out)| {
                let net = inv + self.receipts(p, t) - out - backlog;
                inv = net.max(0.0);
                backlog = if self.model.backorder_pairs.contains(&p) { (-net).max(0.0) } else { 0.0 };
                inv
            })
            .collect()
    }

    /// Demand, expiry and draws of consumers per week.
    fn outflow(&self, p: usize) -> Vec<f64> {
        let m = self.model;
        (0..m.t_len)
            .map(|t| {
                m.demand[p][t]
                    + self.extra_out[p][t]
                    + m.projected_expiries.as_ref().map_or(0.0, |e| e[p][t])
                    + bom_out_qty(m, self.prod_raw, self.runs, p, t)
                    + transport_out_qty(m, self.lanes, self.ship_out, p, t)
            })
            .collect()
    }

    /// Stock above its limit: receive less, in the same week if possible, else in the weeks before.
    fn cut_inventory(&mut self, p: usize) {
        let m = self.model;
        if !(0..m.t_len).any(|t| m.limits.inventory.contains_key(&(p, t))) {
            return;
        }
        let out = self.outflow(p);
        for t in 0..m.t_len {
            let Some(max) = m.limits.inventory.get(&(p, t)) else { continue };
            for s in (0..=t).rev() {
                let over = self.stock(p, &out)[t] - max;
                if over <= m.zero_tol {
                    break;
                }
                self.cut_together(self.free_receipts(p, s), over);
            }
        }
    }

    /// Limits that firm quantities or lots keep the plan from meeting.
    fn report_unmet(&self, warnings: &mut Vec<ModelWarning>) {
        let m = self.model;
        let mut unmet = |location: &str, sku: Option<&str>, t: usize, what: &str, value: f64, limit: f64, side: &str| {
            warnings.push(ModelWarning {
                code: "limit_not_met".to_string(),
                location: Some(location.to_string()),
                sku: sku.map(str::to_string),
                week: Some(m.weeks[t].clone()),
                message: format!("{what} {value:.1} が{side} {limit} を守れていません。"),
            });
        };
        for (p, pair) in m.all_pairs.iter().enumerate() {
            let has_max = (0..m.t_len).any(|t| m.limits.inventory.contains_key(&(p, t)));
            let stock = if has_max { self.stock(p, &self.outflow(p)) } else { vec![0.0; m.t_len] };
            for (t, &stock) in stock.iter().enumerate() {
                let receipts = self.receipts(p, t);
                let checks = [
                    ("在庫", m.limits.inventory.get(&(p, t)).map(|&v| (stock, v)), 1.0),
                    ("総入庫", m.limits.receipt.get(&(p, t)).map(|&v| (receipts, v)), 1.0),
                    ("総入庫", m.limits.receipt_min.get(&(p, t)).map(|&v| (receipts, v)), -1.0),
                ];
                for (what, check, sign) in checks {
                    if let Some((value, limit)) = check.filter(|(value, limit)| sign * (value - limit) > m.zero_tol) {
                        let side = if sign > 0.0 { "上限" } else { "下限" };
                        unmet(&pair.location, Some(&pair.sku), t, what, value, limit, side);
                    }
                }
            }
        }
        let previous = [
            ("生産", &m.limits.production_min, &*self.prod_raw),
            ("発注", &m.limits.order_min, &*self.release_out),
            ("補充", &m.limits.replenishment_min, &*self.replen_out),
        ];
        for (what, cells, plan) in previous {
            for (&(p, t), &min) in cells {
                let (pair, value) = (&m.all_pairs[p], plan.get(&(p, t)).copied().unwrap_or(0) as f64);
                if min - value > m.zero_tol {
                    let what = format!("{what}数");
                    unmet(&pair.location, Some(&pair.sku), t, &what, value, min, "前回計画からの変動幅の下限");
                }
            }
        }
        for h in &m.handling {
            for t in 0..m.t_len {
                if let Some(cap) = h.cap[t] {
                    let load = self.handling_cells(h, t).0;
                    if load > cap + m.zero_tol {
                        unmet(&h.location, None, t, "荷役量", load, cap, "上限");
                    }
                }
            }
        }
        for s in &m.limits.shared {
            for ship in 0..m.t_len {
                if let Some(cap) = s.cap[ship] {
                    let load = self.shared_load(s, ship);
                    if load > cap + m.zero_tol {
                        unmet(&s.location, s.sku.as_deref(), ship, "輸送量", load, cap, "上限");
                    }
                }
            }
        }
    }
}
