//! The rows of the request, resolved to cells of the model.

use std::collections::{BTreeMap, BTreeSet, HashMap};

use chrono::{Duration, NaiveDate};

use crate::lookups::storage_uom_coeff;
use crate::schema::{ChangeType, ClosureType, LimitType, ModelWarning, OptimizeRequestPayload, OptimizerError};

use super::super::options::route_lots_on;
use super::super::LpModel;
use super::{CellLimits, Limits, SharedLimit};

/// Which week a row is about.
enum WeekRef {
    Every,
    One(usize),
    /// Before or after the planning horizon.
    Outside,
    /// Not the start of a planned week.
    Unplanned,
}

/// Limit for every week, replaced where a week has its own. The tighter of duplicate rows counts.
#[derive(Default)]
struct Series {
    every: Option<f64>,
    weekly: HashMap<usize, f64>,
}

impl Series {
    fn add(&mut self, week: &WeekRef, v: f64, tighter: fn(f64, f64) -> f64) {
        match week {
            WeekRef::Every => self.every = Some(self.every.map_or(v, |o| tighter(o, v))),
            WeekRef::One(t) => {
                self.weekly.entry(*t).and_modify(|o| *o = tighter(*o, v)).or_insert(v);
            }
            _ => {}
        }
    }

    fn at(&self, t: usize) -> Option<f64> {
        self.weekly.get(&t).copied().or(self.every)
    }
}

/// What a `quantity_limits` row limits.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Target {
    Pair(LimitType, usize),
    /// All routes of one SKU from a location to the pair.
    Lane(String, usize),
}

pub(super) struct LimitBuilder<'a> {
    pub model: &'a LpModel,
    pub out: Limits,
    pub warnings: Vec<ModelWarning>,
}

fn tighten(map: &mut CellLimits, key: (usize, usize), v: f64) {
    map.entry(key).and_modify(|o| *o = o.min(v)).or_insert(v);
}

