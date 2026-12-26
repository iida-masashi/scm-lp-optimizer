//! Handling of goods at a location (capacity and cost of everything that arrives and leaves) and
//! vehicles with a fixed cost per trip.

use std::collections::{BTreeMap, HashMap};

use crate::lookups::storage_uom_coeff;
use crate::schema::{ModelWarning, OptimizeRequestPayload, OptimizerError, SolverConfig, SourceType};

use super::lp::FormulatedLp;
use super::limits::edge_flow;
use super::soft::SoftKind;
use super::{var_idx, LpModel, SLOT_E, SLOT_R, SLOT_U};

/// Handling at one location. Inbound: transport and purchase arrivals, scheduled receipts. Outbound:
/// shipments to other locations and deliveries of demand. Production moves nothing.
#[derive(Debug, Clone)]
pub struct Handling {
    pub location: String,
    pub in_cost: f64,
    pub out_cost: f64,
    /// `(pair, capacity units per base unit)`.
    pub pairs: Vec<(usize, f64)>,
    /// Limit per week on inbound plus outbound.
    pub cap: Vec<Option<f64>>,
}

#[derive(Debug, Clone)]
pub struct Vehicle {
    pub name: String,
    pub capacity: f64,
    pub fixed_cost: f64,
    pub max: Option<f64>,
}

/// The vehicles that may run on one lane.
#[derive(Debug, Clone)]
pub struct VehicleLane {
    pub from: String,
    pub to: String,
    /// `(transport_edges index, load units per base unit)`.
    pub edges: Vec<(usize, f64)>,
    pub vehicles: Vec<Vehicle>,
}

/// Most vehicle types per lane.
const MAX_TYPES: usize = 3;

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let bad = |v: f64| !v.is_finite() || v < 0.0;
    let costs = |l: &crate::schema::LocationRow| [l.inbound_handling_cost, l.outbound_handling_cost];
    if let Some(l) = req.locations.iter().find(|l| costs(l).into_iter().flatten().any(bad)) {
        return err(format!("locations の荷役コストには 0 以上の値を指定してください（{}）。", l.location));
    }
    if let Some(r) = req.handling_capacities.iter().find(|r| bad(r.max_capacity)) {
        return err(format!("handling_capacities.max_capacity には 0 以上の値を指定してください（{}）。", r.location));
    }
    let mut types: HashMap<(&str, &str), usize> = HashMap::new();
    for r in &req.transport_vehicles {
        let at = format!("{} -> {}", r.from_location, r.to_location);
        if bad(r.capacity) || r.capacity <= 0.0 || bad(r.fixed_cost) || r.max_vehicles.is_some_and(|m| m < 0) {
            return err(format!("transport_vehicles の capacity には正の値、fixed_cost と max_vehicles には 0 以上の値を指定してください（{at}）。"));
        }
        let n = types.entry((&r.from_location, &r.to_location)).or_insert(0);
        *n += 1;
        if *n > MAX_TYPES {
            return err(format!("transport_vehicles の車種は1区間につき {MAX_TYPES} 種類までです（{at}）。"));
        }
    }
    let days = |i: &crate::schema::ItemLocationRow| [i.goods_receipt_days, i.goods_issue_days];
    if let Some(i) = req.item_locations.iter().find(|i| days(i).into_iter().flatten().any(bad)) {
        return err(format!("item_locations の goods_receipt_days と goods_issue_days には 0 以上の値を指定してください（{}/{}）。", i.location, i.sku));
    }
    let used = req.locations.iter().any(|l| costs(l).into_iter().any(|c| c.is_some()))
        || !req.handling_capacities.is_empty()
        || !req.transport_vehicles.is_empty()
        || uses_processing_times(req);
    if used && req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では、荷役・輸送手段・入出庫の処理時間を使えません。".into());
    }
    Ok(())
}

fn uses_processing_times(req: &OptimizeRequestPayload) -> bool {
    req.item_locations.iter().any(|i| i.goods_receipt_days.is_some() || i.goods_issue_days.is_some())
}

