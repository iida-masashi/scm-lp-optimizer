//! Planning options of `config` and the masters: cost weights, constraint switches, holding-cost
//! basis, item-level shortage penalty, HiGHS threads and the version output.

use scm_lp_optimizer::schema::{CostBreakdown, OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use scm_lp_optimizer::{available_solvers, run_optimization, VERSION};
use serde_json::{json, Value};

fn all_solvers() -> Vec<&'static str> {
    if cfg!(feature = "highs") { vec!["lp", "highs", "milp"] } else { vec!["lp"] }
}

fn sample(solver: &str) -> Value {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["config"]["solver"] = json!(solver);
    v
}

fn try_run(v: &Value) -> Result<OptimizeResponsePayload, String> {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    run_optimization(&req).map_err(|e| e.to_string())
}

fn run(v: &Value) -> OptimizeResponsePayload {
    try_run(v).unwrap()
}

fn plan(resp: &OptimizeResponsePayload) -> Vec<(i64, i64, i64)> {
    resp.sku_psi_details.iter().map(|r| (r.production_qty, r.transport_in_qty, r.order_release_qty)).collect()
}

fn sum(resp: &OptimizeResponsePayload, loc: &str, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> f64) -> f64 {
    resp.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == sku).map(f).sum()
}

fn costs(resp: &OptimizeResponsePayload) -> &CostBreakdown {
    &resp.cost_summary.as_ref().unwrap().final_plan
}

// --- cost weights -------------------------------------------------------------------------------

/// Two sources with different transport and production costs: the weight decides which one wins.
fn two_sources(solver: &str) -> Value {
    let mut v = sample(solver);
    for (table, field) in [("facts", "location"), ("lines", "location"), ("item_locations", "location"), ("bom", "target_location")] {
        let mut copies: Vec<Value> =
            v[table].as_array().unwrap().iter().filter(|r| r[field] == "PLANT-A").cloned().collect();
        copies.iter_mut().for_each(|r| r[field] = json!("PLANT-B"));
        v[table].as_array_mut().unwrap().extend(copies);
    }
    for r in v["item_locations"].as_array_mut().unwrap() {
        if r["location"] == "PLANT-B" && r["sku"] == "FG-1" {
            r["cost"] = json!(6.0);
        }
    }
    v["config"]["dynamic_sourcing"] = json!(true);
    // PLANT-A: cheap to make, dear to ship. PLANT-B: 3.0 dearer to make, 2.0 cheaper to ship.
    v["transport_routes"] = json!([("PLANT-A", 2.5), ("PLANT-B", 0.5)].map(|(from, cost)| json!({
        "from_location": from, "to_location": "DC-EAST", "sku": "FG-1", "transport_lt": 1,
        "transport_cost_per_unit": cost, "shipping_lot_size": 10})));
    v
}

fn shipped_from(resp: &OptimizeResponsePayload, from: &str) -> i64 {
    resp.transport_flows.iter().filter(|f| f.from_location == from).map(|f| f.qty).sum()
}

#[test]
fn weights_change_the_plan_but_not_the_reported_unit_costs() {
    for solver in all_solvers() {
        let mut v = two_sources(solver);
        let base = run(&v);
        assert!(shipped_from(&base, "PLANT-A") > shipped_from(&base, "PLANT-B"), "{solver}");
        v["config"]["cost_weights"] = json!({"production": 1.0});
        assert_eq!(plan(&base), plan(&run(&v)), "{solver}: 1.0 is the default");

        v["config"]["cost_weights"] = json!({"transport": 10.0});
        let resp = run(&v);
        assert!(shipped_from(&resp, "PLANT-B") > shipped_from(&resp, "PLANT-A"), "{solver}");
        let expected = 2.5 * shipped_from(&resp, "PLANT-A") as f64 + 0.5 * shipped_from(&resp, "PLANT-B") as f64;
        assert!((costs(&resp).transport - expected).abs() < 0.02, "{solver}: reported without the weight");
    }
}

