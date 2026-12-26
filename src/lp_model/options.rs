//! Flags in the master rows that choose how an item is planned: the row's flag first, then `config`, then the
//! default. Resolved once per pair ([`ItemOptions`]), so that the rest of the model does not ask twice.

use std::collections::{HashMap, HashSet};

use crate::schema::{
    DemandPolicy, ExpiredStock, HoldingCostBasis, ItemLocationRow, LotSizing, OptimizeRequestPayload, OptimizerError,
    SafetyStockBasis, SolverConfig, SourceUsage, SourcingMode, TransportRouteRow,
};

use super::PairNode;

#[derive(Debug, Clone, Copy)]
pub struct ItemOptions {
    pub dynamic_sourcing: bool,
    pub expired_stock: ExpiredStock,
    /// Lots, minimum and maximum quantities of production and purchases.
    pub lots: bool,
    pub safety_stock_basis: SafetyStockBasis,
    pub holding_cost_basis: HoldingCostBasis,
    pub backorder: bool,
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let flagged = |i: &ItemLocationRow| {
        i.sourcing_mode.is_some()
            || i.expired_stock.is_some()
            || i.lot_sizing.is_some()
            || i.safety_stock_basis.is_some()
            || i.demand_policy.is_some()
            || i.prebuild_max_weeks.is_some()
    };
    let used = req.item_locations.iter().any(flagged)
        || req.transport_routes.iter().any(|r| r.lot_sizing.is_some() || r.usage.is_some())
        || req.line_eligibility.iter().any(|r| r.usage.is_some())
        || req.locations.iter().any(|l| l.holding_cost_basis.is_some());
    if !used {
        return Ok(());
    }
    if req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では、マスタの行ごとの処理の選択（sourcing_mode、expired_stock、lot_sizing、safety_stock_basis、holding_cost_basis、usage、demand_policy、prebuild_max_weeks）を使えません。".into());
    }
    let destinations: HashSet<(&str, &str)> =
        req.transport_routes.iter().map(|r| (r.to_location.as_str(), r.sku.as_str())).collect();
    for i in &req.item_locations {
        let at = format!("{}/{}", i.location, i.sku);
        if i.expired_stock.is_some() && i.shelf_life_weeks.is_none() {
            return err(format!("item_locations.expired_stock を使うには shelf_life_weeks が必要です（{at}）。"));
        }
        if i.sourcing_mode.is_some() && !destinations.contains(&(i.location.as_str(), i.sku.as_str())) {
            return err(format!("item_locations.sourcing_mode は、transport_routes の納品先になっている品目で使えます（{at}）。"));
        }
        if i.sourcing_mode == Some(SourcingMode::Dynamic) && req.config.formulation_mode == "glop" {
            return err(format!("item_locations.sourcing_mode の dynamic は、formulation_mode = \"glop\" では使えません（{at}）。"));
        }
        if i.prebuild_max_weeks.is_some_and(|w| w < 0) {
            return err(format!("item_locations.prebuild_max_weeks には 0 以上の週数を指定してください（{at}）。"));
        }
    }
    Ok(())
}

fn lots_on(flag: Option<LotSizing>, cfg: &SolverConfig) -> bool {
    flag.map_or(cfg.constraints.lot_sizes, |f| f == LotSizing::Enforce)
}

/// Lots, minimum and maximum quantities of the route count.
pub fn route_lots_on(r: &TransportRouteRow, cfg: &SolverConfig) -> bool {
    lots_on(r.lot_sizing, cfg)
}

/// Lots, minimum and maximum quantities of the item's production and purchases count.
pub fn item_lots_on(i: &ItemLocationRow, cfg: &SolverConfig) -> bool {
    lots_on(i.lot_sizing, cfg)
}

pub fn is_manual(usage: Option<SourceUsage>) -> bool {
    usage == Some(SourceUsage::Manual)
}

/// Unmet demand of the row's item is delivered later. `listed`: the item is in `backorder_skus`.
pub fn is_backorder(i: &ItemLocationRow, listed: bool) -> bool {
    i.demand_policy.map_or(listed, |d| d == DemandPolicy::Backorder)
}

/// The options of every pair.
pub fn resolve(req: &OptimizeRequestPayload, pairs: &[PairNode], index: &HashMap<(String, String), usize>) -> Vec<ItemOptions> {
    let cfg = &req.config;
    let bases: HashMap<&str, HoldingCostBasis> =
        req.locations.iter().filter_map(|l| Some((l.location.as_str(), l.holding_cost_basis?))).collect();
    let listed: HashSet<&str> = req.backorder_skus.iter().map(String::as_str).collect();
    let mut out: Vec<ItemOptions> = pairs
        .iter()
        .map(|pair| ItemOptions {
            dynamic_sourcing: cfg.dynamic_sourcing,
            expired_stock: cfg.expired_stock,
            lots: cfg.constraints.lot_sizes,
            safety_stock_basis: cfg.safety_stock_basis,
            holding_cost_basis: bases.get(pair.location.as_str()).copied().unwrap_or(cfg.holding_cost_basis),
            backorder: listed.contains(pair.sku.as_str()),
        })
        .collect();
    for i in &req.item_locations {
        let Some(&p) = index.get(&(i.location.clone(), i.sku.clone())) else { continue };
        let o = &mut out[p];
        o.dynamic_sourcing = i.sourcing_mode.map_or(o.dynamic_sourcing, |m| m == SourcingMode::Dynamic);
        o.expired_stock = i.expired_stock.unwrap_or(o.expired_stock);
        o.lots = i.lot_sizing.map_or(o.lots, |l| l == LotSizing::Enforce);
        o.safety_stock_basis = i.safety_stock_basis.unwrap_or(o.safety_stock_basis);
        o.backorder = is_backorder(i, o.backorder);
    }
    out
}