/// The request with goods issue and receipt times added to the lead times of routes and purchases, or
/// `None` if there are none. The days of both ends are added up, then rounded up to whole weeks.
pub fn with_processing_times(req: &OptimizeRequestPayload) -> Option<OptimizeRequestPayload> {
    if !uses_processing_times(req) || req.config.legacy_openscm_parity {
        return None;
    }
    let of = |f: fn(&crate::schema::ItemLocationRow) -> Option<f64>| -> HashMap<(String, String), f64> {
        req.item_locations.iter().filter_map(|i| Some(((i.location.clone(), i.sku.clone()), f(i)?))).collect()
    };
    let (receipt, issue) = (of(|i| i.goods_receipt_days), of(|i| i.goods_issue_days));
    let at = |m: &HashMap<(String, String), f64>, loc: &str, sku: &str| {
        m.get(&(loc.to_string(), sku.to_string())).copied().unwrap_or(0.0).max(0.0)
    };
    let weeks = |days: f64| (days / 7.0 - 1e-9).ceil().max(0.0) as i64;
    let mut out = req.clone();
    for r in &mut out.transport_routes {
        let extra = weeks(at(&issue, &r.from_location, &r.sku) + at(&receipt, &r.to_location, &r.sku));
        if extra > 0 {
            r.transport_lt = Some(r.transport_lt.unwrap_or(0) + extra);
        }
    }
    for i in &mut out.item_locations {
        let extra = weeks(i.goods_receipt_days.unwrap_or(0.0));
        if extra > 0 {
            i.procurement_lt_weeks = Some(i.procurement_lt_weeks.unwrap_or(0) + extra);
        }
    }
    for r in &mut out.lead_time_periods {
        let own = at(&receipt, &r.location, &r.sku);
        r.lead_time_weeks += match r.source_type {
            SourceType::Production => 0,
            SourceType::Procurement => weeks(own),
            SourceType::Transport => weeks(own + at(&issue, r.from_location.as_deref().unwrap_or(""), &r.sku)),
        };
    }
    Some(out)
}

fn clean_uom(uom: &Option<String>) -> Option<String> {
    uom.as_deref().map(|u| u.trim().to_uppercase()).filter(|u| !u.is_empty() && u != "BASE")
}

fn warning(code: &str, location: &str, week: Option<&str>, message: String) -> ModelWarning {
    let (location, week) = (Some(location.to_string()), week.map(str::to_string));
    ModelWarning { code: code.to_string(), location, sku: None, week, message }
}

/// Resolve the request's rows to `model.handling` and `model.vehicles`.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    let mut warnings = Vec::new();
    model.handling = resolve_handling(model, req, &mut warnings);
    model.vehicles = resolve_vehicles(model, req, &mut warnings);
    model.warnings.extend(warnings);
}

