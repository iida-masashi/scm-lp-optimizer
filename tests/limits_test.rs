//! Weekly limits: transport capacity, `quantity_limits`, maximum lots and calendar closures. The
//! returned integer plan must respect them with every solver, also after lot rounding.

use std::collections::BTreeMap;

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload, SkuPsiDetailRow};
use serde_json::{json, Value};

const W: [&str; 4] = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26"];

fn all_solvers() -> Vec<&'static str> {
    if cfg!(feature = "highs") { vec!["lp", "highs", "milp"] } else { vec!["lp"] }
}

/// PLANT-A makes FG-1 from RAW-1 and ships it to DC-EAST (lead time 1, lots of 10).
fn sample(solver: &str) -> Value {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
    v["config"]["solver"] = json!(solver);
    v
}

/// Copy the rows of `table` whose `field` is `from`, with `field` set to `to`.
fn clone_rows(v: &mut Value, table: &str, field: &str, from: &str, to: &str) {
    let mut c: Vec<Value> = v[table].as_array().unwrap().iter().filter(|r| r[field] == from).cloned().collect();
    c.iter_mut().for_each(|r| r[field] = json!(to));
    v[table].as_array_mut().unwrap().extend(c);
}

fn try_run(v: &Value) -> Result<OptimizeResponsePayload, String> {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).map_err(|e| e.to_string())?;
    run_optimization(&req).map_err(|e| e.to_string())
}

fn run(v: &Value) -> OptimizeResponsePayload {
    try_run(v).unwrap()
}

fn weekly(resp: &OptimizeResponsePayload, loc: &str, sku: &str, f: impl Fn(&SkuPsiDetailRow) -> f64) -> Vec<f64> {
    resp.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == sku).map(f).collect()
}

/// `(from, sku, ship week) -> qty`.
fn shipments(resp: &OptimizeResponsePayload) -> BTreeMap<(String, String, String), i64> {
    let mut m = BTreeMap::new();
    for f in &resp.transport_flows {
        *m.entry((f.from_location.clone(), f.sku.clone(), f.ship_week.clone())).or_insert(0) += f.qty;
    }
    m
}

fn has_warning(resp: &OptimizeResponsePayload, code: &str) -> bool {
    resp.warnings.iter().any(|w| w.code == code)
}

/// No location ships or consumes more than it has: only DC-EAST has sales, so only it can be short.
fn assert_supply_is_consistent(resp: &OptimizeResponsePayload, ctx: &str) {
    for r in resp.sku_psi_details.iter().filter(|r| r.location != "DC-EAST") {
        assert!(r.shortage_qty < 0.01, "{ctx}: {r:?}");
    }
}

// --- transport capacity -------------------------------------------------------------------------

#[test]
fn transport_capacity_limits_shipments_and_is_reported() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["transport_capacities"] = json!([{"from_location": "PLANT-A", "to_location": "DC-EAST", "max_capacity": 95.0}]);
        let resp = run(&v);
        let s = shipments(&resp);
        assert!(s.values().all(|&q| q <= 95 && q % 10 == 0), "{solver}: {s:?}");
        assert!(s.values().sum::<i64>() >= 260, "{solver}: {s:?}");
        assert!(resp.bottlenecks.iter().any(|b| b.description.contains("Transport Capacity at PLANT-A -> DC-EAST")) || solver == "milp",
            "{solver}: {:?}", resp.bottlenecks);
        assert_supply_is_consistent(&resp, solver);

        v["config"]["constraints"] = json!({"transport_capacity": false});
        assert!(shipments(&run(&v)).values().any(|&q| q > 95), "{solver}");
    }
}

