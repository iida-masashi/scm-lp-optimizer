use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use thiserror::Error;

#[derive(Debug, Error)]
pub enum OptimizerError {
    #[error("LP solver error (status={status}): {message} ({solver_message})")]
    SolverError {
        message: String,
        status: i32,
        solver_message: String,
    },
    #[error("Invalid input data: {0}")]
    InvalidInput(String),
    #[error("計算を取り消しました。")]
    Cancelled,
}

/// Configuration parameters for the LP objective and safety stock target calculation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SolverConfig {
    #[serde(default = "default_holding_cost")]
    pub holding_cost: f64,
    #[serde(default = "default_shortage_penalty")]
    pub shortage_penalty: f64,
    #[serde(default = "default_procurement_cost")]
    pub procurement_cost: f64,
    #[serde(default = "default_production_cost")]
    pub production_cost: f64,
    #[serde(default = "default_replenishment_cost")]
    pub replenishment_cost: f64,
    #[serde(default = "default_ss_violation_penalty")]
    pub ss_violation_penalty: f64,
    #[serde(default = "default_backlog_penalty_per_week")]
    pub backlog_penalty_per_week: f64,
    #[serde(default = "default_plan_stability_lambda")]
    pub plan_stability_lambda: f64,
    #[serde(default)]
    pub profit_maximization: bool,
    pub terminal_lookback_weeks: Option<usize>,
    /// Solver backend behavior mode:
    /// - `"scipy"` (default): uses Network Design explicit `TR` edge variables when no quota split is active.
    /// - `"glop"`: uses direct `transport_consumers` multiplier coefficients on `R` variables.
    #[serde(default = "default_formulation_mode")]
    pub formulation_mode: String,
    /// SS violation penalty is raised to `min(k * v, 0.5 * shortage_cost)` where `v` is the
    /// supply unit cost (`SS_PENALTY_COST_RATIO`, openSCM sync).
    #[serde(default = "default_ss_penalty_cost_ratio")]
    pub ss_penalty_cost_ratio: f64,
    /// Terminal inventory valued at `kappa * v` (`TERMINAL_INVENTORY_VALUE_RATIO`, clamped to [0, 0.99]).
    #[serde(default = "default_terminal_inventory_value_ratio")]
    pub terminal_inventory_value_ratio: f64,
    /// When true, destinations with >= 2 un-quota'd inbound routes keep ALL routes as
    /// Network-Design `TR` edges so the LP can choose / split among them (openSCM `dynamic_sourcing`).
    #[serde(default)]
    pub dynamic_sourcing: bool,
    /// `"lp"` (default, Clarabel interior point, duals), `"highs"` (HiGHS simplex LP: vertex solutions
    /// identical in kind to openSCM, with duals) or `"milp"` (HiGHS branch & cut with
    /// lot-size integers and setup binaries).
    #[serde(default = "default_solver")]
    pub solver: String,
    /// MILP wall-clock limit in seconds (HiGHS `time_limit`; best incumbent is returned).
    #[serde(default = "default_milp_time_limit")]
    pub milp_time_limit_secs: f64,
    /// MILP relative MIP gap (HiGHS `mip_rel_gap`).
    #[serde(default = "default_milp_gap")]
    pub milp_relative_gap: f64,
    /// Reproduce openSCM exactly (numeric parity), including behaviour this crate otherwise fixes:
    /// terminal inventory valued without a cap, and LP values down to 1e-7 treated as real
    /// quantities when rounding to lots. Default `false`.
    #[serde(default)]
    pub legacy_openscm_parity: bool,
    #[serde(default)]
    pub cost_weights: CostWeights,
    #[serde(default)]
    pub constraints: ConstraintSwitches,
    #[serde(default)]
    pub holding_cost_basis: HoldingCostBasis,
    #[serde(default)]
    pub safety_stock_basis: SafetyStockBasis,
    #[serde(default)]
    pub discrete_weeks: DiscreteWeekLimits,
    /// MILP: solve the horizon window by window (absent: all weeks at once).
    #[serde(default)]
    pub time_decomposition: Option<TimeDecomposition>,
    #[serde(default)]
    pub demand_priority: DemandPriority,
    #[serde(default)]
    pub undefined_source_quota: UndefinedSource,
    /// Threads of the HiGHS backends (`0`: HiGHS decides; capped at the machine's logical CPUs).
    #[serde(default = "default_highs_threads")]
    pub highs_threads: usize,
    #[serde(default)]
    pub expired_stock: ExpiredStock,
    #[serde(default)]
    pub plan_mode: PlanMode,
    #[serde(default)]
    pub deployment_rule: DeploymentRule,
}

fn default_highs_threads() -> usize { 1 }

fn default_milp_time_limit() -> f64 { 60.0 }
fn default_milp_gap() -> f64 { 0.005 }
fn default_solver() -> String { "lp".to_string() }
fn default_holding_cost() -> f64 { 1.0 }
fn default_shortage_penalty() -> f64 { 1000.0 }
fn default_procurement_cost() -> f64 { 0.1 }
fn default_production_cost() -> f64 { 5.0 }
fn default_replenishment_cost() -> f64 { 2.0 }
fn default_ss_violation_penalty() -> f64 { 100.0 }
fn default_backlog_penalty_per_week() -> f64 { 50.0 }
fn default_plan_stability_lambda() -> f64 { 0.0 }
fn default_ss_penalty_cost_ratio() -> f64 { 1.0 }
fn default_terminal_inventory_value_ratio() -> f64 { 0.95 }
fn default_formulation_mode() -> String { "scipy".to_string() }

impl Default for SolverConfig {
    fn default() -> Self {
        Self {
            holding_cost: default_holding_cost(),
            shortage_penalty: default_shortage_penalty(),
            procurement_cost: default_procurement_cost(),
            production_cost: default_production_cost(),
            replenishment_cost: default_replenishment_cost(),
            ss_violation_penalty: default_ss_violation_penalty(),
            backlog_penalty_per_week: default_backlog_penalty_per_week(),
            plan_stability_lambda: default_plan_stability_lambda(),
            profit_maximization: false,
            terminal_lookback_weeks: None,
            formulation_mode: default_formulation_mode(),
            ss_penalty_cost_ratio: default_ss_penalty_cost_ratio(),
            terminal_inventory_value_ratio: default_terminal_inventory_value_ratio(),
            dynamic_sourcing: false,
            solver: default_solver(),
            milp_time_limit_secs: default_milp_time_limit(),
            milp_relative_gap: default_milp_gap(),
            legacy_openscm_parity: false,
            cost_weights: CostWeights::default(),
            constraints: ConstraintSwitches::default(),
            holding_cost_basis: HoldingCostBasis::default(),
            safety_stock_basis: SafetyStockBasis::default(),
            discrete_weeks: DiscreteWeekLimits::default(),
            time_decomposition: None,
            demand_priority: DemandPriority::default(),
            undefined_source_quota: UndefinedSource::default(),
            highs_threads: default_highs_threads(),
            expired_stock: ExpiredStock::default(),
            plan_mode: PlanMode::default(),
            deployment_rule: DeploymentRule::default(),
        }
    }
}