impl LimitBuilder<'_> {
    fn week(&self, week: Option<&str>) -> WeekRef {
        let Some(w) = week.map(str::trim).filter(|w| !w.is_empty()) else {
            return WeekRef::Every;
        };
        let weeks = &self.model.weeks;
        if let Some(t) = weeks.iter().position(|x| x == w) {
            return WeekRef::One(t);
        }
        let date = |s: &str| NaiveDate::parse_from_str(s, "%Y-%m-%d").ok();
        match (date(w), date(&weeks[0]), date(&weeks[weeks.len() - 1])) {
            (Some(d), Some(first), Some(last)) if d < first || d >= last + Duration::weeks(1) => WeekRef::Outside,
            _ => WeekRef::Unplanned,
        }
    }

    fn not_applied(&mut self, location: &str, sku: Option<&str>, week: Option<&str>, what: &str) {
        self.warnings.push(ModelWarning {
            code: "limit_not_applied".to_string(),
            location: Some(location.to_string()),
            sku: sku.map(str::to_string),
            week: week.map(str::to_string),
            message: format!("{what}ため、この上限・休業を無視しました。"),
        });
    }

    /// The week of a row, or `None` (with a warning unless it is outside the horizon).
    fn usable_week(&mut self, week: Option<&str>, location: &str, sku: Option<&str>) -> Option<WeekRef> {
        match self.week(week) {
            WeekRef::Outside => None,
            WeekRef::Unplanned => {
                self.not_applied(location, sku, week, "計画週の開始日と一致しない");
                None
            }
            w => Some(w),
        }
    }

    fn edges(&self, keep: impl Fn(&str, usize) -> bool) -> Vec<usize> {
        let m = self.model;
        (0..m.transport_edges.len())
            .filter(|&e| keep(&m.all_pairs[m.transport_edges[e].0].location, m.transport_edges[e].1))
            .collect()
    }

    /// Arrival week of what route `e` ships in week `ship`, if inside the horizon.
    pub fn arrival(&self, e: usize, ship: usize) -> Option<usize> {
        self.model.arrival_week(e, ship)
    }

    /// Returns the minimum inventories.
    pub fn add_quantity_limits(&mut self, req: &OptimizeRequestPayload) -> Result<CellLimits, OptimizerError> {
        let mut series: BTreeMap<Target, (Series, Series)> = BTreeMap::new();
        for r in &req.quantity_limits {
            let pair = self.model.pair_idx_map.get(&(r.location.clone(), r.sku.clone())).copied();
            let usable = pair.filter(|&p| {
                let node = &self.model.all_pairs[p];
                match r.limit_type {
                    LimitType::Production => node.can_produce,
                    LimitType::Procurement => node.can_procure,
                    LimitType::Transport => self.model.lookups.transport_list.iter().any(|x| {
                        x.sku == r.sku && x.to_location == r.location && Some(&x.from_location) == r.from_location.as_ref()
                    }),
                    LimitType::Inventory | LimitType::Receipt => true,
                }
            });
            let Some(p) = usable else {
                self.not_applied(&r.location, Some(&r.sku), r.week_start.as_deref(), "対象の供給・在庫が計画に無い");
                continue;
            };
            let Some(week) = self.usable_week(r.week_start.as_deref(), &r.location, Some(&r.sku)) else {
                continue;
            };
            let target = match (&r.limit_type, &r.from_location) {
                (LimitType::Transport, Some(from)) => Target::Lane(from.clone(), p),
                _ => Target::Pair(r.limit_type, p),
            };
            let (max, min) = series.entry(target).or_default();
            if let Some(v) = r.max_qty {
                max.add(&week, v, f64::min);
            }
            if let Some(v) = r.min_qty {
                min.add(&week, v, f64::max);
            }
        }

        let t_len = self.model.t_len;
        let mut inventory_min = CellLimits::new();
        for (target, (max, min)) in series {
            match target {
                Target::Pair(kind, p) => {
                    for t in 0..t_len {
                        let (hi, lo) = (max.at(t), min.at(t));
                        if let (Some(hi), Some(lo)) = (hi, lo) {
                            if lo > hi {
                                let pair = &self.model.all_pairs[p];
                                return Err(OptimizerError::InvalidInput(format!(
                                    "quantity_limits の下限 {lo} が上限 {hi} を超えています（{}/{} {}）。",
                                    pair.location, pair.sku, self.model.weeks[t]
                                )));
                            }
                        }
                        let (upper, lower) = match kind {
                            LimitType::Production => (&mut self.out.production, None),
                            LimitType::Procurement => (&mut self.out.order, None),
                            LimitType::Inventory => (&mut self.out.inventory, Some(&mut inventory_min)),
                            _ => (&mut self.out.receipt, Some(&mut self.out.receipt_min)),
                        };
                        if let Some(v) = hi {
                            upper.insert((p, t), v);
                        }
                        if let (Some(v), Some(lower)) = (lo, lower) {
                            lower.insert((p, t), v);
                        }
                    }
                }
                Target::Lane(from, p) => {
                    let edges = self.edges(|src, dst| src == from && dst == p);
                    if let [e] = edges[..] {
                        for ship in 0..t_len {
                            if let (Some(v), Some(td)) = (max.at(ship), self.arrival(e, ship)) {
                                tighten(&mut self.out.edge, (e, td), v);
                            }
                        }
                    } else if !edges.is_empty() {
                        let pair = &self.model.all_pairs[p];
                        self.out.shared.push(SharedLimit {
                            name: format!("Transport Limit at {from} -> {} ({})", pair.location, pair.sku),
                            location: pair.location.clone(),
                            sku: Some(pair.sku.clone()),
                            edges: edges.into_iter().map(|e| (e, 1.0)).collect(),
                            cap: (0..t_len).map(|t| max.at(t)).collect(),
                        });
                    }
                }
            }
        }
        Ok(inventory_min)
    }

    /// Maximum lots: the most of one item (or on one route) per week.
    pub fn add_max_lots(&mut self, req: &OptimizeRequestPayload) {
        for r in &req.item_locations {
            let pair = self.model.pair_idx_map.get(&(r.location.clone(), r.sku.clone()));
            if let (Some(max), Some(&p)) = (r.max_production_qty, pair.filter(|&&p| self.model.options[p].lots)) {
                for t in 0..self.model.t_len {
                    tighten(&mut self.out.production, (p, t), max as f64);
                }
            }
        }
        for (e, route) in self.model.edge_routes.iter().enumerate() {
            let row = &req.transport_routes[route.route];
            if let Some(max) = row.max_shipping_qty.filter(|_| route_lots_on(row, &req.config)) {
                for td in (0..self.model.t_len).filter(|&td| self.model.ship_week(e, td).is_some()) {
                    tighten(&mut self.out.edge, (e, td), max as f64);
                }
            }
        }
    }

    pub fn add_transport_capacities(&mut self, req: &OptimizeRequestPayload) {
        let mut series: BTreeMap<(String, String, Option<String>), Series> = BTreeMap::new();
        for r in &req.transport_capacities {
            let known = |x: &crate::schema::TransportRouteRow| {
                x.from_location == r.from_location && x.to_location == r.to_location
            };
            if !self.model.lookups.transport_list.iter().any(known) {
                self.not_applied(&r.to_location, None, r.week_start.as_deref(), "この区間の輸送ルートが無い");
                continue;
            }
            let Some(week) = self.usable_week(r.week_start.as_deref(), &r.to_location, None) else {
                continue;
            };
            let uom = r.uom.as_deref().map(|u| u.trim().to_uppercase()).filter(|u| !u.is_empty() && u != "BASE");
            let key = (r.from_location.clone(), r.to_location.clone(), uom);
            series.entry(key).or_default().add(&week, r.max_capacity, f64::min);
        }
        for ((from, to, uom), s) in series {
            let m = self.model;
            let edges = self.edges(|src, dst| src == from && m.all_pairs[dst].location == to);
            if edges.is_empty() {
                continue;
            }
            for &e in &edges {
                let sku = &m.all_pairs[m.transport_edges[e].1].sku;
                if let Some(u) = uom.as_ref().filter(|u| !m.lookups.uom_factors.contains_key(&(sku.clone(), (*u).clone()))) {
                    self.warnings.push(ModelWarning {
                        code: "uom_factor_missing".to_string(),
                        location: Some(to.clone()),
                        sku: Some(sku.clone()),
                        week: None,
                        message: format!("単位 {u} の換算係数が無いため、1 個を 1 {u} として輸送能力に数えました。"),
                    });
                }
            }
            let coeff = |e: usize| {
                storage_uom_coeff(&m.all_pairs[m.transport_edges[e].1].sku, uom.as_ref(), &m.lookups.uom_factors)
            };
            self.out.shared.push(SharedLimit {
                name: format!("Transport Capacity at {from} -> {to}"),
                location: to,
                sku: None,
                edges: edges.into_iter().map(|e| (e, coeff(e))).collect(),
                cap: (0..m.t_len).map(|t| s.at(t)).collect(),
            });
        }
    }

    /// Lanes where every vehicle type has a maximum.
    pub fn add_vehicle_limits(&mut self) {
        let m = self.model;
        for lane in &m.vehicles {
            let Some(cap) = lane.vehicles.iter().map(|v| Some(v.capacity * v.max?)).sum::<Option<f64>>() else {
                continue;
            };
            self.out.shared.push(SharedLimit {
                name: format!("Vehicle Capacity at {} -> {}", lane.from, lane.to),
                location: lane.to.clone(),
                sku: None,
                edges: lane.edges.clone(),
                cap: vec![Some(cap); m.t_len],
            });
        }
    }

    /// A closed week is a limit of 0 on what ships or arrives in it.
    pub fn add_closures(&mut self, req: &OptimizeRequestPayload) {
        let m = self.model;
        for r in &req.calendar_closures {
            let is = |a: &Option<String>, b: &str| a.as_deref() == Some(b);
            let place = r.location.as_deref().or(r.to_location.as_deref()).unwrap_or_default();
            let edges = match r.closure_type {
                ClosureType::Shipping => self.edges(|src, _| is(&r.location, src)),
                ClosureType::Receiving => self.edges(|_, dst| is(&r.location, &m.all_pairs[dst].location)),
                ClosureType::Transport => self
                    .edges(|src, dst| is(&r.from_location, src) && is(&r.to_location, &m.all_pairs[dst].location)),
            };
            let known = match r.closure_type {
                ClosureType::Transport => m
                    .lookups
                    .transport_list
                    .iter()
                    .any(|x| is(&r.from_location, &x.from_location) && is(&r.to_location, &x.to_location)),
                _ => m.all_pairs.iter().any(|p| is(&r.location, &p.location)),
            };
            if !known {
                self.not_applied(place, None, Some(&r.week_start), "対象の拠点・輸送ルートが計画に無い");
                continue;
            }
            let Some(WeekRef::One(t)) = self.usable_week(Some(&r.week_start), place, None) else {
                continue;
            };
            if r.closure_type == ClosureType::Receiving {
                for e in edges {
                    tighten(&mut self.out.edge, (e, t), 0.0);
                }
                for (p, pair) in m.all_pairs.iter().enumerate() {
                    if pair.can_procure && is(&r.location, &pair.location) {
                        if let Some(te) = m.order_week(p, t) {
                            tighten(&mut self.out.order, (p, te), 0.0);
                        }
                    }
                }
            } else {
                for e in edges {
                    if let Some(td) = self.arrival(e, t) {
                        tighten(&mut self.out.edge, (e, td), 0.0);
                    }
                }
            }
        }
    }

    /// Keep free quantities within the allowed distance of the previous plan. The upper side is a limit
    /// like any other; the lower side is a minimum with a high penalty, because material or capacity may
    /// be gone.
    pub fn add_change_limits(&mut self, req: &OptimizeRequestPayload) {
        let m = self.model;
        let mut skipped: BTreeSet<(usize, ChangeType)> = BTreeSet::new();
        for r in &req.plan_change_limits {
            let is = |a: &Option<String>, b: &str| a.as_deref().is_none_or(|a| a.is_empty() || a == b);
            for (p, pair) in m.all_pairs.iter().enumerate() {
                let planned = match r.change_type {
                    ChangeType::Production => pair.can_produce,
                    ChangeType::Replenishment => pair.can_replenish || pair.can_procure,
                    ChangeType::Procurement => pair.can_procure,
                };
                if !planned || m.ghost_pairs.contains(&p) || !is(&r.location, &pair.location) || !is(&r.sku, &pair.sku) {
                    continue;
                }
                let first = r.from_week.unwrap_or(1).max(1) - 1;
                for t in first..r.to_week.unwrap_or(m.t_len).min(m.t_len) {
                    let Some(prev) = self.previous(r.change_type, p, t) else { continue };
                    let by_pct = r.max_change_pct.map_or(0.0, |x| prev * x / 100.0);
                    let room = r.max_change_qty.unwrap_or(0.0).max(by_pct);
                    let (max, min) = (prev + room, prev - room);
                    let cells = match r.change_type {
                        ChangeType::Production => {
                            tighten(&mut self.out.production, (p, t), max);
                            &mut self.out.production_min
                        }
                        ChangeType::Procurement => {
                            tighten(&mut self.out.order, (p, t), max);
                            &mut self.out.order_min
                        }
                        ChangeType::Replenishment => {
                            let mut routes = m.edge_index.into[p].iter().copied();
                            if !pair.can_produce {
                                let scheduled = m.receipts.as_ref().map_or(0.0, |r| r[p][t]);
                                tighten(&mut self.out.receipt, (p, t), max + scheduled);
                            } else if let (Some(e), None, false) = (routes.next(), routes.next(), pair.can_procure) {
                                tighten(&mut self.out.edge, (e, t), max);
                            } else {
                                skipped.insert((p, r.change_type));
                                continue;
                            }
                            &mut self.out.replenishment_min
                        }
                    };
                    if min > 0.0 {
                        cells.entry((p, t)).and_modify(|o| *o = o.max(min)).or_insert(min);
                    }
                }
            }
        }
        for (p, _) in skipped {
            let pair = &m.all_pairs[p];
            self.warnings.push(ModelWarning {
                code: "limit_not_applied".to_string(),
                location: Some(pair.location.clone()),
                sku: Some(pair.sku.clone()),
                week: None,
                message: "生産と、複数の入荷元（輸送ルート・調達）を併用する品目のため、補充の変動幅の上限を無視しました。".to_string(),
            });
        }
    }

    /// Quantity of the previous plan, or `None` where this plan has no choice (firm, or inside the lead
    /// time).
    fn previous(&self, kind: ChangeType, p: usize, t: usize) -> Option<f64> {
        let m = self.model;
        let pair = &m.all_pairs[p];
        let fact = |t: usize, f: fn(&crate::schema::FactRow) -> i64| m.fact(p, t).map_or(0.0, |r| f(r) as f64);
        match kind {
            ChangeType::Production => (!m.protected_p.contains(&(p, t)) && !m.production_blocked(p, t))
                .then(|| fact(t, |r| r.production_qty)),
            ChangeType::Replenishment => {
                let shipped = pair.can_replenish && !m.arrivals_blocked(p, t, true);
                let bought = pair.can_procure && m.order_week(p, t).is_some();
                (!m.protected_r.contains(&(p, t)) && (shipped || bought)).then(|| fact(t, |r| r.replenishment_qty))
            }
            ChangeType::Procurement => {
                let arrival = m.order_arrival(p, t).filter(|_| !m.protected_e.contains(&(p, t)))?;
                let released = m.fact(p, t).and_then(|r| r.order_release_qty);
                // Plans without order quantities still show the purchase as a receipt.
                Some(released.map_or_else(
                    || if pair.can_replenish { 0.0 } else { fact(arrival, |r| r.replenishment_qty) },
                    |q| q as f64,
                ))
            }
        }
    }
}