/// Two SKUs share a lane measured in pallets (10 and 4 units each).
#[test]
fn transport_capacity_is_shared_between_skus_in_its_own_unit() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        for (t, f) in [("facts", "sku"), ("item_locations", "sku"), ("bom", "parent_sku"), ("transport_routes", "sku")] {
            clone_rows(&mut v, t, f, "FG-1", "FG-2");
        }
        v["lines"][0]["available_hours_per_week"] = json!(500.0);
        v["transport_routes"][0]["shipping_lot_size"] = json!(7);
        v["transport_routes"][0]["min_shipping_qty"] = json!(14);
        v["uom_factors"] = json!([{"sku": "FG-1", "uom": "PAL", "factor": 10.0}, {"sku": "FG-2", "uom": "PAL", "factor": 4.0}]);
        v["transport_capacities"] = json!([
            {"from_location": "PLANT-A", "to_location": "DC-EAST", "max_capacity": 32.0, "uom": "pal"},
            {"from_location": "PLANT-A", "to_location": "DC-EAST", "max_capacity": 11.5, "uom": "PAL", "week_start": W[1]}]);
        let resp = run(&v);
        let s = shipments(&resp);
        let q = |sku: &str, w: &str| *s.get(&("PLANT-A".into(), sku.into(), w.into())).unwrap_or(&0) as f64;
        for w in &W[..3] {
            let load = q("FG-1", w) / 10.0 + q("FG-2", w) / 4.0;
            let cap = if *w == W[1] { 11.5 } else { 32.0 };
            assert!(load <= cap + 1e-6, "{solver} {w}: {load}");
            assert!(load > 0.4 * cap, "{solver} {w}: {load} uses the capacity");
            assert!(q("FG-1", w) % 7.0 == 0.0 && q("FG-2", w) % 10.0 == 0.0, "{solver}");
        }
        assert_supply_is_consistent(&resp, solver);
    }
}

// --- maximum lots -------------------------------------------------------------------------------

#[test]
fn maximum_lots_limit_production_and_shipping() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["item_locations"][1]["max_production_qty"] = json!(105);
        let resp = run(&v);
        let made = weekly(&resp, "PLANT-A", "FG-1", |r| r.production_qty as f64);
        assert!(made.iter().all(|&q| q <= 100.0) && made[..3].iter().sum::<f64>() >= 300.0, "{solver}: {made:?}");

        let mut v = sample(solver);
        v["transport_routes"][0]["max_shipping_qty"] = json!(105);
        let s = shipments(&run(&v));
        assert!(s.values().all(|&q| q <= 100) && s.values().sum::<i64>() >= 300, "{solver}: {s:?}");
        v["config"]["constraints"] = json!({"lot_sizes": false});
        assert!(shipments(&run(&v)).values().any(|&q| q > 105), "{solver}");
    }
}

// --- weekly quantity limits ---------------------------------------------------------------------

fn limit(kind: &str, loc: &str, sku: &str, week: Option<&str>, max: f64) -> Value {
    json!({"type": kind, "location": loc, "sku": sku, "week_start": week, "max_qty": max})
}

#[test]
fn quantity_limits_hold_in_their_week() {
    for solver in all_solvers() {
        let check = |row: Value, sku: &str, loc: &str, f: fn(&SkuPsiDetailRow) -> f64, t: usize, max: f64| {
            let mut v = sample(solver);
            let before = weekly(&run(&v), loc, sku, f)[t];
            v["quantity_limits"] = json!([row]);
            let resp = run(&v);
            let after = weekly(&resp, loc, sku, f);
            assert!(before > max && after[t] <= max + 1e-6, "{solver} {row}: {before} -> {after:?}");
            assert_supply_is_consistent(&resp, solver);
            v["config"]["constraints"] = json!({"quantity_limits": false});
            assert_eq!(weekly(&run(&v), loc, sku, f)[t], before);
            after
        };
        check(limit("procurement", "PLANT-A", "RAW-1", Some(W[1]), 90.0), "RAW-1", "PLANT-A", |r| r.order_release_qty as f64, 1, 90.0);
        let made = check(limit("production", "PLANT-A", "FG-1", Some(W[1]), 55.0), "FG-1", "PLANT-A", |r| r.production_qty as f64, 1, 55.0);
        assert!(made[0] > 130.0, "{solver}: made earlier instead, {made:?}");
        let mut row = limit("transport", "DC-EAST", "FG-1", Some(W[1]), 55.0);
        row["from_location"] = json!("PLANT-A");
        check(row, "FG-1", "DC-EAST", |r| r.transport_in_qty as f64, 2, 55.0);
        check(limit("inventory", "DC-EAST", "FG-1", Some(W[2]), 33.0), "FG-1", "DC-EAST", |r| r.ending_inv, 2, 33.0);
        check(limit("receipt", "DC-EAST", "FG-1", Some(W[2]), 95.0), "FG-1", "DC-EAST", |r| (r.transport_in_qty + r.procurement_in_qty + r.production_qty) as f64, 2, 95.0);
    }
}

