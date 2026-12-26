//! Demand classes, latest delivery of backorders, limits on plan changes, cost as a cause of shortages,
//! and the hint at cheaper routes.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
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
    try_run(v).unwrap()
}

/// Items `A` and `B` made on one line of 100 units a week, 80 of each sold per week; no stock.
fn shared_line(solver: &str) -> Value {
    let mut facts = Vec::new();
    for sku in ["A", "B"] {
        for w in W {
            facts.push(json!({"location": "P", "sku": sku, "week_start": w, "sales_qty": 80.0, "safety_stock_weeks": 0.0}));
        }
    }
    // The bought material `M` last: facts[0..8] are the sold items.
    facts.extend(W.map(|w| json!({"location": "P", "sku": "M", "week_start": w, "safety_stock_weeks": 0.0})));
    json!({
        "config": {"solver": solver},
        "facts": facts,
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 100.0}],
        "bom": [{"target_location": "P", "parent_sku": "A", "child_sku": "M", "quantity": 1.0, "line_id": "L"},
                {"target_location": "P", "parent_sku": "B", "child_sku": "M", "quantity": 1.0, "line_id": "L"}],
        "item_locations": [{"location": "P", "sku": "M", "can_procure": true, "procurement_lt_weeks": 0}]
    })
}

fn weekly(r: &OptimizeResponsePayload, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> f64) -> Vec<f64> {
    r.sku_psi_details.iter().filter(|r| r.sku == sku).map(f).collect()
}

fn of_class(r: &OptimizeResponsePayload, class: &str, f: impl Fn(&scm_lp_optimizer::schema::DemandFulfillmentRow) -> f64) -> f64 {
    r.demand_fulfillment.iter().filter(|r| r.demand_class == class).map(f).sum()
}

fn details(v: &mut Value, class: &str, sku: &str, qty: f64) {
    if v.get("demand_details").is_none() {
        v["demand_details"] = json!([]);
    }
    for w in W {
        v["demand_details"].as_array_mut().unwrap().push(
            json!({"location": "P", "sku": sku, "week_start": w, "demand_class": class, "qty": qty}));
    }
}

fn check_costs(r: &OptimizeResponsePayload, what: &str) {
    let s = r.cost_summary.as_ref().unwrap();
    let (a, b) = (s.solver_solution.total, s.final_plan.total);
    assert!((a - b).abs() <= 1e-4 * a.abs().max(1.0) + 0.5, "{what}: solver {a}, plan {b}");
}

#[test]
fn orders_are_served_before_the_forecast() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        v["demand_classes"] = json!([
            {"demand_class": "ORDER", "shortage_penalty_factor": 3.0},
            {"demand_class": "FORECAST", "shortage_penalty_factor": 0.5}]);
        for sku in ["A", "B"] {
            details(&mut v, "ORDER", sku, 45.0);
            details(&mut v, "FORECAST", sku, 35.0);
        }
        let r = run(&v);
        assert_eq!(of_class(&r, "ORDER", |r| r.shortage_qty), 0.0, "{solver}");
        // 160 sold, 100 made: 60 a week are short.
        assert_eq!(of_class(&r, "FORECAST", |r| r.shortage_qty), 240.0, "{solver}");
        for r in &r.demand_fulfillment {
            assert_eq!(r.delivered_qty + r.shortage_qty, r.demand_qty, "{solver}: {r:?}");
        }
        let s = r.cost_summary.as_ref().unwrap();
        assert!((s.final_plan.shortage_penalty - 240.0 * 500.0).abs() < 1.0, "{solver}: {s:?}");
        check_costs(&r, solver);
    }
}

#[test]
fn volume_steps_and_unclassified_demand() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        // The first 30 of a customer's demand count more than the rest.
        v["demand_classes"] = json!([
            {"demand_class": "KEY", "shortage_penalty_factor": 4.0},
            {"demand_class": "KEY", "above_qty": 30.0, "shortage_penalty_factor": 0.25}]);
        details(&mut v, "KEY", "A", 60.0);
        let r = run(&v);
        let step = |above: f64, f: fn(&scm_lp_optimizer::schema::DemandFulfillmentRow) -> f64| -> f64 {
            r.demand_fulfillment.iter().filter(|r| r.demand_class == "KEY" && r.above_qty == above).map(f).sum()
        };
        assert_eq!((step(0.0, |r| r.demand_qty), step(0.0, |r| r.shortage_qty)), (120.0, 0.0), "{solver}");
        assert_eq!((step(30.0, |r| r.demand_qty), step(30.0, |r| r.shortage_qty)), (120.0, 120.0), "{solver}");
        // The other 20 of A have no class; B is not listed.
        assert_eq!(of_class(&r, "UNCLASSIFIED", |r| r.demand_qty), 80.0, "{solver}");
        assert!(r.demand_fulfillment.iter().all(|r| r.sku == "A"));
        check_costs(&r, solver);
    }
}

