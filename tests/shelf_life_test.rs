//! Shelf life of receipts during the horizon (`item_locations.shelf_life_weeks`).

use crate::common;
use common::*;
use serde_json::{json, Value};

/// Item bought at `DC`; 100 are needed in the 4th week, but only 40 can be bought per week.
fn base(solver: &str) -> Value {
    json!({
        "config": {"solver": solver},
        "facts": facts("DC", "A", &[10.0, 10.0, 10.0, 100.0]),
        "item_locations": [{"location": "DC", "sku": "A", "weekly_procurement_capacity": 40.0, "procurement_unit_cost": 3.0}]
    })
}

#[test]
fn nothing_is_stocked_for_longer_than_its_shelf_life() {
    for solver in all_solvers() {
        let mut v = base(solver);
        let free = run(&v);
        assert_eq!(weekly(&free, "DC", "A", |r| r.shortage_qty), [0.0; 4], "{solver}");
        // Usable in the week of arrival and the next one: only the 3rd week can prebuild for the 4th.
        v["item_locations"][0]["shelf_life_weeks"] = json!(2);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "A", |r| r.shortage_qty), &[0.0, 0.0, 0.0, 20.0]), "{solver}: {}", brief(&r));
        assert!(close(&weekly(&r, "DC", "A", |r| r.expired_qty), &[0.0; 4]), "{solver}");
        assert!(close(&weekly(&r, "DC", "A", |r| r.ending_inv), &[0.0, 10.0, 40.0, 0.0]), "{solver}");
        // The switch turns the limit off.
        v["config"]["constraints"] = json!({"shelf_life": false});
        assert_eq!(weekly(&run(&v), "DC", "A", |r| r.shortage_qty), [0.0; 4], "{solver}");
        // Two of three weeks must remain: same as a shelf life of one week.
        v["config"]["constraints"] = json!({});
        v["item_locations"][0]["shelf_life_weeks"] = json!(3);
        v["item_locations"][0]["min_remaining_shelf_life_weeks"] = json!(2);
        assert!(close(&weekly(&run(&v), "DC", "A", |r| r.shortage_qty), &[0.0, 0.0, 0.0, 60.0]), "{solver}");
    }
}

#[test]
fn unavoidable_scrap_is_reported_and_priced() {
    for solver in all_solvers() {
        // 100 in stock, usable for two weeks, 20 of them can be sold.
        let mut v = base(solver);
        v["init_inventory"] = json!([{"location": "DC", "sku": "A", "qty": 100.0}]);
        v["item_locations"][0]["shelf_life_weeks"] = json!(2);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "A", |r| r.expired_qty), &[0.0, 80.0, 0.0, 0.0]), "{solver}: {}", brief(&r));
        let c = r.cost_summary.unwrap();
        // Default: what it costs to supply the item.
        assert!((c.final_plan.shelf_life_penalty - 240.0).abs() < 0.1, "{solver}: {c:?}");
        assert!((c.solver_solution.shelf_life_penalty - 240.0).abs() < 0.1, "{solver}: {c:?}");
        assert!((c.final_plan.total - c.final_plan.operating_total - c.final_plan.penalty_total - c.final_plan.terminal_inventory_credit).abs() < 0.02);

        // Kept instead: old stock is used first, and every week it is kept costs the penalty.
        v["config"]["expired_stock"] = json!("continue");
        v["item_locations"][0]["expired_stock_penalty"] = json!(0.5);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "A", |r| r.expired_qty), &[0.0; 4]), "{solver}");
        assert!(close(&weekly(&r, "DC", "A", |r| r.over_age_qty), &[0.0, 80.0, 70.0, 0.0]), "{solver}: {}", brief(&r));
        assert!((r.cost_summary.unwrap().final_plan.shelf_life_penalty - 75.0).abs() < 0.1, "{solver}");
    }
}

/// The FEFO projection takes dated opening lots out in the week they expire; they are not counted twice.
#[test]
fn dated_lots_are_not_scrapped_twice() {
    for solver in all_solvers() {
        let mut v = base(solver);
        v["init_lots"] = json!([{"location": "DC", "sku": "A", "qty": 100.0, "expiry_week": W[2]}]);
        v["item_locations"][0]["shelf_life_weeks"] = json!(2);
        let r = run(&v);
        assert!(close(&weekly(&r, "DC", "A", |r| r.expired_qty), &[0.0, 0.0, 80.0, 0.0]), "{solver}: {}", brief(&r));
        assert!(r.cost_summary.unwrap().final_plan.shelf_life_penalty < 0.1, "{solver}");
    }
}

#[test]
fn settings_that_cannot_be_meant_are_rejected() {
    for (field, value) in [("shelf_life_weeks", json!(0)), ("expired_stock_penalty", json!(1.0))] {
        let mut v = base("lp");
        v["item_locations"][0][field] = value;
        assert!(try_run(&v).unwrap_err().contains(field));
    }
    let mut v = base("lp");
    v["item_locations"][0]["shelf_life_weeks"] = json!(2);
    v["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));
}
