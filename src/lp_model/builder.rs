use std::borrow::Cow;
use std::collections::{BTreeSet, HashMap, HashSet};

use chrono::NaiveDate;

use crate::graph::{
    assert_uniform_weekly_axis, bucket_receipts_by_week, compute_safety_stock_target,
    propagate_downstream_demand, BomWindows, Validity,
};
use crate::lookups::{
    apply_profit_masters, apply_shortage_penalties, build_capacity_calendar, build_master_lookups,
    drop_disabled_constraints, MasterLookups,
};
use crate::schema::{
    FactRow, ModelWarning, OptimizeRequestPayload, OptimizerError, SolverConfig, TransportRouteRow,
};

use super::cost::{bom_factor, compute_value_added_costs};
use super::carryover;
use super::limits::{self, Limits};
use super::discrete::{self, DiscreteWeeks};
use super::demand;
use super::freeze;
use super::logistics;
use super::options::{self, ItemOptions};
use super::periods;
use super::recipes;
use super::soft::{self, SoftLimits};
use super::shelf_life;
use super::sourcing;
use super::substitution;
use super::tiers;
use super::{
    compute_projected_lot_expiries, route_unit_cost, AltLineEdge, EdgeRoute, LpModel,
    PairNode,
};

/// Supplier -> `(destination, lead time, share)`.
type TransportConsumers = HashMap<usize, Vec<(usize, i64, f64)>>;

struct TransportGraph {
    consumers: HashMap<usize, Vec<(usize, i64, f64)>>,
    edges: Vec<(usize, usize, i64, f64)>,
    dynamic_edges: Vec<(usize, usize, i64, f64)>,
    replen_cost_by_dst: HashMap<usize, f64>,
    has_quota_split: bool,
    edge_routes: Vec<EdgeRoute>,
    quota_dsts: HashSet<usize>,
    /// Lots of the chosen route per single-source destination.
    chosen_lots: HashMap<(String, String), (i64, i64)>,
}

struct FirmAndProtected {
    firm_purchase: HashMap<(usize, usize), f64>,
    firm_purchase_rhs: HashMap<(usize, usize), f64>,
    protected_p: HashSet<(usize, usize)>,
    protected_r: HashSet<(usize, usize)>,
    protected_e: HashSet<(usize, usize)>,
    has_firm_cells: bool,
}