#[test]
fn strict_priority_beats_any_cost() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        // B is a hundred times dearer to miss, but A's demand is an order.
        v["item_locations"].as_array_mut().unwrap().extend([
            json!({"location": "P", "sku": "A", "shortage_penalty": 200.0}),
            json!({"location": "P", "sku": "B", "shortage_penalty": 20000.0})]);
        v["demand_classes"] = json!([{"demand_class": "ORDER", "priority": 1}, {"demand_class": "FORECAST", "priority": 2}]);
        details(&mut v, "ORDER", "A", 80.0);
        details(&mut v, "FORECAST", "B", 80.0);
        let short = |v: &Value| {
            let r = run(v);
            (of_class(&r, "ORDER", |r| r.shortage_qty), of_class(&r, "FORECAST", |r| r.shortage_qty))
        };
        assert_eq!(short(&v), (240.0, 0.0), "{solver}: by cost");
        v["config"]["demand_priority"] = json!("strict");
        assert_eq!(short(&v), (0.0, 240.0), "{solver}: strict");
        // Also where penalties are not used.
        v["config"]["profit_maximization"] = json!(true);
        v["item_locations"][1]["price"] = json!(20.0);
        v["item_locations"][2]["price"] = json!(90.0);
        assert_eq!(short(&v), (0.0, 240.0), "{solver}: strict profit");
    }
}

#[test]
fn strict_priority_with_infeasible_firm_quantities() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        v["config"]["demand_priority"] = json!("strict");
        v["demand_classes"] = json!([{"demand_class": "ORDER", "priority": 1}]);
        details(&mut v, "ORDER", "A", 80.0);
        // 130 of B is firm on a line of 100.
        v["facts"][4]["is_fixed"] = json!(true);
        v["facts"][4]["production_qty"] = json!(130);
        let r = run(&v);
        assert!(r.warnings.iter().any(|w| w.code == "firm_qty_not_feasible"), "{solver}");
        assert_eq!(weekly(&r, "A", |r| r.production_qty as f64)[0], 0.0, "{solver}: firm quantities come first");
        assert_eq!(weekly(&r, "A", |r| r.shortage_qty)[1..], [0.0, 0.0, 0.0], "{solver}");
    }
}

/// One item, 10 sold per week, nothing available before the receipt in week 4.
fn late(solver: &str) -> Value {
    let facts: Vec<Value> = W
        .iter()
        .map(|w| json!({"location": "D", "sku": "A", "week_start": w, "sales_qty": 10.0, "safety_stock_weeks": 0.0}))
        .collect();
    json!({"config": {"solver": solver, "terminal_inventory_value_ratio": 0.0}, "facts": facts, "backorder_skus": ["A"],
        "scheduled_receipts": [{"location": "D", "sku": "A", "due_week": W[3], "qty": 40.0}],
        "item_locations": [{"location": "D", "sku": "A", "can_procure": false}]})
}

