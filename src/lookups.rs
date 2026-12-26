use crate::schema::{
    BomRow, CapacityOverrideRow, ItemLocationRow, LineEligibilityRow,
    LocationRow, OptimizeRequestPayload, ProductionLineRow, SolverConfig, TransportRouteRow,
};
use crate::lp_model::recipes::recipe_of;
use crate::lp_model::options::{is_manual, route_lots_on, ItemOptions};
use std::collections::{HashMap, HashSet};

pub type LocSku = (String, String);
pub type LocLine = (String, String);

#[derive(Debug, Clone)]
pub struct RateInfo {
    pub rate_per_hour: f64,
    pub yield_rate: f64,
}

#[derive(Debug, Clone)]
pub struct EnrichedBomRow {
    pub source_location: String,
    pub target_location: String,
    pub parent_sku: String,
    pub child_sku: String,
    pub quantity: f64,
    pub fixed_quantity: f64,
    pub scrap_rate: f64,
    /// Production rate and yield, if the row has valid ones.
    pub rate_per_hour: Option<f64>,
    pub yield_rate: Option<f64>,
    pub line_id: Option<String>,
    pub valid_from: Option<String>,
    pub valid_to: Option<String>,
}

/// A `bom` row of a further recipe.
#[derive(Debug, Clone)]
pub struct RecipeBomRow {
    pub recipe_id: String,
    pub row: EnrichedBomRow,
}

/// Master-data lookup dictionaries (Rust equivalent of `solver_base._build_master_lookups`).
#[derive(Debug, Clone, Default)]
pub struct MasterLookups {
    pub line_capacity: HashMap<LocLine, f64>,
    pub line_hours: HashMap<LocLine, f64>,
    pub location_capacity: HashMap<String, f64>,
    pub sku_to_line: HashMap<LocSku, String>,
    pub sku_production_rate: HashMap<LocSku, RateInfo>,
    pub bom_keys: HashSet<LocSku>,
    /// The standard recipes.
    pub bom_list: Vec<EnrichedBomRow>,
    pub recipe_bom: Vec<RecipeBomRow>,
    pub transport_keys: HashSet<LocSku>,
    /// The rows of `transport_routes`; see [`MasterLookups::in_plan`].
    pub transport_list: Vec<TransportRouteRow>,
    /// Destinations whose routes are all `usage: manual`.
    pub manual_dsts: HashSet<LocSku>,
    pub transport_cost: HashMap<LocSku, f64>,
    pub prod_lt_map: HashMap<LocSku, i64>,
    pub prod_block_lt_map: HashMap<LocSku, i64>,
    pub production_lot_map: HashMap<LocSku, (i64, i64)>,
    pub procurement_lot_map: HashMap<LocSku, (i64, i64)>,
    pub procurement_capacity_map: HashMap<LocSku, f64>,
    pub procurement_lt_map: HashMap<LocSku, i64>,
    pub shipping_lot_map: HashMap<LocSku, (i64, i64)>,
    pub ss_weeks_map: HashMap<LocSku, f64>,
    pub buffer_ratio_map: HashMap<LocSku, f64>,
    pub init_inv_map: HashMap<LocSku, f64>,
    pub location_holding_cost: HashMap<String, f64>,
    pub location_holding_rate: HashMap<String, f64>,
    pub storage_capacity_map: HashMap<String, f64>,
    pub margin_map: HashMap<LocSku, f64>,
    pub price_map: HashMap<LocSku, f64>,
    pub cost_map: HashMap<LocSku, f64>,
    pub procurement_cost_map: HashMap<LocSku, f64>,
    pub can_procure_override_map: HashMap<LocSku, bool>,
    /// `(target_location, parent_sku)` -> normalized yield rate (default 1.0).
    pub yield_map: HashMap<LocSku, f64>,
    pub var_mfg_cost_map: HashMap<LocSku, f64>,
    pub allocation_priority_map: HashMap<String, i64>,
    /// `location -> storage UOM` (upper-case; BASE omitted).
    pub storage_uom_map: HashMap<String, String>,
    pub uom_factors: HashMap<(String, String), f64>,
    /// `(location, sku) -> [(alt_line, efficiency)]` sorted by (-efficiency, line_id).
    pub line_eligibility_map: HashMap<LocSku, Vec<(String, f64)>>,
    pub min_rem_shelf_map: HashMap<LocSku, i64>,
    pub setup_cost_map: HashMap<LocSku, f64>,
    pub setup_time_map: HashMap<LocSku, f64>,
    /// Profit-maximization masters (see `apply_profit_masters`).
    pub selling_cost_map: HashMap<LocSku, f64>,
    pub variable_cost_map: HashMap<LocSku, f64>,
    pub terminal_value_map: HashMap<LocSku, f64>,
    /// `item_locations.shortage_penalty` (empty in profit maximization).
    pub shortage_penalty_map: HashMap<LocSku, f64>,
}