/// Build the backend-agnostic LP model (`solver_lp_model._build_lp_model`).
/// Returns `Ok(None)` when `facts` is empty or has no pairs.
pub fn build_lp_model(req: &OptimizeRequestPayload) -> Result<Option<LpModel>, OptimizerError> {
    validate(req)?;
    if req.facts.is_empty() {
        return Ok(None);
    }

    let mut lookups = read_masters(req);
    let on = req.config.constraints;

    let (facts_pairs, weeks) = collect_pairs_and_weeks(&req.facts);
    let t_len = weeks.len();
    assert_uniform_weekly_axis(&weeks)?;

    let Pairs { all: all_pairs, index: pair_idx_map, ghosts: ghost_pairs, warnings } =
        build_pairs_and_ghosts(&lookups, &facts_pairs);
    let options = options::resolve(req, &all_pairs, &pair_idx_map);
    drop_disabled_constraints(&mut lookups, &req.config, &pair_idx_map, &options);

    let n = all_pairs.len();
    if n == 0 {
        return Ok(None);
    }

    let BomAdjacency { consumers: bom_consumers, windows: bom_win_map, fixed: mut bom_fixed } = build_bom_adjacency(&lookups, &pair_idx_map);
    if !discrete::is_milp(req) {
        bom_fixed.clear();
    }
    let tr = build_transport_graph(&lookups, &pair_idx_map, &req.config, &options, &sourcing::soft_destinations(req));
    if !req.config.legacy_openscm_parity {
        lookups.shipping_lot_map = tr.chosen_lots;
    }
    let (supply_p_lt, supply_r_lt) =
        compute_supply_lead_times(&all_pairs, &lookups, &tr.consumers);

    let facts = facts_by_cell(&req.facts, &pair_idx_map, n, &weeks);
    let demand: Vec<Vec<f64>> =
        facts.chunks(t_len).map(|row| row.iter().map(|f| f.as_ref().map_or(0.0, |f| f.sales_qty)).collect()).collect();
    let substitution = substitution::resolve(req, &weeks, &pair_idx_map)?;
    let bom_windows = BomWindows {
        windows: bom_win_map,
        weeks: weeks.clone(),
    };
    let closed_dsts: HashSet<usize> = lookups.manual_dsts.iter().filter_map(|key| pair_idx_map.get(key).copied()).collect();
    let served = served_demand(&demand, &substitution, &bom_consumers, &open_consumers(&tr.consumers, &closed_dsts), &bom_windows);

    let target_inv = build_target_inventory(
        &all_pairs,
        t_len,
        &lookups,
        &facts,
        &served.by_target,
        req.config.terminal_lookback_weeks,
    );
    let receipts_opt = build_scheduled_receipts(&req.scheduled_receipts, &weeks, &pair_idx_map, n);
    let calendar = build_capacity_calendar(
        &lookups.line_capacity,
        &lookups.location_capacity,
        &lookups.line_hours,
        if on.capacity_overrides { &req.capacity_overrides } else { &[] },
        &weeks,
    );
    let value_added_map = compute_value_added_costs(&lookups);
    let projected_expiries = build_projected_expiries(
        if on.shelf_life { &req.init_lots } else { &[] },
        &weeks,
        &pair_idx_map,
        &lookups,
        &served.by_lots,
        n,
    );
    let alt_line_edges = build_alt_line_edges(&all_pairs, &lookups, &req.config);

    let backorder_pairs = (0..n).filter(|&p| options[p].backorder).collect();
    let fixed_order_cost = fixed_order_costs(req, &pair_idx_map);

    let mut model = LpModel {
        lookups,
        all_pairs,
        pair_idx_map,
        n,
        t_len,
        weeks,
        facts,
        demand,
        target_inv,
        receipts: receipts_opt,
        calendar,
        production_capacity_on: on.production_capacity,
        backorder_pairs,
        options,
        closed_dsts,
        limits: Limits::default(),
        soft: SoftLimits::default(),
        demand_model: Default::default(),
        handling: Vec::new(),
        vehicles: Vec::new(),
        quotas: Vec::new(),
        cost_tiers: Vec::new(),
        shelf_life: Default::default(),
        substitution,
        freeze: Default::default(),
        lead_times: Default::default(),
        weekly_rates: HashMap::new(),
        bom_consumers,
        bom_fixed,
        fixed_order_cost,
        discrete: DiscreteWeeks::from_request(req),
        carryover: Default::default(),
        bom_windows,
        transport_consumers: tr.consumers,
        edge_index: super::EdgeIndex::new(n, &tr.edges, &tr.edge_routes),
        transport_edges: tr.edges,
        edge_routes: tr.edge_routes,
        has_quota_split: tr.has_quota_split,
        quota_dsts: tr.quota_dsts,
        supply_p_lt,
        supply_r_lt,
        replen_cost_by_dst: tr.replen_cost_by_dst,
        value_added_map,
        ghost_pairs,
        projected_expiries,
        alt_line_edges,
        recipes: Default::default(),
        dynamic_transport_edges: tr.dynamic_edges,
        firm_purchase: HashMap::new(),
        firm_purchase_rhs: HashMap::new(),
        protected_p: HashSet::new(),
        protected_r: HashSet::new(),
        protected_e: HashSet::new(),
        has_firm_cells: false,
        without_bom: HashSet::new(),
        relax_firm: false,
        zero_tol: if req.config.legacy_openscm_parity { super::ZERO_TOL } else { super::PLAN_ZERO_TOL },
        legacy: req.config.legacy_openscm_parity,
        warnings,
    };
    apply_settings(&mut model, req, &served.by_target)?;
    Ok(Some(model))
}

fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    validate_costs(req)?;
    options::validate(req)?;
    limits::validate(req)?;
    soft::validate(req)?;
    discrete::validate(req)?;
    demand::validate(req)?;
    logistics::validate(req)?;
    sourcing::validate(req)?;
    periods::validate(req)?;
    recipes::validate(req)?;
    tiers::validate(req)?;
    shelf_life::validate(req)?;
    substitution::validate(req)?;
    freeze::validate(req)
}

/// The masters with the costs of the objective.
fn read_masters(req: &OptimizeRequestPayload) -> MasterLookups {
    let mut lookups = build_master_lookups(req);
    if req.config.profit_maximization {
        // A penalty is not money, so it would distort the profit objective.
        lookups.shortage_penalty_map.clear();
        apply_profit_masters(&mut lookups);
    } else {
        apply_shortage_penalties(&mut lookups);
    }
    apply_init_lot_fallback(&mut lookups, &req.init_lots);
    lookups
}