/// A row without a week is the default; a row for a week replaces it, and duplicates use the lower.
#[test]
fn a_weekly_limit_replaces_the_default() {
    let mut v = sample("lp");
    v["quantity_limits"] = json!([
        limit("production", "PLANT-A", "FG-1", None, 40.0),
        limit("production", "PLANT-A", "FG-1", Some(W[0]), 170.0),
        limit("production", "PLANT-A", "FG-1", Some(W[0]), 160.0)]);
    let made = weekly(&run(&v), "PLANT-A", "FG-1", |r| r.production_qty as f64);
    assert_eq!(made[..3], [160.0, 40.0, 40.0]);
}

// --- calendar -----------------------------------------------------------------------------------

#[test]
fn closed_weeks_are_planned_around() {
    for solver in all_solvers() {
        for closure in [
            json!({"type": "shipping", "location": "PLANT-A", "week_start": W[1]}),
            json!({"type": "receiving", "location": "DC-EAST", "week_start": W[2]}),
            json!({"type": "transport", "from_location": "PLANT-A", "to_location": "DC-EAST", "week_start": W[1]}),
        ] {
            let mut v = sample(solver);
            v["lines"][0]["available_hours_per_week"] = json!(200.0);
            let before = weekly(&run(&v), "DC-EAST", "FG-1", |r| r.transport_in_qty as f64);
            v["calendar_closures"] = json!([closure]);
            let resp = run(&v);
            let after = weekly(&resp, "DC-EAST", "FG-1", |r| r.transport_in_qty as f64);
            assert_eq!(after[2], 0.0, "{solver} {closure}");
            assert!(after[1] >= before[1] + 100.0, "{solver}: brought forward, {before:?} -> {after:?}");
            assert_eq!(resp.sku_psi_details.iter().map(|r| r.shortage_qty).sum::<f64>(), 0.0, "{solver}");
            v["config"]["constraints"] = json!({"calendar": false});
            assert_eq!(weekly(&run(&v), "DC-EAST", "FG-1", |r| r.transport_in_qty as f64), before);
        }
        // Purchases may not arrive in a week closed for receiving; the order is placed earlier.
        let mut v = sample(solver);
        v["item_locations"][0]["procurement_lt_weeks"] = json!(1);
        v["init_inventory"].as_array_mut().unwrap().push(json!({"location": "PLANT-A", "sku": "RAW-1", "qty": 300.0}));
        v["calendar_closures"] = json!([{"type": "receiving", "location": "PLANT-A", "week_start": W[2]}]);
        let resp = run(&v);
        assert_eq!(weekly(&resp, "PLANT-A", "RAW-1", |r| r.procurement_in_qty as f64)[2], 0.0, "{solver}");
        assert_eq!(resp.sku_psi_details.iter().map(|r| r.shortage_qty).sum::<f64>(), 0.0, "{solver}");
    }
}

// --- all limits together ------------------------------------------------------------------------

