//! `cost_summary`: total cost and its breakdown, for the solver's solution and the final plan.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{CostBreakdown, CostSummary, OptimizeRequestPayload, OptimizeResponsePayload};
use serde_json::{json, Value};

fn all_solvers() -> Vec<&'static str> {
    if cfg!(feature = "highs") { vec!["lp", "highs", "milp"] } else { vec!["lp"] }
}

fn sample() -> Value {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn run(v: &Value) -> OptimizeResponsePayload {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).unwrap();
    run_optimization(&req).unwrap()
}

fn summary(resp: &OptimizeResponsePayload) -> &CostSummary {
    resp.cost_summary.as_ref().expect("cost_summary")
}

fn assert_adds_up(b: &CostBreakdown, ctx: &str) {
    let operating = b.production + b.alternate_line + b.setup + b.procurement + b.transport + b.holding;
    let penalty = b.shortage_penalty + b.backlog_penalty + b.safety_stock_penalty + b.plan_stability_penalty;
    assert!((b.operating_total - operating).abs() < 0.006, "{ctx}: operating {b:?}");
    assert!((b.penalty_total - penalty).abs() < 0.006, "{ctx}: penalty {b:?}");
    assert!((b.total - (operating + penalty + b.terminal_inventory_credit)).abs() < 0.006, "{ctx}: total {b:?}");
}

fn close(a: f64, b: f64, ctx: &str) {
    assert!((a - b).abs() < 0.02 + 1e-6 * b.abs(), "{ctx}: {a} != {b}");
}

/// Sum of `f` over the PSI rows of a location / SKU.
fn psi(resp: &OptimizeResponsePayload, loc: &str, sku: &str, f: impl Fn(&scm_lp_optimizer::schema::SkuPsiDetailRow) -> f64) -> f64 {
    resp.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == sku).map(f).sum()
}

/// Every plan cost is quantity x unit cost, recomputed here from the reported plan and the masters
/// (value-added production cost: FG 3.0 less 1 RAW at 1.0 per unit = 2.0 with the sample's BOM).
#[test]
fn final_plan_costs_match_the_reported_plan() {
    for solver in all_solvers() {
        let mut v = sample();
        v["config"]["solver"] = json!(solver);
        v["config"]["holding_cost"] = json!(1.5);
        v["locations"] = json!([]);
        v["transport_routes"][0]["transport_cost_per_unit"] = json!(0.5);
        v["bom"][0]["quantity"] = json!(1.0);
        v["bom"][0]["yield_rate"] = json!(1.0);
        v["bom"][0]["scrap_rate"] = json!(0.0);
        v["item_locations"][1]["setup_cost"] = json!(7.0);
        let resp = run(&v);
        let s = summary(&resp);
        assert_eq!(s.objective, "cost");
        let b = &s.final_plan;
        assert_adds_up(b, solver);
        assert_adds_up(&s.solver_solution, solver);

        let prod = psi(&resp, "PLANT-A", "FG-1", |r| r.production_qty as f64);
        assert!(prod > 0.0);
        close(b.production, 2.0 * prod, solver);
        let runs = resp.sku_psi_details.iter().filter(|r| r.production_qty > 0).count();
        close(b.setup, 7.0 * runs as f64, solver);
        close(b.procurement, psi(&resp, "PLANT-A", "RAW-1", |r| r.order_release_qty as f64), solver);
        close(b.transport, resp.transport_flows.iter().map(|f| f.total_cost).sum(), solver);
        close(b.holding, 1.5 * resp.sku_psi_details.iter().map(|r| r.ending_inv).sum::<f64>(), solver);
        assert_eq!(b.shortage_penalty, 0.0, "{solver}");
        assert!(b.terminal_inventory_credit <= 0.0, "{solver}");
    }
}

/// Unmet demand is charged at the shortage penalty.
#[test]
fn shortages_are_charged() {
    for solver in all_solvers() {
        let mut v = sample();
        v["config"]["solver"] = json!(solver);
        v["lines"][0]["available_hours_per_week"] = json!(20.0);
        let resp = run(&v);
        // Lost sales = demand less what left stock.
        let dc: Vec<_> = resp.sku_psi_details.iter().filter(|r| r.location == "DC-EAST").collect();
        let served = dc[0].opening_inv + dc.iter().map(|r| r.transport_in_qty as f64).sum::<f64>()
            - dc.last().unwrap().ending_inv;
        let short = dc.iter().map(|r| r.sales_demand_qty).sum::<f64>() - served;
        assert!(short > 0.0);
        close(resp.sku_psi_details.iter().map(|r| r.shortage_qty).sum(), short, solver);
        let b = &summary(&resp).final_plan;
        close(b.shortage_penalty, 1000.0 * short, solver);
        assert_adds_up(b, solver);
    }
}

