//! Handling capacity and cost, vehicles, source shares, shipping lots with quotas, and goods issue and
//! receipt times.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

const W: [&str; 5] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26", "2026-02-02"];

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

/// Plants `A` and `B` (a line of 200 each) supply `DC`, which sells 60 of `X` and 40 of `Y` per week.
fn two_plants(solver: &str) -> Value {
    let (mut facts, mut routes, mut bom, mut items) = (vec![], vec![], vec![], vec![]);
    for (sku, sold) in [("X", 60.0), ("Y", 40.0)] {
        for w in W {
            facts.push(json!({"location": "DC", "sku": sku, "week_start": w, "sales_qty": sold, "safety_stock_weeks": 0.0}));
        }
        for plant in ["A", "B"] {
            facts.extend(W.map(|w| json!({"location": plant, "sku": sku, "week_start": w, "safety_stock_weeks": 0.0})));
            routes.push(json!({"from_location": plant, "to_location": "DC", "sku": sku, "transport_lt": 0,
                               "transport_cost_per_unit": if plant == "A" { 1.0 } else { 1.5 }}));
            bom.push(json!({"target_location": plant, "parent_sku": sku, "child_sku": "M", "quantity": 1.0, "line_id": plant}));
        }
        items.push(json!({"location": "DC", "sku": sku, "can_procure": false}));
    }
    for plant in ["A", "B"] {
        facts.extend(W.map(|w| json!({"location": plant, "sku": "M", "week_start": w, "safety_stock_weeks": 0.0})));
        items.push(json!({"location": plant, "sku": "M", "can_procure": true, "procurement_lt_weeks": 0}));
        items.push(json!({"location": plant, "sku": "X", "can_procure": false}));
        items.push(json!({"location": plant, "sku": "Y", "can_procure": false}));
    }
    json!({
        "config": {"solver": solver, "dynamic_sourcing": true},
        "facts": facts, "transport_routes": routes, "bom": bom, "item_locations": items,
        "lines": [{"location": "A", "line_id": "A", "max_capacity": 200.0}, {"location": "B", "line_id": "B", "max_capacity": 200.0}]
    })
}

fn at<'a>(r: &'a OptimizeResponsePayload, loc: &'a str, sku: &'a str) -> impl Iterator<Item = &'a SkuPsiDetailRow> {
    r.sku_psi_details.iter().filter(move |d| d.location == loc && d.sku == sku)
}

fn flow(r: &OptimizeResponsePayload, from: &str, sku: &str, week: usize) -> f64 {
    r.transport_flows
        .iter()
        .filter(|f| f.from_location == from && f.sku == sku && f.arrival_week == W[week])
        .map(|f| f.qty as f64)
        .sum()
}

fn check_costs(r: &OptimizeResponsePayload, what: &str) {
    let c = r.cost_summary.as_ref().unwrap();
    for b in [&c.solver_solution, &c.final_plan] {
        let sum = b.operating_total + b.penalty_total + b.terminal_inventory_credit;
        assert!((b.total - sum).abs() < 0.1, "{what}: {b:?}");
    }
}

#[test]
fn handling_capacity_is_never_exceeded() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        // 100 in and 100 out per week are wanted; 150 fit, and only 100 in the third week.
        v["handling_capacities"] = json!([{"location": "DC", "max_capacity": 150.0},
                                          {"location": "DC", "week_start": W[2], "max_capacity": 100.0}]);
        let r = run(&v);
        assert_eq!(r.handling_loads.len(), 5, "{solver}");
        for (t, h) in r.handling_loads.iter().enumerate() {
            let cap = if t == 2 { 100.0 } else { 150.0 };
            assert_eq!(h.max_capacity, Some(cap));
            assert!(h.inbound + h.outbound <= cap + 0.01, "{solver}: {h:?}");
            assert!(h.inbound + h.outbound >= cap - 2.0, "{solver} uses the capacity: {h:?}");
        }
        assert!(r.root_causes.iter().flat_map(|c| &c.factors).any(|f| f.category == "handling_capacity"),
                "{solver}: named as the cause");
        check_costs(&r, solver);

        v["config"]["constraints"] = json!({"handling_capacity": false});
        assert!(run(&v).sku_psi_details.iter().all(|d| d.shortage_qty == 0.0), "{solver}: switched off");
    }
}

