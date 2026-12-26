//! Quantities that do not depend on the lot size (MILP): setup time per line, fixed material
//! consumption, fixed cost per order; and the weeks that are planned in whole lots.
#![cfg(feature = "highs")]

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

const W: [&str; 4] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26"];

/// Plant `P` makes `A` from `R` on line `L`; `R` is bought.
fn case(demand: &[i64]) -> Value {
    let facts: Vec<Value> = demand
        .iter()
        .zip(W)
        .flat_map(|(d, w)| {
            [json!({"location": "P", "sku": "A", "week_start": w, "sales_qty": d}), json!({"location": "P", "sku": "R", "week_start": w})]
        })
        .collect();
    json!({
        "config": {"solver": "milp", "milp_relative_gap": 0.0, "holding_cost": 0.1},
        "facts": facts,
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 80, "available_hours_per_week": 40}],
        "bom": [{"target_location": "P", "parent_sku": "A", "child_sku": "R", "quantity": 1, "line_id": "L", "rate_per_hour": 2}],
        "item_locations": [
            {"location": "P", "sku": "A"},
            {"location": "P", "sku": "R", "can_procure": true, "procurement_unit_cost": 1.0}],
    })
}

fn try_run(v: &Value) -> Result<OptimizeResponsePayload, String> {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    run_optimization(&req).map_err(|e| e.to_string())
}

fn run(v: &Value) -> OptimizeResponsePayload {
    try_run(v).unwrap()
}

fn weekly(r: &OptimizeResponsePayload, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> f64) -> Vec<f64> {
    r.sku_psi_details.iter().filter(|r| r.sku == sku).map(f).collect()
}

fn made(r: &OptimizeResponsePayload) -> Vec<f64> {
    weekly(r, "A", |r| r.production_qty as f64)
}

fn orders(r: &OptimizeResponsePayload) -> Vec<f64> {
    weekly(r, "R", |r| r.order_release_qty as f64)
}

#[test]
fn setup_time_counts_on_the_line_that_is_used() {
    let mut v = case(&[200]);
    v["lines"].as_array_mut().unwrap().push(json!({"location": "P", "line_id": "M", "max_capacity": 20, "available_hours_per_week": 10}));
    v["line_eligibility"] = json!([{"location": "P", "sku": "A", "line_id": "M", "efficiency_rate": 1.0}]);
    v["item_locations"][0]["setup_time_hours"] = json!(0);
    assert_eq!(made(&run(&v)), [100.0]);
    // 2 of 40 hours (4 units) on L, 2 of 10 hours (4 units) on M.
    v["item_locations"][0]["setup_time_hours"] = json!(2);
    assert_eq!(made(&run(&v)), [92.0]);
    // Only the line that works needs a setup.
    v["capacity_overrides"] = json!([{"location": "P", "line_id": "L", "week_start": W[0], "max_capacity": 0}]);
    assert_eq!(made(&run(&v)), [16.0]);
    v["capacity_overrides"] = json!([{"location": "P", "line_id": "M", "week_start": W[0], "max_capacity": 0}]);
    assert_eq!(made(&run(&v)), [76.0]);
}

#[test]
fn fixed_material_is_consumed_once_per_run() {
    let mut v = case(&[20, 20]);
    let resp = run(&v);
    assert_eq!((made(&resp), orders(&resp)), (vec![20.0, 20.0], vec![20.0, 20.0]));

    v["bom"][0]["fixed_quantity"] = json!(10);
    let resp = run(&v);
    assert_eq!((made(&resp), orders(&resp)), (vec![40.0, 0.0], vec![50.0, 0.0]), "one run saves 10 units of R");
    assert_eq!(weekly(&resp, "R", |r| r.bom_demand_qty), [50.0, 0.0]);

    // 45 units of R: 10 for the run, 35 units of A.
    v["item_locations"][1]["can_procure"] = json!(false);
    v["init_inventory"] = json!([{"location": "P", "sku": "R", "qty": 45}]);
    let resp = run(&v);
    assert_eq!(made(&resp).iter().sum::<f64>(), 35.0);
    assert!(weekly(&resp, "R", |r| r.shortage_qty).iter().all(|&s| s == 0.0));

    // A committed run consumes it as well.
    v["facts"][0]["is_fixed"] = json!(true);
    v["facts"][0]["production_qty"] = json!(15);
    let resp = run(&v);
    assert_eq!(made(&resp), [15.0, 10.0]);
    assert_eq!(weekly(&resp, "R", |r| r.bom_demand_qty), [25.0, 20.0]);
}