#[test]
fn demand_is_lost_after_the_maximum_delay() {
    for solver in all_solvers() {
        let mut v = late(solver);
        let all = |r: &OptimizeResponsePayload| {
            (weekly(r, "A", |r| r.backlog_qty), weekly(r, "A", |r| r.lost_qty), weekly(r, "A", |r| r.ending_inv))
        };
        assert_eq!(all(&run(&v)), (vec![10.0, 20.0, 30.0, 0.0], vec![0.0; 4], vec![0.0; 4]), "{solver}");
        for (delay, expected) in [
            (2, (vec![10.0, 20.0, 20.0, 0.0], vec![0.0, 0.0, 10.0, 0.0], vec![0.0, 0.0, 0.0, 10.0])),
            (1, (vec![10.0, 10.0, 10.0, 0.0], vec![0.0, 10.0, 10.0, 0.0], vec![0.0, 0.0, 0.0, 20.0])),
            (0, (vec![0.0; 4], vec![10.0, 10.0, 10.0, 0.0], vec![0.0, 0.0, 0.0, 30.0])),
        ] {
            v["item_locations"][0]["max_delay_weeks"] = json!(delay);
            v["item_locations"][0]["backlog_penalty_per_week"] = json!(7.0);
            let r = run(&v);
            assert_eq!(all(&r), expected, "{solver}, {delay}");
            let plan = &r.cost_summary.as_ref().unwrap().final_plan;
            assert_eq!(plan.backlog_penalty, 7.0 * expected.0.iter().sum::<f64>(), "{solver}, {delay}");
            assert_eq!(plan.shortage_penalty, 1000.0 * expected.1.iter().sum::<f64>(), "{solver}, {delay}");
            check_costs(&r, &format!("{solver}, {delay}"));
            assert!(r.root_causes.iter().any(|c| c.issue_type == "shortage"), "{solver}");
        }
    }
}

#[test]
fn backlog_penalty_per_item_decides_who_waits() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        v["facts"].as_array_mut().unwrap()[..8].iter_mut().for_each(|f| {
            f["sales_qty"] = json!(if f["week_start"] == W[0] { 80.0 } else { 10.0 });
        });
        v["backorder_skus"] = json!(["A", "B"]);
        v["item_locations"].as_array_mut().unwrap().extend([
            json!({"location": "P", "sku": "A", "backlog_penalty_per_week": 5.0}),
            json!({"location": "P", "sku": "B", "backlog_penalty_per_week": 90.0})]);
        let r = run(&v);
        assert_eq!((weekly(&r, "A", |r| r.backlog_qty)[0], weekly(&r, "B", |r| r.backlog_qty)[0]), (60.0, 0.0), "{solver}");
        check_costs(&r, solver);
    }
}

#[test]
fn the_plan_stays_near_the_previous_one() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        v["facts"].as_array_mut().unwrap()[..8].iter_mut().for_each(|f| f["production_qty"] = json!(30));
        v["plan_change_limits"] = json!([
            {"type": "production", "to_week": 2, "max_change_pct": 10.0},
            {"type": "production", "from_week": 3, "max_change_qty": 15.0, "max_change_pct": 10.0}]);
        let made = |r: &OptimizeResponsePayload, sku: &str| weekly(r, sku, |r| r.production_qty as f64);
        let r = run(&v);
        // Demand of 80 cannot be followed: the rest is a shortage.
        for sku in ["A", "B"] {
            assert_eq!(made(&r, sku), [33.0, 33.0, 45.0, 45.0], "{solver}");
        }
        assert!(r.root_causes.iter().any(|c| c.factors.iter().any(|f| f.category == "quantity_limit")), "{solver}");
        // Demand is gone: production goes down only as far as allowed.
        v["facts"].as_array_mut().unwrap().iter_mut().for_each(|f| f["sales_qty"] = json!(0.0));
        let r = run(&v);
        assert_eq!(made(&r, "A"), [27.0, 27.0, 15.0, 15.0], "{solver}");
        assert!(!r.warnings.iter().any(|w| w.code == "limit_not_met"), "{solver}: {:?}", r.warnings);
        // The line is down: the minimum cannot be kept, and the plan says so.
        v["capacity_overrides"] = json!([{"location": "P", "line_id": "L", "week_start": W[0], "max_capacity": 0.0}]);
        let r = run(&v);
        assert_eq!(made(&r, "A"), [0.0, 27.0, 15.0, 15.0], "{solver}");
        assert!(r.warnings.iter().any(|w| w.code == "limit_not_met" && w.week.as_deref() == Some(W[0])), "{solver}");
        assert!(r.cost_summary.unwrap().final_plan.plan_stability_penalty > 0.0);
    }
}

