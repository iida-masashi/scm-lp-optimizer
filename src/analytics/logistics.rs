//! Handling loads, vehicles and source shares of the final plan.

use std::collections::HashMap;

use crate::lp_model::logistics::vehicles_for;
use crate::lp_model::sourcing::{sources, Source};
use crate::lp_model::LpModel;
use crate::postprocess::PostprocessOutput;
use crate::schema::{HandlingLoadRow, SkuPsiDetailRow, SourceType, SourcingShareRow, VehicleUsageRow};

use super::round2;

/// Quantity arriving on route `e` in week `t` of the integer plan.
fn route_qty(model: &LpModel, post: &PostprocessOutput, e: usize, t: usize) -> f64 {
    post.lanes.lane_qty(e, t).map_or_else(
        || {
            let dst = model.transport_edges[e].1;
            if post.lanes.lane_dsts.contains(&dst) {
                return 0.0;
            }
            model.edge_routes[e].mult * post.ship_out.get(&(dst, t)).copied().unwrap_or(0) as f64
        },
        |q| q as f64,
    )
}

/// Quantity `p` receives from a source in week `t` of the integer plan.
pub(super) fn source_qty(model: &LpModel, post: &PostprocessOutput, p: usize, s: Source, t: usize) -> f64 {
    let get = |m: &HashMap<(usize, usize), i64>, key| m.get(&key).copied().unwrap_or(0) as f64;
    match s {
        Source::Production => get(&post.prod_raw, (p, t)),
        Source::Route(e) => route_qty(model, post, e, t),
        Source::Purchase => model.order_week(p, t).map_or(0.0, |te| get(&post.release_out, (p, te))),
    }
}

/// Goods in and out of a pair in one week: arrivals from outside the location, and shipments plus
/// deliveries. `previous` is the row of the week before.
pub(super) fn handled(row: &SkuPsiDetailRow, previous: Option<&SkuPsiDetailRow>) -> (f64, f64) {
    let inbound = (row.transport_in_qty + row.procurement_in_qty) as f64 + row.scheduled_receipt_qty;
    let open = row.sales_demand_qty + previous.map_or(0.0, |r| r.backlog_qty);
    let delivered = (open - row.shortage_qty - row.lost_qty).max(0.0);
    (inbound, row.transport_out_qty + delivered)
}

/// `(location, week) -> load` of the locations with handling settings. `psi` comes pair by pair.
pub fn handling_loads(model: &LpModel, psi: &[SkuPsiDetailRow]) -> Vec<HandlingLoadRow> {
    let mut out = Vec::new();
    for h in &model.handling {
        for (t, w) in model.weeks.iter().enumerate() {
            let (mut inbound, mut outbound) = (0.0, 0.0);
            for &(p, uom) in &h.pairs {
                let i = p * model.t_len + t;
                let (a, b) = handled(&psi[i], (t > 0).then(|| &psi[i - 1]));
                inbound += uom * a;
                outbound += uom * b;
            }
            out.push(HandlingLoadRow {
                location: h.location.clone(),
                week_start: w.clone(),
                inbound: round2(inbound),
                outbound: round2(outbound),
                max_capacity: h.cap[t],
            });
        }
    }
    out
}

/// Vehicles that carry the final plan's shipments, by ship week.
pub fn vehicle_usage(model: &LpModel, post: &PostprocessOutput) -> Vec<VehicleUsageRow> {
    let mut out = Vec::new();
    for lane in &model.vehicles {
        for (ship, w) in model.weeks.iter().enumerate() {
            let load: f64 = lane
                .edges
                .iter()
                .filter_map(|&(e, coeff)| Some((e, model.arrival_week(e, ship)?, coeff)))
                .map(|(e, td, coeff)| coeff * route_qty(model, post, e, td))
                .sum();
            if load <= 0.0 {
                continue;
            }
            for (v, n) in lane.vehicles.iter().zip(vehicles_for(load, &lane.vehicles)) {
                if n > 0.0 {
                    out.push(VehicleUsageRow {
                        from_location: lane.from.clone(),
                        to_location: lane.to.clone(),
                        ship_week: w.clone(),
                        vehicle_type: v.name.clone(),
                        vehicles: n as i64,
                        lane_load: round2(load),
                        capacity: v.capacity * n,
                        fixed_cost: round2(v.fixed_cost * n),
                    });
                }
            }
        }
    }
    out
}

/// Share of each source per item and week, for items with more than one.
pub fn sourcing_shares(model: &LpModel, post: &PostprocessOutput) -> Vec<SourcingShareRow> {
    let mut out = Vec::new();
    for (p, pair) in model.all_pairs.iter().enumerate() {
        let all = sources(model, p);
        if all.len() < 2 {
            continue;
        }
        for (t, w) in model.weeks.iter().enumerate() {
            let qty: Vec<f64> = all.iter().map(|&s| source_qty(model, post, p, s, t)).collect();
            let total: f64 = qty.iter().sum();
            if total <= 0.0 {
                continue;
            }
            for (&s, q) in all.iter().zip(qty) {
                let (source_type, from) = match s {
                    Source::Production => (SourceType::Production, None),
                    Source::Purchase => (SourceType::Procurement, None),
                    Source::Route(e) => {
                        let from = &model.all_pairs[model.transport_edges[e].0].location;
                        (SourceType::Transport, Some(from.clone()))
                    }
                };
                out.push(SourcingShareRow {
                    source_type,
                    location: pair.location.clone(),
                    sku: pair.sku.clone(),
                    from_location: from,
                    share_pct: (100.0 * q / total * 1e6).round() / 1e6,
                    valid_from: w.clone(),
                    valid_to: w.clone(),
                    qty: round2(q),
                });
            }
        }
    }
    out
}