fn resolve_handling(model: &LpModel, req: &OptimizeRequestPayload, warnings: &mut Vec<ModelWarning>) -> Vec<Handling> {
    // One entry per location and unit; the costs go with the first.
    let mut handling: BTreeMap<(String, Option<String>), Handling> = BTreeMap::new();
    let entry = |location: &str, uom: Option<String>| {
        let pairs = model
            .all_pairs
            .iter()
            .enumerate()
            .filter(|(_, pair)| pair.location == location)
            .map(|(p, pair)| (p, storage_uom_coeff(&pair.sku, uom.as_ref(), &model.lookups.uom_factors)))
            .collect();
        Handling { location: location.to_string(), in_cost: 0.0, out_cost: 0.0, pairs, cap: vec![None; model.t_len] }
    };
    let capacity_on = req.config.constraints.handling_capacity;
    // Rows for every week first, so that a week's own row replaces them.
    let every = |w: &Option<String>| w.as_deref().is_none_or(|w| w.trim().is_empty());
    let mut rows: Vec<_> = req.handling_capacities.iter().filter(|_| capacity_on).collect();
    rows.sort_by_key(|r| !every(&r.week_start));
    for r in rows {
        if !model.all_pairs.iter().any(|p| p.location == r.location) {
            warnings.push(warning("limit_not_applied", &r.location, r.week_start.as_deref(), "計画に無い拠点のため、この荷役能力を無視しました。".into()));
            continue;
        }
        let uom = clean_uom(&r.uom);
        let h = handling.entry((r.location.clone(), uom.clone())).or_insert_with(|| entry(&r.location, uom));
        for (t, w) in model.weeks.iter().enumerate() {
            if every(&r.week_start) || r.week_start.as_deref().map(str::trim) == Some(w) {
                h.cap[t] = Some(r.max_capacity);
            }
        }
    }
    for l in &req.locations {
        let (i, o) = (l.inbound_handling_cost.unwrap_or(0.0), l.outbound_handling_cost.unwrap_or(0.0));
        if i > 0.0 || o > 0.0 {
            // Costs are per base unit.
            let h = handling.entry((l.location.clone(), None)).or_insert_with(|| entry(&l.location, None));
            (h.in_cost, h.out_cost) = (i, o);
        }
    }
    for h in handling.values_mut() {
        for t in 0..model.t_len {
            let Some(cap) = h.cap[t] else { continue };
            let fixed: f64 = h.pairs.iter().map(|&(p, u)| u * model.fixed_receipts(p, t)).sum();
            if fixed > cap {
                h.cap[t] = Some(fixed);
                let message = format!("確定済みの入荷 {fixed} が荷役能力 {cap} を超えています。確定数量を優先しました。");
                warnings.push(warning("firm_exceeds_limit", &h.location, Some(&model.weeks[t]), message));
            }
        }
    }
    handling.into_values().collect()
}

fn resolve_vehicles(model: &LpModel, req: &OptimizeRequestPayload, warnings: &mut Vec<ModelWarning>) -> Vec<VehicleLane> {
    let mut lanes: BTreeMap<(String, String), VehicleLane> = BTreeMap::new();
    for r in &req.transport_vehicles {
        let uom = clean_uom(&r.uom);
        let on_lane = |e: &usize| {
            let (src, dst, _, _) = model.transport_edges[*e];
            model.all_pairs[src].location == r.from_location && model.all_pairs[dst].location == r.to_location
        };
        let edges: Vec<usize> = (0..model.transport_edges.len()).filter(on_lane).collect();
        if edges.is_empty() {
            let message = format!("{} からの輸送ルートが無いため、輸送手段を無視しました。", r.from_location);
            warnings.push(warning("limit_not_applied", &r.to_location, None, message));
            continue;
        }
        let key = (r.from_location.clone(), r.to_location.clone());
        // Loads are measured in the unit of the lane's first row.
        let lane = lanes.entry(key).or_insert_with(|| VehicleLane {
            from: r.from_location.clone(),
            to: r.to_location.clone(),
            edges: edges
                .iter()
                .map(|&e| {
                    let sku = &model.all_pairs[model.transport_edges[e].1].sku;
                    (e, storage_uom_coeff(sku, uom.as_ref(), &model.lookups.uom_factors))
                })
                .collect(),
            vehicles: Vec::new(),
        });
        lane.vehicles.push(Vehicle {
            name: r.vehicle_type.clone().unwrap_or_else(|| "DEFAULT".to_string()),
            capacity: r.capacity,
            fixed_cost: r.fixed_cost,
            max: r.max_vehicles.map(|m| m as f64),
        });
    }
    lanes.into_values().collect()
}

/// Cheapest number of each vehicle that carries `load`, within the maximums if possible.
pub fn vehicles_for(load: f64, vehicles: &[Vehicle]) -> Vec<f64> {
    fn best(load: f64, vehicles: &[Vehicle]) -> Option<(f64, Vec<f64>)> {
        let (v, rest) = vehicles.split_first()?;
        let need = (load / v.capacity - 1e-6).ceil().max(0.0);
        let most = need.min(v.max.unwrap_or(f64::INFINITY));
        let mut found: Option<(f64, Vec<f64>)> = None;
        // From the most of this type down; the last type has to take what is left.
        let mut n = most;
        while n >= 0.0 {
            let left = load - n * v.capacity;
            let tail = if left <= 1e-6 * v.capacity { Some((0.0, vec![0.0; rest.len()])) } else { best(left, rest) };
            if let Some((cost, mut counts)) = tail {
                let cost = cost + n * v.fixed_cost;
                if found.as_ref().is_none_or(|f| cost < f.0 - 1e-9) {
                    counts.insert(0, n);
                    found = Some((cost, counts));
                }
            }
            if rest.is_empty() {
                break;
            }
            n -= 1.0;
        }
        found
    }
    best(load, vehicles).map(|b| b.1).unwrap_or_else(|| {
        // Over the maximum: show how many it takes.
        let mut out = vec![0.0; vehicles.len()];
        out[0] = (load / vehicles[0].capacity - 1e-6).ceil().max(0.0);
        out
    })
}