#[test]
fn fixed_order_cost_bundles_orders() {
    let mut v = case(&[20, 20, 20]);
    let count = |r: &OptimizeResponsePayload| orders(r).iter().filter(|&&q| q > 0.0).count();
    assert_eq!(count(&run(&v)), 3);
    v["item_locations"][1]["fixed_procurement_cost"] = json!(500);
    let resp = run(&v);
    assert_eq!(count(&resp), 1);
    let s = resp.cost_summary.unwrap();
    assert_eq!((s.final_plan.procurement_fixed, s.solver_solution.procurement_fixed), (500.0, 500.0));
    assert_eq!(s.final_plan.total, s.solver_solution.total);
}

#[test]
fn whole_lots_only_in_the_discrete_weeks() {
    let mut v = case(&[13, 13, 13, 13]);
    v["item_locations"][0]["production_lot_size"] = json!(10);
    v["item_locations"][1]["purchase_lot_size"] = json!(8);
    let lots = |q: &[f64], lot: f64| q.iter().all(|q| q % lot == 0.0);
    let resp = run(&v);
    assert!(lots(&made(&resp), 10.0) && lots(&orders(&resp), 8.0));

    v["config"]["discrete_weeks"] = json!({"production_lots": 2, "procurement": 1});
    let resp = run(&v);
    let (m, o) = (made(&resp), orders(&resp));
    assert!(lots(&m[..2], 10.0) && !lots(&m[2..], 10.0), "{m:?}");
    assert!(lots(&o[..1], 8.0) && !lots(&o[1..], 8.0), "{o:?}");
    assert_eq!(m.iter().sum::<f64>(), 52.0, "nothing is rounded up at the end");

    // Setups, minimum lots and fixed consumption end with their own weeks.
    v["item_locations"][0]["min_production_qty"] = json!(30);
    v["bom"][0]["fixed_quantity"] = json!(5);
    v["config"]["discrete_weeks"] = json!({"production_lots": 0, "setups": 1, "procurement": 0});
    let resp = run(&v);
    let (m, used) = (made(&resp), weekly(&resp, "R", |r| r.bom_demand_qty));
    assert!(m[0] >= 30.0 && m[3] > 0.0 && m[3] < 30.0, "{m:?}");
    assert_eq!((used[0], used[3]), (m[0] + 5.0, m[3]));
}

#[test]
fn shipping_lots_end_with_their_weeks() {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["config"]["solver"] = json!("milp");
    v["config"]["milp_relative_gap"] = json!(0.0);
    v["facts"][11]["sales_qty"] = json!(127);
    for lot in ["production_lot_size", "min_production_qty"] {
        v["item_locations"][1][lot] = json!(null);
    }
    let mut second = v["transport_routes"][0].clone();
    second["transport_cost_per_unit"] = json!(0.6);
    second["from_location"] = json!("PLANT-B");
    for dynamic in [false, true] {
        let mut v = v.clone();
        if dynamic {
            v["transport_routes"].as_array_mut().unwrap().push(second.clone());
            v["config"]["dynamic_sourcing"] = json!(true);
        }
        v["config"]["discrete_weeks"] = json!({"shipping": 3});
        let resp = run(&v);
        let q: Vec<i64> =
            resp.sku_psi_details.iter().filter(|r| r.location == "DC-EAST").map(|r| r.transport_in_qty).collect();
        assert!(q[..3].iter().all(|q| q % 10 == 0) && q[3] % 10 != 0, "{q:?}");
    }
}

