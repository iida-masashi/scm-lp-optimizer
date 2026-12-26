//! Plan analytics: line utilization, transport flows, SKU PSI and root-cause diagnosis.

use std::collections::{BTreeSet, HashMap};

use crate::lp_model::objective::{unit_costs, ObjectiveCoeffs};
use crate::lp_model::{FormulatedLp, LpModel};
use crate::postprocess::{made, split_by_weight, Lanes, PairWeekKey, RequestLookup, Runs};
use crate::schema::{
    Bottleneck, ExpiredStock, LineSkuBreakdown, LineUtilizationRow, OptimizeRequestPayload, SkuPsiDetailRow,
    SubstitutionFlowRow, TransportFlowRow, TransportRouteRow,
};

mod costs;
mod demand;
mod deviations;
mod diagnosis;
mod logistics;
mod plan;

pub use costs::{compute_cost_summary, ReportedPlan};
pub use demand::{demand_fulfillment, SegmentWeek};
pub use deviations::{compute_capacity_deviations, line_use, LineUse};
pub use diagnosis::compute_root_causes;
pub use logistics::{handling_loads, sourcing_shares, vehicle_usage};
pub use plan::PlanView;

fn round2(val: f64) -> f64 {
    (val * 100.0).round() / 100.0
}

/// Compute weekly production line utilization rows and SKU breakdowns.
pub fn compute_line_utilizations(
    prod_raw: &HashMap<PairWeekKey, i64>,
    line_use: &LineUse,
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
            rows.push(line_week_row(prod_raw, line_use, runs, model, bottlenecks, &pairs, &week));
        }
    }
    rows
}

/// `(location, line_id)`.
type LineKey = (String, String);