/// Two plants, every way of choosing between them, awkward lots, and all limits at once.
#[test]
fn every_limit_holds_in_every_sourcing_mode() {
    for solver in all_solvers() {
        for (dynamic, quota, glop) in [(false, None, false), (true, None, false), (false, Some([60.0, 40.0]), false), (false, Some([60.0, 40.0]), true), (false, None, true)] {
            for (la, lb) in [(1, 1), (7, 20), (30, 12)] {
                let ctx = format!("{solver} dynamic={dynamic} quota={quota:?} glop={glop} lots={la}/{lb}");
                let mut v = sample(solver);
                for (t, f) in [("facts", "location"), ("lines", "location"), ("item_locations", "location"), ("bom", "target_location")] {
                    clone_rows(&mut v, t, f, "PLANT-A", "PLANT-B");
                }
                v["config"]["dynamic_sourcing"] = json!(dynamic);
                v["config"]["milp_time_limit_secs"] = json!(5.0);
                if glop {
                    v["config"]["formulation_mode"] = json!("glop");
                }
                v["transport_routes"] = json!([("PLANT-A", la, 0), ("PLANT-B", lb, 1)].map(|(from, lot, i)| json!({
                    "from_location": from, "to_location": "DC-EAST", "sku": "FG-1", "transport_lt": 1, "transport_cost_per_unit": 0.5,
                    "shipping_lot_size": lot, "max_shipping_qty": 65, "quota_pct": quota.map(|q| q[i])})));
                v["transport_capacities"] = json!([{"from_location": "PLANT-A", "to_location": "DC-EAST", "max_capacity": 58.5}]);
                v["quantity_limits"] = json!([
                    limit("receipt", "DC-EAST", "FG-1", None, 101.0),
                    limit("inventory", "PLANT-A", "FG-1", None, 23.0),
                    limit("inventory", "PLANT-A", "RAW-1", Some(W[1]), 31.0),
                    limit("inventory", "DC-EAST", "FG-1", Some(W[1]), 45.0),
                    limit("production", "PLANT-A", "FG-1", None, 48.0),
                    limit("procurement", "PLANT-A", "RAW-1", None, 95.0)]);
                v["scheduled_receipts"] = json!([]);
                let resp = run(&v);
                let max = |loc: &str, sku: &str, f: fn(&SkuPsiDetailRow) -> f64| weekly(&resp, loc, sku, f).into_iter().fold(0.0, f64::max);
                for ((from, _, w), q) in shipments(&resp) {
                    assert!(q <= if from == "PLANT-A" { 58 } else { 65 }, "{ctx}: {from} {w} {q}");
                    assert_eq!(q % if from == "PLANT-A" { la } else { lb }, 0, "{ctx}: {from} {w} {q}");
                }
                assert!(max("DC-EAST", "FG-1", |r| r.transport_in_qty as f64) <= 101.0, "{ctx}");
                assert!(max("PLANT-A", "FG-1", |r| r.ending_inv) <= 23.0, "{ctx}");
                assert!(weekly(&resp, "PLANT-A", "RAW-1", |r| r.ending_inv)[1] <= 31.0, "{ctx}");
                assert!(weekly(&resp, "DC-EAST", "FG-1", |r| r.ending_inv)[1] <= 45.0, "{ctx}");
                assert!(max("PLANT-A", "FG-1", |r| r.production_qty as f64) <= 40.0, "{ctx}");
                assert!(max("PLANT-A", "RAW-1", |r| r.order_release_qty as f64) <= 80.0, "{ctx}");
                assert!(shipments(&resp).values().sum::<i64>() > 0, "{ctx}");
                assert!(!has_warning(&resp, "limit_not_met"), "{ctx}: {:?}", resp.warnings);
                assert_supply_is_consistent(&resp, &ctx);
                // Flows and PSI tell the same story.
                let flows: i64 = resp.transport_flows.iter().map(|f| f.qty).sum();
                assert_eq!(flows as f64, weekly(&resp, "DC-EAST", "FG-1", |r| r.transport_in_qty as f64).iter().sum::<f64>(), "{ctx}");
            }
        }
    }
}

// --- firm quantities and input problems ---------------------------------------------------------

#[test]
fn firm_quantities_are_kept_and_reported() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        for f in v["facts"].as_array_mut().unwrap() {
            if f["sku"] == "FG-1" && f["location"] == "PLANT-A" && f["week_start"] == W[0] {
                f["is_fixed"] = json!(true);
                f["production_qty"] = json!(120);
            }
            if f["location"] == "DC-EAST" && f["week_start"] == W[1] {
                f["is_fixed"] = json!(true);
                f["replenishment_qty"] = json!(110);
            }
        }
        v["quantity_limits"] = json!([limit("production", "PLANT-A", "FG-1", None, 60.0), limit("receipt", "DC-EAST", "FG-1", None, 80.0)]);
        v["transport_capacities"] = json!([{"from_location": "PLANT-A", "to_location": "DC-EAST", "max_capacity": 70.0}]);
        let resp = run(&v);
        assert_eq!(weekly(&resp, "PLANT-A", "FG-1", |r| r.production_qty as f64)[0], 120.0, "{solver}");
        let arrivals = weekly(&resp, "DC-EAST", "FG-1", |r| r.transport_in_qty as f64);
        assert_eq!(arrivals[1], 110.0, "{solver}");
        assert!(arrivals[2] <= 70.0 && arrivals[3] <= 70.0, "{solver}: {arrivals:?}");
        assert!(has_warning(&resp, "firm_exceeds_limit"), "{solver}");
        assert!(!has_warning(&resp, "firm_qty_not_feasible"), "{solver}");
    }
}

