//! Plan analytics: line utilization, transport flows, SKU PSI and root-cause diagnosis.

use std::collections::{BTreeSet, HashMap};

use crate::lp_model::objective::unit_costs;
use crate::lp_model::freeze::receipt_is_fixed;
use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_I, SLOT_U};
use crate::postprocess::{bom_out_qty, split_by_weight, transport_out_qty, Lanes, PairWeekKey, RequestLookup, Runs};
use crate::schema::{
    Bottleneck, ExpiredStock, LineSkuBreakdown, LineUtilizationRow, OptimizeRequestPayload, SkuPsiDetailRow,
    SubstitutionFlowRow, TransportFlowRow, TransportRouteRow,
};

mod costs;
mod demand;
mod deviations;
mod diagnosis;
mod logistics;

pub use costs::compute_cost_summary;
pub use demand::{demand_fulfillment, SegmentWeek};
pub use deviations::compute_capacity_deviations;
pub use diagnosis::compute_root_causes;
pub use logistics::{handling_loads, sourcing_shares, vehicle_usage};

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

/// Compute weekly production line utilization rows and SKU breakdowns.
pub fn compute_line_utilizations(
    prod_raw: &HashMap<PairWeekKey, i64>,
    runs: &Runs,
    model: &LpModel,
    req: &OptimizeRequestPayload,
    bottlenecks: &[Bottleneck],
) -> Vec<LineUtilizationRow> {
    let (line_keys, line_to_pairs) = utilization_lines(model, req);
    let mut rows = Vec::new();
    for (loc, line_id) in line_keys {
        let lk = (loc.clone(), line_id.clone());
        let pairs = line_to_pairs.get(&lk).cloned().unwrap_or_default();
        let base_hours = *model.lookups.line_hours.get(&lk).unwrap_or(&0.0);
        let base_cap = *model
            .lookups
            .line_capacity
            .get(&lk)
            .or_else(|| model.lookups.location_capacity.get(&loc))
            .unwrap_or(&0.0);
        let use_time_based = !pairs.is_empty() && model.line_is_time_based(&loc, &line_id, &pairs);

        for (t, w) in model.weeks.iter().enumerate() {
            let avail_hours = *model
                .calendar
                .hours_t
                .get(&(loc.clone(), line_id.clone(), t))
                .unwrap_or(&base_hours);
            let max_cap_qty = *model
                .calendar
                .line_cap_t
                .get(&(loc.clone(), line_id.clone(), t))
                .unwrap_or(&base_cap);
            let week = LineWeek { loc: &loc, line_id: &line_id, t, w, avail_hours, max_cap_qty, use_time_based };
            rows.push(line_week_row(prod_raw, runs, model, bottlenecks, &pairs, &week));
        }
    }
    rows
}

/// Lines to report (the request's lines, then lines and `DEFAULT` location pseudo-lines that
/// producible pairs use, first-seen order) and the producible pairs on each.
fn utilization_lines(
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> (Vec<(String, String)>, HashMap<(String, String), Vec<usize>>) {
    let mut line_keys: Vec<(String, String)> = Vec::new();
    let mut seen_lines: BTreeSet<(String, String)> = BTreeSet::new();
    let mut push = |k: (String, String)| {
        if seen_lines.insert(k.clone()) {
            line_keys.push(k);
        }
    };
    for l in &req.lines {
        push((l.location.clone(), l.line_id.clone()));
    }
    let mut line_to_pairs: HashMap<(String, String), Vec<usize>> = HashMap::new();
    for (p, pair) in model.all_pairs.iter().enumerate() {
        if !pair.can_produce {
            continue;
        }
        let line = model.lookups.sku_to_line.get(&model.key(p));
        if let Some(line_id) = line {
            push((pair.location.clone(), line_id.clone()));
        } else if model.lookups.location_capacity.contains_key(&pair.location) {
            push((pair.location.clone(), "DEFAULT".to_string()));
        }
        let line_id = line.cloned().unwrap_or_else(|| "DEFAULT".to_string());
        line_to_pairs.entry((pair.location.clone(), line_id)).or_default().push(p);
    }
    (line_keys, line_to_pairs)
}

/// One line in one week, with its capacity in both units.
struct LineWeek<'a> {
    loc: &'a str,
    line_id: &'a str,
    t: usize,
    w: &'a str,
    avail_hours: f64,
    max_cap_qty: f64,
    use_time_based: bool,
}