/// The consumers without the destinations that nothing is planned for.
fn open_consumers<'a>(consumers: &'a TransportConsumers, closed: &HashSet<usize>) -> Cow<'a, TransportConsumers> {
    if closed.is_empty() {
        return Cow::Borrowed(consumers);
    }
    let open = |edges: &Vec<(usize, i64, f64)>| edges.iter().filter(|e| !closed.contains(&e.0)).copied().collect();
    Cow::Owned(consumers.iter().map(|(&src, edges)| (src, open(edges))).collect())
}

/// Demand per pair and week, with what the pairs further down need.
struct ServedDemand {
    /// For the safety stock targets.
    by_target: Vec<Vec<f64>>,
    /// For the opening lots: an old item keeps its demand while it is used up.
    by_lots: Vec<Vec<f64>>,
}

fn served_demand(
    demand: &[Vec<f64>],
    substitution: &substitution::Substitution,
    bom_consumers: &HashMap<usize, Vec<(usize, f64, i64)>>,
    transport_consumers: &HashMap<usize, Vec<(usize, i64, f64)>>,
    bom_windows: &BomWindows,
) -> ServedDemand {
    let served = |old_items_keep_theirs: bool| {
        let mut out = demand.to_vec();
        substitution.move_demand(&mut out, old_items_keep_theirs);
        propagate_downstream_demand(&mut out, bom_consumers, transport_consumers, demand.len(), bom_windows);
        out
    };
    let by_target = served(false);
    let by_lots = if substitution.edges.is_empty() { by_target.clone() } else { served(true) };
    ServedDemand { by_target, by_lots }
}

/// `item_locations.fixed_procurement_cost` per pair.
fn fixed_order_costs(req: &OptimizeRequestPayload, pair_idx_map: &HashMap<(String, String), usize>) -> HashMap<usize, f64> {
    let rows = req.item_locations.iter().filter_map(|r| {
        let p = pair_idx_map.get(&(r.location.clone(), r.sku.clone()))?;
        r.fixed_procurement_cost.filter(|&c| c > 0.0).map(|c| (*p, c))
    });
    rows.collect()
}

/// Resolve the settings that need the assembled model. Later ones build on earlier ones. `need`: see
/// [`ServedDemand::by_target`].
fn apply_settings(model: &mut LpModel, req: &OptimizeRequestPayload, need: &[Vec<f64>]) -> Result<(), OptimizerError> {
    carryover::apply(model, req)?;
    periods::apply(model, req);
    freeze::apply(model, req);
    let firm = build_firm_and_protected(model);
    model.firm_purchase = firm.firm_purchase;
    model.firm_purchase_rhs = firm.firm_purchase_rhs;
    model.protected_p = firm.protected_p;
    model.protected_r = firm.protected_r;
    model.protected_e = firm.protected_e;
    model.has_firm_cells = firm.has_firm_cells;
    recipes::apply(model, req)?;
    let without_bom = periods::missing_bom_warnings(model);
    model.warnings.extend(without_bom);
    freeze::set_need(model);
    logistics::apply(model, req);
    limits::apply(model, req)?;
    soft::apply(model, req, need);
    demand::apply(model, req);
    sourcing::apply(model, req);
    tiers::apply(model, req);
    shelf_life::apply(model, req);
    substitution::apply(model);
    model.warnings.extend(discrete::warnings(req));
    Ok(())
}

/// Negative weights or penalties would reward what they are meant to discourage.
fn validate_costs(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let ok = |v: f64| v.is_finite() && v >= 0.0;
    if !req.config.cost_weights.values().into_iter().all(ok) {
        return Err(OptimizerError::InvalidInput("config.cost_weights には 0 以上の値を指定してください。".to_string()));
    }
    match req.item_locations.iter().find(|r| !r.shortage_penalty.is_none_or(ok)) {
        Some(r) => Err(OptimizerError::InvalidInput(format!(
            "item_locations.shortage_penalty には 0 以上の値を指定してください（{}/{}）。",
            r.location, r.sku
        ))),
        None => Ok(()),
    }
}

