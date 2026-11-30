use scm_lp_optimizer::lp_model::{build_lp_model, formulate_lp};
use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload};
use serde_json::{json, Value};

const WEEKS: [&str; 3] = ["2026-01-05", "2026-01-12", "2026-01-19"];

/// One purchased item at one location with 10 units of demand per week.
fn request(profit: bool, item: Value) -> Value {
    let facts: Vec<Value> = WEEKS
        .iter()
        .map(|w| json!({"location": "DC", "sku": "A", "week_start": w, "sales_qty": 10.0}))
        .collect();
    let mut il = json!({"location": "DC", "sku": "A", "can_procure": true});
    il.as_object_mut().unwrap().extend(item.as_object().unwrap().clone());
    json!({
        "config": {"profit_maximization": profit, "solver": "lp"},
        "facts": facts,
        "item_locations": [il],
        "locations": [{"location": "DC", "holding_cost": 0.1}]
    })
}

fn run(v: Value) -> OptimizeResponsePayload {
    let req: OptimizeRequestPayload = serde_json::from_value(v).unwrap();
    run_optimization(&req).unwrap()
}

/// Objective coefficients of the formulated LP.
fn coefficients(v: Value) -> Vec<f64> {
    let req: OptimizeRequestPayload = serde_json::from_value(v).unwrap();
    let model = build_lp_model(&req).unwrap().unwrap();
    formulate_lp(&model, &req.config).c
}

fn shortages(resp: &OptimizeResponsePayload) -> Vec<f64> {
    let mut rows: Vec<_> = resp.sku_psi_details.iter().collect();
    rows.sort_by(|a, b| a.week_start.cmp(&b.week_start));
    rows.iter().map(|r| r.shortage_qty as f64).collect()
}

fn has_warning(resp: &OptimizeResponsePayload, code: &str) -> bool {
    resp.warnings.iter().any(|w| w.code == code)
}

#[test]
fn weekly_unit_price_below_cost_is_not_served_that_week() {
    let mut v = request(true, json!({"price": 20.0, "procurement_unit_cost": 10.0}));
    v["facts"][1]["unit_price"] = json!(5.0);
    assert_eq!(shortages(&run(v)), vec![0.0, 10.0, 0.0]);
}

#[test]
fn selling_cost_is_deducted_from_price() {
    let item = json!({"price": 20.0, "procurement_unit_cost": 10.0, "variable_selling_cost": 15.0});
    assert_eq!(shortages(&run(request(true, item))), vec![10.0, 10.0, 10.0]);
}

#[test]
fn variable_cost_replaces_standard_cost_in_profit_mode() {
    let standard = run(request(true, json!({"price": 20.0, "cost": 30.0})));
    assert_eq!(shortages(&standard), vec![10.0, 10.0, 10.0]);
    let variable = run(request(true, json!({"price": 20.0, "cost": 30.0, "variable_cost": 10.0})));
    assert_eq!(shortages(&variable), vec![0.0, 0.0, 0.0]);
}

#[test]
fn huge_terminal_value_is_capped_and_stays_bounded() {
    let item = json!({"price": 20.0, "procurement_unit_cost": 10.0, "terminal_inventory_value": 1.0e9});
    let resp = run(request(true, item));
    assert!(has_warning(&resp, "terminal_value_capped"));
    let bought: f64 = resp.sku_psi_details.iter().map(|r| r.order_release_qty as f64).sum();
    assert!(bought <= 31.0, "bought {bought}");
}

#[test]
fn allocation_priority_weights_shortage_only_in_cost_mode() {
    let coeffs = |profit: bool, priority: bool| {
        let mut v = request(profit, json!({"price": 20.0}));
        if priority {
            v["locations"][0]["allocation_priority"] = json!(1);
        }
        coefficients(v)
    };
    assert_eq!(coeffs(true, true), coeffs(true, false));
    assert_ne!(coeffs(false, true), coeffs(false, false));
}

#[test]
fn cost_mode_ignores_profit_only_fields() {
    let base = json!({"price": 20.0, "procurement_unit_cost": 10.0, "cost": 12.0});
    let mut extra = base.clone();
    extra["variable_selling_cost"] = json!(19.0);
    extra["variable_cost"] = json!(1.0);
    extra["terminal_inventory_value"] = json!(9.0);
    let mut v = request(false, extra);
    v["facts"][1]["unit_price"] = json!(0.0);
    assert_eq!(coefficients(request(false, base)), coefficients(v));
}

#[test]
fn placeholder_costs_are_reported_in_profit_mode_only() {
    assert!(has_warning(&run(request(true, json!({}))), "missing_cost_master"));
    assert!(!has_warning(&run(request(false, json!({}))), "missing_cost_master"));
}

/// Safety stock is a policy target, not money: it must not displace a profitable sale.
#[test]
fn profitable_demand_is_served_before_safety_stock() {
    let mut v = request(true, json!({"price": 20.0, "cost": 5.0, "safety_stock_weeks": 2.0, "can_procure": false}));
    v["init_inventory"] = json!([{"location": "DC", "sku": "A", "qty": 30.0}]);
    assert_eq!(shortages(&run(v)), vec![0.0, 0.0, 0.0]);
}

/// With ample supply the safety stock target is still built in profit maximization.
#[test]
fn safety_stock_is_still_held_when_supply_is_ample() {
    let item = json!({"price": 20.0, "procurement_unit_cost": 5.0, "safety_stock_weeks": 1.0});
    let resp = run(request(true, item));
    assert_eq!(shortages(&resp), vec![0.0, 0.0, 0.0]);
    let first = resp.sku_psi_details.iter().find(|r| r.week_start == WEEKS[0]).unwrap();
    assert!(first.ending_inv >= 10.0, "ending {}", first.ending_inv);
}
