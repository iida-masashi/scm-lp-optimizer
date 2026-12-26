//! Production rates, yields and lead times that change over time.

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

const W: [&str; 6] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26", "2026-02-02", "2026-02-09"];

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

fn rows(loc: &str, sku: &str, sold: f64) -> Vec<Value> {
    W.iter()
        .map(|w| json!({"location": loc, "sku": sku, "week_start": w, "sales_qty": sold, "safety_stock_weeks": 0.0}))
        .collect()
}

/// `P` makes `X` from the bought material `M` (10 per hour, 10 hours a week) and ships it to `DC`.
fn chain(solver: &str, sold: f64) -> Value {
    let facts: Vec<Value> = [rows("DC", "X", sold), rows("P", "X", 0.0), rows("P", "M", 0.0)].concat();
    json!({
        "config": {"solver": solver},
        "facts": facts,
        "transport_routes": [{"from_location": "P", "to_location": "DC", "sku": "X", "transport_lt": 0, "transport_cost_per_unit": 1.0}],
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 1000.0, "available_hours_per_week": 10.0}],
        "bom": [{"target_location": "P", "parent_sku": "X", "child_sku": "M", "quantity": 2.0, "line_id": "L", "rate_per_hour": 10.0}],
        "item_locations": [{"location": "P", "sku": "M", "can_procure": true, "procurement_lt_weeks": 0},
                           {"location": "P", "sku": "X", "can_procure": false}, {"location": "DC", "sku": "X", "can_procure": false}]
    })
}

fn of<T>(r: &OptimizeResponsePayload, loc: &str, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> T) -> Vec<T> {
    r.sku_psi_details.iter().filter(|d| d.location == loc && d.sku == sku).map(f).collect()
}

fn check_balance(r: &OptimizeResponsePayload, what: &str) {
    for d in &r.sku_psi_details {
        assert!(d.ending_inv >= -1e-6, "{what}: {d:?}");
    }
}

#[test]
fn rate_and_yield_follow_the_valid_bom_row() {
    for solver in all_solvers() {
        let mut v = chain(solver, 300.0);
        let row = v["bom"][0].clone();
        let mut later = row.clone();
        v["bom"][0]["valid_to"] = json!(W[1]);
        later["valid_from"] = json!(W[2]);
        later["rate_per_hour"] = json!(8.0);
        later["yield_rate"] = json!(0.5);
        v["bom"].as_array_mut().unwrap().push(later);
        let r = run(&v);
        assert_eq!(of(&r, "P", "X", |d| d.production_qty), [100, 100, 40, 40, 40, 40], "{solver}: 10 h at 10/h, then at 4 good units/h");
        assert_eq!(of(&r, "P", "M", |d| d.bom_demand_qty), [200.0, 200.0, 160.0, 160.0, 160.0, 160.0], "{solver}");
        assert!(r.line_utilizations.iter().all(|u| (u.utilization_pct - 100.0).abs() < 0.1), "{solver}: {:?}", r.line_utilizations);
        check_balance(&r, solver);

        // The same rows without dates: the first one counts, as before.
        let mut undated = v.clone();
        undated["bom"].as_array_mut().unwrap().truncate(1);
        undated["bom"][0]["valid_to"] = Value::Null;
        assert_eq!(of(&run(&undated), "P", "X", |d| d.production_qty), [100; 6], "{solver}");
    }
}

