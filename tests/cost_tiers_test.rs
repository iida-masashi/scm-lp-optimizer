//! Unit costs that change with the weekly quantity.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload};
use serde_json::{json, Value};

const W: [&str; 4] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26"];

fn all_solvers() -> Vec<&'static str> {
    if cfg!(feature = "highs") { vec!["lp", "highs", "milp"] } else { vec!["lp"] }
}

fn try_run(v: &Value) -> Result<OptimizeResponsePayload, String> {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    run_optimization(&req).map_err(|e| e.to_string())
}

fn run(v: &Value) -> OptimizeResponsePayload {
    try_run(v).unwrap_or_else(|e| panic!("{e}\n{v}"))
}

/// `X` is bought at `P` for 10, or made at `P` for 4, and sold there: `sold` per week. Holding costs 1.
fn one_item(solver: &str, sold: [f64; 4]) -> Value {
    let facts: Vec<Value> = (0..4)
        .map(|t| json!({"location": "P", "sku": "X", "week_start": W[t], "sales_qty": sold[t], "safety_stock_weeks": 0.0}))
        .collect();
    json!({
        "config": {"solver": solver, "terminal_inventory_value_ratio": 0.0},
        "facts": facts,
        "locations": [{"location": "P", "holding_cost": 1.0}],
        "item_locations": [{"location": "P", "sku": "X", "can_procure": true, "procurement_lt_weeks": 0, "procurement_unit_cost": 10.0}]
    })
}

fn tier(kind: &str, above: f64, cost: f64) -> Value {
    json!({"type": kind, "location": "P", "sku": "X", "above_qty": above, "unit_cost": cost})
}

fn orders(r: &OptimizeResponsePayload) -> Vec<i64> {
    r.sku_psi_details.iter().filter(|d| d.sku == "X" && d.location == "P").map(|d| d.order_release_qty).collect()
}

#[test]
fn a_rising_cost_spreads_the_quantity() {
    for solver in all_solvers() {
        let mut v = one_item(solver, [20.0, 20.0, 20.0, 100.0]);
        // Above 50 a unit costs 2.5 more: worth buying up to two weeks earlier.
        v["cost_tiers"] = json!([tier("procurement", 50.0, 12.5)]);
        let r = run(&v);
        assert_eq!(orders(&r), [20, 40, 50, 50], "{solver}");
        let c = r.cost_summary.unwrap();
        for b in [&c.solver_solution, &c.final_plan] {
            assert!((b.procurement - 1600.0).abs() < 0.1, "{solver}: {b:?}");
            assert!((b.holding - 70.0).abs() < 0.1, "{solver}: {b:?}");
        }

        // One week of holding costs less than 1.5 more, two weeks do not.
        v["cost_tiers"] = json!([tier("procurement", 50.0, 11.5)]);
        let r = run(&v);
        assert_eq!(orders(&r), [20, 20, 50, 70], "{solver}");
        let c = r.cost_summary.unwrap();
        assert!((c.final_plan.procurement - (1600.0 + 1.5 * 20.0)).abs() < 0.01, "{solver}: {c:?}");
        assert!((c.solver_solution.procurement - (1600.0 + 1.5 * 20.0)).abs() < 0.1, "{solver}: {c:?}");
    }
}

#[test]
fn a_discount_bundles_the_orders_in_the_milp() {
    for solver in all_solvers() {
        let mut v = one_item(solver, [20.0; 4]);
        // Above 20 a unit costs 5 instead of 10: buying one, two or three weeks early pays.
        v["cost_tiers"] = json!([tier("procurement", 20.0, 5.0)]);
        let r = run(&v);
        let warned = r.warnings.iter().any(|w| w.code == "milp_only_setting");
        let c = r.cost_summary.clone().unwrap();
        if solver == "milp" {
            assert_eq!(orders(&r), [80, 0, 0, 0]);
            assert!((c.solver_solution.procurement - (200.0 + 300.0)).abs() < 0.01, "{c:?}");
            assert!((c.final_plan.procurement - (200.0 + 300.0)).abs() < 0.01, "{c:?}");
            assert!((c.final_plan.total - (500.0 + 120.0)).abs() < 0.01, "{c:?}");
            assert!(!warned);
        } else {
            assert_eq!(orders(&r), [20; 4], "{solver}");
            assert!(warned, "{solver}");
        }
    }
}