/// Opening inventory defaults to the sum of initial lots when no `init_inventory` row exists.
fn apply_init_lot_fallback(
    lookups: &mut MasterLookups,
    init_lots: &[crate::schema::InitLotRow],
) {
    let mut lot_sum: HashMap<(String, String), f64> = HashMap::new();
    for l in init_lots {
        if l.qty > 0.0 {
            *lot_sum
                .entry((l.location.clone(), l.sku.clone()))
                .or_insert(0.0) += l.qty;
        }
    }
    for (k, q) in lot_sum {
        lookups.init_inv_map.entry(k).or_insert(q);
    }
}

fn collect_pairs_and_weeks(facts: &[FactRow]) -> (BTreeSet<(String, String)>, Vec<String>) {
    let mut ls_pairs_set: BTreeSet<(String, String)> = BTreeSet::new();
    let mut weeks_set: BTreeSet<String> = BTreeSet::new();
    for f in facts {
        ls_pairs_set.insert((f.location.clone(), f.sku.clone()));
        weeks_set.insert(f.week_start.clone());
    }
    (ls_pairs_set, weeks_set.into_iter().collect())
}

struct Pairs {
    all: Vec<PairNode>,
    index: HashMap<(String, String), usize>,
    /// Suppliers that have no rows in `facts`.
    ghosts: HashSet<usize>,
    warnings: Vec<ModelWarning>,
}

fn build_pairs_and_ghosts(
    lookups: &MasterLookups,
    facts_pairs: &BTreeSet<(String, String)>,
) -> Pairs {
    let manufactured_skus: HashSet<String> = lookups
        .bom_list
        .iter()
        .map(|r| r.parent_sku.clone())
        .collect();

    let mut all_pairs = Vec::with_capacity(facts_pairs.len());
    let mut pair_idx_map = HashMap::with_capacity(facts_pairs.len());
    for (loc, sku) in facts_pairs {
        let key = (loc.clone(), sku.clone());
        let can_produce =
            lookups.location_capacity.contains_key(loc) && lookups.bom_keys.contains(&key);
        let can_replenish = lookups.transport_keys.contains(&key);
        let can_procure = match lookups.can_procure_override_map.get(&key) {
            Some(&cp) => cp,
            None => !can_produce && !can_replenish && !manufactured_skus.contains(sku),
        };
        let p_idx = all_pairs.len();
        pair_idx_map.insert(key, p_idx);
        all_pairs.push(PairNode {
            location: loc.clone(),
            sku: sku.clone(),
            can_produce,
            can_replenish,
            can_procure,
        });
    }

    // Ghost suppliers: pairs that feed a facts pair via transport/BOM but have no facts rows.
    let mut ghost_needed: BTreeSet<(String, String)> = BTreeSet::new();
    for r in lookups.transport_list.iter().filter(|r| lookups.in_plan(r)) {
        if facts_pairs.contains(&(r.to_location.clone(), r.sku.clone())) {
            ghost_needed.insert((r.from_location.clone(), r.sku.clone()));
        }
    }
    for r in lookups.bom_list.iter().chain(lookups.recipe_bom.iter().map(|b| &b.row)) {
        if facts_pairs.contains(&(r.target_location.clone(), r.parent_sku.clone())) {
            ghost_needed.insert((r.source_location.clone(), r.child_sku.clone()));
        }
    }
    let mut ghost_pairs: HashSet<usize> = HashSet::new();
    let mut warnings: Vec<ModelWarning> = Vec::new();
    for (loc, sku) in ghost_needed.difference(facts_pairs) {
        let p_idx = all_pairs.len();
        ghost_pairs.insert(p_idx);
        pair_idx_map.insert((loc.clone(), sku.clone()), p_idx);
        all_pairs.push(PairNode {
            location: loc.clone(),
            sku: sku.clone(),
            can_produce: false,
            can_replenish: false,
            can_procure: false,
        });
        warnings.push(ModelWarning {
            code: "supplier_pair_missing_in_facts".to_string(),
            location: Some(loc.clone()),
            sku: Some(sku.clone()),
            week: None,
            message: "供給元の計画行が無いため、期首在庫と入荷予定だけを供給として扱いました。"
                .to_string(),
        });
    }

    Pairs { all: all_pairs, index: pair_idx_map, ghosts: ghost_pairs, warnings }
}