/// A weight below 1 must not make it profitable to fill the horizon's end with stock: the value of the
/// ending inventory stays below the weighted cost of supplying it (uncapped credit in legacy mode).
#[test]
fn low_weights_do_not_make_stock_profitable() {
    for legacy in [false, true] {
        let mut v = sample("lp");
        v["config"]["legacy_openscm_parity"] = json!(legacy);
        let base = run(&v);
        let ending = |r: &OptimizeResponsePayload| {
            sum(r, "PLANT-A", "RAW-1", |x| x.ending_inv) + sum(r, "PLANT-A", "FG-1", |x| x.ending_inv)
        };
        v["config"]["cost_weights"] = json!({"production": 0.1, "procurement": 0.1, "transport": 0.1});
        let resp = run(&v);
        assert!(ending(&resp) <= ending(&base) + 40.0, "legacy={legacy}: {} vs {}", ending(&resp), ending(&base));
    }
}

#[test]
fn invalid_weights_and_unknown_names_are_rejected() {
    let with = |key: &str, value: Value| {
        let mut v = sample("lp");
        v["config"][key] = value;
        try_run(&v)
    };
    assert!(with("cost_weights", json!({"holding": -1.0})).unwrap_err().contains("cost_weights"));
    assert!(with("cost_weights", json!({"holdng": 2.0})).unwrap_err().contains("holdng"));
    assert!(with("constraints", json!({"lots": false})).unwrap_err().contains("lots"));
    assert!(with("holding_cost_basis", json!("mean")).unwrap_err().contains("mean"));
}

// --- constraint switches ------------------------------------------------------------------------

fn switched_off(v: &Value, name: &str) -> OptimizeResponsePayload {
    let mut v = v.clone();
    v["config"]["constraints"] = json!({ name: false });
    run(&v)
}

#[test]
fn production_capacity_can_be_switched_off() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["lines"][0]["available_hours_per_week"] = json!(20.0);
        v["item_locations"][1]["setup_time_hours"] = json!(1.0);
        v["lines"].as_array_mut().unwrap().push(json!({"location": "PLANT-A", "line_id": "ALT", "max_capacity": 5.0}));
        v["line_eligibility"] = json!([{"location": "PLANT-A", "sku": "FG-1", "line_id": "ALT", "efficiency_rate": 0.5}]);
        let on = run(&v);
        assert!(costs(&on).shortage_penalty > 0.0, "{solver}");
        assert!(on.line_utilizations.iter().all(|l| l.utilization_pct <= 100.5), "{solver}");

        let off = switched_off(&v, "production_capacity");
        assert_eq!(costs(&off).shortage_penalty, 0.0, "{solver}");
        assert!(off.line_utilizations.iter().any(|l| l.utilization_pct > 100.0), "{solver}: overload is visible");
        assert!(off.bottlenecks.iter().all(|b| !b.description.contains("Line")), "{solver}");
        assert!(off.alt_line_usage.is_empty(), "{solver}");
    }
}

#[test]
fn storage_and_procurement_capacity_can_be_switched_off() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["item_locations"][0]["weekly_procurement_capacity"] = json!(40.0);
        assert!(costs(&run(&v)).shortage_penalty > 0.0, "{solver}");
        assert_eq!(costs(&switched_off(&v, "procurement_capacity")).shortage_penalty, 0.0, "{solver}");

        let mut v = sample(solver);
        v["init_inventory"][0]["qty"] = json!(0.0);
        v["locations"][1]["max_storage_capacity"] = json!(5.0);
        let stock = |r: &OptimizeResponsePayload| {
            r.sku_psi_details.iter().filter(|x| x.location == "DC-EAST").map(|x| x.safety_stock_deficit).sum::<f64>()
        };
        assert!(stock(&switched_off(&v, "storage_capacity")) < stock(&run(&v)), "{solver}");
    }
}