#[test]
fn rising_and_falling_tiers_together() {
    for solver in all_solvers() {
        let mut v = one_item(solver, [90.0, 0.0, 0.0, 0.0]);
        // 30 at 10, 30 at 14, 30 at 5.
        v["cost_tiers"] = json!([tier("procurement", 60.0, 5.0), tier("procurement", 30.0, 14.0)]);
        let c = run(&v).cost_summary.unwrap();
        assert!((c.final_plan.procurement - 870.0).abs() < 0.01, "{solver}: {c:?}");
        if solver == "milp" {
            assert!((c.solver_solution.procurement - 870.0).abs() < 0.01, "{c:?}");
        }
    }
}

#[test]
fn production_and_route_tiers() {
    for solver in all_solvers() {
        let row = |loc: &str, sku: &str, w: &str, sold: f64| {
            json!({"location": loc, "sku": sku, "week_start": w, "sales_qty": sold, "safety_stock_weeks": 0.0})
        };
        let mut facts = Vec::new();
        for w in W {
            facts.extend([row("DC", "X", w, 60.0), row("A", "X", w, 0.0), row("B", "X", w, 0.0)]);
        }
        let make = |loc: &str| json!({"target_location": loc, "parent_sku": "X", "child_sku": "M", "quantity": 0.0, "line_id": "L"});
        let route = |from: &str, cost: f64| {
            json!({"from_location": from, "to_location": "DC", "sku": "X", "transport_lt": 0, "transport_cost_per_unit": cost})
        };
        let mut v = json!({
            "config": {"solver": solver, "dynamic_sourcing": true, "terminal_inventory_value_ratio": 0.0},
            "facts": facts, "bom": [make("A"), make("B")], "transport_routes": [route("A", 1.0), route("B", 2.0)],
            "lines": [{"location": "A", "line_id": "L", "max_capacity": 500.0}, {"location": "B", "line_id": "L", "max_capacity": 500.0}],
            "item_locations": [{"location": "A", "sku": "X", "cost": 5.0, "can_procure": false}, {"location": "B", "sku": "X", "cost": 5.0, "can_procure": false},
                               {"location": "DC", "sku": "X", "cost": 5.0, "can_procure": false}]
        });
        let from_a = |r: &OptimizeResponsePayload| -> i64 {
            r.transport_flows.iter().filter(|f| f.from_location == "A").map(|f| f.qty).sum()
        };
        assert_eq!(from_a(&run(&v)), 240, "{solver}");
        // Above 45 a week the route from A, then the production at A, costs more than B.
        v["cost_tiers"] = json!([{"type": "transport", "location": "DC", "sku": "X", "from_location": "A", "above_qty": 45.0, "unit_cost": 2.5}]);
        let r = run(&v);
        assert_eq!(from_a(&r), 180, "{solver}");
        assert!((r.cost_summary.unwrap().final_plan.transport - (180.0 + 2.0 * 60.0)).abs() < 0.01, "{solver}");
        v["cost_tiers"] = json!([{"type": "production", "location": "A", "sku": "X", "above_qty": 45.0, "unit_cost": 6.5}]);
        assert_eq!(from_a(&run(&v)), 180, "{solver}");
    }
}

#[test]
fn unusable_tiers_are_rejected_or_reported() {
    let mut v = one_item("lp", [10.0; 4]);
    for (rows, text) in [
        (json!([tier("procurement", -1.0, 1.0)]), "above_qty"),
        (json!([tier("procurement", 5.0, 1.0), tier("procurement", 5.0, 2.0)]), "重複"),
        (json!([tier("transport", 5.0, 1.0)]), "from_location"),
    ] {
        v["cost_tiers"] = rows;
        let e = try_run(&v).unwrap_err();
        assert!(e.contains(text), "{e}");
    }
    v["cost_tiers"] = json!([tier("production", 5.0, 1.0)]);
    assert!(run(&v).warnings.iter().any(|w| w.code == "cost_tier_not_applied"));
    v["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));
}