fn line_week_row(
    prod_raw: &HashMap<PairWeekKey, i64>,
    runs: &Runs,
    model: &LpModel,
    bottlenecks: &[Bottleneck],
    pairs: &[usize],
    lw: &LineWeek<'_>,
) -> LineUtilizationRow {
    let LineWeek { loc, line_id, t, w, avail_hours, max_cap_qty, use_time_based } = *lw;
    let mut used_qty: i64 = 0;
    let mut used_hours: f64 = 0.0;
    let mut sku_items: Vec<(String, i64, f64, bool)> = Vec::new();

    for &p in pairs {
        let qty = *prod_raw.get(&(p, t)).unwrap_or(&0);
        let sku = model.all_pairs[p].sku.clone();
        let hrs = if let Some(hours) = model.hours_per_unit(p, t) {
            (qty as f64) * hours
        } else if max_cap_qty > 0.0 && avail_hours > 0.0 {
            (qty as f64) * (avail_hours / max_cap_qty)
        } else {
            0.0
        };
        used_qty += qty;
        used_hours += hrs;
        sku_items.push((sku, qty, hrs, model.carries_setup(p, t) && runs.starts(prod_raw, p, t)));
    }

    // Share of the week's capacity, in hours or units depending on the line mode.
    let share_of = |hours: f64, qty: f64| -> f64 {
        if use_time_based && avail_hours > 0.0 {
            (hours / avail_hours) * 100.0
        } else if max_cap_qty > 0.0 {
            (qty / max_cap_qty) * 100.0
        } else {
            0.0
        }
    };
    let util_pct = share_of(used_hours, used_qty as f64);

    let descs = [
        format!("Line Time Capacity at {loc} ({line_id}) in Week {w}"),
        format!("Line Qty Capacity at {loc} ({line_id}) in Week {w}"),
        format!("Location Capacity at {loc} in Week {w}"),
    ];
    let shadow_price = bottlenecks
        .iter()
        .find(|b| descs.contains(&b.description))
        .map(|b| b.marginal_value.abs())
        .unwrap_or(0.0);

    let sku_breakdown = sku_items
        .into_iter()
        .map(|(sku, q, h, setup_start)| LineSkuBreakdown {
            sku,
            production_qty: q,
            used_hours: round2(h),
            share_pct: round2(share_of(h, q as f64)),
            setup_start,
        })
        .collect();

    LineUtilizationRow {
        location: loc.to_string(),
        line_id: line_id.to_string(),
        week_start: w.to_string(),
        capacity_mode: if use_time_based { "hours" } else { "quantity" }.to_string(),
        used_quantity: used_qty,
        max_capacity_quantity: round2(max_cap_qty),
        used_hours: round2(used_hours),
        available_hours: round2(avail_hours),
        utilization_pct: round2(util_pct),
        is_bottleneck: shadow_price > 1e-4 || util_pct >= 99.5,
        shadow_price: round2(shadow_price),
        sku_breakdown,
    }
}

/// Compute route-level inter-location transport flows across all weeks.
///
/// Each destination's arrivals (`ship_out`, after rounding and clipping) are split over its routes
/// the way the plan uses them: by the LP's per-route `TR` flow under dynamic sourcing, otherwise
/// by the route multiplier (quota share, or 1 for the single-source winner and 0 for the rest).
/// Every route gets a row per week, 0 when unused.
pub fn compute_transport_flows(
    ship_out: &HashMap<PairWeekKey, i64>,
    lanes: &Lanes,
    x: &[f64],
    lp: &FormulatedLp,
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> Vec<TransportFlowRow> {
    let mut flows = Vec::new();
    let mut dst_routes: HashMap<(String, String), Vec<(usize, &TransportRouteRow)>> = HashMap::new();
    for (i, r) in req.transport_routes.iter().enumerate() {
        dst_routes.entry((r.to_location.clone(), r.sku.clone())).or_default().push((i, r));
    }

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let Some(routes) = dst_routes.get(&(pair.location.clone(), pair.sku.clone())) else {
            continue;
        };
        let weights: Vec<RouteWeight> = routes.iter().map(|&(i, _)| route_weight(model, lp, p, i)).collect();

        for (t, arrival_w) in model.weeks.iter().enumerate() {
            let qtys: Vec<i64> = if lanes.lane_dsts.contains(&p) {
                // Planned per route: the per-lane shipments after rounding and clipping.
                routes
                    .iter()
                    .map(|&(i, _)| model.edge_index.of_route(i).and_then(|e| lanes.lane_qty(e, t)).unwrap_or(0))
                    .collect()
            } else {
                let total = *ship_out.get(&(p, t)).unwrap_or(&0);
                let w: Vec<f64> = weights.iter().map(|rw| rw.at(x, t)).collect();
                split_by_weight(total, &w)
            };

            for (&(i, r), route_qty) in routes.iter().zip(qtys) {
                let lt = model.edge_index.of_route(i)
                    .map_or(r.transport_lt.unwrap_or(0).max(0), |e| t as i64 - model.ship_start(e, t));
                let ship_w = if (t as i64) >= lt {
                    model.weeks[(t as i64 - lt) as usize].clone()
                } else {
                    format!("{} (期首/先行出荷)", model.weeks[0])
                };
                let unit_cost = r.transport_cost_per_unit.unwrap_or(0.0);
                flows.push(TransportFlowRow {
                    from_location: r.from_location.clone(),
                    to_location: r.to_location.clone(),
                    sku: r.sku.clone(),
                    ship_week: ship_w,
                    arrival_week: arrival_w.clone(),
                    transport_lt: lt,
                    qty: route_qty,
                    unit_cost: round2(unit_cost),
                    total_cost: round2((route_qty as f64) * unit_cost),
                });
            }
        }
    }

    flows
}

