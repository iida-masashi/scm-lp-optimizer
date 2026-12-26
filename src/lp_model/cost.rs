use std::collections::{BTreeSet, HashMap, HashSet};

use crate::graph::supplier_to_consumer_order;
use crate::lookups::MasterLookups;
use crate::schema::{CostWeights, ModelWarning, SolverConfig};

use super::route_unit_cost;
use super::LpModel;

/// Per-pair objective coefficients (`compute_pair_cost_coeffs`).
#[derive(Debug, Clone, Copy)]
pub struct PairCost {
    pub hc: f64,
    pub prod: f64,
    pub replen: f64,
    pub procure: f64,
    pub shortage: f64,
}

pub(crate) fn bom_factor(quantity: f64, scrap: f64, yield_rate: f64) -> f64 {
    let s = if scrap < 1.0 { 1.0 - scrap } else { 1.0 };
    quantity / s / yield_rate
}

/// `compute_value_added_costs`: parent standard cost minus yield/scrap-adjusted child material cost.
/// Only parents that have a standard cost and BOM rows are returned; negatives clamp to 0.
pub fn compute_value_added_costs(lookups: &MasterLookups) -> HashMap<(String, String), f64> {
    let mut mat: HashMap<(String, String), f64> = HashMap::new();
    for r in &lookups.bom_list {
        let parent = (r.target_location.clone(), r.parent_sku.clone());
        if !lookups.cost_map.contains_key(&parent) {
            continue;
        }
        let yr = *lookups.yield_map.get(&parent).unwrap_or(&1.0);
        let factor = bom_factor(r.quantity, r.scrap_rate, yr);
        let child = (r.target_location.clone(), r.child_sku.clone());
        let child_cost = lookups
            .cost_map
            .get(&child)
            .or_else(|| lookups.procurement_cost_map.get(&child))
            .copied()
            .unwrap_or(0.0);
        *mat.entry(parent).or_insert(0.0) += factor * child_cost;
    }
    mat.into_iter()
        .map(|(k, m)| {
            let va = lookups.cost_map[&k] - m;
            (k, va.max(0.0))
        })
        .collect()
}

/// Selling price less `variable_selling_cost`, floored at 0.
fn net_price(model: &LpModel, key: &(String, String), price: f64) -> f64 {
    (price - model.lookups.selling_cost_map.get(key).copied().unwrap_or(0.0)).max(0.0)
}

/// The `unit_price` of pair `p` in week `t`, if the facts row has one.
fn weekly_price(model: &LpModel, p: usize, t: usize) -> Option<f64> {
    model.fact(p, t).and_then(|r| r.unit_price)
}

/// Cost of one unit short in week `t`: in profit maximization a weekly `unit_price` wins over the
/// item-level coefficient.
pub(crate) fn shortage_cost_at(
    model: &LpModel,
    p: usize,
    t: usize,
    cfg: &SolverConfig,
    item: f64,
) -> f64 {
    if !cfg.profit_maximization {
        return item;
    }
    let pair = &model.all_pairs[p];
    let key = (pair.location.clone(), pair.sku.clone());
    weekly_price(model, p, t).map_or(item, |price| net_price(model, &key, price))
}

/// Profit maximization: ceiling of the weekly safety-stock penalty. The penalty is a policy weight,
/// not money, so even summed over the whole horizon it stays at half of the thinnest positive unit
/// margin (net price - supply unit cost) of any priced demand. Global rather than per pair, because
/// one item's safety stock competes for the capacity of another item's sales.
pub(crate) fn profit_ss_penalty_cap(
    model: &LpModel,
    cfg: &SolverConfig,
    costs: &[PairCost],
    supply: &[f64],
) -> f64 {
    if !cfg.profit_maximization {
        return f64::INFINITY;
    }
    let mut thinnest = f64::INFINITY;
    for (p, pair) in model.all_pairs.iter().enumerate() {
        let priced = model.lookups.price_map.contains_key(&(pair.location.clone(), pair.sku.clone()));
        for t in 0..model.t_len {
            if model.demand[p][t] <= 0.0 || !(priced || weekly_price(model, p, t).is_some()) {
                continue;
            }
            let margin = shortage_cost_at(model, p, t, cfg, costs[p].shortage) - supply[p];
            if margin > 0.0 {
                thinnest = thinnest.min(margin);
            }
        }
    }
    0.5 * thinnest / model.t_len as f64
}

