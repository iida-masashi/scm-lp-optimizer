//! Limits against lots and firm quantities: rounded down to whole lots, and raised where a firm quantity is
//! already above them.

use std::collections::{BTreeMap, HashSet};

use crate::lookups::round_down_to_lot;
use crate::schema::ModelWarning;

use super::super::LpModel;
use super::read::LimitBuilder;

impl LimitBuilder<'_> {
    /// Minimums of the previous plan cannot be above the limits, which are rounded to lots.
    fn fit_change_minimums(&mut self) {
        let m = self.model;
        let cap = |cells: &mut BTreeMap<(usize, usize), f64>, max: &dyn Fn((usize, usize)) -> Option<f64>| {
            for (&key, min) in cells.iter_mut() {
                *min = max(key).map_or(*min, |max| min.min(max));
            }
            cells.retain(|_, min| *min > 0.0);
        };
        let out = &mut self.out;
        cap(&mut out.production_min, &|key| out.production.get(&key).copied());
        cap(&mut out.order_min, &|key| out.order.get(&key).copied());
        cap(&mut out.replenishment_min, &|(p, t)| {
            let route = (0..m.transport_edges.len()).find(|&e| m.transport_edges[e].1 == p);
            let scheduled = m.receipts.as_ref().map_or(0.0, |r| r[p][t]);
            if m.all_pairs[p].can_produce {
                return out.edge.get(&(route?, t)).copied();
            }
            out.receipt.get(&(p, t)).map(|v| v - scheduled)
        });
    }

    fn firm_over(&mut self, location: &str, sku: Option<&str>, t: usize, firm: f64, limit: f64) {
        self.warnings.push(ModelWarning {
            code: "firm_exceeds_limit".to_string(),
            location: Some(location.to_string()),
            sku: sku.map(str::to_string),
            week: Some(self.model.weeks[t].clone()),
            message: format!("確定済みの数量 {firm} が上限 {limit} を超えています。確定数量を優先しました。"),
        });
    }

    /// Round limits on a single quantity down to its lots, and raise limits below a firm quantity.
    pub fn fit_to_lots_and_firm(&mut self) {
        let m = self.model;
        let mut over: Vec<(usize, usize, f64, f64)> = Vec::new();
        for (&(p, t), v) in &mut self.out.production {
            if m.protected_p.contains(&(p, t)) {
                raise(v, firm_production(m, p, t), (p, t), &mut over);
            } else if m.recipes_of(p).is_empty() {
                let (moq, lot) = m.production_lots(p, t);
                *v = round_down_to_lot(*v, moq, lot, SLACK) as f64;
            }
        }
        for (&(p, te), v) in &mut self.out.order {
            if m.protected_e.contains(&(p, te)) {
                raise(v, firm_order(m, p, te), (p, te), &mut over);
            } else {
                let (moq, lot) = m.procurement_lots(p, te);
                *v = round_down_to_lot(*v, moq, lot, SLACK) as f64;
            }
        }
        self.fit_edges(&mut over);
        let cells: Vec<(usize, usize)> = self.out.receipt.keys().copied().collect();
        for (p, t) in cells {
            let firm = firm_receipts(m, p, t);
            let v = self.out.receipt.get_mut(&(p, t)).expect("key of this map");
            raise(v, firm, (p, t), &mut over);
            if let Some((moq, lot)) = only_free_lots(m, &self.out.free_edges, p, t) {
                *v = firm + round_down_to_lot(*v - firm, moq, lot, SLACK) as f64;
            }
        }
        over.sort_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)).then(a.3.total_cmp(&b.3)));
        for (p, t, firm, limit) in over {
            let pair = &m.all_pairs[p];
            self.firm_over(&pair.location, Some(&pair.sku), t, firm, limit);
        }

        let mut shared = std::mem::take(&mut self.out.shared);
        for s in &mut shared {
            for ship in 0..m.t_len {
                let Some(cap) = s.cap[ship] else { continue };
                let mut firm = 0.0;
                for &(e, coeff) in &s.edges {
                    let dst = m.transport_edges[e].1;
                    if let Some(td) = self.arrival(e, ship).filter(|&td| m.protected_r.contains(&(dst, td))) {
                        if !self.out.free_edges.contains(&e) {
                            firm += coeff * m.edge_routes[e].mult * firm_arrivals(m, dst, td);
                        }
                    }
                }
                if firm > cap + SLACK {
                    self.firm_over(&s.location, s.sku.as_deref(), ship, firm, cap);
                    s.cap[ship] = Some(firm);
                    continue;
                }
                if let [(e, coeff)] = s.edges[..] {
                    if firm == 0.0 {
                        let (moq, lot) = m.route_lots(e, m.arrival_week(e, ship).unwrap_or(ship));
                        s.cap[ship] = Some(coeff * round_down_to_lot(cap / coeff, moq, lot, SLACK) as f64);
                    }
                }
            }
        }
        self.out.shared = shared;
        self.fit_change_minimums();
    }

    /// Route limits. Firm arrivals keep their total: on fixed shares the limit is raised to the
    /// route's share, on free routes the limits are dropped if they cannot carry the total.
    fn fit_edges(&mut self, over: &mut Vec<(usize, usize, f64, f64)>) {
        let m = self.model;
        let mut free_firm: HashSet<(usize, usize)> = HashSet::new();
        for (&(e, td), v) in &mut self.out.edge {
            let dst = m.transport_edges[e].1;
            if !m.protected_r.contains(&(dst, td)) {
                let (moq, lot) = m.route_lots(e, td);
                *v = round_down_to_lot(*v, moq, lot, SLACK) as f64;
            } else if self.out.free_edges.contains(&e) {
                *v = (*v + SLACK).floor();
                free_firm.insert((dst, td));
            } else {
                raise(v, m.edge_routes[e].mult * firm_arrivals(m, dst, td), (dst, td), over);
            }
        }
        for (dst, td) in free_firm {
            let edges = &m.edge_index.into[dst];
            let limit: f64 =
                edges.iter().map(|&e| self.out.edge.get(&(e, td)).copied().unwrap_or(f64::INFINITY)).sum();
            let firm = firm_arrivals(m, dst, td);
            if firm > limit + SLACK {
                over.push((dst, td, firm, limit));
                for &e in edges {
                    self.out.edge.remove(&(e, td));
                }
            }
        }
    }
}

