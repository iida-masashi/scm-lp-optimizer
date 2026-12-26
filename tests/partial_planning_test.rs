//! Quantities a run must not change: `planning_scope` and deployment runs.

use crate::common;
use common::*;
use scm_lp_optimizer::schema::{FactRow, OptimizeResponsePayload};
use serde_json::{json, Value};

fn sample(solver: &str) -> Value {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["config"]["solver"] = json!(solver);
    // A plan to start from.
    let planned = run(&v);
    v["facts"] = serde_json::to_value(&planned.facts).unwrap();
    v
}

fn plan(f: &FactRow) -> (i64, i64, Option<i64>) {
    (f.production_qty, f.replenishment_qty, f.order_release_qty)
}

fn before(v: &Value) -> Vec<FactRow> {
    serde_json::from_value(v["facts"].clone()).unwrap()
}

/// Raise every sales quantity, so that an unrestricted run changes the whole plan.
fn more_demand(v: &mut Value) {
    for f in v["facts"].as_array_mut().unwrap() {
        f["sales_qty"] = json!(f["sales_qty"].as_f64().unwrap() * 1.3);
    }
}

fn assert_only_scope_changes(v: &Value, r: &OptimizeResponsePayload, inside: impl Fn(&FactRow) -> bool, name: &str) {
    let mut changed = 0;
    for (old, new) in before(v).iter().zip(&r.facts) {
        if inside(old) {
            changed += usize::from(plan(old) != plan(new));
        } else {
            assert_eq!(plan(old), plan(new), "{name}: {} {} {}", old.location, old.sku, old.week_start);
        }
        assert_eq!(old.is_fixed, new.is_fixed);
    }
    // The scope can only change if its customers or its suppliers are free as well.
    assert!(changed > 0 || name.contains("consider") || name.ends_with("PLANT-A"), "{name}: the scope is planned");
    assert!(r.edits.iter().all(|e| before(v).iter().any(|f| inside(f)
        && (&f.location, &f.sku, &f.week_start) == (&e.location, &e.sku, &e.week_start))), "{name}");
}

#[test]
fn only_the_scope_is_planned_again() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        more_demand(&mut v);
        let locations: Vec<String> = before(&v).iter().map(|f| f.location.clone()).collect();
        let (plant, other) = ("PLANT-A".to_string(), locations.iter().find(|l| *l != "PLANT-A").unwrap().clone());
        for (stock, demand) in [("consider", "demand"), ("ignore", "hard")] {
            for loc in [&plant, &other] {
                v["planning_scope"] = json!({"locations": [loc], "external_stock": stock, "fixed_demand": demand});
                let r = run(&v);
                assert_only_scope_changes(&v, &r, |f| &f.location == loc, &format!("{solver} {stock} {loc}"));
            }
        }
        v["planning_scope"] = json!({"week_from": W[2]});
        assert_only_scope_changes(&v, &run(&v), |f| f.week_start.as_str() >= W[2], &format!("{solver} weeks"));
        v["planning_scope"] = json!({"week_to": W[1]});
        assert_only_scope_changes(&v, &run(&v), |f| f.week_start.as_str() <= W[1], &format!("{solver} first weeks"));
    }
}

/// `PLANT` has 50 and makes nothing; `DC` wants 80 in the 2nd week.
fn two_stage(solver: &str) -> Value {
    let mut rows = facts("PLANT", "A", &[0.0; 3]);
    rows.extend(facts("DC", "A", &[0.0, 80.0, 0.0]));
    json!({
        "config": {"solver": solver},
        "facts": rows,
        "init_inventory": [{"location": "PLANT", "sku": "A", "qty": 50.0}],
        "item_locations": [{"location": "PLANT", "sku": "A", "can_procure": false}],
        "transport_routes": [{"from_location": "PLANT", "to_location": "DC", "sku": "A", "transport_lt": 0}]
    })
}