/// Columns of the vehicles per lane, type and ship week, and of the goods handled per pair and week.
pub(super) fn add_logistics(model: &LpModel, cfg: &SolverConfig, lp: &mut FormulatedLp) {
    let (t_len, tr_base, w) = (model.t_len, lp.tr_base, &cfg.cost_weights);
    for (i, lane) in model.vehicles.iter().enumerate() {
        for ship in 0..t_len {
            let mut terms: BTreeMap<usize, f64> = BTreeMap::new();
            for &(e, coeff) in &lane.edges {
                if let Some(td) = model.arrival_week(e, ship) {
                    let (col, share) = edge_flow(model, tr_base, e, td);
                    *terms.entry(col).or_insert(0.0) += coeff * share;
                }
            }
            terms.retain(|_, v| *v > 0.0);
            if terms.is_empty() {
                continue;
            }
            for v in &lane.vehicles {
                let col = lp.add_soft_col(SoftKind::Vehicle, v.max.unwrap_or(f64::INFINITY), v.fixed_cost, w);
                lp.soft.vehicles.entry((i, ship)).or_default().push(col);
                terms.insert(col, -v.capacity);
            }
            lp.add_ub_row(terms.into_iter().collect(), 0.0);
        }
    }
    for h in &model.handling {
        for t in 0..t_len {
            let mut total = Vec::new();
            for &(p, uom) in &h.pairs {
                let pair = &model.all_pairs[p];
                let mut inbound = Vec::new();
                if pair.can_replenish {
                    inbound.push((var_idx(p, t, SLOT_R, t_len), 1.0));
                }
                if let Some(te) = model.order_week(p, t).filter(|_| pair.can_procure) {
                    inbound.push((var_idx(p, te, SLOT_E, t_len), 1.0));
                }
                let mut outbound: BTreeMap<usize, f64> = BTreeMap::new();
                for &e in &model.edge_index.from[p] {
                    let (src, dst, lt, _) = model.transport_edges[e];
                    for td in model.arrivals_shipped(src, dst, lt, t) {
                        let (col, share) = edge_flow(model, tr_base, e, td);
                        *outbound.entry(col).or_insert(0.0) += share;
                    }
                }
                if model.demand[p][..=t].iter().any(|&d| d > 0.0) {
                    // Delivered: this week's demand less what stays open or is given up.
                    outbound.insert(var_idx(p, t, SLOT_U, t_len), -1.0);
                    if t > 0 && model.backorder_pairs.contains(&p) {
                        outbound.insert(var_idx(p, t - 1, SLOT_U, t_len), 1.0);
                    }
                    outbound.extend(lp.soft.lost.get(&(p, t)).into_iter().flatten().map(|&col| (col, -1.0)));
                }
                let flows = [
                    (inbound, model.fixed_receipts(p, t), h.in_cost),
                    (outbound.into_iter().collect(), model.demand[p][t], h.out_cost),
                ];
                for (mut terms, constant, cost) in flows {
                    if terms.is_empty() && constant <= 0.0 {
                        continue;
                    }
                    let col = lp.add_soft_col(SoftKind::Handling, f64::INFINITY, cost, w);
                    terms.push((col, -1.0));
                    lp.add_eq_row(terms, -constant);
                    total.push((col, uom));
                }
            }
            if let Some(cap) = h.cap[t].filter(|_| !total.is_empty()) {
                lp.add_capacity_row(total, cap, format!("Handling Capacity at {} in Week {}", h.location, model.weeks[t]));
            }
        }
    }
}