#[test]
fn input_problems_are_explained() {
    let mut v = case(&[20]);
    v["bom"][0]["fixed_quantity"] = json!(5);
    v["item_locations"][1]["fixed_procurement_cost"] = json!(5);
    let mut lp = v.clone();
    lp["config"]["solver"] = json!("lp");
    let resp = run(&lp);
    assert_eq!(resp.warnings.iter().filter(|w| w.code == "milp_only_setting").count(), 2);
    assert_eq!(weekly(&resp, "R", |r| r.bom_demand_qty), [20.0]);

    let mut legacy = v.clone();
    legacy["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&legacy).unwrap_err().contains("legacy_openscm_parity"));
    let mut bad = v.clone();
    bad["bom"][0]["fixed_quantity"] = json!(-1);
    assert!(try_run(&bad).unwrap_err().contains("fixed_quantity"));
    bad = v.clone();
    bad["item_locations"][1]["fixed_procurement_cost"] = json!(-1);
    assert!(try_run(&bad).unwrap_err().contains("fixed_procurement_cost"));
    bad = v;
    bad["config"]["discrete_weeks"] = json!({"lots": 1});
    assert!(try_run(&bad).unwrap_err().contains("lots"));
}

/// In whole lots the returned plan is the solver's solution: same cost, and no material is missing.
#[test]
fn random_plans_match_the_solver() {
    let cases = std::env::var("FIXED_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(25u64);
    let (mut both_lines, mut compared) = (0, 0);
    for seed in 0..cases {
        let mut x = seed * 7919 + 3;
        let mut below = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((x >> 33) % n) as i64
        };
        let mut v = case(&[0, 0, 0, 0].map(|_: i64| 10 * below(12)));
        v["lines"].as_array_mut().unwrap().push(json!({"location": "P", "line_id": "M", "max_capacity": 60, "available_hours_per_week": 30}));
        v["line_eligibility"] = json!([{"location": "P", "sku": "A", "line_id": "M", "efficiency_rate": 1.0}]);
        v["bom"][0]["fixed_quantity"] = json!(5 * below(4));
        let a = &mut v["item_locations"][0];
        a["production_lot_size"] = json!(10);
        a["setup_time_hours"] = json!(5 * below(3));
        a["setup_cost"] = json!(50 * below(3));
        a["min_production_qty"] = json!(10 * below(4));
        let r = &mut v["item_locations"][1];
        r["purchase_lot_size"] = json!(5);
        r["fixed_procurement_cost"] = json!(40 * below(4));
        r["procurement_lt_weeks"] = json!(below(2));
        v["init_inventory"] = json!([{"location": "P", "sku": "R", "qty": 100}]);
        if below(2) == 0 {
            v["config"]["discrete_weeks"] = json!({"setups": 1 + below(3)});
        }
        let resp = run(&v);
        both_lines += (!resp.alt_line_usage.is_empty()) as usize;
        assert!(weekly(&resp, "R", |r| r.shortage_qty).iter().all(|&s| s < 0.01), "{seed}: {v}");
        let hours = v["item_locations"][0]["setup_time_hours"].as_f64().unwrap();
        let setups = v["config"]["discrete_weeks"]["setups"].as_u64().unwrap_or(4) as usize;
        for (t, q) in made(&resp).into_iter().enumerate() {
            let setup = if t < setups { hours * 2.0 } else { 0.0 };
            assert!(q <= (80.0 - setup).max(0.0) + (60.0 - setup).max(0.0) + 0.01, "{seed} {t}: {q}");
        }
        let s = resp.cost_summary.unwrap();
        if s.solver_solution.shortage_penalty == 0.0 && v["config"]["discrete_weeks"].is_null() {
            compared += 1;
            assert!((s.solver_solution.total - s.final_plan.total).abs() < 0.5, "{seed}: {s:?}");
        }
    }
    assert!(both_lines > 0 && compared as u64 > cases / 5, "{both_lines} {compared}");
}

/// `A` and `B` in single units on line `L`, 3.05 units an hour, where a run of either takes `setup` hours.
fn two_on_a_line(setup: f64) -> Value {
    let mut v = case(&[100, 100]);
    let demand = W[..2].iter().map(|w| json!({"location": "P", "sku": "B", "week_start": w, "sales_qty": 100}));
    v["facts"].as_array_mut().unwrap().extend(demand);
    let mut row = v["bom"][0].clone();
    row["parent_sku"] = json!("B");
    v["bom"].as_array_mut().unwrap().push(row);
    (0..2).for_each(|i| v["bom"][i]["rate_per_hour"] = json!(3.05));
    let item = |sku: &str| json!({"location": "P", "sku": sku, "setup_time_hours": setup, "min_production_qty": 10});
    v["item_locations"][0] = item("A");
    v["item_locations"].as_array_mut().unwrap().push(item("B"));
    v["lines"][0] = json!({"location": "P", "line_id": "L", "max_capacity": 1000, "available_hours_per_week": 10});
    v
}

#[test]
fn rounding_leaves_room_for_the_setups() {
    for (setup, most) in [(0.0, 30.0), (1.0, 27.0), (2.0, 24.0)] {
        let resp = run(&two_on_a_line(setup));
        for u in &resp.line_utilizations {
            assert_eq!((u.used_quantity as f64, u.setup_hours), (most, setup), "{u:?}");
            assert!((u.used_hours - most / 3.05 - setup).abs() < 0.01 && u.used_hours <= 10.0, "{u:?}");
            assert!((u.utilization_pct - 10.0 * u.used_hours).abs() < 0.1, "{u:?}");
            assert!(u.sku_breakdown.iter().all(|b| b.setup_hours == if b.production_qty > 0 { setup } else { 0.0 }), "{u:?}");
        }
    }
    // The LP does not plan for setups, and the first week alone has some with `discrete_weeks`.
    let mut v = two_on_a_line(1.0);
    v["config"]["discrete_weeks"] = json!({"setups": 1});
    assert_eq!(run(&v).line_utilizations.iter().map(|u| u.setup_hours).collect::<Vec<_>>(), [1.0, 0.0]);
    v["config"]["constraints"] = json!({"production_capacity": false});
    v["config"]["discrete_weeks"] = json!({});
    assert!(run(&v).line_utilizations.iter().all(|u| u.setup_hours == 2.0 && u.utilization_pct > 600.0));
    v["config"] = json!({"solver": "lp"});
    assert!(run(&v).line_utilizations.iter().all(|u| u.setup_hours == 0.0));
}

#[test]
fn setup_hours_with_setup_carryover() {
    let mut v = two_on_a_line(1.0);
    v["lines"][0]["setup_carryover"] = json!(true);
    let resp = run(&v);
    assert_eq!(resp.line_utilizations.iter().map(|u| u.setup_hours).collect::<Vec<_>>(), [1.0, 0.0]);
    for u in &resp.line_utilizations {
        assert!((u.used_hours - u.used_quantity as f64 / 3.05 - u.setup_hours).abs() < 0.01 && u.used_hours <= 10.0, "{u:?}");
    }
}

/// Items in single units, with setups, on two lines they can share: no line is used beyond its capacity.
#[test]
fn random_plans_fit_the_lines_with_their_setups() {
    let (mut with_setups, mut with_alternate) = (0, 0);
    for seed in 0..std::env::var("FIXED_CASES").map_or(60u64, |s| s.parse().unwrap()) {
        let mut x = seed * 7919 + 3;
        let mut below = |n: u64| {
            x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((x >> 33) % n) as f64
        };
        let (by_hours, alternates, overtime) = (seed % 2 == 0, seed % 3 == 0, seed % 5 == 0);
        let lines = ["L", "M"];
        let rate = 2.0 + below(20) / 7.0;
        let (mut facts, mut bom, mut items, mut eligible) = (vec![], vec![], vec![], vec![]);
        for i in 0..4 {
            let sku = format!("A{i}");
            facts.extend(W.iter().map(|w| json!({"location": "P", "sku": sku, "week_start": w, "sales_qty": 5.0 + below(200) / 7.0})));
            bom.push(json!({"target_location": "P", "parent_sku": sku, "child_sku": "R", "quantity": 1, "line_id": lines[i % 2],
                "rate_per_hour": if by_hours { json!(rate) } else { json!(null) }}));
            items.push(json!({"location": "P", "sku": sku, "setup_time_hours": below(5) / 4.0, "min_production_qty": below(3) * 4.0,
                "variable_manufacturing_cost": below(9)}));
            if alternates {
                eligible.push(json!({"location": "P", "sku": sku, "line_id": lines[1 - i % 2], "efficiency_rate": 0.8 + below(3) / 10.0}));
            }
        }
        items.iter_mut().for_each(|i| i["min_production_qty"] = json!(i["min_production_qty"].as_f64().unwrap() as i64));
        facts.extend(W.iter().map(|w| json!({"location": "P", "sku": "R", "week_start": w})));
        items.push(json!({"location": "P", "sku": "R", "can_procure": true}));
        // The same capacity in both units, as the alternate lines are planned in units.
        let hours = 14.0 + below(8);
        let line = |id: &str| json!({"location": "P", "line_id": id, "max_capacity": hours * rate, "available_hours_per_week": hours,
            "overtime_cost": if overtime { json!(3.0) } else { json!(null) },
            "max_overtime": if overtime { json!(if by_hours { 3.0 } else { 3.0 * rate }) } else { json!(null) }});
        let v = json!({"config": {"solver": "milp", "milp_relative_gap": 0.01}, "facts": facts, "bom": bom, "item_locations": items,
            "lines": [line("L"), line("M")], "line_eligibility": eligible});
        let resp = run(&v);
        for u in &resp.line_utilizations {
            let beyond = |d: &&scm_lp_optimizer::schema::CapacityDeviationRow| {
                d.line_id.as_ref() == Some(&u.line_id) && d.week_start == u.week_start
            };
            let extra: f64 = resp.capacity_deviations.iter().filter(beyond).map(|d| if by_hours { d.qty } else { d.qty / rate }).sum();
            let mut used = 0.0;
            for b in u.sku_breakdown.iter().filter(|b| b.used_hours > 0.0) {
                let i: usize = b.sku[1..].parse().unwrap();
                let eff = if b.alternate { v["line_eligibility"][i]["efficiency_rate"].as_f64().unwrap() } else { 1.0 };
                let setup = v["item_locations"][i]["setup_time_hours"].as_f64().unwrap();
                assert_eq!(b.setup_hours, setup, "{seed}: {b:?}");
                used += b.used_hours;
                assert!((b.used_hours - b.production_qty as f64 / rate / eff - setup).abs() < 0.5 / rate / eff + 0.01, "{seed}: {b:?}");
                with_setups += (setup > 0.0) as usize;
                with_alternate += b.alternate as usize;
            }
            assert!((u.used_hours - used).abs() < 0.03, "{seed}: {used} {u:?}");
            assert!(u.used_hours <= hours + extra + 0.02, "{seed}: {} of {hours} + {extra}: {u:?}", u.used_hours);
            assert!((u.utilization_pct - u.used_hours / hours * 100.0).abs() < 0.2, "{seed}: {u:?}");
        }
    }
    assert!(with_setups > 100 && with_alternate > 20, "{with_setups} {with_alternate}");
}