impl MasterLookups {
    /// The plan knows the route: it is not `usage: manual`, or the destination has no other for its firm quantities.
    pub fn in_plan(&self, r: &TransportRouteRow) -> bool {
        !is_manual(r.usage) || self.manual_dsts.contains(&(r.to_location.clone(), r.sku.clone()))
    }

    /// `(to_location, sku)` -> its rows of `transport_list` with their positions.
    pub fn routes_by_destination(&self) -> HashMap<(&str, &str), Vec<(usize, &TransportRouteRow)>> {
        let mut out: HashMap<_, Vec<_>> = HashMap::new();
        for (i, r) in self.transport_list.iter().enumerate() {
            out.entry((r.to_location.as_str(), r.sku.as_str())).or_default().push((i, r));
        }
        out
    }

    /// `lines`: capacity and hours, also added up per location.
    fn add_lines(&mut self, lines: &[ProductionLineRow]) {
        for row in lines {
            let key = (row.location.clone(), row.line_id.clone());
            let cap = row.max_capacity;
            let hours = match row.available_hours_per_week {
                Some(h) if h > 0.0 => h,
                _ => 120.0,
            };
            self.line_capacity.insert(key.clone(), cap);
            self.line_hours.insert(key, hours);
            *self.location_capacity
                .entry(row.location.clone())
                .or_insert(0.0) += cap;
        }
    }

    /// `bom`: structure, and line, rate and yield of the made items.
    fn add_bom(&mut self, bom: &[BomRow]) {
        let day = |d: &Option<String>| d.as_deref().map(str::trim).filter(|d| !d.is_empty()).map(str::to_string);
        let row = |r: &BomRow| EnrichedBomRow {
            source_location: resolve_bom_source_location(&r.target_location),
            target_location: r.target_location.clone(),
            parent_sku: r.parent_sku.clone(),
            child_sku: r.child_sku.clone(),
            quantity: r.quantity,
            fixed_quantity: r.fixed_quantity.unwrap_or(0.0),
            scrap_rate: normalize_scrap_rate(r.scrap_rate),
            rate_per_hour: r.rate_per_hour.filter(|&v| v > 0.0),
            yield_rate: r.yield_rate.filter(|&v| v > 0.0 && v <= 1.0),
            line_id: r.line_id.clone(),
            valid_from: day(&r.valid_from),
            valid_to: day(&r.valid_to),
        };
        for r in bom {
            if let Some(id) = recipe_of(&r.recipe_id) {
                self.recipe_bom.push(RecipeBomRow { recipe_id: id.to_string(), row: row(r) });
                continue;
            }
            let rate_key = (r.target_location.clone(), r.parent_sku.clone());
            self.bom_keys.insert(rate_key.clone());
            if let Some(ref line_id) = r.line_id {
                if !line_id.is_empty() {
                    self.sku_to_line.insert(rate_key.clone(), line_id.clone());
                }
            }
            self.yield_map
                .entry(rate_key.clone())
                .or_insert(normalize_yield_rate(r.yield_rate));
            if let Some(rate_per_hour) = r.rate_per_hour.filter(|&rate| rate > 0.0) {
                let rate = RateInfo { rate_per_hour, yield_rate: normalize_yield_rate(r.yield_rate) };
                self.sku_production_rate.entry(rate_key).or_insert(rate);
            }
            self.bom_list.push(row(r));
        }
    }