#[test]
fn handling_capacity_in_another_unit_and_at_the_source() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        v["transport_routes"].as_array_mut().unwrap().retain(|r| r["from_location"] == "A");
        // One X is 0.5 pallets, one Y 1 pallet: 70 pallets a week are wanted. M is counted in pieces.
        v["uom_factors"] = json!([{"sku": "X", "uom": "PAL", "factor": 2.0},
                                  {"sku": "Y", "uom": "PAL", "factor": 1.0},
                                  {"sku": "M", "uom": "PAL", "factor": 10000.0}]);
        v["handling_capacities"] = json!([{"location": "A", "max_capacity": 50.0, "uom": "PAL"}]);
        let r = run(&v);
        for t in 0..5 {
            let pallets = 0.5 * flow(&r, "A", "X", t) + flow(&r, "A", "Y", t);
            assert!(pallets <= 50.01, "{solver} week {t}: {pallets}");
            assert!(pallets >= 48.0, "{solver} week {t}: {pallets}");
        }
        assert!(r.root_causes.iter().flat_map(|c| &c.factors)
                    .any(|f| f.category == "handling_capacity" && f.location == "A"), "{solver}");
    }
}

#[test]
fn handling_costs_are_in_the_objective() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        // Shipping from A becomes dearer than from B.
        v["locations"] = json!([{"location": "A", "outbound_handling_cost": 1.0},
                                {"location": "DC", "inbound_handling_cost": 0.2, "outbound_handling_cost": 0.3}]);
        let r = run(&v);
        let c = r.cost_summary.as_ref().unwrap();
        assert!((0..5).all(|t| flow(&r, "A", "X", t) == 0.0), "{solver}");
        assert!((c.final_plan.handling - 250.0).abs() < 1.0, "{solver}: {}", c.final_plan.handling);
        assert!((c.solver_solution.handling - 250.0).abs() < 1.0, "{solver}: {}", c.solver_solution.handling);
        check_costs(&r, solver);
    }
}

#[test]
fn vehicles_cost_whole_trips() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        v["transport_vehicles"] = json!([
            {"from_location": "A", "to_location": "DC", "vehicle_type": "BIG", "capacity": 80.0, "fixed_cost": 60.0},
            {"from_location": "A", "to_location": "DC", "vehicle_type": "SMALL", "capacity": 25.0, "fixed_cost": 25.0}]);
        v["transport_routes"].as_array_mut().unwrap().retain(|r| r["from_location"] == "A");
        let r = run(&v);
        let mut total = 0.0;
        for w in W {
            let rows: Vec<_> = r.vehicle_usage.iter().filter(|u| u.ship_week == w).collect();
            let capacity: f64 = rows.iter().map(|u| u.capacity).sum();
            for u in &rows {
                assert!(u.lane_load <= capacity + 0.01, "{solver}: {rows:?}");
                assert!((u.fixed_cost - u.vehicles as f64 * if u.vehicle_type == "BIG" { 60.0 } else { 25.0 }).abs() < 0.01);
                total += u.fixed_cost;
            }
        }
        let c = r.cost_summary.as_ref().unwrap();
        assert!((c.final_plan.transport_fixed - total).abs() < 0.1, "{solver}: {} {total}", c.final_plan.transport_fixed);
        assert!(r.sku_psi_details.iter().all(|d| d.shortage_qty == 0.0), "{solver}");
        check_costs(&r, solver);
        if solver == "milp" {
            // 100 a week: a big and a small vehicle.
            assert!((c.solver_solution.transport_fixed - c.final_plan.transport_fixed).abs() < 0.1, "{:?} {:?}", c.solver_solution, c.final_plan);
            assert!(total <= 5.0 * 85.0 + 0.1, "{total}");
        }
    }
}