/// The parents per component; the lists of a component are parallel.
struct BomAdjacency {
    /// `(parent, quantity per unit, production lead time)`.
    consumers: HashMap<usize, Vec<(usize, f64, i64)>>,
    windows: HashMap<usize, Vec<Validity>>,
    /// Quantity per production run, for components that have one.
    fixed: HashMap<usize, Vec<f64>>,
}

fn build_bom_adjacency(
    lookups: &MasterLookups,
    pair_idx_map: &HashMap<(String, String), usize>,
) -> BomAdjacency {
    let mut consumers: HashMap<usize, Vec<(usize, f64, i64)>> = HashMap::new();
    let mut windows: HashMap<usize, Vec<Validity>> = HashMap::new();
    let mut fixed: HashMap<usize, Vec<f64>> = HashMap::new();
    for r in &lookups.bom_list {
        let src = (r.source_location.clone(), r.child_sku.clone());
        let parent = (r.target_location.clone(), r.parent_sku.clone());
        if let (Some(&src_p), Some(&parent_p)) = (pair_idx_map.get(&src), pair_idx_map.get(&parent))
        {
            let prod_lt = *lookups.prod_lt_map.get(&parent).unwrap_or(&0);
            let yr = *lookups.yield_map.get(&parent).unwrap_or(&1.0);
            let effective_qty = bom_factor(r.quantity, r.scrap_rate, yr);
            consumers
                .entry(src_p)
                .or_default()
                .push((parent_p, effective_qty, prod_lt));
            windows
                .entry(src_p)
                .or_default()
                .push((r.valid_from.clone(), r.valid_to.clone()));
            fixed.entry(src_p).or_default().push(r.fixed_quantity);
        }
    }
    fixed.retain(|_, v| v.iter().any(|&q| q > 0.0));
    BomAdjacency { consumers, windows, fixed }
}

/// `(index in transport_list, quota_pct)` of a route.
type QuotaEntry = (usize, Option<f64>);

/// How the routes to each destination share its arrivals.
struct RouteShares {
    /// Per route: its fixed share; 0 for a route that only the solver can choose, or that is not used.
    multiplier: Vec<f64>,
    has_quota_split: bool,
    /// Destinations whose routes the solver chooses from.
    dynamic_dsts: HashSet<(String, String)>,
    quota_dsts: HashSet<usize>,
    /// Lots of the chosen route per single-source destination.
    chosen_lots: HashMap<(String, String), (i64, i64)>,
}

fn route_lots(r: &TransportRouteRow) -> (i64, i64) {
    (r.min_shipping_qty.unwrap_or(0).max(0), r.shipping_lot_size.unwrap_or(1).max(1))
}

/// The route used without quotas: by (transport_lt, transport_cost_per_unit) ascending; tie-broken by first index.
fn first_choice(lookups: &MasterLookups, entries: &[QuotaEntry]) -> usize {
    entries
        .iter()
        .min_by(|&&(idx_a, _), &&(idx_b, _)| {
            let ra = &lookups.transport_list[idx_a];
            let rb = &lookups.transport_list[idx_b];
            let lt_a = ra.transport_lt.unwrap_or(0);
            let lt_b = rb.transport_lt.unwrap_or(0);
            let cost_a = ra.transport_cost_per_unit.unwrap_or(0.0);
            let cost_b = rb.transport_cost_per_unit.unwrap_or(0.0);
            lt_a.cmp(&lt_b)
                .then_with(|| {
                    cost_a
                        .partial_cmp(&cost_b)
                        .unwrap_or(std::cmp::Ordering::Equal)
                })
                .then_with(|| idx_a.cmp(&idx_b))
        })
        .map(|&(idx, _)| idx)
        .unwrap()
}