/// Multipliers on the objective coefficients by cost type (default 1.0). They steer the plan;
/// `cost_summary` reports costs without them.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CostWeights {
    /// Production, including the extra cost of alternate lines.
    pub production: f64,
    pub setup: f64,
    pub procurement: f64,
    pub transport: f64,
    pub holding: f64,
    pub shortage: f64,
    pub backlog: f64,
    pub safety_stock: f64,
}

impl Default for CostWeights {
    fn default() -> Self {
        Self {
            production: 1.0,
            setup: 1.0,
            procurement: 1.0,
            transport: 1.0,
            holding: 1.0,
            shortage: 1.0,
            backlog: 1.0,
            safety_stock: 1.0,
        }
    }
}

impl CostWeights {
    pub fn values(&self) -> [f64; 8] {
        [
            self.production,
            self.setup,
            self.procurement,
            self.transport,
            self.holding,
            self.shortage,
            self.backlog,
            self.safety_stock,
        ]
    }
}

/// Constraint types to respect (default: all). Switching one off plans as if its masters were empty.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct ConstraintSwitches {
    /// Line hours / quantities and location production capacity.
    pub production_capacity: bool,
    /// `locations.max_storage_capacity`.
    pub storage_capacity: bool,
    /// `item_locations.weekly_procurement_capacity`.
    pub procurement_capacity: bool,
    /// Weekly `capacity_overrides`; when off, the static capacity applies in every week.
    pub capacity_overrides: bool,
    /// Lot sizes, minimum and maximum quantities of production, transport and procurement.
    pub lot_sizes: bool,
    /// Expiry of `init_lots` and `item_locations.shelf_life_weeks`.
    pub shelf_life: bool,
    /// `transport_capacities`.
    pub transport_capacity: bool,
    /// `quantity_limits`.
    pub quantity_limits: bool,
    /// `calendar_closures`.
    pub calendar: bool,
    /// `handling_capacities`.
    pub handling_capacity: bool,
}

impl Default for ConstraintSwitches {
    fn default() -> Self {
        Self {
            production_capacity: true,
            storage_capacity: true,
            procurement_capacity: true,
            capacity_overrides: true,
            lot_sizes: true,
            shelf_life: true,
            transport_capacity: true,
            quantity_limits: true,
            calendar: true,
            handling_capacity: true,
        }
    }
}

/// Inventory that `holding_cost` is charged on.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum HoldingCostBasis {
    /// Stock at the end of the week.
    #[default]
    Ending,
    /// Mean of the stock at the start and at the end of the week.
    Average,
}

/// MILP: number of weeks, from the first one, in which each decision is discrete (absent: all).
/// Later weeks are planned in single units, which shortens the solve.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct DiscreteWeekLimits {
    /// Production lot sizes.
    pub production_lots: Option<usize>,
    /// Minimum production lots, setup cost and time, fixed material consumption.
    pub setups: Option<usize>,
    /// Minimum and lot of transport, by arrival week.
    pub shipping: Option<usize>,
    /// Minimum, lot and fixed cost of purchase orders, by order week.
    pub procurement: Option<usize>,
}

/// Rolling windows of the MILP: whole lots and setups are decided for `window_weeks` weeks at a time,
/// with the later weeks planned continuously; those of the first `fixed_weeks` weeks are then kept and
/// the window moves on by as many weeks.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct TimeDecomposition {
    pub window_weeks: usize,
    /// Default: half of the window.
    #[serde(default)]
    pub fixed_weeks: Option<usize>,
    #[serde(default)]
    pub replanned_items: ReplannedItems,
    /// Spend the time left on deciding the whole numbers of a few items and weeks again, as long as costs fall.
    #[serde(default)]
    pub improve: bool,
}

/// Items whose quantities may change while the whole numbers of others are decided.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ReplannedItems {
    /// Those that share a limit with them or are next to them in the supply chain.
    #[default]
    Near,
    All,
}

impl TimeDecomposition {
    pub fn step(&self) -> usize {
        self.fixed_weeks.unwrap_or(self.window_weeks.div_ceil(2))
    }
}

/// How a safety-stock shortfall is penalized.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum SafetyStockBasis {
    /// Per unit short.
    #[default]
    Quantity,
    /// Per unit short, rising with the share of the target that is missing, so that items share a
    /// shortage in proportion to their targets.
    Ratio,
}

/// What the quotas of an item (`sourcing_quotas`) mean for its sources without a row.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UndefinedSource {
    /// They may supply freely; the shares hold among the others.
    #[default]
    Ignore,
    /// Their share is 0.
    Zero,
}

/// What happens to stock older than `item_locations.shelf_life_weeks`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExpiredStock {
    /// It is scrapped at the end of its last usable week.
    #[default]
    Dispose,
    /// It stays usable; each week it is kept costs the penalty.
    Continue,
}

/// How the route into an item is chosen where several exist.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourcingMode {
    /// Only the route with the shortest lead time.
    Fixed,
    /// By cost.
    Dynamic,
}

/// Whether lots, minimum and maximum quantities count.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LotSizing {
    Enforce,
    /// Planned in single units.
    Ignore,
}

/// Whether the plan may use a source by itself.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceUsage {
    #[default]
    Auto,
    /// Listed for emergencies: the plan leaves it out.
    Manual,
}

/// What happens to demand that is not met in its week.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DemandPolicy {
    Lost,
    /// It is delivered in a later week.
    Backorder,
}

/// What the run decides.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PlanMode {
    /// Production, transport and purchasing.
    #[default]
    Network,
    /// Transport only: production and purchases keep the quantities in `facts`.
    Deployment,
}

/// How a deployment run shares scarce supply between locations.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeploymentRule {
    /// By cost.
    #[default]
    Cost,
    /// Every location is short by the same share of its demand.
    Proportional,
    /// By `locations.allocation_priority` (lower first).
    Priority,
}

/// Quantities outside `planning_scope` that the scope draws on or has to serve.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExternalStock {
    /// Suppliers outside the scope give no more than their fixed plan leaves.
    #[default]
    Consider,
    /// Suppliers outside the scope can give any quantity.
    Ignore,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FixedDemand {
    /// What fixed orders need competes with sales demand at the shortage cost.
    #[default]
    Demand,
    /// It is met before any other demand.
    Hard,
}

