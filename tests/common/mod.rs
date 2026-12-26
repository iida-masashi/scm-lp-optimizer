//! Helpers for tests that check a plan through `sku_psi_details`.
#![allow(dead_code)]

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{DemandPolicy, OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

pub const W: [&str; 6] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26", "2026-02-02", "2026-02-09"];

pub fn all_solvers() -> Vec<&'static str> {
    if cfg!(feature = "highs") { vec!["lp", "highs", "milp"] } else { vec!["lp"] }
}

pub fn try_run(v: &Value) -> Result<OptimizeResponsePayload, String> {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    let resp = run_optimization(&req).map_err(|e| e.to_string())?;
    assert_balanced(&resp, &req);
    Ok(resp)
}

pub fn run(v: &Value) -> OptimizeResponsePayload {
    try_run(v).unwrap()
}

/// Facts rows of one item, one per week.
pub fn facts(loc: &str, sku: &str, sales: &[f64]) -> Vec<Value> {
    sales.iter().zip(W).map(|(q, w)| json!({"location": loc, "sku": sku, "week_start": w, "sales_qty": q})).collect()
}

pub fn weekly(r: &OptimizeResponsePayload, loc: &str, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> f64) -> Vec<f64> {
    r.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == sku).map(f).collect()
}

/// The plan in one line per row, for failure messages.
pub fn brief(r: &OptimizeResponsePayload) -> String {
    let row = |r: &SkuPsiDetailRow| {
        format!("\n{}/{} {}: open {} +P{} +T{} +E{} -x{} old{} +sub{} -sub{} +unc{} +ext{} -D{} -B{} -S{} = {} short {}",
            r.location, r.sku, r.week_start, r.opening_inv, r.production_qty, r.transport_in_qty, r.procurement_in_qty,
            r.expired_qty, r.over_age_qty, r.substituted_qty, r.substitute_out_qty, r.uncovered_fixed_qty,
            r.external_supply_qty, r.sales_demand_qty, r.bom_demand_qty, r.transport_out_qty, r.ending_inv, r.shortage_qty)
    };
    r.sku_psi_details.iter().map(row).collect()
}

pub fn close(a: &[f64], b: &[f64]) -> bool {
    a.len() == b.len() && a.iter().zip(b).all(|(a, b)| (a - b).abs() < 0.02)
}

/// Every row balances and opens with the ending inventory of the week before.
pub fn assert_balanced(resp: &OptimizeResponsePayload, req: &OptimizeRequestPayload) {
    let mut before: Option<&SkuPsiDetailRow> = None;
    for r in &resp.sku_psi_details {
        let prev = before.filter(|b| (&b.location, &b.sku) == (&r.location, &r.sku));
        let supply = r.opening_inv + (r.production_qty + r.transport_in_qty + r.procurement_in_qty) as f64
            + r.scheduled_receipt_qty - r.expired_qty + r.substituted_qty + r.external_supply_qty + r.uncovered_fixed_qty;
        let demand = r.sales_demand_qty + r.bom_demand_qty + r.transport_out_qty + r.substitute_out_qty;
        let policy = req.item_locations.iter().find(|i| (&i.location, &i.sku) == (&r.location, &r.sku)).and_then(|i| i.demand_policy);
        let backorder = policy.map_or(req.backorder_skus.contains(&r.sku), |p| p == DemandPolicy::Backorder);
        let open = if backorder { r.backlog_qty + r.lost_qty } else { r.shortage_qty };
        let left = supply - demand - prev.map_or(0.0, |b| b.backlog_qty) + open;
        assert!((left - r.ending_inv).abs() < 0.05, "{left}: {r:?}");
        if let Some(b) = prev {
            assert_eq!(b.ending_inv, r.opening_inv);
        }
        before = Some(r);
    }
}

/// `f` of every seed, on four threads, for tests that would otherwise run on alone after all others.
pub fn for_seeds<T: Send>(seeds: u64, f: impl Fn(u64) -> T + Sync) -> Vec<T> {
    let f = &f;
    std::thread::scope(|scope| {
        let parts: Vec<_> = (0..4).map(|k| scope.spawn(move || (k..seeds).step_by(4).map(f).collect::<Vec<T>>())).collect();
        // The message of a failed seed is already printed.
        parts.into_iter().flat_map(|p| p.join().expect("a seed failed")).collect()
    })
}
