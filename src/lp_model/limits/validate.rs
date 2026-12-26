use std::collections::HashSet;

use super::super::carryover::carried_items;
use crate::schema::{ClosureType, ItemLocationRow, LimitType, OptimizeRequestPayload, OptimizerError};

/// Reject entries that cannot be meant, before anything is planned.
pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    for r in &req.plan_change_limits {
        let bad = |v: Option<f64>| v.is_some_and(|v| !v.is_finite() || v < 0.0);
        let problem = if bad(r.max_change_qty) || bad(r.max_change_pct) {
            "max_change_qty と max_change_pct には 0 以上の値を指定してください"
        } else if r.max_change_qty.is_none() && r.max_change_pct.is_none() {
            "max_change_qty か max_change_pct が必要です"
        } else if r.from_week == Some(0) || r.to_week.is_some_and(|w| w < r.from_week.unwrap_or(1)) {
            "from_week は 1 以上、to_week は from_week 以上にしてください"
        } else if req.config.legacy_openscm_parity {
            "legacy_openscm_parity では使えません"
        } else {
            continue;
        };
        return Err(OptimizerError::InvalidInput(format!("plan_change_limits: {problem}。")));
    }
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let ok = |v: Option<f64>| v.map_or(true, |v| v.is_finite() && v >= 0.0);

    let max_lots = req.item_locations.iter().any(|r| r.max_production_qty.is_some())
        || req.transport_routes.iter().any(|r| r.max_shipping_qty.is_some());
    if req.config.legacy_openscm_parity
        && (max_lots
            || !req.quantity_limits.is_empty()
            || !req.transport_capacities.is_empty()
            || !req.calendar_closures.is_empty())
    {
        return err("legacy_openscm_parity では quantity_limits / transport_capacities / calendar_closures / 最大ロットを使えません。".into());
    }
    for r in &req.quantity_limits {
        let at = format!("{}/{} {}", r.location, r.sku, r.week_start.as_deref().unwrap_or("全週"));
        if !ok(r.max_qty) || !ok(r.min_qty) {
            return err(format!("quantity_limits の max_qty / min_qty には 0 以上の値を指定してください（{at}）。"));
        }
        if r.max_qty.is_none() && r.min_qty.is_none() {
            return err(format!("quantity_limits には max_qty か min_qty を指定してください（{at}）。"));
        }
        if r.min_qty.is_some() && !matches!(r.limit_type, LimitType::Inventory | LimitType::Receipt) {
            return err(format!("quantity_limits の min_qty は inventory と receipt だけで使えます（{at}）。"));
        }
        if r.limit_type == LimitType::Transport && r.from_location.is_none() {
            return err(format!("quantity_limits の transport には from_location が必要です（{at}）。"));
        }
    }
    for r in &req.transport_capacities {
        if !ok(Some(r.max_capacity)) {
            return err(format!(
                "transport_capacities.max_capacity には 0 以上の値を指定してください（{} -> {}）。",
                r.from_location, r.to_location
            ));
        }
    }
    for r in &req.calendar_closures {
        let missing = match r.closure_type {
            ClosureType::Transport if r.from_location.is_none() => "from_location",
            ClosureType::Transport if r.to_location.is_none() => "to_location",
            ClosureType::Shipping | ClosureType::Receiving if r.location.is_none() => "location",
            _ => continue,
        };
        return err(format!("calendar_closures の {} の行に {missing} が必要です。", r.week_start));
    }
    if req.config.constraints.lot_sizes {
        let too_small = |max: Option<i64>, moq: Option<i64>, lot: Option<i64>| {
            max.is_some_and(|m| m < moq.unwrap_or(0).max(lot.unwrap_or(1)).max(1))
        };
        // Where a run goes on over several weeks, its lots are not those of a week.
        let carried = carried_items(req);
        let discrete = req.config.discrete_weeks;
        let weeks = req.facts.iter().map(|f| f.week_start.as_str()).collect::<HashSet<_>>().len();
        let later_lots =
            discrete.setups.is_some_and(|s| s < weeks && discrete.production_lots.is_none_or(|lots| lots > s));
        let week_too_small = |r: &&ItemLocationRow| {
            let carried = carried.contains(&(r.location.as_str(), r.sku.as_str()));
            let moq = r.min_production_qty.filter(|_| !carried);
            too_small(r.max_production_qty, moq, r.production_lot_size.filter(|_| !carried || later_lots))
        };
        if let Some(r) = req.item_locations.iter().find(week_too_small) {
            return err(format!(
                "max_production_qty が最小生産量またはロットサイズより小さいため、生産できません（{}/{}）。",
                r.location, r.sku
            ));
        }
        if let Some(r) =
            req.transport_routes.iter().find(|r| too_small(r.max_shipping_qty, r.min_shipping_qty, r.shipping_lot_size))
        {
            return err(format!(
                "max_shipping_qty が最小出荷量またはロットサイズより小さいため、出荷できません（{} -> {} {}）。",
                r.from_location, r.to_location, r.sku
            ));
        }
    }
    Ok(())
}