    /// `transport_routes`, with the cheapest cost and the lots per destination.
    fn add_transport_routes(&mut self, transport: &[TransportRouteRow]) {
        let key = |r: &TransportRouteRow| (r.to_location.clone(), r.sku.clone());
        self.manual_dsts = transport.iter().filter(|r| is_manual(r.usage)).map(key).collect();
        if !self.manual_dsts.is_empty() {
            for r in transport.iter().filter(|r| !is_manual(r.usage)) {
                self.manual_dsts.remove(&key(r));
            }
        }
        for r in transport {
            let key = key(r);
            self.transport_keys.insert(key.clone());
            self.transport_list.push(r.clone());
            if !self.in_plan(r) {
                continue;
            }
            let cost = r.transport_cost_per_unit.unwrap_or(0.0);
            if cost > 0.0 {
                let entry = self.transport_cost.entry(key.clone()).or_insert(cost);
                if cost < *entry {
                    *entry = cost;
                }
            }
            let ship_min = r.min_shipping_qty.unwrap_or(0);
            let ship_lot = r.shipping_lot_size.unwrap_or(1);
            if ship_min > 0 || ship_lot > 1 {
                self.shipping_lot_map.insert(key, (ship_min, ship_lot));
            }
        }
    }

    /// `item_locations`: planning parameters, costs and penalties per item and location.
    fn add_item_locations(&mut self, item_locations: &[ItemLocationRow]) {
        fn put<V>(map: &mut HashMap<LocSku, V>, key: &LocSku, value: Option<V>) {
            if let Some(v) = value {
                map.insert(key.clone(), v);
            }
        }
        // Minimum and lot size, if one of them matters.
        let lots = |min: Option<i64>, lot: Option<i64>| {
            Some((min.unwrap_or(0), lot.unwrap_or(1))).filter(|&(min, lot)| min > 0 || lot > 1)
        };
        let positive = |v: Option<f64>| v.filter(|&v| v > 0.0);
        for r in item_locations {
            let key = &(r.location.clone(), r.sku.clone());
            let production_lt = r.production_lt.filter(|&lt| lt != 0);
            put(&mut self.can_procure_override_map, key, r.can_procure);
            put(&mut self.prod_lt_map, key, production_lt);
            put(&mut self.prod_block_lt_map, key, production_lt.map(|lt| (lt - r.safety_lt_weeks.unwrap_or(0)).max(0)));
            put(&mut self.production_lot_map, key, lots(r.min_production_qty, r.production_lot_size));
            put(&mut self.procurement_lot_map, key, lots(r.min_procurement_qty, r.purchase_lot_size));
            put(&mut self.procurement_capacity_map, key, r.weekly_procurement_capacity);
            put(&mut self.procurement_lt_map, key, r.procurement_lt_weeks.filter(|&lt| lt > 0));
            put(&mut self.ss_weeks_map, key, r.safety_stock_weeks);
            put(&mut self.buffer_ratio_map, key, r.excess_inventory_buffer_ratio);
            put(&mut self.price_map, key, r.price);
            put(&mut self.margin_map, key, r.price.map(|price| price - r.cost.unwrap_or(0.0)));
            put(&mut self.cost_map, key, r.cost);
            put(&mut self.setup_cost_map, key, positive(r.setup_cost));
            put(&mut self.setup_time_map, key, positive(r.setup_time_hours));
            put(&mut self.min_rem_shelf_map, key, r.min_remaining_shelf_life_weeks.filter(|&weeks| weeks > 0));
            put(&mut self.var_mfg_cost_map, key, positive(r.variable_manufacturing_cost));
            put(&mut self.selling_cost_map, key, r.variable_selling_cost);
            put(&mut self.variable_cost_map, key, r.variable_cost);
            put(&mut self.terminal_value_map, key, r.terminal_inventory_value);
            put(&mut self.shortage_penalty_map, key, r.shortage_penalty);
            put(&mut self.procurement_cost_map, key, r.procurement_unit_cost);
        }
    }

    /// `locations`: holding cost, storage and allocation priority.
    fn add_locations(&mut self, locations: &[LocationRow]) {
        for row in locations {
            if let Some(hc) = row.holding_cost {
                self.location_holding_cost.insert(row.location.clone(), hc);
            }
            if let Some(hr) = row.holding_cost_rate {
                self.location_holding_rate.insert(row.location.clone(), hr);
            }
            if let Some(u) = row.storage_capacity_uom.as_deref() {
                let u = u.trim().to_uppercase();
                if !u.is_empty() && u != "BASE" {
                    self.storage_uom_map.insert(row.location.clone(), u);
                }
            }
            if let Some(ap) = row.allocation_priority {
                self.allocation_priority_map.insert(row.location.clone(), ap);
            }
            if let Some(sc) = row.max_storage_capacity {
                self.storage_capacity_map.insert(row.location.clone(), sc);
            }
        }
    }

