//! Settings of the MILP's discrete decisions: quantities that do not depend on the lot size (fixed
//! material consumption, fixed cost per order) and the weeks planned in whole lots.

use crate::schema::{ModelWarning, OptimizeRequestPayload, OptimizerError};

use super::carryover::setup_item;

/// Number of weeks, from the start of the horizon, in which each decision is discrete
/// (`usize::MAX`: all). Later weeks are planned and returned without lots and setups.
#[derive(Debug, Clone, Copy)]
pub struct DiscreteWeeks {
    pub production_lots: usize,
    /// Minimum lots, setup cost and time, and fixed material consumption.
    pub setups: usize,
    /// By arrival week.
    pub shipping: usize,
    /// By order week.
    pub procurement: usize,
}

impl DiscreteWeeks {
    /// `config.discrete_weeks`; the LP solvers round to lots in every week.
    pub fn from_request(req: &OptimizeRequestPayload) -> Self {
        let d = if is_milp(req) { req.config.discrete_weeks } else { Default::default() };
        let weeks = |w: Option<usize>| w.unwrap_or(usize::MAX);
        Self {
            production_lots: weeks(d.production_lots),
            setups: weeks(d.setups),
            shipping: weeks(d.shipping),
            procurement: weeks(d.procurement),
        }
    }
}

pub fn is_milp(req: &OptimizeRequestPayload) -> bool {
    req.config.solver.eq_ignore_ascii_case("milp")
}

/// `(minimum, lot)` where each applies only if its week is discrete.
pub(super) fn lots_at((moq, lot): (i64, i64), min_applies: bool, lot_applies: bool) -> (i64, i64) {
    (if min_applies { moq } else { 0 }, if lot_applies { lot } else { 1 })
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let bad = |v: Option<f64>| v.is_some_and(|v| !v.is_finite() || v < 0.0);
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    if let Some(r) = req.bom.iter().find(|r| bad(r.fixed_quantity)) {
        return err(format!(
            "bom.fixed_quantity には 0 以上の値を指定してください（{}/{} -> {}）。",
            r.target_location, r.child_sku, r.parent_sku
        ));
    }
    if let Some(r) = req.item_locations.iter().find(|r| bad(r.fixed_procurement_cost)) {
        return err(format!(
            "item_locations.fixed_procurement_cost には 0 以上の値を指定してください（{}/{}）。",
            r.location, r.sku
        ));
    }
    if req.config.time_decomposition.is_some_and(|d| d.step() == 0 || d.step() > d.window_weeks) {
        return err("time_decomposition の window_weeks と fixed_weeks には 1 以上を指定し、fixed_weeks は window_weeks 以下にしてください。".into());
    }
    if req.config.legacy_openscm_parity && req.lines.iter().any(|l| l.setup_carryover) {
        return err("legacy_openscm_parity では lines.setup_carryover を使えません。".into());
    }
    if let Some(l) = req.lines.iter().find(|l| setup_item(l).is_some() && !l.setup_carryover) {
        return err(format!(
            "lines.setup_item を指定するラインには setup_carryover: true を指定してください（{}/{}）。",
            l.location, l.line_id
        ));
    }
    let used = req.config.discrete_weeks != Default::default()
        || req.config.time_decomposition.is_some()
        || req.bom.iter().any(|r| r.fixed_quantity.is_some())
        || req.item_locations.iter().any(|r| r.fixed_procurement_cost.is_some());
    if used && req.config.legacy_openscm_parity {
        return err(
            "legacy_openscm_parity では fixed_quantity / fixed_procurement_cost / discrete_weeks / time_decomposition を使えません。".into()
        );
    }
    Ok(())
}

/// Settings that the LP solvers do not plan for.
pub fn warnings(req: &OptimizeRequestPayload) -> Vec<ModelWarning> {
    if is_milp(req) {
        return Vec::new();
    }
    let set = |v: Option<f64>| v.is_some_and(|v| v > 0.0);
    let warn = |location: &str, sku: &str, message: &str| ModelWarning {
        code: "milp_only_setting".to_string(),
        location: Some(location.to_string()),
        sku: Some(sku.to_string()),
        week: None,
        message: message.to_string(),
    };
    let material = req.bom.iter().filter(|r| set(r.fixed_quantity)).map(|r| {
        warn(
            &r.target_location,
            &r.child_sku,
            "固定の材料消費（fixed_quantity）は solver = \"milp\" でだけ使います。この計画の在庫と発注には含めていません。",
        )
    });
    let orders = req.item_locations.iter().filter(|r| set(r.fixed_procurement_cost)).map(|r| {
        warn(
            &r.location,
            &r.sku,
            "発注の固定費（fixed_procurement_cost）で発注をまとめるのは solver = \"milp\" だけです。費用の内訳（final_plan）には含めています。",
        )
    });
    let lines = req.lines.iter().filter(|l| l.setup_carryover).map(|l| ModelWarning {
        code: "milp_only_setting".to_string(),
        location: Some(l.location.clone()),
        sku: None,
        week: None,
        message: format!(
            "段取りの引き継ぎ（setup_carryover）は solver = \"milp\" でだけ使います。ライン {} は引き継ぎなしで計画しました。",
            l.line_id
        ),
    });
    material.chain(orders).chain(lines).collect()
}