/// Part of the network to plan. An empty list or a missing week sets no limit. Everything else keeps the
/// quantities in `facts`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PlanningScope {
    pub locations: Vec<String>,
    pub skus: Vec<String>,
    /// First and last week of the receipts to plan (week starts, inclusive).
    pub week_from: Option<String>,
    pub week_to: Option<String>,
    pub external_stock: ExternalStock,
    pub fixed_demand: FixedDemand,
}

/// One item replaced by another from a date on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubstitutionRow {
    /// Empty: every location that has both items.
    #[serde(default)]
    pub location: Option<String>,
    pub from_sku: String,
    pub to_sku: String,
    /// The old item is not made or bought for weeks that start on or after this date.
    pub valid_from: String,
    /// Quantity of the new item that replaces one unit of the old one (default 1).
    #[serde(default)]
    pub ratio: Option<f64>,
    /// Use up the stock of the old item first (default), or stop using it at `valid_from`.
    #[serde(default)]
    pub use_up: Option<bool>,
    /// Last week in which the old item may be used up.
    #[serde(default)]
    pub use_up_until: Option<String>,
    /// The old item may also serve demand of the new one.
    #[serde(default)]
    pub both_directions: Option<bool>,
}

/// How demand classes compete for scarce supply.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DemandPriority {
    /// By shortage cost (`demand_classes.shortage_penalty_factor`).
    #[default]
    Cost,
    /// A class is served as far as possible before the next one (`demand_classes.priority`).
    Strict,
}

/// Weekly fact row for a (location, sku, week_start) cell.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct FactRow {
    /// Firmed bucket (`facts_weekly.is_fixed`): P/R are pinned to the committed plan values.
    #[serde(default)]
    pub is_fixed: bool,
    pub location: String,
    pub sku: String,
    pub week_start: String,
    #[serde(default)]
    pub sales_qty: f64,
    #[serde(default)]
    pub dependent_demand_qty: f64,
    #[serde(default)]
    pub production_qty: i64,
    #[serde(default)]
    pub replenishment_qty: i64,
    #[serde(default)]
    pub production_request: Option<i64>,
    #[serde(default)]
    pub replenishment_request: Option<i64>,
    #[serde(default)]
    pub order_release_qty: Option<i64>,
    #[serde(default)]
    pub safety_stock_weeks: Option<f64>,
    #[serde(default)]
    pub production_fence_weeks: Option<i64>,
    #[serde(default)]
    pub replenishment_fence_weeks: Option<i64>,
    /// Selling price for this week (profit maximization only); falls back to `item_locations.price`.
    #[serde(default)]
    pub unit_price: Option<f64>,
    /// Preserve any additional caller fields so write-back can round-trip them if needed.
    #[serde(flatten)]
    pub extra: HashMap<String, serde_json::Value>,
}

/// Production line definition (`master_production_lines`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ProductionLineRow {
    pub location: String,
    pub line_id: String,
    pub max_capacity: f64,
    #[serde(default)]
    pub available_hours_per_week: Option<f64>,
    /// Cost of one unit of capacity beyond the regular one: per hour on a line planned in hours, else
    /// per unit produced. Without it the regular capacity is a firm limit.
    #[serde(default)]
    pub overtime_cost: Option<f64>,
    /// Most capacity that can be added per week (same unit; no limit if absent).
    #[serde(default)]
    pub max_overtime: Option<f64>,
    /// Usage the line should reach every week (same unit).
    #[serde(default)]
    pub min_usage: Option<f64>,
    /// Penalty per unit of capacity below `min_usage`.
    #[serde(default)]
    pub min_usage_penalty: Option<f64>,
    /// An item the line is still set up for from the week before needs no new setup, and at most one
    /// setup starts per week (MILP).
    #[serde(default)]
    pub setup_carryover: bool,
    /// Item that the line is set up for when the horizon starts (with `setup_carryover`).
    #[serde(default)]
    pub setup_item: Option<String>,
}

/// Bill of Materials row (`master_bom`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BomRow {
    pub target_location: String,
    pub parent_sku: String,
    pub child_sku: String,
    /// Row of a further recipe (`recipes`), whose line, rate and yield are set there; the standard recipe if absent.
    #[serde(default)]
    pub recipe_id: Option<String>,
    pub quantity: f64,
    /// Consumed once per production run (week with production), whatever its size (MILP).
    #[serde(default)]
    pub fixed_quantity: Option<f64>,
    #[serde(default)]
    pub line_id: Option<String>,
    #[serde(default)]
    pub rate_per_hour: Option<f64>,
    #[serde(default)]
    pub yield_rate: Option<f64>,
    #[serde(default)]
    pub scrap_rate: Option<f64>,
    /// First parent start week (ISO date, inclusive) for which this BOM row applies; open if absent.
    #[serde(default)]
    pub valid_from: Option<String>,
    /// Last parent start week (ISO date, inclusive) for which this BOM row applies; open if absent.
    #[serde(default)]
    pub valid_to: Option<String>,
}

/// Transport route row (`master_transport_routes` after wildcard expansion).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TransportRouteRow {
    pub from_location: String,
    pub to_location: String,
    pub sku: String,
    #[serde(default)]
    pub transport_lt: Option<i64>,
    #[serde(default)]
    pub transport_cost_per_unit: Option<f64>,
    #[serde(default)]
    pub min_shipping_qty: Option<i64>,
    #[serde(default)]
    pub shipping_lot_size: Option<i64>,
    /// Most units shipped on this route per week.
    #[serde(default)]
    pub max_shipping_qty: Option<i64>,
    #[serde(default)]
    pub quota_pct: Option<f64>,
    /// Default: `config.constraints.lot_sizes`.
    #[serde(default)]
    pub lot_sizing: Option<LotSizing>,
    /// Default: `auto`. Firm arrivals stay in the plan although every route is `manual`.
    #[serde(default)]
    pub usage: Option<SourceUsage>,
}