#[test]
fn lots_overrides_and_shelf_life_can_be_switched_off() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["item_locations"][1]["production_lot_size"] = json!(7);
        v["transport_routes"][0]["shipping_lot_size"] = json!(7);
        let off = switched_off(&v, "lot_sizes");
        assert!(run(&v).sku_psi_details.iter().all(|r| r.production_qty % 7 == 0), "{solver}");
        assert!(off.sku_psi_details.iter().any(|r| r.production_qty % 7 != 0), "{solver}");
        assert!(off.sku_psi_details.iter().any(|r| r.transport_in_qty % 7 != 0), "{solver}");

        let mut v = sample(solver);
        let weeks: Vec<Value> = v["facts"].as_array().unwrap()[..4].iter().map(|f| f["week_start"].clone()).collect();
        v["capacity_overrides"] = json!(weeks.iter().map(|w| json!({
            "location": "PLANT-A", "line_id": "LINE-FG", "week_start": w, "max_capacity": 0.0})).collect::<Vec<_>>());
        assert_eq!(sum(&run(&v), "PLANT-A", "FG-1", |r| r.production_qty as f64), 0.0, "{solver}");
        assert!(sum(&switched_off(&v, "capacity_overrides"), "PLANT-A", "FG-1", |r| r.production_qty as f64) > 0.0);

        let mut v = sample(solver);
        v["init_inventory"] = json!([]);
        v["init_lots"] = json!([{"location": "DC-EAST", "sku": "FG-1", "qty": 500.0, "expiry_week": weeks[1]}]);
        let expired = |r: &OptimizeResponsePayload| sum(r, "DC-EAST", "FG-1", |x| x.expired_qty);
        assert!(expired(&run(&v)) > 0.0, "{solver}");
        let off = switched_off(&v, "shelf_life");
        assert_eq!(expired(&off), 0.0, "{solver}");
        assert_eq!(off.sku_psi_details.iter().find(|r| r.location == "DC-EAST").unwrap().opening_inv, 500.0);
    }
}

// --- holding cost basis -------------------------------------------------------------------------

#[test]
fn holding_cost_can_use_the_average_inventory() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["config"]["holding_cost"] = json!(1.5);
        v["locations"] = json!([]);
        v["config"]["holding_cost_basis"] = json!("ending");
        assert_eq!(plan(&run(&v)), plan(&run(&{ let mut d = v.clone(); d["config"].as_object_mut().unwrap().remove("holding_cost_basis"); d })));
        v["config"]["holding_cost_basis"] = json!("average");
        let resp = run(&v);
        let expected: f64 = resp.sku_psi_details.iter().map(|r| 1.5 * 0.5 * (r.opening_inv + r.ending_inv)).sum();
        assert!(expected > 0.0 && (costs(&resp).holding - expected).abs() < 0.02, "{solver}");
    }
}

// --- item-level shortage penalty ----------------------------------------------------------------

/// FG-1 and FG-2 share a line that covers only part of the demand.
fn two_products(solver: &str) -> Value {
    let mut v = sample(solver);
    for (table, field) in [("facts", "sku"), ("item_locations", "sku"), ("bom", "parent_sku"), ("transport_routes", "sku"), ("init_inventory", "sku")] {
        let mut copies: Vec<Value> =
            v[table].as_array().unwrap().iter().filter(|r| r[field] == "FG-1").cloned().collect();
        copies.iter_mut().for_each(|r| r[field] = json!("FG-2"));
        v[table].as_array_mut().unwrap().extend(copies);
    }
    v["lines"][0]["available_hours_per_week"] = json!(40.0);
    v
}

fn set_penalty(v: &mut Value, sku: &str, penalty: f64) {
    for r in v["item_locations"].as_array_mut().unwrap() {
        if r["location"] == "DC-EAST" && r["sku"] == sku {
            r["shortage_penalty"] = json!(penalty);
        }
    }
}