#[test]
fn nothing_is_made_in_weeks_without_a_valid_bom_row() {
    let warned = |r: &OptimizeResponsePayload, code: &str| -> Vec<Option<String>> {
        r.warnings.iter().filter(|w| w.code == code && w.sku.as_deref() == Some("X")).map(|w| w.week.clone()).collect()
    };
    for solver in all_solvers() {
        let mut v = chain(solver, 50.0);
        v["bom"][0]["valid_to"] = json!(W[1]);
        let r = run(&v);
        assert_eq!(of(&r, "P", "X", |d| d.production_qty), [100, 100, 0, 0, 0, 0], "{solver}: full weeks ahead of the end");
        assert_eq!(of(&r, "P", "M", |d| d.bom_demand_qty), [200.0, 200.0, 0.0, 0.0, 0.0, 0.0], "{solver}");
        assert_eq!(of(&r, "DC", "X", |d| d.shortage_qty).iter().sum::<f64>(), 100.0, "{solver}");
        assert_eq!(warned(&r, "bom_not_valid"), [Some(W[2].to_string())], "{solver}");
        check_balance(&r, solver);

        // openSCM goes on without the material.
        let mut legacy = v.clone();
        legacy["config"]["legacy_openscm_parity"] = json!(true);
        let r = run(&legacy);
        assert_eq!(of(&r, "P", "X", |d| d.production_qty), [50; 6], "{solver}");
        assert!(warned(&r, "bom_not_valid").is_empty(), "{solver}");

        // A gap between two rows; the start week counts, and a firm quantity stays.
        v["item_locations"][1]["production_lt"] = json!(1);
        let mut later = v["bom"][0].clone();
        later["valid_from"] = json!(W[3]);
        later["valid_to"] = Value::Null;
        v["bom"].as_array_mut().unwrap().push(later);
        let made = of(&run(&v), "P", "X", |d| d.production_qty);
        assert!(made[3] == 0 && made[2] > 0 && made[4] > 0, "{solver}: {made:?}");
        let firm = v["facts"].as_array_mut().unwrap().iter_mut().find(|f| f["location"] == "P" && f["sku"] == "X" && f["week_start"] == W[3]).unwrap();
        firm["is_fixed"] = json!(true);
        firm["production_qty"] = json!(30);
        let r = run(&v);
        assert_eq!(of(&r, "P", "X", |d| d.production_qty)[3], 30, "{solver}");
        assert_eq!(warned(&r, "firm_production_without_bom"), [Some(W[3].to_string())], "{solver}");

        // Rows that cover every start week together leave no gap.
        v["bom"][1]["valid_from"] = json!(W[2]);
        let r = run(&v);
        assert!(warned(&r, "bom_not_valid").is_empty() && warned(&r, "firm_production_without_bom").is_empty(), "{solver}: {:?}", r.warnings);
    }
}

#[test]
fn blank_bom_dates_set_no_limit() {
    for solver in all_solvers() {
        let mut v = chain(solver, 50.0);
        let undated = run(&v);
        v["bom"][0]["valid_from"] = json!("");
        v["bom"][0]["valid_to"] = json!(" ");
        let r = run(&v);
        assert_eq!(of(&r, "P", "M", |d| d.bom_demand_qty), [100.0; 6], "{solver}");
        assert_eq!(r.sku_psi_details, undated.sku_psi_details, "{solver}");
    }
}

#[test]
fn the_start_week_decides_which_rate_applies() {
    for solver in all_solvers() {
        let mut v = chain(solver, 300.0);
        v["item_locations"][1]["production_lt"] = json!(1);
        let mut later = v["bom"][0].clone();
        v["bom"][0]["valid_to"] = json!(W[1]);
        later["valid_from"] = json!(W[2]);
        later["rate_per_hour"] = json!(5.0);
        v["bom"].as_array_mut().unwrap().push(later);
        let r = run(&v);
        assert_eq!(of(&r, "P", "X", |d| d.production_qty), [0, 100, 100, 50, 50, 50], "{solver}");
    }
}

fn period(kind: &str, loc: &str, sku: &str, from: Option<&str>, weeks: (usize, usize), lt: i64) -> Value {
    json!({"type": kind, "location": loc, "sku": sku, "from_location": from,
           "valid_from": W[weeks.0], "valid_to": W[weeks.1], "lead_time_weeks": lt})
}

#[test]
fn transport_takes_longer_for_a_while() {
    for solver in all_solvers() {
        for dynamic in [false, true] {
            let mut v = chain(solver, 50.0);
            v["config"]["dynamic_sourcing"] = json!(dynamic);
            v["transport_routes"][0]["transport_lt"] = json!(1);
            // Shipments of weeks 3 and 4 take 2 weeks: nothing arrives in week 4.
            v["lead_time_periods"] = json!([period("transport", "DC", "X", Some("P"), (2, 3), 2)]);
            let r = run(&v);
            let what = format!("{solver} dynamic={dynamic}");
            let mut arrivals: Vec<(usize, usize, i64)> = r
                .transport_flows
                .iter()
                .filter(|f| f.qty > 0)
                .map(|f| {
                    let at = |w: &str| W.iter().position(|x| *x == w).unwrap();
                    (at(&f.ship_week), at(&f.arrival_week), f.transport_lt)
                })
                .collect();
            arrivals.sort();
            assert_eq!(arrivals, [(0, 1, 1), (1, 2, 1), (2, 4, 2), (4, 5, 1)], "{what}: weeks 4 and 5 both arrive in week 6");
            let short: Vec<f64> = of(&r, "DC", "X", |d| d.shortage_qty);
            assert_eq!(short, [50.0, 0.0, 0.0, 0.0, 0.0, 0.0], "{what}: stock is built up for week 4");
            assert_eq!(of(&r, "P", "X", |d| d.transport_out_qty), [50.0, 100.0, 50.0, 0.0, 50.0, 0.0], "{what}");
            check_balance(&r, &what);
        }
    }
}