/// Data-quality warnings for the profit objective: places where a placeholder from `config` enters
/// the objective as if it were money, mixed cost bases, and capped ending-inventory values.
pub fn profit_warnings(model: &LpModel, cfg: &SolverConfig) -> Vec<ModelWarning> {
    let mut out = Vec::new();
    if !cfg.profit_maximization {
        return out;
    }
    let lk = &model.lookups;
    let warn = |code: &str, key: &(String, String), message: String| ModelWarning {
        code: code.to_string(),
        location: Some(key.0.clone()),
        sku: Some(key.1.clone()),
        week: None,
        message,
    };
    let costs: Vec<PairCost> = (0..model.n).map(|p| compute_pair_cost(model, p, cfg, 0)).collect();
    let supply = compute_supply_unit_costs(model, &costs);
    let routes = lk.routes_by_destination();

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let cost = lk.cost_map.get(&key);
        let mut missing: Vec<&str> = Vec::new();
        if !lk.price_map.contains_key(&key)
            && (0..model.t_len).any(|t| model.demand[p][t] > 0.0 && weekly_price(model, p, t).is_none())
        {
            missing.push("price / unit_price");
        }
        if pair.can_produce && cost.is_none() {
            missing.push("variable_cost / cost");
        }
        if pair.can_procure && cost.is_none() && !lk.procurement_cost_map.contains_key(&key) {
            missing.push("procurement_unit_cost");
        }
        if pair.can_replenish
            && routes
                .get(&(pair.location.as_str(), pair.sku.as_str()))
                .is_some_and(|l| l.iter().any(|(_, r)| r.transport_cost_per_unit.unwrap_or(0.0) <= 0.0))
        {
            missing.push("transport_cost_per_unit");
        }
        let rate_holding = lk.location_holding_rate.contains_key(&pair.location) && cost.is_some();
        if !rate_holding && !lk.location_holding_cost.contains_key(&pair.location) {
            missing.push("holding_cost_rate / holding_cost");
        }
        if !missing.is_empty() {
            out.push(warn(
                "missing_cost_master",
                &key,
                format!("利益計算に使う項目が未設定のため、config の既定値で代用しました: {}", missing.join(", ")),
            ));
        }
        if let Some(&tv) = lk.terminal_value_map.get(&key) {
            let cap = 0.99 * supply[p];
            if tv > cap {
                out.push(warn(
                    "terminal_value_capped",
                    &key,
                    format!("terminal_inventory_value {tv} は供給単位コストの99% ({cap:.4}) に制限しました。"),
                ));
            }
        }
    }

    let mut mixed: BTreeSet<(String, String)> = BTreeSet::new();
    for r in &lk.bom_list {
        let parent = (r.target_location.clone(), r.parent_sku.clone());
        let child = (r.target_location.clone(), r.child_sku.clone());
        let var = |k: &(String, String)| lk.variable_cost_map.contains_key(k);
        let std_only = |k: &(String, String)| !var(k) && lk.cost_map.contains_key(k);
        if (var(&parent) && std_only(&child)) || (var(&child) && std_only(&parent)) {
            mixed.insert(parent);
        }
    }
    for parent in mixed {
        out.push(warn(
            "mixed_cost_basis",
            &parent,
            "親品目と子部品で variable_cost と標準原価 cost が混在し、付加価値コストがずれる可能性があります。".to_string(),
        ));
    }
    out
}