#[test]
fn an_impossible_stock_limit_names_the_cell() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        v["quantity_limits"] = json!([limit("inventory", "DC-EAST", "FG-1", Some(W[0]), 30.0)]);
        let e = try_run(&v).unwrap_err();
        assert!(e.contains("DC-EAST/FG-1") && e.contains(W[0]) && e.contains("30") && e.contains("50"), "{solver}: {e}");
    }
}

#[test]
fn input_problems_are_explained() {
    let with = |table: &str, row: Value| {
        let mut v = sample("lp");
        v[table] = json!([row]);
        try_run(&v)
    };
    let err = |table: &str, row: Value, part: &str| {
        let e = with(table, row).unwrap_err();
        assert!(e.contains(part), "{e}");
    };
    err("quantity_limits", limit("production", "PLANT-A", "FG-1", None, -1.0), "quantity_limits");
    err("quantity_limits", limit("transport", "DC-EAST", "FG-1", None, 1.0), "from_location");
    err("quantity_limits", limit("sales", "DC-EAST", "FG-1", None, 1.0), "sales");
    err("transport_capacities", json!({"from_location": "PLANT-A", "to_location": "DC-EAST", "max_capacity": -1.0}), "transport_capacities");
    err("calendar_closures", json!({"type": "shipping", "week_start": W[0]}), "location");
    err("calendar_closures", json!({"type": "transport", "from_location": "PLANT-A", "week_start": W[0]}), "to_location");

    // Unknown targets and days that are not the start of a planned week are ignored with a warning,
    // weeks outside the horizon silently.
    let code = "limit_not_applied";
    assert!(has_warning(&with("quantity_limits", limit("production", "PLANT-X", "FG-1", None, 1.0)).unwrap(), code));
    assert!(has_warning(&with("quantity_limits", limit("production", "PLANT-A", "FG-1", Some("2026-01-14"), 1.0)).unwrap(), code));
    assert!(!has_warning(&with("quantity_limits", limit("production", "PLANT-A", "FG-1", Some("2026-03-02"), 1.0)).unwrap(), code));

    let mut v = sample("lp");
    v["config"]["legacy_openscm_parity"] = json!(true);
    v["quantity_limits"] = json!([limit("production", "PLANT-A", "FG-1", None, 60.0)]);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));
}

#[test]
fn minimums_raise_stock_and_receipts() {
    for solver in all_solvers() {
        let mut v = sample(solver);
        let before = run(&v);
        let min = |kind: &str, week: &str, qty: f64| json!({"type": kind, "location": "DC-EAST", "sku": "FG-1", "week_start": week, "min_qty": qty});
        v["quantity_limits"] = json!([min("inventory", W[1], 95.0)]);
        let stock = |r: &OptimizeResponsePayload| weekly(r, "DC-EAST", "FG-1", |r| r.ending_inv)[1];
        assert!(stock(&before) < 95.0 && stock(&run(&v)) >= 95.0, "{solver}");

        let arrivals = |r: &OptimizeResponsePayload| weekly(r, "DC-EAST", "FG-1", |r| r.transport_in_qty as f64)[1];
        let more = arrivals(&before) + 25.0;
        v["quantity_limits"] = json!([min("receipt", W[1], more)]);
        let resp = run(&v);
        assert!(arrivals(&resp) >= more && !has_warning(&resp, "limit_not_met"), "{solver}");

        // Nothing can arrive in the first week: reported, not an error.
        v["quantity_limits"] = json!([min("receipt", W[0], 10.0)]);
        assert!(has_warning(&run(&v), "limit_not_met"), "{solver}");
    }
    let mut v = sample("lp");
    v["quantity_limits"] = json!([{"type": "inventory", "location": "DC-EAST", "sku": "FG-1", "min_qty": 50.0, "max_qty": 40.0}]);
    assert!(try_run(&v).unwrap_err().contains("50"));
    v["quantity_limits"] = json!([{"type": "production", "location": "PLANT-A", "sku": "FG-1", "min_qty": 50.0}]);
    assert!(try_run(&v).unwrap_err().contains("min_qty"));
}