#[test]
#[cfg(feature = "highs")]
fn a_costly_vehicle_is_filled_before_it_runs() {
    let mut v = two_plants("milp");
    v["transport_vehicles"] = json!([{"from_location": "A", "to_location": "DC", "capacity": 300.0, "fixed_cost": 500.0},
                                     {"from_location": "B", "to_location": "DC", "capacity": 300.0, "fixed_cost": 500.0}]);
    let r = run(&v);
    let trips: i64 = r.vehicle_usage.iter().map(|u| u.vehicles).sum();
    assert_eq!(trips, 2, "500 pieces, 300 per vehicle: {:?}", r.vehicle_usage);
    assert!(r.sku_psi_details.iter().all(|d| d.shortage_qty == 0.0));
}

#[test]
fn most_vehicles_per_week_limit_the_lane() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        v["transport_vehicles"] = json!([{"from_location": "A", "to_location": "DC", "capacity": 35.0, "fixed_cost": 1.0, "max_vehicles": 2}]);
        let r = run(&v);
        for t in 0..5 {
            let from_a = flow(&r, "A", "X", t) + flow(&r, "A", "Y", t);
            assert!(from_a <= 70.0, "{solver} week {t}: {from_a}");
        }
        assert!(r.vehicle_usage.iter().all(|u| u.vehicles <= 2), "{solver}: {:?}", r.vehicle_usage);
        assert!(r.sku_psi_details.iter().all(|d| d.shortage_qty == 0.0), "{solver}: B supplies the rest");
    }
}

fn share(from: &str, pct: f64, valid: Option<(usize, usize)>) -> Value {
    let mut v = json!({"type": "transport", "location": "DC", "sku": "X", "from_location": from, "share_pct": pct});
    if let Some((a, b)) = valid {
        v["valid_from"] = json!(W[a]);
        v["valid_to"] = json!(W[b]);
    }
    v
}

#[test]
fn shares_can_change_by_week() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        v["sourcing_quotas"] = json!([share("A", 75.0, Some((0, 1))), share("B", 25.0, Some((0, 1))),
                                      share("A", 1.0, Some((2, 3))), share("B", 2.0, Some((2, 3)))]);
        let r = run(&v);
        let from_a: Vec<f64> = (0..5).map(|t| flow(&r, "A", "X", t)).collect();
        for (t, want) in [45.0, 45.0, 20.0, 20.0, 60.0].into_iter().enumerate() {
            assert!((from_a[t] - want).abs() <= 1.0, "{solver}: {from_a:?}");
        }
        assert!((0..5).all(|t| flow(&r, "B", "Y", t) == 0.0), "{solver}: Y keeps the cheapest route");
        check_costs(&r, solver);

        // The shares of the plan, used as quotas, give the same split.
        let mut again = two_plants(solver);
        again["sourcing_quotas"] = serde_json::to_value(&r.sourcing_shares).unwrap();
        let r2 = run(&again);
        for (t, before) in from_a.iter().enumerate() {
            assert!((flow(&r2, "A", "X", t) - before).abs() <= 1.0, "{solver} week {t}");
        }
    }
}

#[test]
fn shares_give_way_to_demand() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        v["lines"][0]["max_capacity"] = json!(30.0);
        v["sourcing_quotas"] = json!([share("A", 80.0, None), share("B", 20.0, None)]);
        let r = run(&v);
        assert!(r.sku_psi_details.iter().all(|d| d.shortage_qty == 0.0), "{solver}: B makes up for A");
        let c = r.cost_summary.as_ref().unwrap();
        assert!(c.final_plan.quota_penalty > 0.0, "{solver}");
        assert!((c.final_plan.quota_penalty - c.solver_solution.quota_penalty).abs() < 0.02 * c.solver_solution.quota_penalty + 5.0,
                "{solver}: {} {}", c.final_plan.quota_penalty, c.solver_solution.quota_penalty);
    }
}