/// Destinations that are supplied by the fastest route although another one is cheaper, counting what the
/// goods cost at the source. The LP only compares routes under dynamic sourcing.
pub fn cheaper_source_warnings(model: &LpModel, cfg: &SolverConfig) -> Vec<ModelWarning> {
    if model.legacy {
        return Vec::new();
    }
    let costs: Vec<PairCost> = (0..model.n).map(|p| compute_pair_cost(model, p, cfg, 0)).collect();
    let supply = compute_supply_unit_costs(model, &costs);
    let dynamic: HashSet<usize> = model.dynamic_transport_edges.iter().map(|e| e.1).collect();
    let routes = model.lookups.routes_by_destination();
    let mut out = Vec::new();
    for (e, &(src, dst, lt, cost)) in model.transport_edges.iter().enumerate() {
        if dynamic.contains(&dst) || model.quota_dsts.contains(&dst) || model.closed_dsts.contains(&dst) {
            continue;
        }
        let used = cost + supply[src];
        let node = &model.all_pairs[dst];
        let best = routes
            .get(&(node.location.as_str(), node.sku.as_str()))
            .into_iter()
            .flatten()
            .filter(|(i, r)| *i != model.edge_routes[e].route && model.lookups.in_plan(r))
            .filter_map(|(_, r)| {
                let p = *model.pair_idx_map.get(&(r.from_location.clone(), r.sku.clone()))?;
                let from = &model.all_pairs[p];
                // A source that only has stock has no supply cost to compare.
                (from.can_produce || from.can_replenish || from.can_procure)
                    .then(|| (route_unit_cost(r.transport_cost_per_unit, cfg) + supply[p], r))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0));
        if let Some((other, r)) = best.filter(|b| b.0 < used - 1e-6 * used.abs().max(1.0)) {
            out.push(ModelWarning {
                code: "cheaper_route_not_used".to_string(),
                location: Some(node.location.clone()),
                sku: Some(node.sku.clone()),
                week: None,
                message: format!(
                    "リードタイムが最も短い {} からの経路（{lt}週、1個 {used:.2}）だけを使っています。{} からの経路（{}週、1個 {other:.2}）の方が安く済みます。費用で選ぶには、config.dynamic_sourcing を true にするか、この品目の sourcing_mode を dynamic にしてください。",
                    model.all_pairs[src].location,
                    r.from_location,
                    r.transport_lt.unwrap_or(0),
                ),
            });
        }
    }
    out
}

/// Items whose own `shortage_penalty` is below the weekly safety-stock penalty: the plan may leave
/// their demand unmet to hold safety stock.
pub fn shortage_penalty_warnings(model: &LpModel, cfg: &SolverConfig) -> Vec<ModelWarning> {
    let mut keys: Vec<_> = model.lookups.shortage_penalty_map.iter().collect();
    keys.sort_by(|a, b| a.0.cmp(b.0));
    keys.into_iter()
        .filter(|&(_, &penalty)| penalty < cfg.ss_violation_penalty)
        .map(|(key, penalty)| ModelWarning {
            code: "shortage_penalty_below_safety_stock".to_string(),
            location: Some(key.0.clone()),
            sku: Some(key.1.clone()),
            week: None,
            message: format!(
                "shortage_penalty {penalty} が安全在庫の未達ペナルティ {} を下回るため、需要より安全在庫が優先されることがあります。",
                cfg.ss_violation_penalty
            ),
        })
        .collect()
}

/// `compute_pair_cost_coeffs` for one `(location, sku)` pair.
pub fn compute_pair_cost(model: &LpModel, p: usize, cfg: &SolverConfig, max_prio: i64) -> PairCost {
    let pair = &model.all_pairs[p];
    let key = (pair.location.clone(), pair.sku.clone());
    let replen = model
        .replen_cost_by_dst
        .get(&p)
        .copied()
        .unwrap_or(cfg.replenishment_cost);
    let sku_cost = model.lookups.cost_map.get(&key).copied();
    let hr = model.lookups.location_holding_rate.get(&pair.location).copied();
    let hc = match (hr, sku_cost) {
        // `holding_cost_rate` is an ANNUAL rate (openSCM: rate / 52 per week).
        (Some(rate), Some(sc)) => (rate / 52.0) * sc,
        _ => *model
            .lookups
            .location_holding_cost
            .get(&pair.location)
            .unwrap_or(&cfg.holding_cost),
    };
    let vmc = model.lookups.var_mfg_cost_map.get(&key).copied().unwrap_or(0.0);
    let prod = match model.value_added_map.get(&key) {
        Some(va) => *va + vmc,
        None => sku_cost.unwrap_or(cfg.production_cost) + vmc,
    };
    let procure = model
        .lookups
        .procurement_cost_map
        .get(&key)
        .copied()
        .or(sku_cost)
        .unwrap_or(cfg.procurement_cost);
    let sku_price = model.lookups.price_map.get(&key).copied();
    let mut shortage = match (model.lookups.shortage_penalty_map.get(&key), sku_price) {
        (Some(&penalty), _) => penalty,
        (_, Some(sp)) if cfg.profit_maximization => net_price(model, &key, sp),
        (_, Some(sp)) => sp.max(cfg.shortage_penalty),
        _ => cfg.shortage_penalty,
    };
    if let Some(&ap) = model.lookups.allocation_priority_map.get(&pair.location) {
        // Not money, so it would distort the profit objective.
        if max_prio > 0 && !cfg.profit_maximization {
            shortage *= 1.0 + 0.05 * ((max_prio - ap + 1).max(0) as f64);
        }
    }
    PairCost { hc, prod, replen, procure, shortage }
}

