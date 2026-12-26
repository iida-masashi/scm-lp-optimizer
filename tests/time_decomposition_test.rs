//! The MILP solved window by window (`config.time_decomposition`).
#![cfg(feature = "highs")]

use crate::common;

use common::{brief, facts, run, try_run, weekly, W};
use scm_lp_optimizer::schema::OptimizeResponsePayload;
use serde_json::{json, Value};

/// Pseudo-random whole numbers (SplitMix64).
struct Random(u64);

impl Random {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

const LOT: i64 = 5;

/// `items` made in lots on one tight line of plant `P` from bought `R`, shipped to `D`.
fn case(r: &mut Random, items: usize) -> Value {
    let raw = facts("P", "R", &[0.0; 6]);
    let (mut rows, mut masters, mut bom, mut routes) = (raw, Vec::new(), Vec::new(), Vec::new());
    masters.push(json!({"location": "P", "sku": "R", "can_procure": true, "procurement_unit_cost": 1.0, "purchase_lot_size": 20}));
    let mut total = 0.0;
    for i in 0..items {
        let sku = format!("A{i}");
        let sales: Vec<f64> = W.iter().map(|_| r.below(18) as f64).collect();
        total += sales.iter().sum::<f64>();
        rows.extend(facts("P", &sku, &[0.0; 6]));
        rows.extend(facts("D", &sku, &sales));
        masters.push(json!({"location": "P", "sku": sku, "can_procure": false, "production_lot_size": LOT,
            "min_production_qty": 2 * LOT, "setup_cost": 5 + r.below(40), "setup_time_hours": 1}));
        masters.push(json!({"location": "D", "sku": sku, "can_procure": false}));
        bom.push(json!({"target_location": "P", "parent_sku": sku, "child_sku": "R", "quantity": 1, "line_id": "L", "rate_per_hour": 1}));
        routes.push(json!({"from_location": "P", "to_location": "D", "sku": sku, "transport_lt": 1}));
    }
    let hours = (total / 6.0 * 1.3 + items as f64).ceil();
    let stock: Vec<Value> = (0..items).map(|i| json!({"location": "D", "sku": format!("A{i}"), "qty": 15})).collect();
    json!({
        "config": {"solver": "milp", "milp_relative_gap": 0.0, "milp_time_limit_secs": 20.0},
        "facts": rows, "item_locations": masters, "bom": bom, "transport_routes": routes,
        "init_inventory": stock,
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 1000, "available_hours_per_week": hours}],
    })
}

fn in_windows(v: &Value, window: usize, fixed: usize) -> Value {
    let mut v = v.clone();
    v["config"]["time_decomposition"] = json!({"window_weeks": window, "fixed_weeks": fixed});
    v
}

fn cost(r: &OptimizeResponsePayload) -> f64 {
    r.cost_summary.as_ref().unwrap().solver_solution.total
}

fn assert_whole_lots(r: &OptimizeResponsePayload, weeks: usize) {
    for row in r.sku_psi_details.iter().filter(|r| r.location == "P" && r.sku != "R" && W[..weeks].contains(&r.week_start.as_str())) {
        assert!(row.production_qty % LOT == 0 && (row.production_qty == 0 || row.production_qty >= 2 * LOT), "{}", brief(r));
    }
    for l in &r.line_utilizations {
        assert!(l.utilization_pct <= 100.01, "{l:?}");
    }
}

#[test]
fn a_horizon_within_one_window_is_solved_at_once() {
    let v = case(&mut Random(1), 2);
    let (whole, windows) = (run(&v), run(&in_windows(&v, 6, 3)));
    assert_eq!(whole.facts.iter().map(|f| f.production_qty).collect::<Vec<_>>(), windows.facts.iter().map(|f| f.production_qty).collect::<Vec<_>>());
    assert_eq!(windows.run_stats.unwrap().solver_status, "optimal");
}

#[test]
fn windows_give_valid_plans_close_to_the_optimum() {
    let mut r = Random(7);
    let (mut best, mut found) = (0.0, 0.0);
    for i in 0..12 {
        let v = case(&mut r, 2);
        let whole = run(&v);
        let (window, fixed) = [(1, 1), (2, 1), (3, 2), (4, 4)][i % 4];
        let windows = run(&in_windows(&v, window, fixed));
        assert_whole_lots(&windows, 6);
        let stats = windows.run_stats.clone().unwrap();
        let (a, b) = (cost(&whole), cost(&windows));
        assert!(b >= a - 1e-3 * a.abs().max(1.0), "case {i}: {b} is below the optimum {a}");
        // The gap reported is an honest limit on what is left to gain.
        let gap = stats.mip_gap.unwrap();
        assert!(b * (1.0 - gap) <= a + 1e-3 * a.abs(), "case {i}: {b} gap {gap}, optimum {a}");
        assert!(stats.solver_status == "feasible" || gap < 1e-6, "{stats:?}");
        // Without an overlap, a window cannot prepare for the weeks after it.
        if fixed < window {
            best += a;
            found += b;
        }
    }
    assert!(found <= 1.05 * best, "{found} against {best}");
}