    /// `line_eligibility`: alternate lines the plan may use, the most efficient first. Runs after `add_lines`.
    fn add_line_eligibility(&mut self, line_eligibility: &[LineEligibilityRow]) {
        for e in line_eligibility.iter().filter(|e| !is_manual(e.usage)) {
            let eff = match e.efficiency_rate {
                Some(x) if x != 0.0 => x,
                _ => 1.0,
            };
            if eff > 0.0 && self.line_capacity.contains_key(&(e.location.clone(), e.line_id.clone())) {
                self.line_eligibility_map
                    .entry((e.location.clone(), e.sku.clone()))
                    .or_default()
                    .push((e.line_id.clone(), eff));
            }
        }
        for v in self.line_eligibility_map.values_mut() {
            v.sort_by(|a, b| {
                b.1.partial_cmp(&a.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| a.0.cmp(&b.0))
            });
        }
    }
}

/// Parent process yield as a fraction in (0, 1]. None / <=0 / >1 read as 1.0.
pub fn normalize_yield_rate(y: Option<f64>) -> f64 {
    match y {
        Some(v) if v > 0.0 && v <= 1.0 => v,
        _ => 1.0,
    }
}

/// Component scrap as a fraction in [0, 1). None / <0 / >=1 read as 0.0.
pub fn normalize_scrap_rate(s: Option<f64>) -> f64 {
    match s {
        Some(v) if (0.0..1.0).contains(&v) => v,
        _ => 0.0,
    }
}

/// Round qty up to respect MOQ and lot_size constraints (`solver_base._apply_lot_sizing`).
pub fn apply_lot_sizing(qty_f64: f64, moq: i64, lot_size: i64) -> i64 {
    if qty_f64 <= 0.0 {
        return 0;
    }
    let moq_f = moq.max(0) as f64;
    let qty = qty_f64.max(moq_f);
    // The interior-point LP solution carries ~1e-8 relative noise (10.0000003 must not become 11);
    // openSCM's simplex needs only 1e-9, so a slightly larger relative tolerance is used here.
    let tol = 1e-6 * qty.max(1.0);
    if lot_size > 1 {
        let lot_f = lot_size as f64;
        (((qty - tol) / lot_f).ceil().max(1.0) as i64) * lot_size
    } else {
        ((qty - tol).ceil().max(1.0)) as i64
    }
}

/// `max(0, raw)` rounded down to whole lots (`slack` absorbs noise below a whole unit); a
/// remainder below the MOQ becomes 0.
pub(crate) fn round_down_to_lot(raw: f64, moq: i64, lot: i64, slack: f64) -> i64 {
    let lot = lot.max(1);
    let mut keep = (((raw.max(0.0) + slack).floor() as i64) / lot) * lot;
    if keep > 0 && keep < moq {
        keep = 0;
    }
    keep
}

/// Standard MRP consume-at-destination model (`planning_helpers.resolve_bom_source_location`).
pub fn resolve_bom_source_location(target_location: &str) -> String {
    target_location.to_string()
}

pub fn build_master_lookups(req: &OptimizeRequestPayload) -> MasterLookups {
    let mut lookups = MasterLookups::default();
    lookups.add_lines(&req.lines);
    lookups.add_bom(&req.bom);
    lookups.add_transport_routes(&req.transport_routes);
    lookups.add_item_locations(&req.item_locations);
    lookups.add_locations(&req.locations);
    lookups.add_line_eligibility(&req.line_eligibility);
    lookups.init_inv_map.extend(req.init_inventory.iter().map(|r| ((r.location.clone(), r.sku.clone()), r.qty)));
    let factors = req.uom_factors.iter().map(|u| ((u.sku.clone(), u.uom.trim().to_uppercase()), u.factor));
    lookups.uom_factors.extend(factors);
    lookups
}

/// Profit maximization only: `variable_cost` replaces the standard `cost` everywhere it is used
/// (value added, holding, procurement fallback, alternate lines), and the clip priority becomes
/// `price - variable_selling_cost - cost`.
pub fn apply_profit_masters(lookups: &mut MasterLookups) {
    for (k, vc) in &lookups.variable_cost_map {
        lookups.cost_map.insert(k.clone(), *vc);
    }
    for (k, price) in &lookups.price_map {
        let selling = lookups.selling_cost_map.get(k).copied().unwrap_or(0.0);
        let cost = lookups.cost_map.get(k).copied().unwrap_or(0.0);
        lookups.margin_map.insert(k.clone(), price - selling - cost);
    }
}