/// Item-location master and planning parameter overrides (`master_item_locations` + `planning_parameters`).
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ItemLocationRow {
    pub location: String,
    pub sku: String,
    #[serde(default)]
    pub can_procure: Option<bool>,
    #[serde(default)]
    pub production_lt: Option<i64>,
    #[serde(default)]
    pub safety_lt_weeks: Option<i64>,
    #[serde(default)]
    pub min_production_qty: Option<i64>,
    #[serde(default)]
    pub production_lot_size: Option<i64>,
    /// Most units produced per week.
    #[serde(default)]
    pub max_production_qty: Option<i64>,
    #[serde(default)]
    pub min_procurement_qty: Option<i64>,
    #[serde(default)]
    pub purchase_lot_size: Option<i64>,
    #[serde(default)]
    pub weekly_procurement_capacity: Option<f64>,
    #[serde(default)]
    pub procurement_lt_weeks: Option<i64>,
    #[serde(default)]
    pub safety_stock_weeks: Option<f64>,
    /// Safety stock in units; the larger of this and `safety_stock_weeks` counts.
    #[serde(default)]
    pub safety_stock_qty: Option<f64>,
    /// Penalty per unit and week below the safety stock, instead of the one derived from `config`.
    #[serde(default)]
    pub safety_stock_penalty: Option<f64>,
    /// Stock the item should not exceed at week end.
    #[serde(default)]
    pub max_inventory_qty: Option<f64>,
    /// Penalty per unit and week above `max_inventory_qty`.
    #[serde(default)]
    pub excess_inventory_penalty: Option<f64>,
    #[serde(default)]
    pub excess_inventory_buffer_ratio: Option<f64>,
    #[serde(default)]
    pub price: Option<f64>,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub procurement_unit_cost: Option<f64>,
    /// Cost per purchase order (week with an order), whatever its size.
    #[serde(default)]
    pub fixed_procurement_cost: Option<f64>,
    /// Variable manufacturing cost added to the production coefficient (`variable_manufacturing_cost`).
    #[serde(default)]
    pub variable_manufacturing_cost: Option<f64>,
    /// MILP fixed setup cost per production run.
    #[serde(default)]
    pub setup_cost: Option<f64>,
    /// MILP setup time (hours) consumed on the line per production run.
    #[serde(default)]
    pub setup_time_hours: Option<f64>,
    /// Lots that expire within this many weeks are treated as already expired (FEFO).
    #[serde(default)]
    pub min_remaining_shelf_life_weeks: Option<i64>,
    /// Stock produced or received in a week can be used in this many weeks, that week included. The
    /// opening stock counts from the first week unless `init_lots` has its expiry.
    #[serde(default)]
    pub shelf_life_weeks: Option<i64>,
    /// Penalty per unit scrapped (`config.expired_stock: "dispose"`) or per unit and week kept beyond the
    /// shelf life (`"continue"`); default: the cost of supplying the item.
    #[serde(default)]
    pub expired_stock_penalty: Option<f64>,
    /// Per-unit selling cost (commission, rebate, outbound freight) deducted from the selling price
    /// (profit maximization only).
    #[serde(default)]
    pub variable_selling_cost: Option<f64>,
    /// Variable unit cost; replaces the standard `cost` in profit maximization.
    #[serde(default)]
    pub variable_cost: Option<f64>,
    /// Per-unit value of ending inventory in the last week (profit maximization only).
    #[serde(default)]
    pub terminal_inventory_value: Option<f64>,
    /// Cost of one unit short, used instead of `price` / `config.shortage_penalty` (cost minimization only).
    #[serde(default)]
    pub shortage_penalty: Option<f64>,
    /// Backorder SKUs: penalty per unit and week of open backlog, instead of
    /// `config.backlog_penalty_per_week`.
    #[serde(default)]
    pub backlog_penalty_per_week: Option<f64>,
    /// Backorder SKUs: demand not delivered within this many weeks is lost.
    #[serde(default)]
    pub max_delay_weeks: Option<i64>,
    /// Days until arrived goods can be used; added to the lead time of routes and purchases.
    #[serde(default)]
    pub goods_receipt_days: Option<f64>,
    /// Days to get goods ready for shipping; added to the lead time of routes from here.
    #[serde(default)]
    pub goods_issue_days: Option<f64>,
    /// Default: `config.dynamic_sourcing`. Quotas come first.
    #[serde(default)]
    pub sourcing_mode: Option<SourcingMode>,
    /// Default: `config.expired_stock`.
    #[serde(default)]
    pub expired_stock: Option<ExpiredStock>,
    /// Lots of production and purchases; routes have their own flag. Default: `config.constraints.lot_sizes`.
    #[serde(default)]
    pub lot_sizing: Option<LotSizing>,
    /// Default: `config.safety_stock_basis`.
    #[serde(default)]
    pub safety_stock_basis: Option<SafetyStockBasis>,
    /// Default: `backorder` for items in `backorder_skus`, else `lost`.
    #[serde(default)]
    pub demand_policy: Option<DemandPolicy>,
    /// Weeks of later demand that may be in stock on top of the safety stock (no limit if absent).
    #[serde(default)]
    pub prebuild_max_weeks: Option<i64>,
}

/// Location master (`master_locations`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LocationRow {
    pub location: String,
    #[serde(default)]
    pub holding_cost: Option<f64>,
    #[serde(default)]
    pub holding_cost_rate: Option<f64>,
    #[serde(default)]
    pub max_storage_capacity: Option<f64>,
    /// Cost per storage unit and week above `max_storage_capacity`. Without it the capacity is a firm limit.
    #[serde(default)]
    pub storage_overflow_cost: Option<f64>,
    /// Most that can be stored above the capacity (no limit if absent).
    #[serde(default)]
    pub max_storage_overflow: Option<f64>,
    /// Lower value = higher allocation priority; raises the shortage penalty by up to 5% per rank.
    #[serde(default)]
    pub allocation_priority: Option<i64>,
    /// Storage capacity unit; `None` / `"BASE"` means the SKU base unit.
    #[serde(default)]
    pub storage_capacity_uom: Option<String>,
    /// Cost per unit arriving by transport or purchase.
    #[serde(default)]
    pub inbound_handling_cost: Option<f64>,
    /// Cost per unit shipped to another location or delivered to demand.
    #[serde(default)]
    pub outbound_handling_cost: Option<f64>,
    /// Default: `config.holding_cost_basis`.
    #[serde(default)]
    pub holding_cost_basis: Option<HoldingCostBasis>,
}

/// Alternate production line eligibility (`master_line_eligibility`).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct LineEligibilityRow {
    pub location: String,
    pub sku: String,
    pub line_id: String,
    #[serde(default)]
    pub efficiency_rate: Option<f64>,
    /// Default: `auto`.
    #[serde(default)]
    pub usage: Option<SourceUsage>,
}

/// Further recipe of an item, besides the standard one in the rows of `bom` without a `recipe_id`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RecipeRow {
    pub location: String,
    pub sku: String,
    pub recipe_id: String,
    /// Default, as for the rate, the yield, the costs and the setup time: that of the standard recipe.
    #[serde(default)]
    pub line_id: Option<String>,
    #[serde(default)]
    pub rate_per_hour: Option<f64>,
    #[serde(default)]
    pub yield_rate: Option<f64>,
    /// Cost per unit without components.
    #[serde(default)]
    pub variable_manufacturing_cost: Option<f64>,
    #[serde(default)]
    pub setup_cost: Option<f64>,
    #[serde(default)]
    pub setup_time_hours: Option<f64>,
    /// Per week in which the recipe is used; the item's minimum applies too.
    #[serde(default)]
    pub min_production_qty: Option<i64>,
    /// Default: the item's.
    #[serde(default)]
    pub production_lot_size: Option<i64>,
    /// Most units of this recipe per week.
    #[serde(default)]
    pub max_production_qty: Option<i64>,
    /// First and last production start week (ISO dates, inclusive).
    #[serde(default)]
    pub valid_from: Option<String>,
    #[serde(default)]
    pub valid_to: Option<String>,
    /// Default: `auto`.
    #[serde(default)]
    pub usage: Option<SourceUsage>,
}