#[test]
fn a_maximum_below_the_lot_is_an_error() {
    let mut v = sample("lp");
    v["item_locations"][1]["max_production_qty"] = json!(5);
    assert!(try_run(&v).unwrap_err().contains("max_production_qty"));
    v["config"]["constraints"] = json!({"lot_sizes": false});
    assert!(try_run(&v).is_ok());
    let mut v = sample("lp");
    v["transport_routes"][0]["max_shipping_qty"] = json!(9);
    assert!(try_run(&v).unwrap_err().contains("max_shipping_qty"));
}

/// Small repeatable generator (LCG), so a failing case can be rerun by its seed.
struct Rng(u64);
impl Rng {
    fn next(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        (self.0 >> 33) % n
    }
    fn chance(&mut self, percent: u64) -> bool {
        self.next(100) < percent
    }
}

/// Random two-plant, two-warehouse, two-item networks with random lots, limits and closures: the
/// reported plan respects every one of them.
#[test]
fn random_plans_respect_all_limits() {
    let cases: u64 = std::env::var("LIMIT_CASES").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let (mut runs, mut planned) = (0, 0);
    for seed in 0..cases {
        for solver in all_solvers() {
            if solver == "milp" && seed % 6 != 0 {
                continue;
            }
            runs += 1;
            planned += check_random_plan(seed, solver) as u64;
        }
    }
    assert!(planned * 4 > runs * 3, "most cases have a plan: {planned} of {runs}");
}