#[test]
fn shares_between_production_purchase_and_routes() {
    for solver in all_solvers() {
        let mut v = two_plants(solver);
        v["item_locations"][0]["can_procure"] = json!(true);
        v["item_locations"][0]["procurement_lt_weeks"] = json!(1);
        v["sourcing_quotas"] = json!([{"type": "procurement", "location": "DC", "sku": "X", "share_pct": 50.0}, share("A", 50.0, None)]);
        // B has no row: free by default, none with `zero`.
        for (undefined, limit) in [("ignore", f64::INFINITY), ("zero", 0.0)] {
            v["config"]["undefined_source_quota"] = json!(undefined);
            let r = run(&v);
            let bought: f64 = at(&r, "DC", "X").map(|d| d.procurement_in_qty as f64).sum();
            let (a, b) = (0..5).fold((0.0, 0.0), |s, t| (s.0 + flow(&r, "A", "X", t), s.1 + flow(&r, "B", "X", t)));
            assert!((bought - a).abs() <= 2.0, "{solver} {undefined}: bought {bought}, from A {a}, from B {b}");
            assert!(b <= limit, "{solver} {undefined}: {b}");
        }
    }
}

#[test]
#[cfg(feature = "highs")]
fn quotas_with_lots_ship_whole_lots_from_the_solver() {
    let mut v = two_plants("milp");
    let routes = v["transport_routes"].as_array_mut().unwrap();
    routes.retain(|r| r["sku"] == "X");
    for (r, lot) in routes.iter_mut().zip([20, 7]) {
        r["quota_pct"] = json!(50.0);
        r["shipping_lot_size"] = json!(lot);
    }
    v["facts"].as_array_mut().unwrap().retain(|f| f["sku"] != "Y");
    let r = run(&v);
    let (mut a, mut b) = (0.0, 0.0);
    for t in 0..5 {
        let (x, y) = (flow(&r, "A", "X", t), flow(&r, "B", "X", t));
        assert_eq!((x % 20.0, y % 7.0), (0.0, 0.0), "week {t}: {x} {y}");
        a += x;
        b += y;
        assert!((a - b).abs() <= 27.0, "week {t}: {a} {b}");
    }
    assert!(r.sku_psi_details.iter().all(|d| d.shortage_qty == 0.0));
    let c = r.cost_summary.as_ref().unwrap();
    assert!((c.solver_solution.transport - c.final_plan.transport).abs() < 0.01, "the solver already ships whole lots: {:?} {:?}", c.solver_solution, c.final_plan);
}

#[test]
fn processing_times_delay_the_goods() {
    for solver in all_solvers() {
        let first = |issue: f64, receipt: f64| {
            let mut v = two_plants(solver);
            for i in v["item_locations"].as_array_mut().unwrap() {
                if i["sku"] == "X" {
                    let at_dc = i["location"] == "DC";
                    i[if at_dc { "goods_receipt_days" } else { "goods_issue_days" }] = json!(if at_dc { receipt } else { issue });
                }
            }
            let r = run(&v);
            let week = at(&r, "DC", "X").position(|d| d.transport_in_qty > 0);
            week.unwrap()
        };
        assert_eq!([first(0.0, 0.0), first(2.0, 3.0), first(3.0, 5.0)], [0, 1, 2], "{solver}: both ends together, in weeks");

        let mut v = two_plants(solver);
        for i in v["item_locations"].as_array_mut().unwrap() {
            if i["sku"] == "M" {
                i["goods_receipt_days"] = json!(1.0);
            }
        }
        let r = run(&v);
        assert_eq!(at(&r, "A", "M").position(|d| d.procurement_in_qty > 0), Some(1), "{solver}: bought material");
    }
}

#[test]
fn unusable_settings_are_rejected() {
    let reject = |edit: &dyn Fn(&mut Value), text: &str| {
        let mut v = two_plants("lp");
        edit(&mut v);
        let e = try_run(&v).expect_err(text);
        assert!(e.contains(text), "{e}");
    };
    let vehicle = json!({"from_location": "A", "to_location": "DC", "capacity": 10.0});
    reject(&|v| v["handling_capacities"] = json!([{"location": "DC", "max_capacity": -1.0}]), "max_capacity");
    reject(&|v| v["transport_vehicles"] = json!([{"from_location": "A", "to_location": "DC", "capacity": 0.0}]), "capacity");
    reject(&|v| v["transport_vehicles"] = json!([vehicle, vehicle, vehicle, vehicle]), "3 種類");
    reject(&|v| v["sourcing_quotas"] = json!([{"type": "transport", "location": "DC", "sku": "X", "share_pct": 1.0}]), "from_location");
    for (key, row) in [("transport_vehicles", vehicle.clone()), ("sourcing_quotas", share("A", 1.0, None)),
                       ("handling_capacities", json!({"location": "DC", "max_capacity": 1.0}))] {
        reject(&|v| { v[key] = json!([row]); v["config"]["legacy_openscm_parity"] = json!(true) }, "legacy_openscm_parity");
    }
    let mut v = two_plants("lp");
    v["sourcing_quotas"] = json!([share("NOWHERE", 1.0, None)]);
    v["handling_capacities"] = json!([{"location": "NOWHERE", "max_capacity": 1.0}]);
    let codes: Vec<String> = run(&v).warnings.into_iter().map(|w| w.code).collect();
    assert!(codes.iter().any(|c| c == "quota_not_applied") && codes.iter().any(|c| c == "limit_not_applied"), "{codes:?}");
}

struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 11) % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

fn random_case(rng: &mut Rng, solver: &str) -> Value {
    let mut v = two_plants(solver);
    v["config"]["milp_time_limit_secs"] = json!(5.0);
    for f in v["facts"].as_array_mut().unwrap() {
        if f["location"] == "DC" {
            f["sales_qty"] = json!(rng.below(90) as f64);
        }
    }
    if rng.chance(50) {
        v["config"]["backorder_skus"] = json!(["X"]);
    }
    for r in v["transport_routes"].as_array_mut().unwrap() {
        r["transport_lt"] = json!(rng.below(2));
        if rng.chance(50) {
            r["shipping_lot_size"] = json!([4, 7, 12][rng.below(3) as usize]);
        }
    }
    if rng.chance(70) {
        v["handling_capacities"] = json!([{"location": "DC", "max_capacity": 80.0 + rng.below(150) as f64},
                                          {"location": "A", "week_start": W[rng.below(5) as usize], "max_capacity": 60.0 + rng.below(90) as f64}]);
    }
    if rng.chance(70) {
        let max = if rng.chance(50) { json!(1 + rng.below(3)) } else { Value::Null };
        v["transport_vehicles"] = json!([{"from_location": "A", "to_location": "DC", "capacity": 20.0 + rng.below(40) as f64,
                                          "fixed_cost": rng.below(40) as f64, "max_vehicles": max}]);
    }
    if rng.chance(50) {
        v["sourcing_quotas"] = json!([share("A", 1.0 + rng.below(9) as f64, Some((0, 2))), share("B", 5.0, None)]);
    }
    if rng.chance(30) {
        v["initial_inventory"] = json!([{"location": "DC", "sku": "X", "qty": rng.below(80) as f64}]);
    }
    v
}

#[test]
fn limits_hold_for_random_settings() {
    let cases: u64 = std::env::var("LOGISTICS_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(40);
    for solver in all_solvers() {
        for seed in 0..cases {
            let mut rng = Rng(0x9E37_79B9_7F4A_7C15 ^ (seed + 1).wrapping_mul(0x2545_F491_4F6C_DD1D));
            let v = random_case(&mut rng, solver);
            let r = run(&v);
            let what = format!("{solver} seed {seed}");
            for h in &r.handling_loads {
                assert!(h.inbound + h.outbound <= h.max_capacity.unwrap_or(f64::INFINITY) + 0.05, "{what}: {h:?}\n{v}");
            }
            let max = v["transport_vehicles"][0]["max_vehicles"].as_i64().unwrap_or(i64::MAX);
            assert!(r.vehicle_usage.iter().all(|u| u.vehicles <= max), "{what}: {:?}\n{v}", r.vehicle_usage);
            assert!(r.warnings.iter().all(|w| w.code != "limit_not_met"), "{what}: {:?}\n{v}", r.warnings);
            let c = r.cost_summary.as_ref().unwrap();
            if solver == "milp" {
                assert!(c.final_plan.transport_fixed <= c.solver_solution.transport_fixed + 0.05, "{what}: {c:?}\n{v}");
                // Rounded to whole pieces, the plan costs what the solver found.
                assert!(c.final_plan.total <= c.solver_solution.total * 1.03 + 4000.0, "{what}: {c:?}\n{v}");
            }
            check_costs(&r, &what);
        }
    }
}