#[test]
fn production_and_purchase_lead_times_change() {
    for solver in all_solvers() {
        let mut v = chain(solver, 50.0);
        v["lead_time_periods"] = json!([period("production", "P", "X", None, (0, 2), 1), period("procurement", "P", "M", None, (3, 5), 1)]);
        let r = run(&v);
        let made = of(&r, "P", "X", |d| d.production_qty);
        assert_eq!(made[0], 0, "{solver}: what starts in week 1 is ready in week 2");
        // Material is used in the start week; production started in week 3 and week 4 is ready in week 4.
        let used = of(&r, "P", "M", |d| d.bom_demand_qty);
        assert_eq!(used[2], 0.0, "{solver}: the later start is used: {used:?}");
        assert_eq!(used[0], 2.0 * made[1] as f64, "{solver}");
        assert_eq!(used[3], 2.0 * made[3] as f64, "{solver}");
        // Orders from week 4 on arrive a week later, so week 4 is ordered in week 3... and nothing arrives then.
        let (ordered, arrived) = (of(&r, "P", "M", |d| d.order_release_qty), of(&r, "P", "M", |d| d.procurement_in_qty));
        assert_eq!(arrived[3], 0, "{solver}: {arrived:?}");
        assert_eq!(arrived[4], ordered[3], "{solver}");
        assert_eq!(arrived[2], ordered[2], "{solver}");
        assert_eq!(of(&r, "DC", "X", |d| d.shortage_qty), [50.0, 0.0, 0.0, 0.0, 0.0, 0.0], "{solver}");
        check_balance(&r, solver);
    }
}

#[test]
fn firm_quantities_stay_in_weeks_without_a_start() {
    for solver in all_solvers() {
        let mut v = chain(solver, 50.0);
        v["transport_routes"][0]["transport_lt"] = json!(1);
        v["lead_time_periods"] = json!([period("transport", "DC", "X", Some("P"), (2, 3), 2), period("procurement", "P", "M", None, (0, 5), 1)]);
        v["facts"][3]["replenishment_qty"] = json!(30);
        v["facts"][3]["is_fixed"] = json!(true);
        let r = run(&v);
        assert_eq!(of(&r, "DC", "X", |d| d.transport_in_qty)[3], 30, "{solver}");
        check_balance(&r, solver);
        let sent: f64 = of(&r, "P", "X", |d| d.transport_out_qty).iter().sum();
        let got: i64 = of(&r, "DC", "X", |d| d.transport_in_qty).iter().sum();
        assert!((sent - got as f64).abs() < 1e-6, "{solver}: {sent} {got}");
    }
}

#[test]
fn a_period_over_the_whole_horizon_equals_the_master_value() {
    for solver in all_solvers() {
        let mut master = chain(solver, 70.0);
        master["transport_routes"][0]["transport_lt"] = json!(2);
        master["item_locations"][0]["procurement_lt_weeks"] = json!(1);
        master["item_locations"][1]["production_lt"] = json!(1);
        let mut dated = chain(solver, 70.0);
        dated["lead_time_periods"] = json!([
            {"type": "transport", "location": "DC", "sku": "X", "from_location": "P", "lead_time_weeks": 2},
            {"type": "production", "location": "P", "sku": "X", "lead_time_weeks": 1},
            {"type": "procurement", "location": "P", "sku": "M", "lead_time_weeks": 1}]);
        let (a, b) = (run(&master), run(&dated));
        assert_eq!(a.sku_psi_details, b.sku_psi_details, "{solver}");
        assert_eq!(a.transport_flows, b.transport_flows, "{solver}");
    }
}

#[test]
fn unusable_rows_are_rejected_or_reported() {
    let mut v = chain("lp", 50.0);
    v["lead_time_periods"] = json!([{"type": "transport", "location": "DC", "sku": "X", "lead_time_weeks": 1}]);
    assert!(try_run(&v).unwrap_err().contains("from_location"));
    v["lead_time_periods"] = json!([{"type": "production", "location": "P", "sku": "X", "lead_time_weeks": -1}]);
    assert!(try_run(&v).unwrap_err().contains("lead_time_weeks"));
    v["lead_time_periods"] = json!([{"type": "production", "location": "P", "sku": "X", "lead_time_weeks": 1, "valid_from": "1/5"}]);
    assert!(try_run(&v).unwrap_err().contains("YYYY-MM-DD"));
    v["lead_time_periods"] = json!([{"type": "production", "location": "P", "sku": "X", "lead_time_weeks": 1}]);
    v["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));
    let mut v = chain("lp", 50.0);
    v["lead_time_periods"] = json!([period("procurement", "DC", "X", None, (0, 1), 1)]);
    assert!(run(&v).warnings.iter().any(|w| w.code == "lead_time_not_applied"));
}