/// Cost minimization only: an item's `shortage_penalty` takes the place of its price in the clip
/// priority, so rounding cuts the items with a low penalty first.
pub fn apply_shortage_penalties(lookups: &mut MasterLookups) {
    for (k, penalty) in &lookups.shortage_penalty_map {
        let cost = lookups.cost_map.get(k).copied().unwrap_or(0.0);
        lookups.margin_map.insert(k.clone(), penalty - cost);
    }
}

/// Empty the masters behind the constraints that are switched off. Production capacity stays (its
/// utilization is still reported) and is skipped where it would bind; see [`crate::schema::ConstraintSwitches`].
/// Lots are dropped per item and route.
pub fn drop_disabled_constraints(
    lookups: &mut MasterLookups,
    cfg: &SolverConfig,
    index: &HashMap<LocSku, usize>,
    options: &[ItemOptions],
) {
    let on = &cfg.constraints;
    if !on.storage_capacity {
        lookups.storage_capacity_map.clear();
    }
    if !on.procurement_capacity {
        lookups.procurement_capacity_map.clear();
    }
    let item_lots = |key: &LocSku| index.get(key).map_or(on.lot_sizes, |&p| options[p].lots);
    lookups.production_lot_map.retain(|key, _| item_lots(key));
    lookups.procurement_lot_map.retain(|key, _| item_lots(key));
    if !on.lot_sizes {
        lookups.shipping_lot_map.clear();
    }
    for r in lookups.transport_list.iter_mut().filter(|r| !route_lots_on(r, cfg)) {
        r.min_shipping_qty = None;
        r.shipping_lot_size = None;
    }
}

/// `storage_uom_coeff`: inventory-to-storage-UOM multiplier for a SKU.
pub fn storage_uom_coeff(
    sku: &str,
    suom: Option<&String>,
    uom_factors: &HashMap<(String, String), f64>,
) -> f64 {
    if let Some(u) = suom {
        if let Some(&fac) = uom_factors.get(&(sku.to_string(), u.clone())) {
            if fac > 0.0 {
                return 1.0 / fac;
            }
        }
    }
    1.0
}

#[derive(Debug, Clone, Default)]
pub struct CapacityCalendar {
    pub line_cap_t: HashMap<(String, String, usize), f64>,
    pub loc_cap_t: HashMap<(String, usize), f64>,
    pub hours_t: HashMap<(String, String, usize), f64>,
}

/// Turn week-keyed capacity overrides into t-indexed maps (`solver_base._build_capacity_calendar`).
pub fn build_capacity_calendar(
    line_capacity: &HashMap<LocLine, f64>,
    location_capacity: &HashMap<String, f64>,
    line_hours: &HashMap<LocLine, f64>,
    capacity_overrides: &[CapacityOverrideRow],
    weeks: &[String],
) -> CapacityCalendar {
    let mut cal = CapacityCalendar::default();
    if capacity_overrides.is_empty() {
        return cal;
    }
    let week_idx: HashMap<&str, usize> = weeks
        .iter()
        .enumerate()
        .map(|(t, w)| (w.as_str(), t))
        .collect();
    let mut loc_delta: HashMap<(String, usize), f64> = HashMap::new();

    for ov in capacity_overrides {
        let Some(&t) = week_idx.get(ov.week_start.as_str()) else {
            continue;
        };
        let cap = ov.max_capacity;
        let line_key = (ov.location.clone(), ov.line_id.clone());
        cal.line_cap_t
            .insert((ov.location.clone(), ov.line_id.clone(), t), cap);
        let static_cap = *line_capacity.get(&line_key).unwrap_or(&0.0);
        *loc_delta.entry((ov.location.clone(), t)).or_insert(0.0) += cap - static_cap;
        let hours = *line_hours.get(&line_key).unwrap_or(&0.0);
        if hours > 0.0 {
            let scaled = if static_cap > 0.0 {
                hours * cap / static_cap
            } else {
                hours
            };
            cal.hours_t
                .insert((ov.location.clone(), ov.line_id.clone(), t), scaled);
        }
    }

    for ((loc, t), d) in loc_delta {
        let base = *location_capacity.get(&loc).unwrap_or(&0.0);
        cal.loc_cap_t.insert((loc, t), (base + d).max(0.0));
    }

    cal
}