#[test]
fn purchases_and_arrivals_stay_near_the_previous_plan() {
    for solver in all_solvers() {
        let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        v["config"]["solver"] = json!(solver);
        let free = run(&v);
        let get = |r: &OptimizeResponsePayload, loc: &str, f: fn(&SkuPsiDetailRow) -> f64| -> Vec<f64> {
            r.sku_psi_details.iter().filter(|r| r.location == loc && r.can_replenish != r.can_procure).map(f).collect()
        };
        // The free plan of a slightly different demand is the previous plan.
        v["facts"] = serde_json::to_value(&free.facts).unwrap();
        v["facts"].as_array_mut().unwrap().iter_mut().for_each(|f| {
            f["sales_qty"] = json!(f["sales_qty"].as_f64().unwrap() * 0.5);
        });
        v["plan_change_limits"] = json!([
            {"type": "replenishment", "location": "DC-EAST", "max_change_qty": 5.0},
            {"type": "procurement", "max_change_qty": 8.0}]);
        let near = run(&v);
        for (loc, f, room) in [
            ("DC-EAST", (|r| r.transport_in_qty as f64) as fn(&SkuPsiDetailRow) -> f64, 5.0),
            ("PLANT-A", |r| r.order_release_qty as f64, 8.0)]
        {
            let (a, b) = (get(&free, loc, f), get(&near, loc, f));
            assert!(a.iter().any(|&q| q > room) && a.len() == b.len());
            assert!(a.iter().zip(&b).all(|(a, b)| (a - b).abs() <= room + 1e-6), "{solver} {loc}: {a:?} -> {b:?}");
        }
        v.as_object_mut().unwrap().remove("plan_change_limits");
        let far = get(&run(&v), "DC-EAST", |r| r.transport_in_qty as f64);
        assert!(get(&free, "DC-EAST", |r| r.transport_in_qty as f64).iter().zip(&far).any(|(a, b)| (a - b).abs() > 5.0));
    }
}

#[test]
fn a_low_penalty_is_named_as_the_cause() {
    for solver in all_solvers() {
        let mut v = shared_line(solver);
        v["lines"][0]["max_capacity"] = json!(1000.0);
        v["item_locations"].as_array_mut().unwrap().push(json!({"location": "P", "sku": "A", "shortage_penalty": 0.5}));
        let r = run(&v);
        assert_eq!(weekly(&r, "A", |r| r.shortage_qty), [80.0; 4], "{solver}");
        assert_eq!(weekly(&r, "B", |r| r.shortage_qty), [0.0; 4], "{solver}");
        let c = &r.root_causes[0];
        assert!(c.factors.iter().any(|f| f.category == "cost_tradeoff") && c.primary_cause.contains("費用要因"), "{solver}: {c:?}");
        let action = &c.actions[0];
        assert_eq!(action.action_type, "increase_shortage_penalty");
        // Following the advice removes the shortage.
        v["item_locations"][1]["shortage_penalty"] = json!(action.new_value);
        assert_eq!(weekly(&run(&v), "A", |r| r.shortage_qty), [0.0; 4], "{solver}");

        // A full line is not a cost problem, a maximum lot is a limit.
        let r = run(&shared_line(solver));
        assert!(!r.root_causes.iter().any(|c| c.factors.iter().any(|f| f.category == "cost_tradeoff")), "{solver}");
        let mut v = shared_line(solver);
        v["lines"][0]["max_capacity"] = json!(1000.0);
        v["item_locations"].as_array_mut().unwrap().push(json!({"location": "P", "sku": "A", "max_production_qty": 50}));
        let r = run(&v);
        assert!(r.root_causes.iter().all(|c| c.sku == "A" && c.factors.iter().any(|f| f.category == "quantity_limit")), "{solver}");
        assert_eq!(r.root_causes.len(), 4, "{solver}");
    }
}

#[test]
fn a_cheaper_slower_route_is_pointed_out() {
    let mut facts = Vec::new();
    for w in W {
        for (location, sold) in [("D", 10.0), ("S1", 0.0), ("S2", 0.0)] {
            facts.push(json!({"location": location, "sku": "A", "week_start": w, "sales_qty": sold, "safety_stock_weeks": 0.0}));
        }
    }
    let mut v = json!({"facts": facts,
        "item_locations": [{"location": "S1", "sku": "A", "can_procure": true, "procurement_unit_cost": 5.0},
                           {"location": "S2", "sku": "A", "can_procure": true, "procurement_unit_cost": 5.0}],
        "transport_routes": [
            {"from_location": "S1", "to_location": "D", "sku": "A", "transport_lt": 0, "transport_cost_per_unit": 9.0},
            {"from_location": "S2", "to_location": "D", "sku": "A", "transport_lt": 1, "transport_cost_per_unit": 1.0}]});
    let told = |v: &Value| run(v).warnings.iter().any(|w| w.code == "cheaper_route_not_used");
    assert!(told(&v));
    v["config"] = json!({"dynamic_sourcing": true});
    assert!(!told(&v));
    v["config"] = json!({"legacy_openscm_parity": true});
    assert!(!told(&v));
    // The goods cost more at the second source than the route saves.
    v["config"] = json!({});
    v["item_locations"][1]["procurement_unit_cost"] = json!(20.0);
    assert!(!told(&v));
}