/// Part of the firm production that a further recipe makes; the rest is made by the standard one. Rows of weeks
/// without firm production are ignored, so that `recipe_production` of the last plan can be passed on.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FirmRecipeProductionRow {
    pub location: String,
    pub sku: String,
    pub recipe_id: String,
    pub week_start: String,
    pub qty: i64,
}

/// SKU unit-of-measure conversion: `1 storage_uom = factor base units`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UomFactorRow {
    pub sku: String,
    pub uom: String,
    pub factor: f64,
}

/// Initial inventory lot with an expiry week (FEFO expiry projection).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitLotRow {
    pub location: String,
    pub sku: String,
    pub qty: f64,
    #[serde(default)]
    pub expiry_week: Option<String>,
}

/// Non-fatal model warning (`code` mirrors openSCM warning codes).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ModelWarning {
    pub code: String,
    pub location: Option<String>,
    pub sku: Option<String>,
    pub week: Option<String>,
    pub message: String,
}

/// Alternate-line spillover quantity (`PA` variable) for `(location, sku, alt_line, week)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AltLineUsageRow {
    pub location: String,
    pub sku: String,
    pub alt_line: String,
    pub week_start: String,
    pub qty: f64,
}

/// Production of a further recipe in the final plan; the rest of the item's production uses the standard one.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RecipeProductionRow {
    pub location: String,
    pub sku: String,
    pub recipe_id: String,
    pub week_start: String,
    pub qty: i64,
    #[serde(default)]
    pub line_id: Option<String>,
}

/// Initial inventory balance per `(location, sku)`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InitInventoryRow {
    pub location: String,
    pub sku: String,
    pub qty: f64,
}

/// Scheduled receipt (`scheduled_receipts`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ScheduledReceiptRow {
    pub location: String,
    pub sku: String,
    pub due_week: String,
    pub qty: f64,
}

/// Weekly line capacity override (`master_capacity_overrides`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapacityOverrideRow {
    pub location: String,
    pub line_id: String,
    pub week_start: String,
    pub max_capacity: f64,
}

/// Quantity a [`QuantityLimitRow`] limits.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum LimitType {
    Production,
    /// Purchase orders, by order week.
    Procurement,
    /// Shipments from `from_location` to `location`, by ship week.
    Transport,
    /// Ending inventory.
    Inventory,
    /// All receipts: production, transport and purchase arrivals, scheduled receipts.
    Receipt,
}

/// Weekly limit of one item at one location (`quantity_limits`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuantityLimitRow {
    #[serde(rename = "type")]
    pub limit_type: LimitType,
    pub location: String,
    pub sku: String,
    /// Source of the shipments (`transport` only).
    #[serde(default)]
    pub from_location: Option<String>,
    /// `None`: every week without a row of its own.
    #[serde(default)]
    pub week_start: Option<String>,
    #[serde(default)]
    pub max_qty: Option<f64>,
    /// Minimum (`inventory` and `receipt` only). A shortfall is penalized like safety stock.
    #[serde(default)]
    pub min_qty: Option<f64>,
}

/// Weekly transport capacity between two locations, shared by all SKUs (`transport_capacities`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportCapacityRow {
    pub from_location: String,
    pub to_location: String,
    /// Ship week; `None`: every week without a row of its own.
    #[serde(default)]
    pub week_start: Option<String>,
    pub max_capacity: f64,
    /// Unit of `max_capacity`, converted by `uom_factors`; `None` / `"BASE"` means the SKU base unit.
    #[serde(default)]
    pub uom: Option<String>,
}

/// Weekly capacity of a location for goods arriving and leaving together (`handling_capacities`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HandlingCapacityRow {
    pub location: String,
    /// `None`: every week without a row of its own.
    #[serde(default)]
    pub week_start: Option<String>,
    pub max_capacity: f64,
    /// Unit of `max_capacity`, converted by `uom_factors`; `None` / `"BASE"` means the SKU base unit.
    #[serde(default)]
    pub uom: Option<String>,
}

/// Vehicle that may run between two locations, shared by all SKUs (`transport_vehicles`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransportVehicleRow {
    pub from_location: String,
    pub to_location: String,
    #[serde(default)]
    pub vehicle_type: Option<String>,
    /// Load of one vehicle.
    pub capacity: f64,
    /// Unit of `capacity`; the lane's first row counts.
    #[serde(default)]
    pub uom: Option<String>,
    /// Cost per vehicle, whatever it carries.
    #[serde(default)]
    pub fixed_cost: f64,
    /// Most vehicles per week.
    #[serde(default)]
    pub max_vehicles: Option<i64>,
}

/// Where an item's supply comes from.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum SourceType {
    Production,
    Transport,
    Procurement,
}

/// Unit cost above a weekly quantity (`cost_tiers`). Below the first threshold the general unit cost applies.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CostTierRow {
    #[serde(rename = "type")]
    pub source_type: SourceType,
    pub location: String,
    pub sku: String,
    /// Source of the route (`transport` only).
    #[serde(default)]
    pub from_location: Option<String>,
    /// Applies to the quantity above this one, up to the next tier.
    pub above_qty: f64,
    pub unit_cost: f64,
}

/// Lead time of an item's production, route or purchase for a period (`lead_time_periods`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeadTimePeriodRow {
    #[serde(rename = "type")]
    pub source_type: SourceType,
    pub location: String,
    pub sku: String,
    /// Source of the route (`transport` only).
    #[serde(default)]
    pub from_location: Option<String>,
    /// First and last start week (production start, shipping or order week; ISO date, inclusive); open if
    /// absent. Outside, the master value applies.
    #[serde(default)]
    pub valid_from: Option<String>,
    #[serde(default)]
    pub valid_to: Option<String>,
    pub lead_time_weeks: i64,
}

