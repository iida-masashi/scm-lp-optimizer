//! The SKU PSI must reconcile with the LP inventory balance: projected lot expiries, firm
//! purchases ordered before the horizon, and the backlog of backorder SKUs.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

const WEEKS: [&str; 4] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26"];

/// One SKU `A` at `DC` with weekly demand 10 and no source of supply unless `extra` adds one.
fn base(extra: Value) -> Value {
    let facts: Vec<Value> = WEEKS
        .iter()
        .map(|w| json!({"location": "DC", "sku": "A", "week_start": w, "sales_qty": 10.0}))
        .collect();
    let mut v = json!({
        "facts": facts,
        "item_locations": [{"location": "DC", "sku": "A", "can_procure": false}]
    });
    for (k, val) in extra.as_object().unwrap() {
        v[k] = val.clone();
    }
    v
}

fn run(v: Value) -> OptimizeResponsePayload {
    run_optimization(&serde_json::from_value(v).unwrap()).unwrap()
}

fn rows(resp: &OptimizeResponsePayload) -> Vec<&SkuPsiDetailRow> {
    resp.sku_psi_details.iter().filter(|r| r.location == "DC" && r.sku == "A").collect()
}

/// Every row balances, and each week opens with the previous week's ending inventory. Unmet
/// demand is carried as backlog (`backorder`) or lost (shortage leaves the balance).
fn assert_balanced(resp: &OptimizeResponsePayload, backorder: bool) {
    let rs = rows(resp);
    for (i, r) in rs.iter().enumerate() {
        let supply = r.opening_inv
            + r.production_qty as f64
            + r.transport_in_qty as f64
            + r.procurement_in_qty as f64
            + r.scheduled_receipt_qty
            - r.expired_qty;
        let demand = r.sales_demand_qty + r.bom_demand_qty + r.transport_out_qty;
        let carried_in = if i > 0 { rs[i - 1].backlog_qty } else { 0.0 };
        let lost = if backorder { 0.0 } else { r.shortage_qty };
        let lhs = supply - demand - carried_in + r.backlog_qty + lost;
        assert!((lhs - r.ending_inv).abs() < 1e-6, "week {}: {:?}", r.week_start, r);
        if i > 0 {
            assert_eq!(r.opening_inv, rs[i - 1].ending_inv);
        }
    }
}

/// 100 units expire in week 2: only 10 were sold before, so 90 are lost and weeks 2-4 go short.
#[test]
fn projected_expiry_reduces_inventory() {
    let resp = run(base(json!({
        "init_lots": [{"location": "DC", "sku": "A", "qty": 100.0, "expiry_week": "2026-01-12"}]
    })));
    let rs = rows(&resp);
    assert_eq!(rs.iter().map(|r| r.expired_qty).collect::<Vec<_>>(), vec![0.0, 90.0, 0.0, 0.0]);
    assert_eq!(rs.iter().map(|r| r.ending_inv).collect::<Vec<_>>(), vec![90.0, 0.0, 0.0, 0.0]);
    assert_eq!(rs.iter().map(|r| r.shortage_qty).collect::<Vec<_>>(), vec![0.0, 10.0, 10.0, 10.0]);
    assert_balanced(&resp, false);
}

/// A firmed purchase of 30 ordered before the horizon (procurement LT 2) arrives in week 1:
/// it is a procurement receipt, not a transport receipt.
#[test]
fn firm_purchase_before_horizon_is_procurement() {
    let mut v = base(json!({
        "item_locations": [{"location": "DC", "sku": "A", "can_procure": true, "procurement_lt_weeks": 2}]
    }));
    v["facts"][0]["is_fixed"] = json!(true);
    v["facts"][0]["replenishment_qty"] = json!(30);
    let resp = run(v);
    let first = rows(&resp)[0];
    assert_eq!((first.procurement_in_qty, first.transport_in_qty), (30, 0), "{first:?}");
    assert_balanced(&resp, false);
}

/// Backorder SKU: weeks 1-2 go unserved (backlog 10, then 20); a receipt of 30 in week 3
/// clears the backlog and that week's demand, so nothing is left in stock.
#[test]
fn backlog_is_carried_and_cleared() {
    let resp = run(base(json!({
        "backorder_skus": ["A"],
        "scheduled_receipts": [{"location": "DC", "sku": "A", "due_week": "2026-01-19", "qty": 30.0}]
    })));
    let rs = rows(&resp);
    assert_eq!(rs.iter().map(|r| r.backlog_qty).collect::<Vec<_>>(), vec![10.0, 20.0, 0.0, 10.0]);
    assert_eq!(rs.iter().map(|r| r.ending_inv).collect::<Vec<_>>(), vec![0.0, 0.0, 0.0, 0.0]);
    assert_balanced(&resp, true);
}

/// A week that ends with stock is not short: `shortage_qty` is the shortage of the returned plan,
/// also when the solver's solution went short in another week (kept in `lp_shortage_qty`).
#[test]
fn shortage_is_that_of_the_returned_plan() {
    let scenarios: Value = serde_json::from_str(include_str!("../src/bin/examples.json")).unwrap();
    let mut moved = 0;
    for (name, scenario) in scenarios.as_object().unwrap() {
        for legacy in [false, true] {
            let mut v = scenario.clone();
            v["config"]["legacy_openscm_parity"] = json!(legacy);
            let resp = run(v);
            for r in &resp.sku_psi_details {
                assert!(r.shortage_qty == 0.0 || r.ending_inv == 0.0, "{name}: {r:?}");
                moved += usize::from(r.lp_shortage_qty > 0.0 && r.shortage_qty == 0.0);
            }
            for d in resp.root_causes.iter().filter(|d| d.issue_type == "shortage") {
                assert!(d.shortage_qty > 0.0);
            }
        }
    }
    assert!(moved > 0, "the scenarios contain a shortage that moved to another week");
    let resp = run(scenarios["shortage_bottleneck"].clone());
    assert_eq!(resp.sku_psi_details.iter().map(|r| r.shortage_qty).sum::<f64>(), 40.0);
}