#[test]
fn unusable_settings_are_rejected() {
    let bad = |f: &dyn Fn(&mut Value)| {
        let mut v = shared_line("lp");
        v["demand_classes"] = json!([{"demand_class": "ORDER"}]);
        details(&mut v, "ORDER", "A", 10.0);
        assert!(try_run(&v).is_ok());
        f(&mut v);
        try_run(&v).expect_err("must be rejected")
    };
    assert!(bad(&|v| v["demand_details"][0]["qty"] = json!(81.0)).contains("超えて"));
    assert!(bad(&|v| v["demand_details"][0]["demand_class"] = json!("X")).contains("demand_classes"));
    assert!(bad(&|v| v["demand_details"][0]["week_start"] = json!("2030-01-07")).contains("facts"));
    assert!(bad(&|v| v["demand_classes"][0]["above_qty"] = json!(5.0)).contains("above_qty"));
    assert!(bad(&|v| v["config"]["demand_priority"] = json!("strict")).contains("priority"));
    assert!(bad(&|v| v["config"]["legacy_openscm_parity"] = json!(true)).contains("legacy"));
    assert!(bad(&|v| v["item_locations"][0]["max_delay_weeks"] = json!(1)).contains("backorder_skus"));
    assert!(bad(&|v| v["plan_change_limits"] = json!([{"type": "production"}])).contains("max_change"));
    assert!(bad(&|v| v["plan_change_limits"] = json!([{"type": "production", "from_week": 0, "max_change_qty": 1.0}])).contains("from_week"));
}

/// Small deterministic generator, so that a failing case can be repeated.
struct Rng(u64);

impl Rng {
    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.below(100) < percent
    }
}

/// Two items made on one line from one scarce material and shipped to two warehouses that sell them.
fn random_network(rng: &mut Rng, solver: &str) -> Value {
    let mut facts = Vec::new();
    let mut items = vec![json!({"location": "P", "sku": "M", "can_procure": true, "procurement_lt_weeks": rng.below(2),
        "weekly_procurement_capacity": 60 + rng.below(200)})];
    let mut routes = Vec::new();
    let mut order = Vec::new();
    for w in W {
        facts.push(json!({"location": "P", "sku": "M", "week_start": w, "safety_stock_weeks": 0.0}));
    }
    for sku in ["A", "B"] {
        for w in W {
            facts.push(json!({"location": "P", "sku": sku, "week_start": w, "safety_stock_weeks": 0.0}));
        }
        if rng.chance(30) {
            items.push(json!({"location": "P", "sku": sku, "production_lot_size": 5}));
        }
        for d in ["D1", "D2"] {
            routes.push(json!({"from_location": "P", "to_location": d, "sku": sku, "transport_lt": rng.below(2),
                "transport_cost_per_unit": 1 + rng.below(5)}));
            items.push(json!({"location": d, "sku": sku, "can_procure": false, "shortage_penalty": 200 + 100 * rng.below(20)}));
            for w in W {
                let (orders, forecast) = (rng.below(40), rng.below(60));
                facts.push(json!({"location": d, "sku": sku, "week_start": w, "sales_qty": orders + forecast,
                    "safety_stock_weeks": if rng.chance(30) { 1.0 } else { 0.0 }}));
                order.push(json!({"location": d, "sku": sku, "week_start": w, "demand_class": "ORDER", "qty": orders}));
            }
        }
    }
    let mut v = json!({
        "config": {"solver": solver, "demand_priority": "strict", "milp_relative_gap": 0.0},
        "facts": facts, "item_locations": items, "transport_routes": routes,
        "init_inventory": [{"location": "D1", "sku": "A", "qty": rng.below(60)}, {"location": "P", "sku": "M", "qty": rng.below(100)}],
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 60 + rng.below(150)}],
        "bom": [{"target_location": "P", "parent_sku": "A", "child_sku": "M", "quantity": 1.0, "line_id": "L"},
                {"target_location": "P", "parent_sku": "B", "child_sku": "M", "quantity": 1 + rng.below(2), "line_id": "L"}],
        "demand_classes": [{"demand_class": "ORDER", "priority": 1, "shortage_penalty_factor": 2.0}],
        "demand_details": order
    });
    if rng.chance(50) {
        v["backorder_skus"] = json!(["A"]);
        let delay = rng.below(3);
        for i in v["item_locations"].as_array_mut().unwrap().iter_mut().filter(|i| i["sku"] == "A") {
            i["max_delay_weeks"] = json!(delay);
        }
    }
    v
}