#[test]
fn stock_of_suppliers_outside_the_scope() {
    for solver in all_solvers() {
        let mut v = two_stage(solver);
        v["planning_scope"] = json!({"locations": ["DC"]});
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "A", |r| r.shortage_qty), &[0.0, 30.0, 0.0]), "{solver}: {}", brief(&r));
        v["planning_scope"]["external_stock"] = json!("ignore");
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "A", |r| r.shortage_qty), &[0.0; 3]), "{solver}: {}", brief(&r));
        assert!((weekly(&r, "PLANT", "A", |r| r.external_supply_qty).iter().sum::<f64>() - 80.0).abs() < 0.02, "{solver}");
    }
}

/// The receipts of `DC` are fixed at 40 and `PLANT` sells itself; there is not enough for both.
#[test]
fn need_of_fixed_orders_is_demand_or_comes_first() {
    for solver in all_solvers() {
        let mut v = two_stage(solver);
        v["facts"][1]["sales_qty"] = json!(30.0);
        v["facts"][4]["replenishment_qty"] = json!(40);
        v["planning_scope"] = json!({"locations": ["PLANT"], "fixed_demand": "hard"});
        let r = run(&v);
        assert!(close(&weekly(&r, "PLANT", "A", |r| r.shortage_qty), &[0.0, 20.0, 0.0]), "{solver}: {}", brief(&r));
        assert!(close(&weekly(&r, "PLANT", "A", |r| r.uncovered_fixed_qty), &[0.0; 3]), "{solver}");

        v["planning_scope"]["fixed_demand"] = json!("demand");
        v["item_locations"][0]["shortage_penalty"] = json!(500.0);
        v["init_inventory"][0]["qty"] = json!(10.0);
        let r = run(&v);
        let total = |f: fn(&scm_lp_optimizer::schema::SkuPsiDetailRow) -> f64| weekly(&r, "PLANT", "A", f).iter().sum::<f64>();
        assert!((total(|r| r.shortage_qty) + total(|r| r.uncovered_fixed_qty) - 60.0).abs() < 0.02, "{solver}");
        assert_eq!(r.facts[4].replenishment_qty, 40, "{solver}");
        let c = r.cost_summary.unwrap().final_plan;
        assert!((c.fixed_demand_penalty + c.shortage_penalty - 30_000.0 - 1000.0 * 40.0).abs() < 1.0, "{solver}: {c:?}");
    }
}

/// `PLANT` has 100 (and a fixed production of 20 in the 3rd week) for three stores.
fn deployment(solver: &str, rule: &str) -> Value {
    let mut rows = facts("PLANT", "A", &[0.0; 4]);
    for (store, qty) in [("S1", 100.0), ("S2", 50.0), ("S3", 50.0)] {
        rows.extend(facts(store, "A", &[0.0, qty, qty, 0.0]));
    }
    rows[2]["production_qty"] = json!(20);
    rows.extend(facts("PLANT", "RM", &[0.0; 4]));
    json!({
        "config": {"solver": solver, "plan_mode": "deployment", "deployment_rule": rule},
        "facts": rows,
        "bom": [{"parent_sku": "A", "child_sku": "RM", "target_location": "PLANT", "quantity": 1.0}],
        "init_inventory": [{"location": "PLANT", "sku": "A", "qty": 100.0}],
        "lines": [{"location": "PLANT", "line_id": "L", "max_capacity": 1000.0}],
        "locations": [
            
            {"location": "S1", "allocation_priority": 3},
            {"location": "S2", "allocation_priority": 1},
            {"location": "S3", "allocation_priority": 2}
        ],
        "transport_routes": (["S1", "S2", "S3"].map(|s| json!({"from_location": "PLANT", "to_location": s, "sku": "A", "transport_lt": 0})))
    })
}

fn received(r: &OptimizeResponsePayload, week: usize) -> Vec<f64> {
    ["S1", "S2", "S3"].map(|s| weekly(r, s, "A", |r| r.sales_demand_qty - r.shortage_qty)[week]).to_vec()
}