fn unmet(resp: &OptimizeResponsePayload, sku: &str) -> f64 {
    let rows: Vec<_> = resp.sku_psi_details.iter().filter(|r| r.location == "DC-EAST" && r.sku == sku).collect();
    let supply = rows[0].opening_inv + rows.iter().map(|r| r.transport_in_qty as f64).sum::<f64>();
    rows.iter().map(|r| r.sales_demand_qty).sum::<f64>() - (supply - rows.last().unwrap().ending_inv)
}

#[test]
fn the_item_with_the_lower_penalty_runs_short_first() {
    for solver in all_solvers() {
        for (low, high) in [("FG-1", "FG-2"), ("FG-2", "FG-1")] {
            let mut v = two_products(solver);
            // The price would favour the other item; the penalty wins.
            for r in v["item_locations"].as_array_mut().unwrap() {
                r["price"] = json!(if r["sku"] == low { 9000.0 } else { 10.0 });
            }
            set_penalty(&mut v, low, 500.0);
            set_penalty(&mut v, high, 2000.0);
            let resp = run(&v);
            assert!(unmet(&resp, low) > unmet(&resp, high) + 50.0, "{solver}: {} {}", unmet(&resp, low), unmet(&resp, high));
            let expected = 500.0 * unmet(&resp, low) + 2000.0 * unmet(&resp, high);
            assert!((costs(&resp).shortage_penalty - expected).abs() < 0.1, "{solver}");
        }
    }
}

#[test]
fn penalty_is_ignored_in_profit_mode_and_checked() {
    let mut v = two_products("lp");
    v["config"]["profit_maximization"] = json!(true);
    let base = plan(&run(&v));
    set_penalty(&mut v, "FG-1", 50.0);
    let resp = run(&v);
    assert_eq!(base, plan(&resp));
    let code = "shortage_penalty_below_safety_stock";
    assert!(resp.warnings.iter().all(|w| w.code != code));
    v["config"]["profit_maximization"] = json!(false);
    assert!(run(&v).warnings.iter().any(|w| w.code == code && w.sku.as_deref() == Some("FG-1")));
    set_penalty(&mut v, "FG-1", -1.0);
    assert!(try_run(&v).unwrap_err().contains("shortage_penalty"));
}

// --- HiGHS threads ------------------------------------------------------------------------------

/// Different thread counts give the same cost, also when they alternate on one thread (HiGHS keeps
/// its pool per thread) and when solves run side by side on short-lived threads.
#[cfg(feature = "highs")]
#[test]
fn thread_count_does_not_change_the_result() {
    let solve = |solver: &str, threads: usize| {
        let mut v = two_products(solver);
        v["config"]["milp_relative_gap"] = json!(0.0);
        v["config"]["highs_threads"] = json!(threads);
        run(&v).cost_summary.unwrap().solver_solution.total
    };
    for solver in ["highs", "milp"] {
        let base = solve(solver, 1);
        for threads in [2, 1, 4, 0, 1, 100_000] {
            let total = solve(solver, threads);
            assert!((total - base).abs() <= 1e-6 * base.abs(), "{solver} x{threads}: {total} != {base}");
        }
        for _ in 0..5 {
            std::thread::scope(|s| {
                let runs: Vec<_> = [1, 2, 3, 1].map(|n| s.spawn(move || solve(solver, n))).into_iter().collect();
                for r in runs {
                    assert!((r.join().unwrap() - base).abs() <= 1e-6 * base.abs(), "{solver}");
                }
            });
        }
    }
}

// --- version ------------------------------------------------------------------------------------

#[test]
fn version_lists_the_solvers_of_this_build() {
    assert_eq!(available_solvers(), all_solvers());
    let out = std::process::Command::new(env!("CARGO_BIN_EXE_scm-lp-cli")).arg("--version").output().unwrap();
    let text = String::from_utf8(out.stdout).unwrap();
    assert!(out.status.success());
    assert_eq!(text.trim(), format!("scm-lp-cli {VERSION} (solvers: {})", available_solvers().join(", ")));
}
