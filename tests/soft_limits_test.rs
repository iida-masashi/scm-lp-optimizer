//! Limits that may be exceeded at a cost: capacity extension (lines, storage), minimum line usage,
//! maximum inventory, and the safety-stock settings per item.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

const W: [&str; 4] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26"];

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

fn weekly(r: &OptimizeResponsePayload, loc: &str, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> f64) -> Vec<f64> {
    r.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == sku).map(f).collect()
}

fn made(r: &OptimizeResponsePayload) -> Vec<f64> {
    weekly(r, "PLANT-A", "FG-1", |r| r.production_qty as f64)
}

fn shortage(r: &OptimizeResponsePayload) -> f64 {
    r.sku_psi_details.iter().map(|r| r.shortage_qty).sum()
}

fn deviations(r: &OptimizeResponsePayload, kind: &str) -> Vec<(String, f64)> {
    let t = |d: &scm_lp_optimizer::schema::CapacityDeviationRow| serde_json::to_value(d.deviation_type).unwrap();
    r.capacity_deviations.iter().filter(|d| t(d) == kind).map(|d| (d.week_start.clone(), d.qty)).collect()
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 0.02
}

#[test]
fn overtime_is_used_when_it_is_cheaper_than_a_shortage() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["lines"][0]["available_hours_per_week"] = json!(40.0); // 80 units
        let before = run(&v);
        v["lines"][0]["overtime_cost"] = json!(10.0);
        v["lines"][0]["max_overtime"] = json!(20.0); // 40 units
        let resp = run(&v);
        let made_now = made(&resp);
        assert!(shortage(&resp) < shortage(&before) - 50.0, "{solver}");
        assert!(made_now.iter().all(|&q| q <= 120.0) && made_now[0] > 80.0, "{solver}: {made_now:?}");
        let hours = deviations(&resp, "overtime");
        for (w, h) in &hours {
            let t = W.iter().position(|x| x == w).unwrap();
            assert!(close(*h, made_now[t] / 2.0 - 40.0) && *h <= 20.0, "{solver}: {w} {h}");
        }
        let cost = 10.0 * hours.iter().map(|h| h.1).sum::<f64>();
        let s = resp.cost_summary.unwrap();
        assert!(cost > 0.0 && close(s.final_plan.overtime, cost), "{solver}: {s:?}");
        assert!(close(s.final_plan.total, s.final_plan.operating_total + s.final_plan.penalty_total + s.final_plan.terminal_inventory_credit));

        // Dearer than any shortage: the plan is that of the normal capacity.
        v["lines"][0]["overtime_cost"] = json!(1.0e6);
        let resp = run(&v);
        assert!(deviations(&resp, "overtime").is_empty() && made(&resp).iter().all(|&q| q <= 80.0), "{solver}");

        // No overtime while the line is shut down.
        v["lines"][0]["overtime_cost"] = json!(10.0);
        v["capacity_overrides"] = json!([{"location": "PLANT-A", "line_id": "LINE-FG", "week_start": W[1], "max_capacity": 0.0}]);
        assert_eq!(made(&run(&v))[1], 0.0, "{solver}");
    }
}

#[test]
fn overtime_works_on_quantity_lines_and_location_capacity() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["bom"][0].as_object_mut().unwrap().remove("rate_per_hour");
        v["lines"][0]["max_capacity"] = json!(80.0);
        v["lines"][0]["overtime_cost"] = json!(10.0);
        v["lines"][0]["max_overtime"] = json!(30.0);
        let m = made(&run(&v));
        assert!(m.iter().all(|&q| q <= 110.0) && m[0] > 80.0, "{solver}: {m:?}");
        // Without a line on the BOM the plant's total capacity counts.
        v["bom"][0].as_object_mut().unwrap().remove("line_id");
        let resp = run(&v);
        let m = made(&resp);
        assert!(m.iter().all(|&q| q <= 110.0) && m[0] > 80.0, "{solver}: {m:?}");
        assert!(!deviations(&resp, "overtime").is_empty(), "{solver}");
    }
}