/// Absorbs floating-point noise when a limit is compared or rounded down.
const SLACK: f64 = 1e-6;

fn raise(limit: &mut f64, firm: f64, (p, t): (usize, usize), over: &mut Vec<(usize, usize, f64, f64)>) {
    if firm > *limit + SLACK {
        over.push((p, t, firm, *limit));
        *limit = firm;
    }
}

fn firm_production(m: &LpModel, p: usize, t: usize) -> f64 {
    m.fact(p, t).map_or(0.0, |r| r.production_qty as f64)
}

/// Transport arrivals of a firm receipt cell.
fn firm_arrivals(m: &LpModel, p: usize, t: usize) -> f64 {
    let purchase = m.firm_purchase.get(&(p, t)).copied().unwrap_or(0.0);
    (m.fact(p, t).map_or(0.0, |r| r.replenishment_qty as f64) - purchase).max(0.0)
}

fn firm_order(m: &LpModel, p: usize, te: usize) -> f64 {
    m.firm_order(p, te)
}

/// Receipts of week `t` that are already decided.
pub(in crate::lp_model) fn firm_receipts(m: &LpModel, p: usize, t: usize) -> f64 {
    let mut firm = m.fixed_receipts(p, t);
    if m.protected_p.contains(&(p, t)) {
        firm += firm_production(m, p, t);
    }
    if m.protected_r.contains(&(p, t)) {
        firm += firm_arrivals(m, p, t);
    }
    if let Some(te) = m.order_week(p, t).filter(|&te| m.protected_e.contains(&(p, te))) {
        firm += firm_order(m, p, te);
    }
    firm
}

/// Lots of the only source that can still add to week `t`'s receipts, if there is exactly one.
fn only_free_lots(m: &LpModel, free_edges: &HashSet<usize>, p: usize, t: usize) -> Option<(i64, i64)> {
    let pair = &m.all_pairs[p];
    let mut lots = Vec::new();
    if !m.recipes_of(p).is_empty() {
        return None;
    }
    if pair.can_produce && !m.protected_p.contains(&(p, t)) {
        lots.push(m.production_lots(p, t));
    }
    if pair.can_replenish && !m.protected_r.contains(&(p, t)) {
        let per_route = m.quota_dsts.contains(&p) || free_edges.iter().any(|&e| m.transport_edges[e].1 == p);
        if per_route {
            return None;
        }
        lots.push(m.shipping_lots(p, t));
    }
    if let Some(te) = m.order_week(p, t).filter(|&te| pair.can_procure && !m.protected_e.contains(&(p, te))) {
        lots.push(m.procurement_lots(p, te));
    }
    match lots[..] {
        [one] => Some(one),
        _ => None,
    }
}
