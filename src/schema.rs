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
}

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
        }
    }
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
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProductionLineRow {
    pub location: String,
    pub line_id: String,
    pub max_capacity: f64,
    #[serde(default)]
    pub available_hours_per_week: Option<f64>,
}

/// Bill of Materials row (`master_bom`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BomRow {
    pub target_location: String,
    pub parent_sku: String,
    pub child_sku: String,
    pub quantity: f64,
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
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    #[serde(default)]
    pub quota_pct: Option<f64>,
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
    #[serde(default)]
    pub excess_inventory_buffer_ratio: Option<f64>,
    #[serde(default)]
    pub price: Option<f64>,
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub procurement_unit_cost: Option<f64>,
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
}

/// Location master (`master_locations`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LocationRow {
    pub location: String,
    #[serde(default)]
    pub holding_cost: Option<f64>,
    #[serde(default)]
    pub holding_cost_rate: Option<f64>,
    #[serde(default)]
    pub max_storage_capacity: Option<f64>,
    /// Lower value = higher allocation priority; raises the shortage penalty by up to 5% per rank.
    #[serde(default)]
    pub allocation_priority: Option<i64>,
    /// Storage capacity unit; `None` / `"BASE"` means the SKU base unit.
    #[serde(default)]
    pub storage_capacity_uom: Option<String>,
}

/// Alternate production line eligibility (`master_line_eligibility`).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LineEligibilityRow {
    pub location: String,
    pub sku: String,
    pub line_id: String,
    #[serde(default)]
    pub efficiency_rate: Option<f64>,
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
    pub uom_factors: Vec<UomFactorRow>,
    #[serde(default)]
    pub init_lots: Vec<InitLotRow>,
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

/// Per-SKU breakdown inside a production line's weekly utilization.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct LineSkuBreakdown {
    pub sku: String,
    pub production_qty: i64,
    pub used_hours: f64,
    pub share_pct: f64,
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
    pub used_hours: f64,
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
    /// Initial-lot quantity projected to expire this week (FEFO; leaves inventory).
    #[serde(default)]
    pub expired_qty: f64,
    pub sales_demand_qty: f64,
    pub bom_demand_qty: f64,
    pub transport_out_qty: f64,
    pub ending_inv: f64,
    pub safety_stock_target: f64,
    pub safety_stock_deficit: f64,
    pub shortage_qty: f64,
    pub lp_shortage_qty: f64,
    /// Backorder SKUs: open backlog at week end (unmet demand carried into later weeks); else 0.
    #[serde(default)]
    pub backlog_qty: f64,
    pub can_produce: bool,
    pub can_replenish: bool,
    pub can_procure: bool,
    pub line_id: Option<String>,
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
    pub transport_flows: Vec<TransportFlowRow>,
    #[serde(default)]
    pub sku_psi_details: Vec<SkuPsiDetailRow>,
    #[serde(default)]
    pub root_causes: Vec<RootCauseDiagnostic>,
    #[serde(default)]
    pub warnings: Vec<ModelWarning>,
    #[serde(default)]
    pub alt_line_usage: Vec<AltLineUsageRow>,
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