#[test]
fn storage_overflow_replaces_infeasibility() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["locations"][1]["max_storage_capacity"] = json!(20.0);
        assert!(try_run(&v).is_err(), "{solver}");
        v["locations"][1]["storage_overflow_cost"] = json!(4.0);
        let resp = run(&v);
        let over = deviations(&resp, "storage_overflow");
        let expected: Vec<f64> =
            weekly(&resp, "DC-EAST", "FG-1", |r| r.ending_inv - 20.0).into_iter().filter(|q| *q > 0.0).collect();
        assert_eq!(over[0], (W[0].to_string(), 30.0), "{solver}");
        assert_eq!(over.iter().map(|o| o.1).collect::<Vec<_>>(), expected, "{solver}");
        assert!(close(resp.cost_summary.unwrap().final_plan.storage_overflow, 4.0 * expected.iter().sum::<f64>()));
        v["locations"][1]["max_storage_overflow"] = json!(10.0);
        assert!(try_run(&v).is_err(), "{solver}: 30 over, 10 allowed");
    }
}

#[test]
fn minimum_line_usage_spreads_production() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        let before = made(&run(&v));
        assert!(before.iter().any(|&q| q < 80.0), "{solver}: {before:?}");
        v["lines"][0]["min_usage"] = json!(40.0);
        v["lines"][0]["min_usage_penalty"] = json!(500.0);
        let resp = run(&v);
        let after = made(&resp);
        assert!(after.iter().all(|&q| q >= 80.0), "{solver}: {before:?} -> {after:?}");
        assert!(deviations(&resp, "min_usage_shortfall").is_empty(), "{solver}");

        v["lines"][0]["min_usage_penalty"] = json!(0.001);
        let resp = run(&v);
        let short = deviations(&resp, "min_usage_shortfall");
        assert!(!short.is_empty(), "{solver}");
        for (w, h) in &short {
            let t = W.iter().position(|x| x == w).unwrap();
            assert!(close(*h, 40.0 - made(&resp)[t] / 2.0), "{solver}");
        }
    }
}

#[test]
fn maximum_inventory_moves_replenishment() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["lines"][0]["available_hours_per_week"] = json!(60.0);
        v["locations"][1]["holding_cost"] = json!(0.1); // stock is built up at the warehouse
        let stock = |r: &OptimizeResponsePayload| weekly(r, "DC-EAST", "FG-1", |r| r.ending_inv);
        let before = stock(&run(&v));
        assert!(before[1] > 60.0, "{solver}: {before:?}");
        v["item_locations"][2]["max_inventory_qty"] = json!(60.0);
        let resp = run(&v);
        let after = stock(&resp);
        assert!(after[1] <= 60.0 + 10.0, "{solver}: {after:?} (one shipping lot of rounding)");
        assert!(shortage(&resp) < 1.0, "{solver}");
        assert!(weekly(&resp, "DC-EAST", "FG-1", |r| r.safety_stock_target).iter().all(|&s| s <= 60.0));

        // What cannot be avoided is planned and reported.
        v["item_locations"][2]["max_inventory_qty"] = json!(20.0);
        v["item_locations"][2]["excess_inventory_penalty"] = json!(7.0);
        let resp = run(&v);
        let excess = weekly(&resp, "DC-EAST", "FG-1", |r| r.excess_inventory_qty);
        assert_eq!(excess[0], 30.0, "{solver}");
        assert!(close(resp.cost_summary.unwrap().final_plan.excess_inventory_penalty, 7.0 * excess.iter().sum::<f64>()));
    }
}

/// One plant, items without components, one shared line.
fn stock_only(solver: &str, targets: [f64; 2]) -> Value {
    let facts: Vec<Value> = W[..2]
        .iter()
        .flat_map(|w| ["A", "B"].map(|s| json!({"location": "P", "sku": s, "week_start": w})))
        .collect();
    json!({
        "config": {"solver": solver}, "facts": facts,
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 30}],
        "bom": (["A", "B"].map(|s| json!({"target_location": "P", "parent_sku": s, "child_sku": "R", "quantity": 1, "line_id": "L"}))),
        "init_inventory": [{"location": "P", "sku": "R", "qty": 1000}],
        "item_locations": [{"location": "P", "sku": "A", "safety_stock_qty": targets[0]}, {"location": "P", "sku": "B", "safety_stock_qty": targets[1]}],
    })
}