/// How much of a destination's weekly arrivals one route carries.
enum RouteWeight {
    /// Constant share (route multiplier).
    Fixed(f64),
    /// LP flow column block of the route (`TR[e, t]` at `base + t`).
    Flow { base: usize },
}

impl RouteWeight {
    fn at(&self, x: &[f64], t: usize) -> f64 {
        match *self {
            RouteWeight::Fixed(m) => m,
            RouteWeight::Flow { base } => x[base + t].max(0.0),
        }
    }
}

/// Share of the destination's arrivals a route carries when lanes are not tracked: the LP flow
/// under dynamic sourcing (legacy mode), else the route multiplier.
fn route_weight(model: &LpModel, lp: &FormulatedLp, dst_p: usize, route: usize) -> RouteWeight {
    let Some(e) = model.edge_index.of_route(route) else {
        return RouteWeight::Fixed(0.0);
    };
    let is_dynamic = model.dynamic_transport_edges.iter().any(|e| e.1 == dst_p);
    match lp.tr_base {
        Some(tr_base) if is_dynamic => RouteWeight::Flow { base: tr_base + e * model.t_len },
        _ => RouteWeight::Fixed(model.edge_routes[e].mult),
    }
}

/// What cells that are planned draw on supplier `p` in week `t`.
fn scope_draws(
    model: &LpModel,
    prod_raw: &HashMap<PairWeekKey, i64>,
    ship_out: &HashMap<PairWeekKey, i64>,
    lanes: &Lanes,
    runs: &Runs,
    p: usize,
    t: usize,
) -> f64 {
    let planned = |parent: usize, tp: usize| !model.protected_p.contains(&(parent, tp));
    let made = |parent: usize, tp: usize| prod_raw.get(&(parent, tp)).copied().unwrap_or(0) as f64;
    let components: f64 =
        model.bom_draws(p, t).into_iter().filter(|d| planned(d.0, d.1)).map(|(parent, tp, qty)| qty * made(parent, tp)).sum();
    let per_run: f64 = model
        .bom_fixed_draws(p, t)
        .into_iter()
        .filter(|d| planned(d.0, d.1) && runs.starts(prod_raw, d.0, d.1))
        .map(|d| d.2)
        .sum();
    let shipped: f64 = lanes
        .legs(model, p, t)
        .iter()
        .filter(|leg| !receipt_is_fixed(model, leg.dst, leg.td))
        .map(|leg| lanes.qty(leg, ship_out))
        .sum();
    components + per_run + shipped
}

/// The rows of `substitution_flows`.
pub fn substitution_flows(model: &LpModel, flows: &[Vec<f64>]) -> Vec<SubstitutionFlowRow> {
    let mut out = Vec::new();
    for (e, f) in model.substitution.edges.iter().zip(flows) {
        for (t, &q) in f.iter().enumerate().filter(|(_, &q)| round2(q) > 0.0) {
            out.push(SubstitutionFlowRow {
                location: model.all_pairs[e.demand].location.clone(),
                week_start: model.weeks[t].clone(),
                demand_sku: model.all_pairs[e.demand].sku.clone(),
                demand_qty: round2(q),
                used_sku: model.all_pairs[e.used].sku.clone(),
                used_qty: round2(e.ratio * q),
            });
        }
    }
    out
}