fn check_random_plan(seed: u64, solver: &str) -> bool {
    let mut r = Rng(seed * 7919 + 1);
    for _ in 0..3 {
        r.next(2);
    }
    let weeks = ["2026-01-05", "2026-01-12", "2026-01-19", "2026-01-26", "2026-02-02", "2026-02-09"];
    let (plants, dcs, skus) = (["P1", "P2"], ["D1", "D2"], ["A", "B"]);
    let lots = [1u64, 5, 7, 12, 30];
    let with_firm = r.chance(30);
    let mut facts = Vec::new();
    let (mut items, mut bom, mut routes, mut inv) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for l in plants.iter().chain(&dcs) {
        let is_plant = l.starts_with('P');
        for s in skus.iter().chain(if is_plant { &["R"][..] } else { &[] }) {
            for w in weeks {
                let mut f = json!({"location": l, "sku": s, "week_start": w,
                    "sales_qty": if is_plant { 0 } else { r.next(120) }});
                if with_firm && *s != "R" && r.chance(12) {
                    f["is_fixed"] = json!(true);
                    f[if is_plant { "production_qty" } else { "replenishment_qty" }] = json!(r.next(8) * 10);
                }
                facts.push(f);
            }
            if r.chance(60) {
                inv.push(json!({"location": l, "sku": s, "qty": r.next(150)}));
            }
            let lot = lots[r.next(5) as usize];
            let mut item = json!({"location": l, "sku": s, "production_lot_size": lot, "purchase_lot_size": lot,
                "procurement_lt_weeks": r.next(2), "production_lt": r.next(2), "safety_stock_weeks": r.next(2)});
            if is_plant && *s != "R" && r.chance(40) {
                item["max_production_qty"] = json!(lot + r.next(80));
            }
            items.push(item);
            if is_plant && *s != "R" {
                bom.push(json!({"target_location": l, "parent_sku": s, "child_sku": "R", "quantity": 1 + r.next(2), "line_id": "L"}));
            }
        }
    }
    for d in dcs {
        for s in skus {
            let quota = r.chance(40);
            for p in plants {
                let lot = lots[r.next(5) as usize];
                let mut route = json!({"from_location": p, "to_location": d, "sku": s, "transport_lt": r.next(3),
                    "transport_cost_per_unit": 1 + r.next(4), "shipping_lot_size": lot});
                if quota {
                    route["quota_pct"] = json!(30 + 10 * r.next(5));
                }
                if r.chance(40) {
                    route["max_shipping_qty"] = json!(lot + r.next(80));
                }
                routes.push(route);
            }
        }
    }
    let week = |r: &mut Rng| if r.chance(50) { Value::Null } else { json!(weeks[r.next(6) as usize]) };
    let mut limits = Vec::new();
    for _ in 0..r.next(9) {
        let plant = r.chance(50);
        let loc = if plant { plants } else { dcs }[r.next(2) as usize];
        let kind = ["inventory", "receipt", if plant { "production" } else { "transport" }][r.next(3) as usize];
        let mut row = json!({"type": kind, "location": loc, "sku": skus[r.next(2) as usize], "week_start": week(&mut r), "max_qty": 20 + r.next(150)});
        if kind == "transport" {
            row["from_location"] = json!(plants[r.next(2) as usize]);
        }
        limits.push(row);
    }
    if r.chance(40) {
        limits.push(json!({"type": "procurement", "location": "P1", "sku": "R", "week_start": week(&mut r), "max_qty": 40 + r.next(150)}));
    }
    let caps: Vec<Value> = (0..r.next(4))
        .map(|_| json!({"from_location": plants[r.next(2) as usize], "to_location": dcs[r.next(2) as usize],
            "week_start": week(&mut r), "max_capacity": r.next(20), "uom": "PAL"}))
        .collect();
    let closures: Vec<Value> = (0..r.next(4))
        .map(|_| {
            let w = weeks[r.next(6) as usize];
            match r.next(3) {
                0 => json!({"type": "shipping", "location": plants[r.next(2) as usize], "week_start": w}),
                1 => json!({"type": "receiving", "location": (["P1", "D1", "D2"][r.next(3) as usize]), "week_start": w}),
                _ => json!({"type": "transport", "from_location": plants[r.next(2) as usize], "to_location": dcs[r.next(2) as usize], "week_start": w}),
            }
        })
        .collect();
    let factor = [10.0, 4.0];
    let v = json!({
        "config": {"solver": solver, "dynamic_sourcing": r.chance(60), "milp_time_limit_secs": 3.0,
            "formulation_mode": if r.chance(15) { "glop" } else { "scipy" }},
        "facts": facts, "item_locations": items, "bom": bom, "transport_routes": routes, "init_inventory": inv,
        "lines": plants.map(|p| json!({"location": p, "line_id": "L", "max_capacity": 150 + r.next(200)})),
        "uom_factors": [{"sku": "A", "uom": "PAL", "factor": factor[0]}, {"sku": "B", "uom": "PAL", "factor": factor[1]}],
        "quantity_limits": limits, "transport_capacities": caps, "calendar_closures": closures,
    });
    let ctx = format!("seed {seed} {solver}");
    let resp = match try_run(&v) {
        Ok(resp) => resp,
        // Opening stock (or firm receipts) that cannot get below a limit.
        Err(e) => {
            assert!(e.contains("在庫の上限") || e.contains("時間制限"), "{ctx}: {e}");
            return false;
        }
    };
    if !with_firm {
        for code in ["limit_not_met", "firm_exceeds_limit", "firm_draw_exceeds_supply"] {
            assert!(!has_warning(&resp, code), "{ctx}: {:?}", resp.warnings);
        }
        for row in resp.sku_psi_details.iter().filter(|r| r.location.starts_with('P')) {
            assert!(row.shortage_qty < 0.01, "{ctx}: {row:?}");
        }
    }
    let firm = |loc: &str, sku: &str, w: &str| facts.iter().any(|f| f["location"] == loc && f["sku"] == sku && f["week_start"] == w && f["is_fixed"] == true);
    let excused = |loc: &str, w: &str| with_firm && resp.warnings.iter().any(|x| (x.code == "limit_not_met" || x.code == "firm_exceeds_limit")
        && x.location.as_deref() == Some(loc) && x.week.as_deref() == Some(w));
    let applies = |rows: &[Value], same: &dyn Fn(&Value, &Value) -> bool, i: usize, w: &str| {
        // A default row does not apply in a week that has a row of its own.
        rows[i]["week_start"] == w || (rows[i]["week_start"].is_null() && !rows.iter().any(|o| same(o, &rows[i]) && o["week_start"] == w))
    };
    let shipped = |from: &str, to: &str, sku: Option<&str>, w: &str| -> Vec<(&str, i64, bool)> {
        resp.transport_flows.iter()
            .filter(|f| f.from_location == from && f.to_location == to && sku.map_or(true, |s| f.sku == s) && f.ship_week == w)
            .map(|f| (f.sku.as_str(), f.qty, firm(to, &f.sku, &f.arrival_week)))
            .collect()
    };
    let same = |a: &Value, b: &Value| a["type"] == b["type"] && a["location"] == b["location"] && a["sku"] == b["sku"] && a["from_location"] == b["from_location"];
    for (i, l) in limits.iter().enumerate() {
        let (loc, sku, max) = (l["location"].as_str().unwrap(), l["sku"].as_str().unwrap(), l["max_qty"].as_f64().unwrap());
        for row in resp.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == sku) {
            let w = row.week_start.as_str();
            if !applies(&limits, &same, i, w) || excused(loc, w) {
                continue;
            }
            let value = match l["type"].as_str().unwrap() {
                "inventory" => row.ending_inv,
                "receipt" => (row.production_qty + row.transport_in_qty + row.procurement_in_qty) as f64,
                "production" => row.production_qty as f64,
                "procurement" => row.order_release_qty as f64,
                _ => shipped(l["from_location"].as_str().unwrap(), loc, Some(sku), w).iter().filter(|f| !f.2).map(|f| f.1 as f64).sum(),
            };
            assert!(value <= max + 0.01 || firm(loc, sku, w), "{ctx}: {l} {w} {value}");
        }
    }
    let lane = |a: &Value, b: &Value| a["from_location"] == b["from_location"] && a["to_location"] == b["to_location"];
    for (i, c) in caps.iter().enumerate() {
        for w in weeks.iter().filter(|w| applies(&caps, &lane, i, w)) {
            let to = c["to_location"].as_str().unwrap();
            let flows = shipped(c["from_location"].as_str().unwrap(), to, None, w);
            let load: f64 = flows.iter().map(|&(s, q, _)| q as f64 / factor[(s == "B") as usize]).sum();
            assert!(load <= c["max_capacity"].as_f64().unwrap() + 0.01 || excused(to, w), "{ctx}: {c} {w} {load}");
        }
    }
    for f in resp.transport_flows.iter().filter(|f| f.qty > 0 && !firm(&f.to_location, &f.sku, &f.arrival_week)) {
        let route = routes.iter().find(|r| r["from_location"] == f.from_location.as_str() && r["to_location"] == f.to_location.as_str() && r["sku"] == f.sku.as_str()).unwrap();
        assert!(route["max_shipping_qty"].as_i64().map_or(true, |m| f.qty <= m), "{ctx}: {f:?}");
        assert_eq!(f.qty % route["shipping_lot_size"].as_i64().unwrap(), 0, "{ctx}: {f:?}");
        for c in &closures {
            let closed = match c["type"].as_str().unwrap() {
                "shipping" => c["location"] == f.from_location.as_str() && c["week_start"] == f.ship_week.as_str(),
                "receiving" => c["location"] == f.to_location.as_str() && c["week_start"] == f.arrival_week.as_str(),
                _ => lane(c, route) && c["week_start"] == f.ship_week.as_str(),
            };
            assert!(!closed, "{ctx}: {c} {f:?}");
        }
    }
    for row in &resp.sku_psi_details {
        let max = items.iter().find(|i| i["location"] == row.location.as_str() && i["sku"] == row.sku.as_str()).unwrap()["max_production_qty"].as_i64();
        assert!(max.map_or(true, |m| row.production_qty <= m) || firm(&row.location, &row.sku, &row.week_start), "{ctx}: {row:?}");
        let closed = closures.iter().any(|c| c["type"] == "receiving" && c["location"] == row.location.as_str() && c["week_start"] == row.week_start.as_str());
        assert!(!closed || row.procurement_in_qty == 0, "{ctx}: {row:?}");
    }
    true
}