/// Demand of lower priority never takes supply away from orders: they are served as well as if they were
/// the only demand, up to rounding. `DEMAND_CASES` runs more cases.
#[test]
fn lower_classes_never_displace_orders() {
    let cases: u64 = std::env::var("DEMAND_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    for case in 0..cases {
        let solvers = all_solvers();
        let solver = solvers[case as usize % solvers.len()];
        let v = random_network(&mut Rng(case * 7919 + 1), solver);
        let r = run(&v);
        for d in &r.demand_fulfillment {
            assert!([d.demand_qty, d.delivered_qty, d.shortage_qty, d.lost_qty].iter().all(|&q| q >= 0.0), "case {case}: {d:?}");
        }
        // The classes add up to the item's totals, and nothing is delivered that was not there.
        for psi in r.sku_psi_details.iter().filter(|p| p.location.starts_with('D')) {
            let of = |f: fn(&scm_lp_optimizer::schema::DemandFulfillmentRow) -> f64| -> f64 {
                r.demand_fulfillment.iter()
                    .filter(|d| (&d.location, &d.sku, &d.week_start) == (&psi.location, &psi.sku, &psi.week_start)).map(f).sum()
            };
            assert!((of(|d| d.shortage_qty) - psi.shortage_qty).abs() < 0.05, "case {case}: {psi:?}");
            assert!((of(|d| d.lost_qty) - psi.lost_qty).abs() < 0.05, "case {case}: {psi:?}");
            let out = psi.opening_inv + psi.transport_in_qty as f64 - psi.ending_inv;
            assert!((of(|d| d.delivered_qty) - out).abs() < 0.05, "case {case}: {psi:?}");
        }
        let mut alone = v.clone();
        let orders: Vec<Value> = v["demand_details"].as_array().unwrap().clone();
        for f in alone["facts"].as_array_mut().unwrap() {
            let own = orders.iter().find(|o| ["location", "sku", "week_start"].iter().all(|k| o[*k] == f[*k]));
            f["sales_qty"] = own.map_or(json!(0.0), |o| o["qty"].clone());
        }
        let missed = |r: &OptimizeResponsePayload| -> f64 {
            r.demand_fulfillment.iter().filter(|d| d.demand_class == "ORDER").map(|d| {
                // Penalty cost of what is late or not delivered.
                let waits = v["backorder_skus"].is_array() && d.sku == "A";
                let last = d.week_start == W[3] || !waits;
                let i = v["item_locations"].as_array().unwrap().iter()
                    .find(|i| i["location"] == json!(d.location) && i["sku"] == json!(d.sku)).unwrap();
                i["shortage_penalty"].as_f64().unwrap() * (d.lost_qty + if last { d.shortage_qty } else { 0.0 })
                    + if waits { 50.0 * d.shortage_qty } else { 0.0 }
            }).sum()
        };
        let (with, without) = (missed(&r), missed(&run(&alone)));
        // Rounding costs a few units, or a lot of 5, over the 16 shipments.
        let slack = 2100.0 * 8.0;
        if std::env::var("DEMAND_SHOW").is_ok() {
            println!("{case} {solver} {}", (with - without) / 2100.0);
            if with > without + slack {
                println!("{}", serde_json::to_string(&v).unwrap());
            }
        }
        assert!(with <= without + slack, "case {case} ({solver}): {with} instead of {without}");
    }
}