fn share_routes(
    lookups: &MasterLookups,
    pair_idx_map: &HashMap<(String, String), usize>,
    options: &[ItemOptions],
    soft_quota: &HashSet<(String, String)>,
) -> RouteShares {
    let mut quota_groups: HashMap<(String, String), Vec<QuotaEntry>> = HashMap::new();
    for (r_idx, r) in lookups.transport_list.iter().enumerate().filter(|(_, r)| lookups.in_plan(r)) {
        let dst_key = (r.to_location.clone(), r.sku.clone());
        quota_groups
            .entry(dst_key)
            .or_default()
            .push((r_idx, r.quota_pct));
    }

    let mut route_multiplier: Vec<f64> = vec![0.0; lookups.transport_list.len()];
    let mut has_quota_split = false;
    let mut dynamic_dsts: HashSet<(String, String)> = HashSet::new();
    let mut quota_dsts: HashSet<usize> = HashSet::new();
    let mut chosen_lots: HashMap<(String, String), (i64, i64)> = HashMap::new();
    for (dst_key, entries) in &quota_groups {
        let soft = soft_quota.contains(dst_key);
        if !soft && entries.len() >= 2 && entries.iter().all(|(_, p)| p.is_some()) {
            let total: f64 = entries.iter().filter_map(|(_, p)| *p).sum();
            let denom = if total > 0.0 { total } else { 1.0 };
            for &(r_idx, p_opt) in entries {
                route_multiplier[r_idx] = p_opt.unwrap_or(0.0) / denom;
            }
            has_quota_split = true;
            quota_dsts.extend(pair_idx_map.get(dst_key));
        } else {
            let dynamic = pair_idx_map.get(dst_key).is_some_and(|&p| options[p].dynamic_sourcing);
            if (dynamic || soft) && entries.len() >= 2 {
                dynamic_dsts.insert(dst_key.clone());
            }
            let winner_idx = first_choice(lookups, entries);
            chosen_lots.insert(dst_key.clone(), route_lots(&lookups.transport_list[winner_idx]));
            for &(r_idx, _) in entries {
                route_multiplier[r_idx] = if r_idx == winner_idx { 1.0 } else { 0.0 };
            }
        }
    }
    RouteShares { multiplier: route_multiplier, has_quota_split, dynamic_dsts, quota_dsts, chosen_lots }
}

fn build_transport_graph(
    lookups: &MasterLookups,
    pair_idx_map: &HashMap<(String, String), usize>,
    cfg: &SolverConfig,
    options: &[ItemOptions],
    soft_quota: &HashSet<(String, String)>,
) -> TransportGraph {
    let shares = share_routes(lookups, pair_idx_map, options, soft_quota);
    let mut consumers: HashMap<usize, Vec<(usize, i64, f64)>> = HashMap::new();
    let mut edges: Vec<(usize, usize, i64, f64)> = Vec::new();
    let mut edge_routes: Vec<EdgeRoute> = Vec::new();
    let mut replen_cost_by_dst: HashMap<usize, f64> = HashMap::new();
    let mut dynamic_edges: Vec<(usize, usize, i64, f64)> = Vec::new();
    for (r_idx, r) in lookups.transport_list.iter().enumerate() {
        let src = (r.from_location.clone(), r.sku.clone());
        let dst = (r.to_location.clone(), r.sku.clone());
        if let (Some(&src_p), Some(&dst_p)) = (pair_idx_map.get(&src), pair_idx_map.get(&dst)) {
            let trans_lt = r.transport_lt.unwrap_or(0);
            let cost = route_unit_cost(r.transport_cost_per_unit, cfg);
            let mult = shares.multiplier[r_idx];
            if mult > 0.0 {
                *replen_cost_by_dst.entry(dst_p).or_insert(0.0) += mult * cost;
            }
            let is_dynamic = shares.dynamic_dsts.contains(&dst) && lookups.in_plan(r);
            if is_dynamic || mult > 0.0 {
                edges.push((src_p, dst_p, trans_lt, cost));
                edge_routes.push(EdgeRoute { route: r_idx, mult, lots: route_lots(r) });
            }
            if is_dynamic {
                dynamic_edges.push((src_p, dst_p, trans_lt, cost));
            }
            if mult <= 0.0 {
                continue;
            }
            consumers
                .entry(src_p)
                .or_default()
                .push((dst_p, trans_lt, mult));
        }
    }

    TransportGraph {
        consumers,
        edges,
        dynamic_edges,
        replen_cost_by_dst,
        has_quota_split: shares.has_quota_split,
        edge_routes,
        quota_dsts: shares.quota_dsts,
        chosen_lots: shares.chosen_lots,
    }
}