#[test]
fn safety_stock_by_quantity_and_ratio() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["item_locations"][2]["safety_stock_qty"] = json!(70.0);
        let t = weekly(&run(&v), "DC-EAST", "FG-1", |r| r.safety_stock_target);
        // The larger of the quantity and the weeks of supply (0.5 weeks = 50, 75, 60).
        assert!(t.iter().all(|&t| t >= 70.0) && t.iter().any(|&t| t > 70.0), "{solver}: {t:?}");

        let mut v = stock_only(solver, [100.0, 20.0]);
        let ratios = |v: &Value| {
            let r = run(v);
            ["A", "B"].map(|s| {
                let d = r.sku_psi_details.iter().filter(|x| x.sku == s).last().unwrap();
                d.safety_stock_deficit / d.safety_stock_target
            })
        };
        // 60 units for a target of 120: with the ratio, both items miss about half.
        v["config"]["safety_stock_basis"] = json!("ratio");
        let [a, b] = ratios(&v);
        assert!((a - b).abs() <= 0.25 && a > 0.35 && b > 0.35, "{solver}: {a} {b}");
        // Item penalties decide who is served first, in either basis.
        for basis in ["quantity", "ratio"] {
            v["config"]["safety_stock_basis"] = json!(basis);
            for (first, pens) in [(0, [900.0, 30.0]), (1, [30.0, 900.0])] {
                for i in 0..2 {
                    v["item_locations"][i]["safety_stock_penalty"] = json!(pens[i]);
                }
                let r = ratios(&v);
                assert!(r[first] <= r[1 - first] && r[first] <= 0.41, "{solver} {basis}: {r:?}");
            }
        }
        let s = run(&v).cost_summary.unwrap();
        assert!(s.solver_solution.safety_stock_penalty > 0.0);
        if solver != "lp" {
            assert!((s.solver_solution.total - s.final_plan.total).abs() < 40.0, "{solver}: {s:?}");
        }
    }
}

#[test]
fn input_problems_are_explained() {
    let err = |path: (&str, usize), fields: Value, part: &str| {
        let mut v = sample("lp");
        for (k, x) in fields.as_object().unwrap() {
            v[path.0][path.1][k] = x.clone();
        }
        let e = try_run(&v).unwrap_err();
        assert!(e.contains(part), "{e}");
    };
    err(("lines", 0), json!({"max_overtime": 5.0}), "overtime_cost");
    err(("lines", 0), json!({"overtime_cost": -1.0}), "overtime_cost");
    err(("lines", 0), json!({"min_usage": 5.0}), "min_usage_penalty");
    err(("locations", 1), json!({"max_storage_overflow": 5.0}), "storage_overflow_cost");
    err(("item_locations", 2), json!({"max_inventory_qty": -5.0}), "max_inventory_qty");
    let mut v = sample("lp");
    v["config"]["legacy_openscm_parity"] = json!(true);
    v["item_locations"][2]["safety_stock_qty"] = json!(5.0);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));
}

/// A plan that fits because one item moves to an alternate line is not cut down to the primary line.
#[test]
fn alternate_lines_leave_room_on_the_primary_line() {
    for solver in all_solvers() {
        let mut v = stock_only(solver, [0.0, 0.0]);
        v["facts"] = json!([
            {"location": "P", "sku": "A", "week_start": W[0], "sales_qty": 60},
            {"location": "P", "sku": "B", "week_start": W[0], "sales_qty": 50}]);
        v["lines"] = json!([
            {"location": "P", "line_id": "L", "max_capacity": 80},
            {"location": "P", "line_id": "M", "max_capacity": 30}]);
        v["line_eligibility"] = json!([{"location": "P", "sku": "A", "line_id": "M", "efficiency_rate": 1.0}]);
        for i in 0..2 {
            v["item_locations"][i]["production_lot_size"] = json!(10);
        }
        assert_eq!(shortage(&run(&v)), 0.0, "{solver}");
    }
}

/// Small deterministic random numbers.
struct Rng(u64);
impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn coin(&mut self) -> bool {
        self.below(2) == 0
    }
}