/// A backorder SKU pays per open week, plus the shortage penalty for what is still open at the end.
#[test]
fn backlog_is_charged_per_week() {
    for solver in all_solvers() {
        let mut v = sample();
        v["config"]["solver"] = json!(solver);
        v["lines"][0]["available_hours_per_week"] = json!(20.0);
        v["backorder_skus"] = json!(["FG-1"]);
        let resp = run(&v);
        let backlog: Vec<f64> =
            resp.sku_psi_details.iter().filter(|r| r.location == "DC-EAST").map(|r| r.backlog_qty).collect();
        assert!(backlog.iter().sum::<f64>() > 0.0);
        let b = &summary(&resp).final_plan;
        close(b.backlog_penalty, 50.0 * backlog.iter().sum::<f64>(), solver);
        close(b.shortage_penalty, 1000.0 * backlog.last().unwrap(), solver);
    }
}

/// Per-route costs: with dynamic sourcing and with a quota the transport cost follows the flows.
#[test]
fn transport_cost_follows_the_routes_used() {
    for solver in all_solvers() {
        for quota in [None, Some(50.0)] {
            let mut v = sample();
            v["config"]["solver"] = json!(solver);
            v["config"]["dynamic_sourcing"] = json!(quota.is_none());
            for (table, field) in [("facts", "location"), ("lines", "location"), ("item_locations", "location"), ("bom", "target_location")] {
                let mut copies: Vec<Value> =
                    v[table].as_array().unwrap().iter().filter(|r| r[field] == "PLANT-A").cloned().collect();
                copies.iter_mut().for_each(|r| r[field] = json!("PLANT-B"));
                v[table].as_array_mut().unwrap().extend(copies);
            }
            for l in v["lines"].as_array_mut().unwrap() {
                l["available_hours_per_week"] = json!(30.0);
            }
            v["transport_routes"] = json!([("PLANT-A", 0.5, 20), ("PLANT-B", 0.9, 7)].map(|(from, cost, lot)| json!({
                "from_location": from, "to_location": "DC-EAST", "sku": "FG-1", "transport_lt": 1,
                "transport_cost_per_unit": cost, "shipping_lot_size": lot, "quota_pct": quota})));
            let resp = run(&v);
            let used: Vec<i64> = ["PLANT-A", "PLANT-B"]
                .map(|p| resp.transport_flows.iter().filter(|f| f.from_location == p).map(|f| f.qty).sum())
                .to_vec();
            assert!(used.iter().all(|&q| q > 0), "{solver} {quota:?}: {used:?}");
            let b = &summary(&resp).final_plan;
            close(b.transport, 0.5 * used[0] as f64 + 0.9 * used[1] as f64, &format!("{solver} {quota:?}"));
        }
    }
}

/// The MILP solution already is an integer plan, so both views cost the same.
#[test]
fn milp_solution_and_final_plan_cost_the_same() {
    if !cfg!(feature = "highs") {
        return;
    }
    let mut v = sample();
    v["config"]["solver"] = json!("milp");
    v["item_locations"][1]["setup_cost"] = json!(7.0);
    v["config"]["plan_stability_lambda"] = json!(0.25);
    let resp = run(&v);
    let s = summary(&resp);
    assert!(s.final_plan.setup > 0.0 && s.final_plan.plan_stability_penalty > 0.0, "{s:?}");
    close(s.solver_solution.total, s.final_plan.total, "total");
}

/// Both views are also filled in profit maximization and in `legacy_openscm_parity` mode.
#[test]
fn profit_mode_and_legacy_mode_are_reported() {
    for (profit, legacy) in [(true, false), (false, true), (true, true)] {
        let mut v = sample();
        v["config"]["profit_maximization"] = json!(profit);
        v["config"]["legacy_openscm_parity"] = json!(legacy);
        let resp = run(&v);
        let s = summary(&resp);
        assert_eq!(s.objective, if profit { "profit" } else { "cost" });
        assert_adds_up(&s.solver_solution, "solver");
        assert_adds_up(&s.final_plan, "plan");
    }
}

/// Clients may send back a response that predates `cost_summary` (`POST /ask`).
#[test]
fn responses_without_a_cost_summary_still_parse() {
    let mut j = serde_json::to_value(run(&sample())).unwrap();
    j.as_object_mut().unwrap().remove("cost_summary");
    let resp: OptimizeResponsePayload = serde_json::from_value(j).unwrap();
    assert!(resp.cost_summary.is_none());
}