fn compute_supply_lead_times(
    all_pairs: &[PairNode],
    lookups: &MasterLookups,
    transport_consumers: &HashMap<usize, Vec<(usize, i64, f64)>>,
) -> (HashMap<usize, i64>, HashMap<usize, i64>) {
    let mut supply_p_lt: HashMap<usize, i64> = HashMap::new();
    for (p, pair) in all_pairs.iter().enumerate() {
        if pair.can_produce {
            let key = (pair.location.clone(), pair.sku.clone());
            let lt = *lookups
                .prod_block_lt_map
                .get(&key)
                .or_else(|| lookups.prod_lt_map.get(&key))
                .unwrap_or(&0);
            supply_p_lt.insert(p, lt);
        }
    }
    let mut supply_r_lt: HashMap<usize, i64> = HashMap::new();
    for consumers in transport_consumers.values() {
        for &(dst_p, trans_lt, _) in consumers {
            let entry = supply_r_lt.entry(dst_p).or_insert(0);
            if trans_lt > *entry {
                *entry = trans_lt;
            }
        }
    }
    (supply_p_lt, supply_r_lt)
}

/// The facts row of pair `p` in week `t` at `p * t_len + t`; the last one wins.
fn facts_by_cell(
    facts: &[FactRow],
    pair_idx_map: &HashMap<(String, String), usize>,
    n: usize,
    weeks: &[String],
) -> Vec<Option<FactRow>> {
    let week_idx: HashMap<&str, usize> = weeks.iter().enumerate().map(|(t, w)| (w.as_str(), t)).collect();
    let mut out = vec![None; n * weeks.len()];
    for f in facts {
        let pair = pair_idx_map.get(&(f.location.clone(), f.sku.clone()));
        if let (Some(p), Some(t)) = (pair, week_idx.get(f.week_start.as_str())) {
            out[p * weeks.len() + t] = Some(f.clone());
        }
    }
    out
}

fn build_target_inventory(
    all_pairs: &[PairNode],
    t_len: usize,
    lookups: &MasterLookups,
    facts: &[Option<FactRow>],
    demand_for_target: &[Vec<f64>],
    terminal_lookback_weeks: Option<usize>,
) -> Vec<Vec<f64>> {
    let n = all_pairs.len();
    let mut target_inv = vec![vec![0.0; t_len]; n];
    for (p, pair) in all_pairs.iter().enumerate() {
        let key = (pair.location.clone(), pair.sku.clone());
        let ss_weeks = lookups
            .ss_weeks_map
            .get(&key)
            .copied()
            .or_else(|| facts[p * t_len].as_ref().and_then(|f| f.safety_stock_weeks))
            .unwrap_or(0.0);
        if ss_weeks > 0.0 {
            target_inv[p] = compute_safety_stock_target(
                &demand_for_target[p],
                ss_weeks,
                terminal_lookback_weeks,
            );
        }
    }
    target_inv
}

fn build_scheduled_receipts(
    scheduled_receipts: &[crate::schema::ScheduledReceiptRow],
    weeks: &[String],
    pair_idx_map: &HashMap<(String, String), usize>,
    n: usize,
) -> Option<Vec<Vec<f64>>> {
    if scheduled_receipts.is_empty() {
        return None;
    }
    let receipts_map = bucket_receipts_by_week(scheduled_receipts, weeks);
    if receipts_map.is_empty() {
        return None;
    }
    let t_len = weeks.len();
    let mut r_mat = vec![vec![0.0; t_len]; n];
    let week_idx: HashMap<&str, usize> = weeks
        .iter()
        .enumerate()
        .map(|(t, w)| (w.as_str(), t))
        .collect();
    for ((loc, sku), weekmap) in receipts_map {
        if let Some(&p) = pair_idx_map.get(&(loc, sku)) {
            for (w, qty) in weekmap {
                if let Some(&t) = week_idx.get(w.as_str()) {
                    r_mat[p][t] += qty;
                }
            }
        }
    }
    Some(r_mat)
}