/// By priority, `S2` gets all it needs in both weeks before `S3` gets anything.
#[test]
fn deployment_changes_transport_only_and_follows_the_rule() {
    for solver in all_solvers() {
        for (rule, expected) in [("proportional", [50.0, 25.0, 25.0]), ("priority", [0.0, 50.0, 20.0])] {
            let v = deployment(solver, rule);
            let r = run(&v);
            assert_eq!(weekly(&r, "PLANT", "A", |r| r.production_qty as f64), [0.0, 0.0, 20.0, 0.0], "{solver} {rule}");
            assert_eq!(weekly(&r, "PLANT", "RM", |r| r.procurement_in_qty as f64), [0.0; 4], "{solver} {rule}");
            assert_eq!(weekly(&r, "PLANT", "RM", |r| r.uncovered_fixed_qty), [0.0, 0.0, 20.0, 0.0], "{solver} {rule}");
            assert!(close(&received(&r, 1), &expected), "{solver} {rule}: {}", brief(&r));
            let third = if rule == "priority" { [0.0, 50.0, 0.0] } else { [10.0, 5.0, 5.0] };
            assert!(close(&received(&r, 2), &third), "{solver} {rule}: {:?}", received(&r, 2));
        }
    }
}

/// A store that nothing can reach yet does not change how the others share.
#[test]
fn unreachable_locations_do_not_distort_the_shares() {
    for solver in all_solvers() {
        let mut v = deployment(solver, "proportional");
        v["transport_routes"][2]["transport_lt"] = json!(2);
        let r = run(&v);
        let got = received(&r, 1);
        assert!(got[2] == 0.0 && (got[0] - 2.0 * got[1]).abs() <= 2.0 && got[0] + got[1] >= 99.0, "{solver}: {got:?}");
    }
}

#[test]
fn settings_that_cannot_be_meant_are_rejected() {
    let bad = |change: &dyn Fn(&mut Value), text: &str| {
        let mut v = two_stage("lp");
        change(&mut v);
        let e = try_run(&v).unwrap_err();
        assert!(e.contains(text), "{e}");
    };
    bad(&|v| v["planning_scope"] = json!({"locations": ["X"]}), "facts");
    bad(&|v| v["planning_scope"] = json!({"week_from": "x"}), "week_from");
    bad(&|v| v["config"]["deployment_rule"] = json!("priority"), "deployment");
    bad(&|v| v["config"] = json!({"plan_mode": "deployment", "legacy_openscm_parity": true}), "legacy_openscm_parity");
}

/// Every bundled scenario, planned once and then re-planned in part: what is outside never changes.
#[test]
fn scenarios_keep_what_is_fixed() {
    let scenarios: Value = serde_json::from_str(include_str!("../src/bin/examples.json")).unwrap();
    for (name, scenario) in scenarios.as_object().unwrap() {
        for dynamic in [false, true] {
            let mut v = scenario.clone();
            v["config"]["dynamic_sourcing"] = json!(dynamic);
            v["facts"] = serde_json::to_value(&run(&v).facts).unwrap();
            more_demand(&mut v);
            let mut locations: Vec<String> = before(&v).iter().map(|f| f.location.clone()).collect();
            locations.sort();
            locations.dedup();
            for loc in &locations {
                for stock in ["consider", "ignore"] {
                    v["planning_scope"] = json!({"locations": [loc], "external_stock": stock});
                    for (old, new) in before(&v).iter().zip(&run(&v).facts).filter(|(f, _)| &f.location != loc) {
                        assert_eq!(plan(old), plan(new), "{name} {loc} {stock}: {} {} {}", old.location, old.sku, old.week_start);
                    }
                }
            }
            v.as_object_mut().unwrap().remove("planning_scope");
            for rule in ["cost", "proportional", "priority"] {
                v["config"]["plan_mode"] = json!("deployment");
                v["config"]["deployment_rule"] = json!(rule);
                let r = run(&v);
                for (old, new) in before(&v).iter().zip(&r.facts) {
                    assert_eq!(old.production_qty, new.production_qty, "{name} {rule}: {} {} {}", old.location, old.sku, old.week_start);
                    assert_eq!(old.order_release_qty, new.order_release_qty, "{name} {rule}: {} {} {}", old.location, old.sku, old.week_start);
                }
            }
        }
    }
}