/// `compute_supply_unit_costs`: cheapest unit cost to make/ship/buy each pair (suppliers first).
pub fn compute_supply_unit_costs(model: &LpModel, costs: &[PairCost]) -> Vec<f64> {
    weighted_supply_unit_costs(model, costs, CostWeights::default())
}

/// [`compute_supply_unit_costs`] of `costs` that are weighted by `w`.
pub(crate) fn weighted_supply_unit_costs(model: &LpModel, costs: &[PairCost], w: CostWeights) -> Vec<f64> {
    let n = model.n;
    let mut order = supplier_to_consumer_order(n, &model.all_bom_consumers(), &model.transport_consumers);
    order.reverse();

    let edge_cost: HashMap<(usize, usize), f64> = model
        .transport_edges
        .iter()
        .map(|&(s, d, _, c)| ((s, d), w.transport * c))
        .collect();
    let dynamic_dst: HashSet<usize> = model.dynamic_transport_edges.iter().map(|e| e.1).collect();
    let mut dynamic_inbound: HashMap<usize, Vec<(usize, f64)>> = HashMap::new();
    for &(s, d, _lt, c) in &model.dynamic_transport_edges {
        dynamic_inbound.entry(d).or_default().push((s, w.transport * c));
    }
    let mut static_inbound: HashMap<usize, Vec<(usize, f64, f64)>> = HashMap::new();
    for (&src_p, edges) in &model.transport_consumers {
        for &(dst_p, _lt, mult) in edges {
            if dynamic_dst.contains(&dst_p) {
                continue;
            }
            let rho = edge_cost.get(&(src_p, dst_p)).copied().unwrap_or(0.0);
            static_inbound.entry(dst_p).or_default().push((src_p, mult, rho));
        }
    }
    let mut parent_bom: HashMap<usize, Vec<(usize, f64)>> = HashMap::new();
    for (&child_p, edges) in &model.bom_consumers {
        for (k, &(parent_p, factor, lt)) in edges.iter().enumerate() {
            if !model.bom_windows.active(child_p, k, 0, lt) {
                continue;
            }
            parent_bom.entry(parent_p).or_default().push((child_p, factor));
        }
    }

    let mut v = vec![0.0; n];
    for p in order {
        let pair = &model.all_pairs[p];
        let mut best: Option<f64> = None;
        let mut push = |c: f64| best = Some(best.map_or(c, |b: f64| b.min(c)));
        if pair.can_produce {
            let mat: f64 = parent_bom
                .get(&p)
                .map(|l| l.iter().map(|&(c, f)| f * v[c]).sum())
                .unwrap_or(0.0);
            // The standard recipe counts unless only others can ever be used.
            if model.recipes_of(p).is_empty() || (0..model.t_len).any(|t| !model.maker_blocked(p, t)) {
                push(costs[p].prod + mat);
            }
            model.recipe_unit_costs(p, costs[p].prod, w.production, &v).for_each(&mut push);
        }
        if pair.can_replenish {
            if dynamic_dst.contains(&p) {
                if let Some(l) = dynamic_inbound.get(&p) {
                    push(l.iter().map(|&(s, c)| c + v[s]).fold(f64::INFINITY, f64::min));
                }
            } else if let Some(l) = static_inbound.get(&p) {
                push(l.iter().map(|&(s, m, c)| m * (c + v[s])).sum());
            }
        }
        if pair.can_procure {
            push(costs[p].procure);
        }
        v[p] = best.unwrap_or(0.0);
    }
    v
}