/// Target share of one source of an item (`sourcing_quotas`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourcingQuotaRow {
    #[serde(rename = "type")]
    pub source_type: SourceType,
    pub location: String,
    pub sku: String,
    /// Source of the route (`transport` only).
    #[serde(default)]
    pub from_location: Option<String>,
    /// Shares of one item are scaled to 100.
    pub share_pct: f64,
    /// First and last arrival week (ISO date, inclusive); open if absent.
    #[serde(default)]
    pub valid_from: Option<String>,
    #[serde(default)]
    pub valid_to: Option<String>,
    /// Penalty per unit and week above and below the share (default: derived from `config`).
    #[serde(default)]
    pub over_penalty: Option<f64>,
    #[serde(default)]
    pub under_penalty: Option<f64>,
}

/// What is closed in a [`CalendarClosureRow`]'s week.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum ClosureType {
    /// Nothing leaves `location`.
    Shipping,
    /// No transport or purchase arrives at `location`.
    Receiving,
    /// Nothing leaves `from_location` for `to_location`.
    Transport,
}

/// Week in which a location or a lane does not work (`calendar_closures`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CalendarClosureRow {
    #[serde(rename = "type")]
    pub closure_type: ClosureType,
    #[serde(default)]
    pub location: Option<String>,
    #[serde(default)]
    pub from_location: Option<String>,
    #[serde(default)]
    pub to_location: Option<String>,
    pub week_start: String,
}

/// Priority of a kind of demand, e.g. orders or a customer group (`demand_classes`). Several rows per
/// class split its weekly quantity into steps.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemandClassRow {
    pub demand_class: String,
    /// The row covers the week's quantity above this, up to the class's next row.
    #[serde(default)]
    pub above_qty: f64,
    /// Lower is served first (`config.demand_priority: strict` only).
    #[serde(default)]
    pub priority: Option<i64>,
    /// Multiplier on the item's shortage and backlog penalty (default 1; cost minimization only).
    #[serde(default)]
    pub shortage_penalty_factor: Option<f64>,
}

/// Part of a facts row's `sales_qty` that belongs to a demand class (`demand_details`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DemandDetailRow {
    pub location: String,
    pub sku: String,
    pub week_start: String,
    pub demand_class: String,
    pub qty: f64,
}

/// Quantity a [`PlanChangeLimitRow`] limits.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(rename_all = "lowercase")]
pub enum ChangeType {
    Production,
    /// Transport and purchase arrivals (`facts.replenishment_qty`).
    Replenishment,
    /// Purchase orders (`facts.order_release_qty`).
    Procurement,
}

/// How far the plan may move from the one in `facts` (`plan_change_limits`). With both a quantity and a
/// percentage, the larger allowance counts.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PlanChangeLimitRow {
    #[serde(rename = "type")]
    pub change_type: ChangeType,
    /// `None`: every location.
    #[serde(default)]
    pub location: Option<String>,
    /// `None`: every SKU.
    #[serde(default)]
    pub sku: Option<String>,
    /// First and last week of the plan the row covers, counted from 1 (default: all).
    #[serde(default)]
    pub from_week: Option<usize>,
    #[serde(default)]
    pub to_week: Option<usize>,
    #[serde(default)]
    pub max_change_qty: Option<f64>,
    /// Percent of the previous quantity.
    #[serde(default)]
    pub max_change_pct: Option<f64>,
}

/// Unconstrained Pass-1 request entry (`request_map`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestMapEntry {
    pub location: String,
    pub sku: String,
    pub week_start: String,
    pub qty: f64,
}

/// Routing kind for unconstrained request (`request_kind_map`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RequestKindEntry {
    pub location: String,
    pub sku: String,
    /// Either `"production_qty"` or `"replenishment_qty"`
    pub kind: String,
}

/// Complete input payload for the LP optimization service.
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct OptimizeRequestPayload {
    #[serde(default)]
    pub config: SolverConfig,
    pub facts: Vec<FactRow>,
    #[serde(default)]
    pub lines: Vec<ProductionLineRow>,
    #[serde(default)]
    pub bom: Vec<BomRow>,
    #[serde(default)]
    pub init_inventory: Vec<InitInventoryRow>,
    #[serde(default)]
    pub transport_routes: Vec<TransportRouteRow>,
    #[serde(default)]
    pub item_locations: Vec<ItemLocationRow>,
    #[serde(default)]
    pub locations: Vec<LocationRow>,
    #[serde(default)]
    pub scheduled_receipts: Vec<ScheduledReceiptRow>,
    #[serde(default)]
    pub backorder_skus: Vec<String>,
    #[serde(default)]
    pub capacity_overrides: Vec<CapacityOverrideRow>,
    #[serde(default)]
    pub request_map: Vec<RequestMapEntry>,
    #[serde(default)]
    pub request_kind_map: Vec<RequestKindEntry>,
    #[serde(default)]
    pub line_eligibility: Vec<LineEligibilityRow>,
    #[serde(default)]
    pub recipes: Vec<RecipeRow>,
    #[serde(default)]
    pub firm_recipe_production: Vec<FirmRecipeProductionRow>,
    #[serde(default)]
    pub uom_factors: Vec<UomFactorRow>,
    #[serde(default)]
    pub init_lots: Vec<InitLotRow>,
    #[serde(default)]
    pub quantity_limits: Vec<QuantityLimitRow>,
    #[serde(default)]
    pub transport_capacities: Vec<TransportCapacityRow>,
    #[serde(default)]
    pub calendar_closures: Vec<CalendarClosureRow>,
    #[serde(default)]
    pub demand_classes: Vec<DemandClassRow>,
    #[serde(default)]
    pub demand_details: Vec<DemandDetailRow>,
    #[serde(default)]
    pub plan_change_limits: Vec<PlanChangeLimitRow>,
    #[serde(default)]
    pub handling_capacities: Vec<HandlingCapacityRow>,
    #[serde(default)]
    pub transport_vehicles: Vec<TransportVehicleRow>,
    #[serde(default)]
    pub sourcing_quotas: Vec<SourcingQuotaRow>,
    #[serde(default)]
    pub lead_time_periods: Vec<LeadTimePeriodRow>,
    #[serde(default)]
    pub cost_tiers: Vec<CostTierRow>,
    #[serde(default)]
    pub substitutions: Vec<SubstitutionRow>,
    #[serde(default)]
    pub planning_scope: Option<PlanningScope>,
}

/// Dual-value capacity / storage bottleneck reported by the LP solver.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Bottleneck {
    pub description: String,
    pub marginal_value: f64,
}

/// Delta edit row returned for convenience (matching `services/solver_runtime.py`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct PlanEditRow {
    pub location: String,
    pub sku: String,
    pub week_start: String,
    pub production_qty: i64,
    pub replenishment_qty: i64,
    pub production_request: i64,
    pub replenishment_request: i64,
    pub order_release_qty: i64,
}

fn is_zero(v: &f64) -> bool {
    *v == 0.0
}

