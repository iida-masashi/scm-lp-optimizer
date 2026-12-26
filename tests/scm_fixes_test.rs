//! Regression tests for SCM/MRP fixes on a two-plant -> one-DC network:
//! PL-A -> DC (LT 1, cost 5) and PL-B -> DC (LT 2, cost 1), no quota, both plants hold 1000 units,
//! DC sells 100 in weeks 3 and 4. The single-source rule picks PL-A (shortest lead time).

use crate::common;
use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload};
use serde_json::json;

const WEEKS: [&str; 4] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26"];

fn request(solver: &str, legacy: bool) -> OptimizeRequestPayload {
    let mut facts = Vec::new();
    for loc in ["PL-A", "PL-B", "DC"] {
        for (t, w) in WEEKS.iter().enumerate() {
            let sales = if loc == "DC" && t >= 2 { 100.0 } else { 0.0 };
            facts.push(json!({"location": loc, "sku": "FG", "week_start": w, "sales_qty": sales}));
        }
    }
    serde_json::from_value(json!({
        "config": {"solver": solver, "legacy_openscm_parity": legacy},
        "facts": facts,
        "init_inventory": [
            {"location": "PL-A", "sku": "FG", "qty": 1000.0},
            {"location": "PL-B", "sku": "FG", "qty": 1000.0}
        ],
        "transport_routes": [
            {"from_location": "PL-A", "to_location": "DC", "sku": "FG", "transport_lt": 1, "transport_cost_per_unit": 5.0},
            {"from_location": "PL-B", "to_location": "DC", "sku": "FG", "transport_lt": 2, "transport_cost_per_unit": 1.0}
        ]
    }))
    .unwrap()
}

/// Solvers available in this build (`highs` needs the `highs` feature).
fn solvers() -> Vec<&'static str> {
    if cfg!(feature = "highs") {
        vec!["lp", "highs"]
    } else {
        vec!["lp"]
    }
}

fn run(solver: &str, legacy: bool) -> OptimizeResponsePayload {
    run_optimization(&request(solver, legacy)).unwrap()
}

fn shipped_from(resp: &OptimizeResponsePayload, from: &str) -> i64 {
    resp.transport_flows.iter().filter(|f| f.from_location == from).map(|f| f.qty).sum()
}

fn dc_ending(resp: &OptimizeResponsePayload) -> f64 {
    resp.sku_psi_details
        .iter()
        .find(|r| r.location == "DC" && r.week_start == WEEKS[3])
        .unwrap()
        .ending_inv
}

/// transport_flows must report the route the plan actually uses, consistent with the PSI.
#[test]
fn transport_flows_follow_the_planned_route() {
    for solver in solvers() {
        let resp = run(solver, false);
        assert_eq!(shipped_from(&resp, "PL-B"), 0, "{solver}: PL-B never ships");
        let dc_in: i64 = resp
            .sku_psi_details
            .iter()
            .filter(|r| r.location == "DC")
            .map(|r| r.transport_in_qty)
            .sum();
        assert_eq!(shipped_from(&resp, "PL-A"), dc_in, "{solver}: flows equal DC arrivals");
    }
}

/// Interior-point noise on a purchase column must not be rounded up to a whole unit.
#[test]
fn solver_noise_is_not_rounded_up_to_a_purchase() {
    let resp = run("lp", false);
    let released: i64 = resp.sku_psi_details.iter().map(|r| r.order_release_qty).sum();
    assert_eq!(released, 0, "nothing needs to be bought");
}

/// Terminal inventory is valued only up to the safety-stock target, so the plan does not push
/// surplus stock downstream at the end of the horizon (no safety stock here -> no credit).
#[test]
fn terminal_value_does_not_push_stock_downstream() {
    for solver in solvers() {
        let resp = run(solver, false);
        assert!(dc_ending(&resp) <= 5.0, "{solver}: DC ends with {}", dc_ending(&resp));
    }
}

/// `legacy_openscm_parity` keeps the openSCM valuation (credit on all ending stock).
#[test]
fn legacy_mode_keeps_openscm_terminal_valuation() {
    let resp = run("lp", true);
    assert!(dc_ending(&resp) > 500.0, "DC ends with {}", dc_ending(&resp));
}