/// Lines to report (the request's lines, then lines and `DEFAULT` location pseudo-lines that
/// producible pairs use, first-seen order) and the makers on each.
fn utilization_lines(
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> (Vec<LineKey>, HashMap<LineKey, Vec<usize>>) {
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
    for p in model.all_makers() {
        let pair = &model.all_pairs[model.maker_pair(p)];
        let line = model.maker_line(p);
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

/// An item on a line in one week. `load` is `qty` in the capacity's units: more where the line is less efficient,
/// and with the setup, as are the `hours`.
struct LineItem {
    p: usize,
    qty: i64,
    load: f64,
    hours: f64,
    setup_hours: f64,
    setup_start: bool,
    alternate: bool,
}

fn line_week_row(
    prod_raw: &HashMap<PairWeekKey, i64>,
    line_use: &LineUse,
    runs: &Runs,
    model: &LpModel,
    bottlenecks: &[Bottleneck],
    pairs: &[usize],
    lw: &LineWeek<'_>,
) -> LineUtilizationRow {
    let LineWeek { loc, line_id, t, w, avail_hours, max_cap_qty, use_time_based } = *lw;
    // Hours that `load` units of `p` take.
    let hours_of = |p: usize, load: f64| -> f64 {
        if let Some(hours) = model.hours_per_unit(p, t) {
            load * hours
        } else if max_cap_qty > 0.0 && avail_hours > 0.0 {
            load * (avail_hours / max_cap_qty)
        } else {
            0.0
        }
    };
    let edges = || model.alt_line_edges.iter().enumerate();
    let made_on = |e: usize| line_use.alternate.get(&(e, t)).copied().unwrap_or(0.0);
    let setup_of = |m: usize, edge: Option<usize>| line_use.setup_hours.get(&(m, edge, t)).copied().unwrap_or(0.0);
    let mut items: Vec<LineItem> = Vec::new();
    for &p in pairs {
        let elsewhere = || edges().filter(|(_, edge)| edge.p == p).map(|(e, _)| made_on(e));
        let made = made(model, prod_raw, p, t);
        let load = made as f64 - elsewhere().sum::<f64>();
        items.push(LineItem {
            p,
            qty: made - elsewhere().map(|q| q.round() as i64).sum::<i64>(),
            load: load + model.setup_units(loc, line_id, setup_of(p, None)),
            hours: hours_of(p, load) + setup_of(p, None),
            setup_hours: setup_of(p, None),
            setup_start: model.carries_setup(p, t) && runs.starts(model, prod_raw, p, t),
            alternate: false,
        });
    }
    for (e, edge) in edges().filter(|(_, edge)| edge.location == loc && edge.alt_line == line_id) {
        let qty = made_on(e);
        if qty > 0.0 {
            let load = qty / edge.efficiency;
            let setup_hours = setup_of(edge.p, Some(e));
            items.push(LineItem {
                p: edge.p,
                qty: qty.round() as i64,
                load: load + model.setup_units(loc, line_id, setup_hours),
                hours: hours_of(edge.p, load) + setup_hours,
                setup_hours,
                setup_start: false,
                alternate: true,
            });
        }
    }
    let used_qty: i64 = items.iter().map(|i| i.qty).sum();
    let used_hours: f64 = items.iter().map(|i| i.hours).sum();
    let setup_hours: f64 = items.iter().map(|i| i.setup_hours).sum();
    let used_load: f64 = items.iter().map(|i| i.load).sum();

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
    let util_pct = share_of(used_hours, used_load);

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

    let sku_breakdown = items
        .into_iter()
        .map(|i| LineSkuBreakdown {
            sku: model.all_pairs[model.maker_pair(i.p)].sku.clone(),
            production_qty: i.qty,
            used_hours: round2(i.hours),
            setup_hours: round2(i.setup_hours),
            share_pct: round2(share_of(i.hours, i.load)),
            setup_start: i.setup_start,
            alternate: i.alternate,
            recipe_id: model.recipe(i.p).map(|r| r.id.clone()),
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
        setup_hours: round2(setup_hours),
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
#[allow(clippy::too_many_arguments)]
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
    let (runs, lp, substitution) = (&Runs::default(), None, &[]);
    let plan = PlanView { model, lp, x, prod_raw, replen_out, release_out, ship_out, lanes, runs, substitution };
    compute_psi_and_segments(&plan, req).0
}

/// [`compute_sku_psi_details`] plus what each demand segment gets.
pub fn compute_psi_and_segments(plan: &PlanView<'_>, req: &OptimizeRequestPayload) -> (Vec<SkuPsiDetailRow>, Vec<SegmentWeek>) {
    let model = plan.model;
    let k = unit_costs(model, &req.config);
    let requests = RequestLookup::new(req);
    let mut segments = Vec::new();
    let mut rows = Vec::with_capacity(model.n * model.t_len);
    for p in 0..model.n {
        pair_rows(plan, req, &requests, &k, p, &mut rows, &mut segments);
    }
    (rows, segments)
}

/// The weeks of one pair, each starting with the stock and the backlog of the week before.
fn pair_rows(
    plan: &PlanView<'_>,
    req: &OptimizeRequestPayload,
    requests: &RequestLookup<'_>,
    k: &ObjectiveCoeffs,
    p: usize,
    rows: &mut Vec<SkuPsiDetailRow>,
    segments: &mut Vec<SegmentWeek>,
) {
    let model = plan.model;
    let pair = &model.all_pairs[p];
    let key = model.key(p);
    let line_id = model.lookups.sku_to_line.get(&key).cloned();
    let mut opening_inv = *model.lookups.init_inv_map.get(&key).unwrap_or(&0.0);
    let is_backorder = model.backorder_pairs.contains(&p);
    let mut backlog_in = 0.0;
    let shelf_life = model.shelf_life.get(&p);
    let mut receipts: Vec<f64> = Vec::with_capacity(model.t_len);
    let mut open_demand = demand::OpenDemand::new(model, &req.config, k, p);

    for (t, w) in model.weeks.iter().enumerate() {
        let q = plan.flows(p, t);
        let mut expired = q.expired;
        receipts.push(q.received());
        let net_balance = q.net_balance(opening_inv, backlog_in);
        let uncovered = plan.uncovered(p, t, net_balance, q.sales + backlog_in);
        let (mut ending_inv, mut shortage_qty) = plan.stock_and_shortage(p, t, net_balance + uncovered, open_demand.is_some());

        let mut over_age = shelf_life.map_or(0.0, |s| round2(s.too_old(t, ending_inv, &receipts)));
        if model.options[p].expired_stock == ExpiredStock::Dispose {
            expired += over_age;
            ending_inv = round2(ending_inv - over_age);
            over_age = 0.0;
        }
        let mut lost_qty = 0.0;
        if let Some(d) = &mut open_demand {
            let (open, lost) = d.serve(t, shortage_qty, segments);
            if is_backorder {
                (shortage_qty, lost_qty) = (round2(open), round2(lost));
            }
        }
        let backlog_qty = if is_backorder { shortage_qty } else { 0.0 };
        let production_request = match requests.get(&pair.location, &pair.sku, w) {
            Some(("production_qty", q)) => q,
            _ => q.produced,
        };
        let ss_target = round2(model.target_inv[p][t]);
        let max_inventory = model.soft.max_inventory.get(&p);

        rows.push(SkuPsiDetailRow {
            location: pair.location.clone(),
            sku: pair.sku.clone(),
            week_start: w.clone(),
            opening_inv: round2(opening_inv),
            production_qty: q.produced,
            production_request,
            transport_in_qty: q.transport_in(),
            procurement_in_qty: q.purchased,
            order_release_qty: PlanView::qty(plan.release_out, p, t),
            scheduled_receipt_qty: round2(q.scheduled),
            expired_qty: round2(expired),
            over_age_qty: over_age,
            substituted_qty: round2(q.substituted),
            substitute_out_qty: round2(q.used_for_others),
            uncovered_fixed_qty: round2(uncovered),
            external_supply_qty: round2(q.external),
            sales_demand_qty: round2(q.sales),
            bom_demand_qty: round2(q.components),
            transport_out_qty: round2(q.shipped),
            ending_inv,
            safety_stock_target: ss_target,
            safety_stock_deficit: if ss_target > ending_inv { round2(ss_target - ending_inv) } else { 0.0 },
            excess_inventory_qty: max_inventory.map_or(0.0, |m| round2((ending_inv - m.max).max(0.0))),
            shortage_qty,
            lp_shortage_qty: plan.lp_shortage(p, t),
            backlog_qty,
            lost_qty,
            can_produce: pair.can_produce,
            can_replenish: pair.can_replenish,
            can_procure: pair.can_procure,
            line_id: line_id.clone(),
        });
        opening_inv = ending_inv;
        backlog_in = backlog_qty;
    }
}