/// Compute SKU-level weekly PSI (Opening Inv, Production, Transport In, Procurement In,
/// Scheduled Receipts, Sales, BOM Demand, Transport Out, Ending Inv, Safety Stock, Shortage).
pub fn compute_sku_psi_details(
    prod_raw: &HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    release_out: &HashMap<PairWeekKey, i64>,
    ship_out: &HashMap<PairWeekKey, i64>,
    lanes: &Lanes,
    x: &[f64],
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> Vec<SkuPsiDetailRow> {
    compute_psi_and_segments(prod_raw, replen_out, release_out, ship_out, lanes, &Runs::default(), x, None, &[], model, req).0
}

/// [`compute_sku_psi_details`] plus what each demand segment gets.
#[allow(clippy::too_many_arguments)]
pub fn compute_psi_and_segments(
    prod_raw: &HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    release_out: &HashMap<PairWeekKey, i64>,
    ship_out: &HashMap<PairWeekKey, i64>,
    lanes: &Lanes,
    runs: &Runs,
    x: &[f64],
    lp: Option<&FormulatedLp>,
    substitution: &[Vec<f64>],
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> (Vec<SkuPsiDetailRow>, Vec<SegmentWeek>) {
    let k = unit_costs(model, &req.config);
    let mut segments = Vec::new();
    let t_len = model.t_len;
    let mut rows = Vec::with_capacity(model.n * t_len);

    let requests = RequestLookup::new(req);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let key = model.key(p);
        let line_id = model.lookups.sku_to_line.get(&key).cloned();
        let mut opening_inv = *model.lookups.init_inv_map.get(&key).unwrap_or(&0.0);
        let is_backorder = model.backorder_pairs.contains(&p);
        let mut backlog_in = 0.0;
        let shelf_life = model.shelf_life.get(&p);
        let mut receipts: Vec<f64> = Vec::with_capacity(t_len);
        let mut open_demand = demand::OpenDemand::new(model, &req.config, &k, p);

        for (t, w) in model.weeks.iter().enumerate() {
            let prod_qty = *prod_raw.get(&(p, t)).unwrap_or(&0);
            let order_release = *release_out.get(&(p, t)).unwrap_or(&0);
            // Purchases arriving this week: orders released `procurement_lt` earlier, or firmed
            // purchases ordered before the horizon (part of the committed replenishment_qty).
            let procurement_in = match model.order_week(p, t) {
                Some(t_order) if pair.can_procure => *release_out.get(&(p, t_order)).unwrap_or(&0),
                _ => model.firm_purchase_rhs.get(&(p, t)).map_or(0, |a| a.round() as i64),
            };
            let total_replen = *replen_out.get(&(p, t)).unwrap_or(&0);
            let transport_in = (total_replen - procurement_in).max(0);

            let sr_qty = model
                .receipts
                .as_ref()
                .map(|r| r[p][t])
                .unwrap_or(0.0);

            let mut expired = model.projected_expiries.as_ref().map_or(0.0, |e| e[p][t]);
            let sales_qty = model.fact(p, t).map(|f| f.sales_qty).unwrap_or(0.0);
            let bom_demand = bom_out_qty(model, prod_raw, runs, p, t);
            let transport_out = transport_out_qty(model, lanes, ship_out, p, t);

            let prod_request = match requests.get(&pair.location, &pair.sku, w) {
                Some(("production_qty", q)) => q,
                _ => prod_qty,
            };

            // Same balance as the LP row: expiries leave stock, and a backorder SKU must also serve
            // the backlog carried in; what stays unmet is carried on (backorder) or lost.
            receipts.push((prod_qty as f64) + (total_replen as f64) + sr_qty);
            let (mut covered, mut used_for_others) = (0.0, 0.0);
            for (e, f) in model.substitution.edges.iter().zip(substitution) {
                covered += if e.demand == p { f[t] } else { 0.0 };
                used_for_others += if e.used == p { e.ratio * f[t] } else { 0.0 };
            }
            let external = if model.freeze.unlimited.contains(&p) {
                scope_draws(model, prod_raw, ship_out, lanes, runs, p, t)
            } else {
                0.0
            };
            let total_supply = opening_inv + receipts[t] - expired + covered + external;
            let total_demand = sales_qty + bom_demand + transport_out + backlog_in + used_for_others;
            let mut net_balance = total_supply - total_demand;
            // Of what is missing, sales demand can only be short by itself; the rest is the uncovered need
            // of fixed orders.
            let need = model.freeze.need.get(p).map_or(0.0, |n| n[t]);
            let uncovered = if need > 0.0 && net_balance < 0.0 {
                let missing = -net_balance;
                let solver = lp.and_then(|lp| lp.soft.uncovered.get(&(p, t))).map_or(0.0, |&c| model.plan_value(x[c]));
                solver.max(missing - sales_qty - backlog_in).min(missing).min(need)
            } else {
                0.0
            };
            net_balance += uncovered;

            // With demand classes the solver may leave a less important demand open to keep stock for a
            // more important one later; the plan keeps that stock too.
            let lp_lost: f64 =
                lp.and_then(|lp| lp.soft.lost.get(&(p, t))).into_iter().flatten().map(|&col| x[col].max(0.0)).sum();
            let handling_limited =
                model.handling.iter().any(|h| h.cap[t].is_some() && h.pairs.iter().any(|x| x.0 == p));
            let withheld = if handling_limited {
                // The solver's deliveries are what the location can handle.
                let open = x[var_idx(p, t, SLOT_U, t_len)].max(0.0) + lp_lost;
                model.plan_value(open - (-net_balance).max(0.0))
            } else if open_demand.is_some() {
                let lp = |slot| x[var_idx(p, t, slot, t_len)];
                let held = model.plan_value(lp(SLOT_I) - net_balance.max(0.0));
                held.min(model.plan_value(lp(SLOT_U) + lp_lost - (-net_balance).max(0.0)))
            } else {
                0.0
            };
            let (mut ending_inv, mut shortage_qty) = if withheld > 0.0 {
                (round2(net_balance.max(0.0) + withheld), round2((-net_balance).max(0.0) + withheld))
            } else if net_balance >= 0.0 {
                (round2(net_balance), 0.0)
            } else {
                (0.0, round2(-net_balance))
            };
            let mut over_age = shelf_life.map_or(0.0, |s| round2(s.too_old(t, ending_inv, &receipts)));
            if req.config.expired_stock == ExpiredStock::Dispose {
                expired += over_age;
                ending_inv = round2(ending_inv - over_age);
                over_age = 0.0;
            }
            let mut lost_qty = 0.0;
            if let Some(d) = &mut open_demand {
                let (open, lost) = d.serve(t, shortage_qty, &mut segments);
                if is_backorder {
                    (shortage_qty, lost_qty) = (round2(open), round2(lost));
                }
            }
            let backlog_out = if is_backorder { shortage_qty } else { 0.0 };

            let lp_shortage = {
                let u_val = x[var_idx(p, t, SLOT_U, t_len)] + lp_lost;
                if u_val > 1e-5 {
                    round2(u_val)
                } else {
                    0.0
                }
            };

            let ss_target = round2(model.target_inv[p][t]);
            let ss_deficit = if ss_target > ending_inv {
                round2(ss_target - ending_inv)
            } else {
                0.0
            };

            rows.push(SkuPsiDetailRow {
                location: pair.location.clone(),
                sku: pair.sku.clone(),
                week_start: w.clone(),
                opening_inv: round2(opening_inv),
                production_qty: prod_qty,
                production_request: prod_request,
                transport_in_qty: transport_in,
                procurement_in_qty: procurement_in,
                order_release_qty: order_release,
                scheduled_receipt_qty: round2(sr_qty),
                expired_qty: round2(expired),
                over_age_qty: over_age,
                substituted_qty: round2(covered),
                substitute_out_qty: round2(used_for_others),
                uncovered_fixed_qty: round2(uncovered),
                external_supply_qty: round2(external),
                sales_demand_qty: round2(sales_qty),
                bom_demand_qty: round2(bom_demand),
                transport_out_qty: round2(transport_out),
                ending_inv,
                safety_stock_target: ss_target,
                safety_stock_deficit: ss_deficit,
                excess_inventory_qty: model.soft.max_inventory.get(&p).map_or(0.0, |m| round2((ending_inv - m.max).max(0.0))),
                shortage_qty,
                lp_shortage_qty: lp_shortage,
                backlog_qty: backlog_out,
                lost_qty,
                can_produce: pair.can_produce,
                can_replenish: pair.can_replenish,
                can_procure: pair.can_procure,
                line_id: line_id.clone(),
            });

            opening_inv = ending_inv;
            backlog_in = backlog_out;
        }
    }

    (rows, segments)
}