fn build_projected_expiries(
    init_lots: &[crate::schema::InitLotRow],
    weeks: &[String],
    pair_idx_map: &HashMap<(String, String), usize>,
    lookups: &MasterLookups,
    demand_for_target: &[Vec<f64>],
    n: usize,
) -> Option<Vec<Vec<f64>>> {
    if init_lots.is_empty() {
        return None;
    }
    let week_dates: Vec<NaiveDate> = weeks
        .iter()
        .filter_map(|w| NaiveDate::parse_from_str(w, "%Y-%m-%d").ok())
        .collect();
    if week_dates.len() != weeks.len() {
        return None;
    }
    let t_len = weeks.len();
    let mut by_pair: HashMap<(String, String), Vec<(f64, NaiveDate)>> = HashMap::new();
    for l in init_lots {
        if l.qty <= 0.0 {
            continue;
        }
        let Some(exp) = l.expiry_week.as_deref() else {
            continue;
        };
        let exp10: String = exp.chars().take(10).collect();
        let Ok(d) = NaiveDate::parse_from_str(&exp10, "%Y-%m-%d") else {
            continue;
        };
        by_pair
            .entry((l.location.clone(), l.sku.clone()))
            .or_default()
            .push((l.qty, d));
    }
    let mut projected_expiries: Option<Vec<Vec<f64>>> = None;
    for (key, lots) in by_pair {
        let Some(&p) = pair_idx_map.get(&key) else {
            continue;
        };
        let min_rem = lookups.min_rem_shelf_map.get(&key).copied().unwrap_or(0);
        let exp = compute_projected_lot_expiries(&lots, &demand_for_target[p], &week_dates, min_rem);
        if !exp.is_empty() {
            let m = projected_expiries.get_or_insert_with(|| vec![vec![0.0; t_len]; n]);
            for (t, q) in exp {
                m[p][t] += q;
            }
        }
    }
    projected_expiries
}

fn build_firm_and_protected(model: &LpModel) -> FirmAndProtected {
    let (all_pairs, t_len) = (&model.all_pairs, model.t_len);
    let mut firm_purchase: HashMap<(usize, usize), f64> = HashMap::new();
    for (p, pair) in all_pairs.iter().enumerate() {
        for t in 0..t_len {
            let row = model.fact(p, t);
            if !model.is_protected(p, t, true) {
                continue;
            }
            let r_qty = row.map(|r| r.replenishment_qty as f64).unwrap_or(0.0);
            let a = if !pair.can_procure {
                0.0
            } else if !pair.can_replenish {
                r_qty
            } else if let Some(te) = model.order_week(p, t) {
                r_qty.min(model.fact(p, te).and_then(|r| r.order_release_qty).unwrap_or(0) as f64)
            } else {
                0.0
            };
            firm_purchase.insert((p, t), a);
        }
    }

    let mut firm_purchase_rhs: HashMap<(usize, usize), f64> = HashMap::new();
    let mut protected_p: HashSet<(usize, usize)> = HashSet::new();
    let mut protected_r: HashSet<(usize, usize)> = HashSet::new();
    let mut protected_e: HashSet<(usize, usize)> = HashSet::new();
    for (&(p, t), &a) in &firm_purchase {
        match model.order_week(p, t) {
            None => drop(firm_purchase_rhs.insert((p, t), a)),
            Some(te) => drop(protected_e.insert((p, te))),
        }
    }
    for (p, pair) in all_pairs.iter().enumerate() {
        for t in 0..t_len {
            if pair.can_produce && model.is_protected(p, t, false) {
                protected_p.insert((p, t));
            }
            if pair.can_replenish && model.is_protected(p, t, true) {
                protected_r.insert((p, t));
            }
        }
    }
    protected_e.extend(model.freeze.orders.keys());
    let has_firm_cells =
        !(protected_p.is_empty() && protected_r.is_empty() && protected_e.is_empty());

    FirmAndProtected {
        firm_purchase,
        firm_purchase_rhs,
        protected_p,
        protected_r,
        protected_e,
        has_firm_cells,
    }
}

fn build_alt_line_edges(
    all_pairs: &[PairNode],
    lookups: &MasterLookups,
    cfg: &SolverConfig,
) -> Vec<AltLineEdge> {
    let mut alt_line_edges: Vec<AltLineEdge> = Vec::new();
    for (p, pair) in all_pairs.iter().enumerate() {
        if !pair.can_produce {
            continue;
        }
        let key = (pair.location.clone(), pair.sku.clone());
        let Some(elig) = lookups.line_eligibility_map.get(&key) else {
            continue;
        };
        let prim_line = lookups.sku_to_line.get(&key);
        let base_cost = lookups
            .cost_map
            .get(&key)
            .copied()
            .unwrap_or(cfg.production_cost);
        for (rank_i, (alt_line, eff)) in elig.iter().enumerate() {
            if Some(alt_line) == prim_line {
                continue;
            }
            let eff_val = eff.max(0.01);
            alt_line_edges.push(AltLineEdge {
                p,
                location: pair.location.clone(),
                sku: pair.sku.clone(),
                alt_line: alt_line.clone(),
                efficiency: eff_val,
                alt_cost: base_cost / eff_val + 0.01 * (rank_i as f64 + 1.0),
            });
        }
    }
    alt_line_edges
}