#[test]
fn improving_reaches_the_optimum_of_small_plans() {
    let mut r = Random(7);
    let (mut best, mut before, mut after) = (0.0, 0.0, 0.0);
    for i in 0..6 {
        let v = case(&mut r, 2);
        // Without an overlap, the windows leave something to gain.
        let mut windows = in_windows(&v, 1 + i % 2, 1);
        let plain = run(&windows);
        windows["config"]["time_decomposition"]["improve"] = json!(true);
        let improved = run(&windows);
        assert_whole_lots(&improved, 6);
        let costs = [&run(&v), &plain, &improved].map(cost);
        let slack = 1e-3 * costs[0].abs().max(1.0);
        assert!(costs[0] <= costs[2] + slack && costs[2] <= costs[1] + slack, "case {i}: {costs:?}");
        (best, before, after) = (best + costs[0], before + costs[1], after + costs[2]);
    }
    assert!(before > 1.001 * best && after - best < 0.5 * (before - best), "{best} {before} {after}");
}

#[test]
fn all_items_can_be_planned_anew() {
    let mut v = in_windows(&case(&mut Random(7), 3), 2, 1);
    v["config"]["time_decomposition"]["replanned_items"] = json!("near");
    let near = run(&v);
    v["config"]["time_decomposition"]["replanned_items"] = json!("all");
    let all = run(&v);
    assert_whole_lots(&near, 6);
    assert_whole_lots(&all, 6);
    v["config"]["time_decomposition"]["replanned_items"] = json!("some");
    assert!(try_run(&v).is_err());
}

#[test]
fn lines_planned_at_the_same_time_give_a_valid_plan() {
    let (mut v, second) = (case(&mut Random(11), 2), case(&mut Random(12), 2));
    // The same plant and warehouse with another line and items of its own; both lines draw on `R`.
    let renamed = serde_json::to_string(&second).unwrap().replace("\"A0\"", "\"B0\"").replace("\"A1\"", "\"B1\"").replace("\"L\"", "\"M\"");
    let second: Value = serde_json::from_str(&renamed).unwrap();
    for table in ["facts", "item_locations", "bom", "transport_routes", "init_inventory", "lines"] {
        let rows = second[table].as_array().unwrap().iter().filter(|r| r["sku"] != "R").cloned();
        v[table].as_array_mut().unwrap().extend(rows);
    }
    let whole = run(&v);
    let mut split = in_windows(&v, 2, 1);
    split["config"]["highs_threads"] = json!(4);
    let windows = run(&split);
    assert_whole_lots(&windows, 6);
    assert!(cost(&windows) <= 1.05 * cost(&whole), "{} {}", cost(&windows), cost(&whole));
    // Which stages end first does not matter.
    assert_eq!(cost(&windows), cost(&run(&split)));
}

#[test]
fn weeks_after_the_discrete_ones_are_planned_too() {
    let mut v = case(&mut Random(3), 2);
    v["config"]["discrete_weeks"] = json!({"production_lots": 3, "setups": 3, "shipping": 3, "procurement": 3});
    let (whole, windows) = (run(&v), run(&in_windows(&v, 1, 1)));
    assert_whole_lots(&windows, 3);
    let made = |r: &OptimizeResponsePayload| -> f64 {
        (0..2).flat_map(|i| weekly(r, "P", &format!("A{i}"), |r| r.production_qty as f64)).skip(3).sum()
    };
    assert!(made(&whole) > 0.0 && made(&windows) > 0.0, "{}", brief(&windows));
    assert!(cost(&windows) <= 1.15 * cost(&whole), "{} {}", cost(&windows), cost(&whole));
}

#[test]
fn windows_follow_strict_priorities() {
    let mut v = case(&mut Random(5), 2);
    v["config"]["demand_priority"] = json!("strict");
    v["lines"][0]["available_hours_per_week"] = json!(14);
    v["demand_classes"] = json!([{"demand_class": "HI", "priority": 1}, {"demand_class": "LO", "priority": 2}]);
    let sold = |f: &&Value| f["location"] == "D" && f["sales_qty"].as_f64().unwrap() > 0.0;
    let details: Vec<Value> = v["facts"].as_array().unwrap().iter().filter(sold).flat_map(|f| {
        ["HI", "LO"].map(|c| json!({"location": "D", "sku": f["sku"], "week_start": f["week_start"], "demand_class": c,
            "qty": f["sales_qty"].as_f64().unwrap() / 2.0}))
    }).collect();
    v["demand_details"] = json!(details);
    let short = |r: &OptimizeResponsePayload, class: &str| -> f64 {
        r.demand_fulfillment.iter().filter(|d| d.demand_class == class).map(|d| d.shortage_qty).sum()
    };
    let windows = run(&in_windows(&v, 2, 1));
    assert_whole_lots(&windows, 6);
    assert!(short(&windows, "LO") > 0.0 && short(&windows, "HI") <= short(&windows, "LO"), "{}", brief(&windows));
}

#[test]
fn settings_are_checked() {
    let v = case(&mut Random(1), 1);
    for (window, fixed) in [(0, 0), (2, 0), (2, 3)] {
        assert!(try_run(&in_windows(&v, window, fixed)).unwrap_err().contains("time_decomposition"));
    }
    let mut unknown = v.clone();
    unknown["config"]["time_decomposition"] = json!({"window_weeks": 2, "weeks": 1});
    assert!(try_run(&unknown).is_err());
    let mut legacy = in_windows(&v, 2, 1);
    legacy["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&legacy).unwrap_err().contains("time_decomposition"));
    // The LP solvers have no whole numbers to decide.
    let mut lp = v.clone();
    lp["config"]["solver"] = json!("lp");
    assert_eq!(cost(&run(&lp)), cost(&run(&in_windows(&lp, 2, 1))));
}