/// Per-SKU breakdown inside a production line's weekly utilization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LineSkuBreakdown {
    pub sku: String,
    pub production_qty: i64,
    /// Production and setup.
    pub used_hours: f64,
    /// Setup time in `used_hours`.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub setup_hours: f64,
    pub share_pct: f64,
    /// A setup for the item starts this week (lines with `setup_carryover`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub setup_start: bool,
    /// The line is an alternate line of the item (`line_eligibility`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub alternate: bool,
    /// Made by a further recipe (`recipes`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe_id: Option<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum DeviationType {
    /// Line capacity added beyond the regular one.
    Overtime,
    /// Stock above the storage capacity.
    StorageOverflow,
    /// Line usage missing to its minimum.
    MinUsageShortfall,
}

/// Capacity used beyond, or missing to, a limit that may be missed at a cost.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CapacityDeviationRow {
    pub deviation_type: DeviationType,
    pub location: String,
    /// `None` for storage.
    pub line_id: Option<String>,
    pub week_start: String,
    pub qty: f64,
    /// `"hours"`, `"quantity"`, or the location's storage unit (`"BASE"`: base units).
    pub unit: String,
    pub cost: f64,
}

/// Weekly utilization summary for a production line `(location, line_id, week_start)`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LineUtilizationRow {
    pub location: String,
    pub line_id: String,
    pub week_start: String,
    /// `"hours"` when all assigned SKUs define `rate_per_hour` and line has hours > 0, else `"quantity"`.
    pub capacity_mode: String,
    pub used_quantity: i64,
    pub max_capacity_quantity: f64,
    /// Production and setup.
    pub used_hours: f64,
    /// Setup time in `used_hours`, where the plan takes it from the capacity.
    #[serde(default)]
    pub setup_hours: f64,
    pub available_hours: f64,
    pub utilization_pct: f64,
    pub is_bottleneck: bool,
    pub shadow_price: f64,
    pub sku_breakdown: Vec<LineSkuBreakdown>,
}

/// Inter-location transport flow for a route `(from_location -> to_location, sku)` in a week.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct TransportFlowRow {
    pub from_location: String,
    pub to_location: String,
    pub sku: String,
    pub ship_week: String,
    pub arrival_week: String,
    pub transport_lt: i64,
    pub qty: i64,
    pub unit_cost: f64,
    pub total_cost: f64,
}

/// SKU-level weekly PSI (Production, Supply, Inventory) and shortage detail row.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SkuPsiDetailRow {
    pub location: String,
    pub sku: String,
    pub week_start: String,
    pub opening_inv: f64,
    pub production_qty: i64,
    pub production_request: i64,
    pub transport_in_qty: i64,
    pub procurement_in_qty: i64,
    pub order_release_qty: i64,
    pub scheduled_receipt_qty: f64,
    /// Stock that leaves because it expires: initial lots (FEFO projection) and what
    /// `shelf_life_weeks` scraps.
    #[serde(default)]
    pub expired_qty: f64,
    /// Ending inventory older than `shelf_life_weeks` (`config.expired_stock: "continue"`).
    #[serde(default)]
    pub over_age_qty: f64,
    /// Demand for this item covered by another one (`substitutions`), in units of this item.
    #[serde(default)]
    pub substituted_qty: f64,
    /// Quantity of this item that covers demand for another one.
    #[serde(default)]
    pub substitute_out_qty: f64,
    /// Need of fixed orders (`planning_scope`, deployment) that nothing covers.
    #[serde(default)]
    pub uncovered_fixed_qty: f64,
    /// Supply of an item outside `planning_scope` beyond its fixed plan (`external_stock: "ignore"`).
    #[serde(default)]
    pub external_supply_qty: f64,
    pub sales_demand_qty: f64,
    pub bom_demand_qty: f64,
    pub transport_out_qty: f64,
    pub ending_inv: f64,
    pub safety_stock_target: f64,
    pub safety_stock_deficit: f64,
    /// Ending inventory above `max_inventory_qty`.
    #[serde(default)]
    pub excess_inventory_qty: f64,
    /// Unmet demand of the returned plan (backorder SKUs: the open backlog).
    pub shortage_qty: f64,
    /// Shortage in the solver's solution (including demand given up), before lot rounding and clipping.
    pub lp_shortage_qty: f64,
    /// Backorder SKUs: open backlog at week end (unmet demand carried into later weeks); else 0.
    #[serde(default)]
    pub backlog_qty: f64,
    /// Backorder SKUs: demand given up this week because `max_delay_weeks` has passed.
    #[serde(default)]
    pub lost_qty: f64,
    pub can_produce: bool,
    pub can_replenish: bool,
    pub can_procure: bool,
    pub line_id: Option<String>,
}

/// Goods handled at a location in one week (`handling_loads`), in the unit of its capacity.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct HandlingLoadRow {
    pub location: String,
    pub week_start: String,
    pub inbound: f64,
    pub outbound: f64,
    pub max_capacity: Option<f64>,
}

/// Vehicles of one type on a lane in one ship week (`vehicle_usage`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct VehicleUsageRow {
    pub from_location: String,
    pub to_location: String,
    pub ship_week: String,
    pub vehicle_type: String,
    pub vehicles: i64,
    /// Load of all vehicles on the lane this week.
    pub lane_load: f64,
    /// Capacity of these vehicles.
    pub capacity: f64,
    pub fixed_cost: f64,
}

/// Share of one source in what an item receives in a week (`sourcing_shares`). The rows can be used as
/// `sourcing_quotas`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SourcingShareRow {
    #[serde(rename = "type")]
    pub source_type: SourceType,
    pub location: String,
    pub sku: String,
    pub from_location: Option<String>,
    pub share_pct: f64,
    pub valid_from: String,
    pub valid_to: String,
    pub qty: f64,
}

/// Demand of one item covered by another in one week (`substitution_flows`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SubstitutionFlowRow {
    pub location: String,
    pub week_start: String,
    /// Item whose demand is covered.
    pub demand_sku: String,
    pub demand_qty: f64,
    /// Item that is used.
    pub used_sku: String,
    pub used_qty: f64,
}

/// Demand of one class in one week and what the plan does with it (`demand_fulfillment`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct DemandFulfillmentRow {
    pub location: String,
    pub sku: String,
    pub week_start: String,
    /// `UNCLASSIFIED`: the part of `sales_qty` without a class.
    pub demand_class: String,
    pub above_qty: f64,
    pub demand_qty: f64,
    /// Delivered this week, including backlog of earlier weeks.
    pub delivered_qty: f64,
    /// Not delivered by week end (backorder SKUs: the open backlog).
    pub shortage_qty: f64,
    /// Given up this week because `max_delay_weeks` has passed.
    pub lost_qty: f64,
}

