//! Replacement of an item by its successor (`substitutions`).

use crate::common;
use common::*;
use serde_json::{json, Value};

/// `OLD` has 25 in stock; `NEW` replaces it from the 2nd week on. 10 of `OLD` are wanted per week.
fn base(solver: &str) -> Value {
    let mut rows = facts("DC", "OLD", &[10.0; 5]);
    rows.extend(facts("DC", "NEW", &[0.0; 5]));
    json!({
        "config": {"solver": solver},
        "facts": rows,
        "init_inventory": [{"location": "DC", "sku": "OLD", "qty": 25.0}],
        "substitutions": [{"location": "DC", "from_sku": "OLD", "to_sku": "NEW", "valid_from": W[1]}]
    })
}

#[test]
fn old_stock_is_used_up_before_the_successor() {
    for solver in all_solvers() {
        let mut v = base(solver);
        // The successor is in stock and dear to keep, so by cost alone it would go first.
        v["init_inventory"].as_array_mut().unwrap().push(json!({"location": "DC", "sku": "NEW", "qty": 25.0}));
        v["locations"] = json!([{"location": "DC", "holding_cost_rate": 52.0}]);
        v["item_locations"] = json!([{"location": "DC", "sku": "OLD", "cost": 0.1}, {"location": "DC", "sku": "NEW", "cost": 9.0}]);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "OLD", |r| r.substituted_qty), &[0.0, 0.0, 5.0, 10.0, 10.0]), "{solver}: {:?}", r.substitution_flows);
        assert!(close(&weekly(&r, "DC", "OLD", |r| r.ending_inv), &[15.0, 5.0, 0.0, 0.0, 0.0]), "{solver}");
        assert!(r.sku_psi_details.iter().all(|r| r.shortage_qty == 0.0), "{solver}");
        assert_eq!(weekly(&r, "DC", "OLD", |r| r.procurement_in_qty as f64), [0.0; 5], "{solver}");
        assert_eq!(r.substitution_flows.len(), 3, "{solver}");
        assert_eq!(r.substitution_flows[0].used_sku, "NEW");
    }
}

#[test]
fn quantities_are_converted_and_targets_move_to_the_successor() {
    for solver in all_solvers() {
        let mut v = base(solver);
        v["substitutions"][0]["ratio"] = json!(2.0);
        v["substitutions"][0]["location"] = json!("");
        v["item_locations"] = json!([
            {"location": "DC", "sku": "OLD", "safety_stock_weeks": 1.0},
            {"location": "DC", "sku": "NEW", "safety_stock_weeks": 1.0}
        ]);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "NEW", |r| r.substitute_out_qty), &[0.0, 0.0, 10.0, 20.0, 20.0]), "{solver}");
        assert!(close(&weekly(&r, "DC", "OLD", |r| r.safety_stock_target)[1..], &[0.0; 4]), "{solver}");
        assert!(close(&weekly(&r, "DC", "NEW", |r| r.safety_stock_target)[1..4], &[20.0; 3]), "{solver}");
    }
}

#[test]
fn old_stock_can_be_left_unused() {
    for solver in all_solvers() {
        let mut v = base(solver);
        v["substitutions"][0]["use_up"] = json!(false);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "OLD", |r| r.substituted_qty), &[0.0, 10.0, 10.0, 10.0, 10.0]), "{solver}: {}", brief(&r));
        assert!(close(&weekly(&r, "DC", "OLD", |r| r.ending_inv), &[15.0; 5]), "{solver}");

        // Until the end of the 2nd week.
        let mut v = base(solver);
        v["substitutions"][0]["use_up_until"] = json!(W[1]);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "OLD", |r| r.ending_inv), &[15.0, 5.0, 5.0, 5.0, 5.0]), "{solver}: {}", brief(&r));
    }
}

#[test]
fn leftover_stock_serves_the_successor_only_in_both_directions() {
    for solver in all_solvers() {
        let mut v = base(solver);
        for t in 0..5 {
            v["facts"][t]["sales_qty"] = json!(0.0);
            v["facts"][5 + t]["sales_qty"] = json!(10.0);
        }
        let used = |v: &Value| weekly(&run(v), "DC", "OLD", |r| r.substitute_out_qty).iter().sum::<f64>();
        assert_eq!(used(&v), 0.0, "{solver}");
        v["substitutions"][0]["both_directions"] = json!(true);
        assert!((used(&v) - 25.0).abs() < 0.02, "{solver}");
    }
}

/// OLD -> NEW -> NEXT, and the old component of a parent item is replaced as well.
#[test]
fn chains_and_components() {
    for solver in all_solvers() {
        let mut v = base(solver);
        v["facts"].as_array_mut().unwrap().extend(facts("DC", "NEXT", &[0.0; 5]));
        v["substitutions"].as_array_mut().unwrap().push(json!({"from_sku": "NEW", "to_sku": "NEXT", "valid_from": W[3]}));
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "NEW", |r| r.procurement_in_qty as f64), &[0.0, 0.0, 5.0, 0.0, 0.0]), "{solver}: {:?}", r.substitution_flows);
        assert!(close(&weekly(&r, "DC", "NEXT", |r| r.procurement_in_qty as f64), &[0.0, 0.0, 0.0, 10.0, 10.0]), "{solver}");

        let mut v = base(solver);
        for t in 0..5 {
            v["facts"][t]["sales_qty"] = json!(0.0);
        }
        v["facts"].as_array_mut().unwrap().extend(facts("DC", "FG", &[10.0; 5]));
        v["lines"] = json!([{"location": "DC", "line_id": "L", "max_capacity": 100.0}]);
        v["bom"] = json!([{"parent_sku": "FG", "child_sku": "OLD", "target_location": "DC", "quantity": 1.0}]);
        let r = run(&v);
        // When to make FG is open: its stock costs as much as that of its component.
        assert!(r.sku_psi_details.iter().all(|r| r.shortage_qty == 0.0), "{solver}: {}", brief(&r));
        assert!((weekly(&r, "DC", "NEW", |r| r.substitute_out_qty).iter().sum::<f64>() - 25.0).abs() < 0.05, "{solver}");
        assert!(weekly(&r, "DC", "OLD", |r| r.ending_inv)[4] < 0.02, "{solver}: {}", brief(&r));
    }
}

#[test]
fn rows_that_cannot_be_meant_are_rejected() {
    for (field, value, text) in [
        ("to_sku", json!("OLD"), "to_sku"),
        ("to_sku", json!("NONE"), "facts"),
        ("ratio", json!(0.0), "ratio"),
        ("valid_from", json!("soon"), "valid_from"),
    ] {
        let mut v = base("lp");
        v["substitutions"][0][field] = value;
        assert!(try_run(&v).unwrap_err().contains(text), "{field}");
    }
    let mut v = base("lp");
    v["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));
}