/// Solver noise in the LP inventory must not make the supply clip cut a whole lot: with the
/// sample line squeezed to 100 units/week, every week from week 2 still receives the planned 100.
#[test]
fn supply_clip_ignores_solver_noise() {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    let mut v: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    for l in v["lines"].as_array_mut().unwrap() {
        l["max_capacity"] = json!(100.0);
        l["available_hours_per_week"] = json!(50.0);
    }
    let resp = run_optimization(&serde_json::from_value(v).unwrap()).unwrap();
    let arrivals: Vec<i64> = resp
        .sku_psi_details
        .iter()
        .filter(|r| r.location == "DC-EAST")
        .map(|r| r.transport_in_qty)
        .collect();
    assert_eq!(arrivals, vec![0, 100, 100, 100]);
}

/// Dynamic sourcing: the LP sources the DC from the cheaper PL-B (not the single-source winner
/// PL-A) and buys the rest at PL-B. Every source's PSI must show what it ships (matching
/// transport_flows), and clipping must not cause a shortage the LP does not have.
#[test]
fn dynamic_sourcing_psi_shows_every_source() {
    for solver in solvers() {
        let mut req = request(solver, false);
        req.config.dynamic_sourcing = true;
        for inv in req.init_inventory.iter_mut() {
            inv.qty = 150.0;
        }
        let resp = run_optimization(&req).unwrap();
        let psi_out = |loc: &str| -> f64 {
            resp.sku_psi_details.iter().filter(|r| r.location == loc).map(|r| r.transport_out_qty).sum()
        };
        let dc_in: i64 =
            resp.sku_psi_details.iter().filter(|r| r.location == "DC").map(|r| r.transport_in_qty).sum();
        assert!(psi_out("PL-B") > 0.0, "{solver}: PL-B ships under dynamic sourcing");
        assert_eq!(psi_out("PL-A") + psi_out("PL-B"), dc_in as f64, "{solver}: outbound = DC inbound");
        for loc in ["PL-A", "PL-B"] {
            assert_eq!(psi_out(loc), shipped_from(&resp, loc) as f64, "{solver}: {loc} PSI = flows");
        }
        let shortage: f64 = resp.sku_psi_details.iter().map(|r| r.shortage_qty).sum();
        assert_eq!(shortage, 0.0, "{solver}: no shortage");
    }
}

/// What an alternate line makes counts there, with its efficiency, and not on the primary line.
#[test]
fn utilization_follows_the_line_that_makes_the_item() {
    for solver in common::all_solvers() {
        for rate in [json!(null), json!(2.0)] {
            let facts = [("RAW", [0.0; 2]), ("A", [130.0, 90.0]), ("B", [10.0; 2])].map(|(sku, sales)| common::facts("P", sku, &sales)).concat();
            let r = common::run(&json!({
                "config": {"solver": solver},
                "facts": facts,
                "lines": [{"location": "P", "line_id": "L1", "max_capacity": 100.0, "available_hours_per_week": 50.0},
                          {"location": "P", "line_id": "L2", "max_capacity": 100.0, "available_hours_per_week": 50.0}],
                "bom": [{"target_location": "P", "parent_sku": "A", "child_sku": "RAW", "quantity": 1.0, "line_id": "L1", "rate_per_hour": rate},
                        {"target_location": "P", "parent_sku": "B", "child_sku": "RAW", "quantity": 1.0, "line_id": "L2", "rate_per_hour": rate}],
                "line_eligibility": [{"location": "P", "sku": "A", "line_id": "L2", "efficiency_rate": 0.5}]
            }));
            let line = |id: &str| r.line_utilizations.iter().filter(|u| u.line_id == id).collect::<Vec<_>>();
            let (l1, l2) = (line("L1"), line("L2"));
            let case = format!("{solver} {rate}: {:?}", r.line_utilizations);
            // Week 1: 30 of the 130 go to L2, which needs twice the time, on top of the 10 of B.
            assert_eq!((l1[0].used_quantity, l2[0].used_quantity), (100, 40), "{case}");
            assert!((l1[0].utilization_pct - 100.0).abs() < 0.1 && (l2[0].utilization_pct - 70.0).abs() < 0.1, "{case}");
            let moved: Vec<_> = l2[0].sku_breakdown.iter().filter(|b| b.alternate).map(|b| (b.sku.as_str(), b.production_qty)).collect();
            assert_eq!(moved, [("A", 30)], "{case}");
            // Week 2 fits the primary line.
            assert_eq!((l1[1].used_quantity, l2[1].used_quantity), (90, 10), "{case}");
            assert!(l2[1].sku_breakdown.iter().all(|b| !b.alternate), "{case}");
            assert!(!l2[1].is_bottleneck, "{case}");
        }
    }
}