/// Single causal factor in a root-cause chain.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CausalFactor {
    pub step: usize,
    pub category: String,
    pub location: String,
    pub target_id: String,
    pub week_start: String,
    pub summary: String,
    pub metric_label: String,
    pub metric_value: f64,
    pub limit_value: Option<f64>,
}

/// Actionable What-If prescription to resolve a shortage or bottleneck.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct WhatIfAction {
    pub action_type: String,
    pub label: String,
    pub description: String,
    pub target_location: String,
    pub target_id: String,
    pub week_start: Option<String>,
    pub recommended_delta: f64,
    pub new_value: f64,
}

/// Root-cause diagnostic entry for a shortage, safety-stock violation, or capacity clip.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RootCauseDiagnostic {
    pub issue_type: String,
    pub severity: String,
    pub location: String,
    pub sku: String,
    pub week_start: String,
    pub shortage_qty: f64,
    pub ss_deficit_qty: f64,
    pub primary_cause: String,
    pub narrative: String,
    pub factors: Vec<CausalFactor>,
    pub actions: Vec<WhatIfAction>,
}

/// Size, time and memory of one run.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct RunStats {
    pub run_id: String,
    pub solver: String,
    /// `optimal`, or why the solver stopped with the solution returned (`time_limit`, ...).
    pub solver_status: String,
    /// The MILP was cut off: the plan can be improved.
    pub time_limit_reached: bool,
    /// Distance of the MILP solution from the best bound, relative (0.01: 1%).
    #[serde(default)]
    pub mip_gap: Option<f64>,
    /// Solver calls (more than one with strict priorities or relaxed firm quantities).
    pub solves: usize,
    pub variables: usize,
    pub integer_variables: usize,
    pub constraints: usize,
    /// Parts of `elapsed_ms`.
    pub formulation_ms: f64,
    pub solve_ms: f64,
    pub postprocess_ms: f64,
    /// Most memory the process has used so far.
    #[serde(default)]
    pub peak_memory_mb: Option<f64>,
}

/// Costs by kind, in the units of the masters and `config` (an amount of money only where those
/// are filled with money; the penalties are weights). `config.cost_weights` is not applied.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CostBreakdown {
    /// `operating_total + penalty_total + terminal_inventory_credit`.
    pub total: f64,
    pub operating_total: f64,
    pub penalty_total: f64,
    pub production: f64,
    /// Extra cost of production moved to alternate lines.
    pub alternate_line: f64,
    /// Line capacity added beyond the regular one.
    #[serde(default)]
    pub overtime: f64,
    pub setup: f64,
    pub procurement: f64,
    /// Fixed cost of purchase orders.
    #[serde(default)]
    pub procurement_fixed: f64,
    pub transport: f64,
    /// Fixed cost of vehicles.
    #[serde(default)]
    pub transport_fixed: f64,
    /// Goods arriving and leaving.
    #[serde(default)]
    pub handling: f64,
    pub holding: f64,
    /// Stock above the storage capacity.
    #[serde(default)]
    pub storage_overflow: f64,
    /// Unmet demand (profit maximization: lost net sales).
    pub shortage_penalty: f64,
    /// Open backlog of backorder SKUs, per week.
    pub backlog_penalty: f64,
    pub safety_stock_penalty: f64,
    /// Line usage below its minimum.
    #[serde(default)]
    pub min_usage_penalty: f64,
    /// Stock above the maximum inventory.
    #[serde(default)]
    pub excess_inventory_penalty: f64,
    /// Stock scrapped or kept beyond `shelf_life_weeks`.
    #[serde(default)]
    pub shelf_life_penalty: f64,
    /// Need of fixed orders that nothing covers.
    #[serde(default)]
    pub fixed_demand_penalty: f64,
    /// Distance from the shares of `sourcing_quotas`.
    #[serde(default)]
    pub quota_penalty: f64,
    /// Changes from the previous plan (`plan_stability_lambda`, minimums of `plan_change_limits`).
    pub plan_stability_penalty: f64,
    /// Value of the ending inventory (zero or negative).
    pub terminal_inventory_credit: f64,
}

/// Cost of the plan (`cost_summary`).
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct CostSummary {
    /// `"cost"` or `"profit"` (maximization), i.e. how shortages are priced.
    pub objective: String,
    /// The solver's solution, before lot rounding and clipping.
    pub solver_solution: CostBreakdown,
    /// The integer plan that is returned.
    pub final_plan: CostBreakdown,
}

/// Complete output payload from the LP optimization service.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OptimizeResponsePayload {
    pub status: String,
    pub elapsed_ms: u64,
    pub facts: Vec<FactRow>,
    pub edits: Vec<PlanEditRow>,
    pub bottlenecks: Vec<Bottleneck>,
    #[serde(default)]
    pub line_utilizations: Vec<LineUtilizationRow>,
    #[serde(default)]
    pub capacity_deviations: Vec<CapacityDeviationRow>,
    #[serde(default)]
    pub transport_flows: Vec<TransportFlowRow>,
    #[serde(default)]
    pub sku_psi_details: Vec<SkuPsiDetailRow>,
    /// Per demand class; empty without `demand_details` and `max_delay_weeks`.
    #[serde(default)]
    pub demand_fulfillment: Vec<DemandFulfillmentRow>,
    #[serde(default)]
    pub handling_loads: Vec<HandlingLoadRow>,
    #[serde(default)]
    pub vehicle_usage: Vec<VehicleUsageRow>,
    /// Items with more than one source.
    #[serde(default)]
    pub sourcing_shares: Vec<SourcingShareRow>,
    #[serde(default)]
    pub substitution_flows: Vec<SubstitutionFlowRow>,
    #[serde(default)]
    pub run_stats: Option<RunStats>,
    #[serde(default)]
    pub root_causes: Vec<RootCauseDiagnostic>,
    #[serde(default)]
    pub warnings: Vec<ModelWarning>,
    #[serde(default)]
    pub alt_line_usage: Vec<AltLineUsageRow>,
    #[serde(default)]
    pub recipe_production: Vec<RecipeProductionRow>,
    /// `None` when there was nothing to plan.
    #[serde(default)]
    pub cost_summary: Option<CostSummary>,
}

/// Natural language Q&A request payload (`POST /ask`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskRequestPayload {
    pub question: String,
    pub request: OptimizeRequestPayload,
    #[serde(default)]
    pub response: Option<OptimizeResponsePayload>,
    #[serde(default)]
    pub gemini_api_key: Option<String>,
}

/// Natural language Q&A response payload (`POST /ask`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AskResponsePayload {
    pub engine: String,
    pub answer_markdown: String,
    pub matched_diagnostics: Vec<RootCauseDiagnostic>,
    pub suggested_actions: Vec<WhatIfAction>,
    pub related_skus: Vec<(String, String)>,
}