/// Two items on one line, one of them also allowed on a second line; every limit set at random.
fn random_case(seed: u64, solver: &str, alternate: bool) -> Value {
    let mut r = Rng(seed * 7919 + 1);
    let mut v = stock_only(solver, [0.0, 0.0]);
    v["facts"] = W.iter()
        .flat_map(|w| ["A", "B"].map(|s| (w, s)))
        .map(|(w, s)| json!({"location": "P", "sku": s, "week_start": w, "sales_qty": 10 * r.below(9)}))
        .collect();
    let hours = r.coin();
    v["lines"] = json!([
        {"location": "P", "line_id": "L", "max_capacity": 80, "overtime_cost": 1 + r.below(30), "min_usage_penalty": 1 + r.below(200)},
        {"location": "P", "line_id": "M", "max_capacity": 30, "overtime_cost": 1 + r.below(30), "max_overtime": 20}]);
    if hours {
        v["lines"][0]["available_hours_per_week"] = json!(40);
        v["bom"].as_array_mut().unwrap().iter_mut().for_each(|b| b["rate_per_hour"] = json!(2));
    }
    let unit = if hours { 0.5 } else { 1.0 };
    v["lines"][0]["min_usage"] = json!(10.0 * r.below(9) as f64 * unit);
    if r.coin() {
        v["lines"][0]["max_overtime"] = json!(10.0 * r.below(6) as f64 * unit);
    }
    if alternate {
        v["line_eligibility"] = json!([{"location": "P", "sku": "A", "line_id": "M", "efficiency_rate": 1.0}]);
    }
    for i in 0..2 {
        let item = &mut v["item_locations"][i];
        item["safety_stock_qty"] = json!(10 * r.below(5));
        item["production_lot_size"] = json!(10);
        item["min_production_qty"] = json!(10);
        if r.coin() {
            item["max_inventory_qty"] = json!(10 * r.below(6));
        }
        if hours && r.coin() {
            item["setup_time_hours"] = json!(5);
        }
    }
    v["locations"] = json!([{"location": "P", "max_storage_capacity": 1000 + 10 * r.below(4), "storage_overflow_cost": 0.5}]);
    v["config"]["safety_stock_basis"] = json!(if r.coin() { "ratio" } else { "quantity" });
    v["config"]["milp_relative_gap"] = json!(0.0);
    v
}

#[test]
fn random_plans_stay_within_the_reported_capacity() {
    let cases = std::env::var("SOFT_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(25);
    let mut with_overtime = 0;
    for solver in all_solvers() {
        for seed in 0..cases {
            for alternate in [false, true] {
                let v = random_case(seed, solver, alternate);
                let ctx = format!("{solver} {seed} {alternate}");
                let resp = run(&v);
                let s = resp.cost_summary.clone().unwrap();
                with_overtime += (s.final_plan.overtime > 0.0) as usize;
                for (t, w) in W.iter().enumerate() {
                    let row = |k: &str| {
                        let of = |d: &&scm_lp_optimizer::schema::CapacityDeviationRow| {
                            &d.week_start == w && serde_json::to_value(d.deviation_type).unwrap() == k
                        };
                        resp.capacity_deviations.iter().filter(of).map(|d| (d.line_id.clone(), d.qty)).collect::<Vec<_>>()
                    };
                    let hours = v["lines"][0].get("available_hours_per_week").is_some();
                    let (cap, unit) = if hours { (40.0, 0.5) } else { (80.0, 1.0) };
                    let load: f64 =
                        ["A", "B"].iter().map(|s| weekly(&resp, "P", s, |r| r.production_qty as f64)[t] * unit).sum();
                    let overtime = |l: &str| {
                        row("overtime").iter().filter(|o| o.0.as_deref() == Some(l)).map(|o| o.1).sum::<f64>()
                    };
                    let max = v["lines"][0]["max_overtime"].as_f64().unwrap_or(f64::INFINITY);
                    assert!(overtime("L") <= max + 0.01 && overtime("M") <= 20.01, "{ctx} {w}");
                    let elsewhere = if alternate { (30.0 + overtime("M")) * unit } else { 0.0 };
                    assert!(load <= cap + overtime("L") + elsewhere + 0.02, "{ctx} {w}: {load} {:?}", row("overtime"));
                    if !alternate {
                        let min = v["lines"][0]["min_usage"].as_f64().unwrap().min(cap);
                        let short: f64 = row("min_usage_shortfall").iter().map(|o| o.1).sum();
                        assert!(close(short, (min - load).max(0.0)), "{ctx} {w}: {short}");
                    }
                }
                // Whole lots in the solver's solution: the plan is that solution, and costs the same. (With
                // a shortage the solver may keep stock while demand is unmet; the plan serves it first.)
                if solver == "milp" {
                    let (a, b) = (&s.solver_solution, &s.final_plan);
                    let tol = 0.5 + 1e-3 * a.total.abs();
                    assert!(a.shortage_penalty > 0.0 || (a.total - b.total).abs() < tol, "{ctx}: {a:?}\n{b:?}");
                    assert!((a.overtime - b.overtime).abs() < 0.5, "{ctx}: {a:?}\n{b:?}");
                }
            }
        }
    }
    assert!(with_overtime > cases as usize / 2, "{with_overtime}");
}
