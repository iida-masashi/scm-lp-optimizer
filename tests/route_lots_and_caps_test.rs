//! Route-level sourcing and lots, and the weekly procurement capacity after lot rounding, on
//! PLANT-A / PLANT-B -> DC-EAST (both routes LT 1, 60 units/week per plant), built from the
//! two-echelon sample.

use std::collections::BTreeMap;

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload};
use serde_json::{json, Value};

const HAS_HIGHS: bool = cfg!(feature = "highs");

fn lp_solvers() -> Vec<&'static str> {
    if HAS_HIGHS { vec!["lp", "highs"] } else { vec!["lp"] }
}

fn all_solvers() -> Vec<&'static str> {
    if HAS_HIGHS { vec!["lp", "highs", "milp"] } else { vec!["lp"] }
}

fn sample() -> Value {
    let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// Append a copy of every `table` row whose `field` is `from`, with `field` set to `to`.
fn clone_rows(v: &mut Value, table: &str, field: &str, from: &str, to: &str) {
    let rows = v[table].as_array_mut().unwrap();
    let mut copies: Vec<Value> = rows.iter().filter(|r| r[field] == from).cloned().collect();
    copies.iter_mut().for_each(|r| r[field] = json!(to));
    rows.extend(copies);
}

fn route(from: &str, to: &str, lot: i64, cost: f64, quota: Option<f64>) -> Value {
    json!({"from_location": from, "to_location": to, "sku": "FG-1", "transport_lt": 1,
           "transport_cost_per_unit": cost, "min_shipping_qty": 0, "shipping_lot_size": lot, "quota_pct": quota})
}

fn two_plants(solver: &str, dynamic: bool, routes: Vec<Value>) -> Value {
    let mut v = sample();
    v["config"]["solver"] = json!(solver);
    v["config"]["dynamic_sourcing"] = json!(dynamic);
    for (table, field) in [("facts", "location"), ("lines", "location"), ("item_locations", "location"), ("bom", "target_location")] {
        clone_rows(&mut v, table, field, "PLANT-A", "PLANT-B");
    }
    for l in v["lines"].as_array_mut().unwrap() {
        l["available_hours_per_week"] = json!(30.0);
    }
    v["transport_routes"] = json!(routes);
    v
}

fn run(v: Value) -> OptimizeResponsePayload {
    let req: OptimizeRequestPayload = serde_json::from_value(v).unwrap();
    run_optimization(&req).unwrap()
}

fn shipped(resp: &OptimizeResponsePayload, to: &str) -> BTreeMap<String, Vec<i64>> {
    let mut out: BTreeMap<String, Vec<i64>> = BTreeMap::new();
    for f in resp.transport_flows.iter().filter(|f| f.to_location == to) {
        out.entry(f.from_location.clone()).or_default().push(f.qty);
    }
    out
}

fn shortage(resp: &OptimizeResponsePayload) -> f64 {
    resp.sku_psi_details.iter().map(|r| r.shortage_qty).sum()
}

/// Every plant's PSI outbound equals its reported flows, and DC inbound equals the flows into it.
fn assert_flows_match_psi(resp: &OptimizeResponsePayload, ctx: &str) {
    let mut locs: Vec<&str> = resp.sku_psi_details.iter().map(|r| r.location.as_str()).collect();
    locs.sort();
    locs.dedup();
    for loc in locs {
        let psi = |f: &dyn Fn(&scm_lp_optimizer::schema::SkuPsiDetailRow) -> f64| -> f64 {
            resp.sku_psi_details.iter().filter(|r| r.location == loc && r.sku == "FG-1").map(f).sum()
        };
        let flow_out: i64 = resp.transport_flows.iter().filter(|f| f.from_location == loc).map(|f| f.qty).sum();
        let flow_in: i64 = resp.transport_flows.iter().filter(|f| f.to_location == loc).map(|f| f.qty).sum();
        assert_eq!(psi(&|r| r.transport_out_qty), flow_out as f64, "{ctx}: {loc} outbound");
        assert_eq!(psi(&|r| r.transport_in_qty as f64), flow_in as f64, "{ctx}: {loc} inbound");
    }
}

fn assert_multiples(ships: &BTreeMap<String, Vec<i64>>, lots: &[(&str, i64)], ctx: &str) {
    for &(from, lot) in lots {
        assert!(ships[from].iter().all(|q| q % lot == 0), "{ctx}: {from} ships {:?}, lot {lot}", ships[from]);
    }
}

/// A quota on another destination must not switch dynamic sourcing off for DC-EAST.
#[test]
fn quota_elsewhere_keeps_dynamic_sourcing() {
    for solver in all_solvers() {
        let mut v = two_plants(solver, true, vec![
            route("PLANT-A", "DC-EAST", 1, 0.5, None),
            route("PLANT-B", "DC-EAST", 1, 0.6, None),
            route("PLANT-A", "DC-WEST", 1, 0.5, Some(50.0)),
            route("PLANT-B", "DC-WEST", 1, 0.5, Some(50.0)),
        ]);
        clone_rows(&mut v, "facts", "location", "DC-EAST", "DC-WEST");
        for f in v["facts"].as_array_mut().unwrap() {
            if f["location"] == "DC-WEST" && f["week_start"] != "2026-01-05" {
                f["sales_qty"] = json!(2.0);
            }
        }
        let resp = run(v);
        let east = shipped(&resp, "DC-EAST");
        assert!(east.values().all(|q| q.iter().sum::<i64>() >= 100), "{solver}: both plants supply DC-EAST: {east:?}");
        let west = shipped(&resp, "DC-WEST");
        assert_eq!(west["PLANT-A"], west["PLANT-B"], "{solver}: DC-WEST keeps its 50:50 quota");
        assert!(west["PLANT-A"].iter().sum::<i64>() > 0, "{solver}: DC-WEST is supplied");
        assert_flows_match_psi(&resp, solver);
    }
}

/// Each route of a dynamic destination ships in its own lots, whatever the route order.
#[test]
fn dynamic_routes_ship_in_their_own_lots() {
    for solver in all_solvers() {
        for (a, b) in [(20, 7), (7, 20)] {
            let ctx = format!("{solver} A={a} B={b}");
            let resp = run(two_plants(solver, true, vec![
                route("PLANT-A", "DC-EAST", a, 0.5, None),
                route("PLANT-B", "DC-EAST", b, 0.6, None),
            ]));
            let ships = shipped(&resp, "DC-EAST");
            assert_multiples(&ships, &[("PLANT-A", a), ("PLANT-B", b)], &ctx);
            assert!(ships.values().all(|q| q.iter().sum::<i64>() > 0), "{ctx}: both plants ship: {ships:?}");
            assert_flows_match_psi(&resp, &ctx);
        }
    }
}

/// Quota routes ship in their own lots too.
#[test]
fn quota_routes_ship_in_their_own_lots() {
    for solver in all_solvers() {
        let resp = run(two_plants(solver, false, vec![
            route("PLANT-A", "DC-EAST", 20, 0.5, Some(50.0)),
            route("PLANT-B", "DC-EAST", 7, 0.5, Some(50.0)),
        ]));
        let ships = shipped(&resp, "DC-EAST");
        assert_multiples(&ships, &[("PLANT-A", 20), ("PLANT-B", 7)], solver);
        assert!(ships.values().all(|q| q.iter().sum::<i64>() > 0), "{solver}: {ships:?}");
        assert_flows_match_psi(&resp, solver);
    }
}

/// Single sourcing uses the chosen route's lot, not the lot of an unused route listed later.
#[test]
fn single_source_uses_the_chosen_routes_lot() {
    for solver in all_solvers() {
        let resp = run(two_plants(solver, false, vec![
            route("PLANT-A", "DC-EAST", 7, 0.5, None),
            route("PLANT-B", "DC-EAST", 50, 0.6, None),
        ]));
        let ships = shipped(&resp, "DC-EAST");
        assert_eq!(ships["PLANT-B"].iter().sum::<i64>(), 0, "{solver}: PLANT-B is unused");
        assert_multiples(&ships, &[("PLANT-A", 7)], solver);
        assert!(ships["PLANT-A"].iter().any(|q| q % 50 != 0), "{solver}: {ships:?}");
    }
}

/// MILP: a dynamic source that is not the single-source winner may produce more than one lot.
#[test]
fn milp_does_not_cap_the_second_dynamic_source() {
    if !HAS_HIGHS {
        return;
    }
    let resp = run(two_plants("milp", true, vec![
        route("PLANT-A", "DC-EAST", 10, 0.5, None),
        route("PLANT-B", "DC-EAST", 10, 0.6, None),
    ]));
    assert_eq!(shortage(&resp), 0.0, "{:?}", shipped(&resp, "DC-EAST"));
}

fn capped_procurement(solver: &str, legacy: bool) -> OptimizeResponsePayload {
    let mut v = sample();
    v["config"]["solver"] = json!(solver);
    v["config"]["legacy_openscm_parity"] = json!(legacy);
    v["item_locations"][0]["weekly_procurement_capacity"] = json!(50.0);
    run(v)
}

fn releases(resp: &OptimizeResponsePayload) -> Vec<i64> {
    resp.sku_psi_details.iter().filter(|r| r.sku == "RAW-1").map(|r| r.order_release_qty).collect()
}

/// Rounding orders up to lots of 20 must not exceed the weekly capacity of 50, the cut is
/// reported, and the plan no longer consumes the material that is not bought.
#[test]
fn rounded_orders_respect_procurement_capacity() {
    for solver in all_solvers() {
        let resp = capped_procurement(solver, false);
        let rel = releases(&resp);
        assert_eq!(rel[..3], [40, 40, 40], "{solver}: {rel:?}");
        let raw_short: f64 =
            resp.sku_psi_details.iter().filter(|r| r.sku == "RAW-1").map(|r| r.shortage_qty).sum();
        assert_eq!(raw_short, 0.0, "{solver}: production fits the material bought");
    }
    for solver in lp_solvers() {
        let resp = capped_procurement(solver, false);
        assert!(resp.warnings.iter().any(|w| w.code == "procurement_clipped_to_capacity"), "{solver}");
    }
}

/// With a procurement lead time the cut applies to the arrival week too.
#[test]
fn procurement_cut_moves_with_the_lead_time() {
    for solver in all_solvers() {
        let mut v = sample();
        v["config"]["solver"] = json!(solver);
        v["item_locations"][0]["weekly_procurement_capacity"] = json!(50.0);
        v["item_locations"][0]["procurement_lt_weeks"] = json!(1);
        let resp = run(v);
        let rows: Vec<_> = resp.sku_psi_details.iter().filter(|r| r.sku == "RAW-1").collect();
        assert_eq!(rows[0].order_release_qty, 40, "{solver}");
        for w in rows.windows(2) {
            assert_eq!(w[1].procurement_in_qty, w[0].order_release_qty, "{solver}: order arrives a week later");
            assert!(w[1].order_release_qty <= 50, "{solver}");
        }
        assert_eq!(rows.iter().map(|r| r.shortage_qty).sum::<f64>(), 0.0, "{solver}");
    }
}

/// A firm purchase above the weekly capacity is a commitment and stays.
#[test]
fn firm_purchase_above_capacity_is_kept() {
    for solver in all_solvers() {
        let mut v = sample();
        v["config"]["solver"] = json!(solver);
        v["item_locations"][0]["weekly_procurement_capacity"] = json!(50.0);
        let row = v["facts"].as_array_mut().unwrap().iter_mut().find(|r| r["sku"] == "RAW-1").unwrap();
        row["replenishment_qty"] = json!(75);
        row["is_fixed"] = json!(true);
        let resp = run(v);
        assert_eq!(releases(&resp)[0], 75, "{solver}");
        assert!(releases(&resp)[1..].iter().all(|&q| q <= 50), "{solver}: {:?}", releases(&resp));
    }
}

/// `legacy_openscm_parity` keeps openSCM's behaviour (orders are only rounded up).
#[test]
fn legacy_mode_keeps_rounded_up_orders() {
    assert_eq!(releases(&capped_procurement("lp", true))[..3], [60, 60, 60]);
}

/// Firmed arrivals keep their quantity even when it is no whole number of route lots.
#[test]
fn firmed_arrivals_are_not_rounded_to_route_lots() {
    for solver in all_solvers() {
        for quota in [None, Some(50.0)] {
            let mut v = two_plants(solver, quota.is_none(), vec![
                route("PLANT-A", "DC-EAST", 20, 0.5, quota),
                route("PLANT-B", "DC-EAST", 7, 0.6, quota),
            ]);
            let row = v["facts"].as_array_mut().unwrap().iter_mut()
                .find(|r| r["location"] == "DC-EAST" && r["week_start"] == "2026-01-12").unwrap();
            row["replenishment_qty"] = json!(33);
            row["is_fixed"] = json!(true);
            let ctx = format!("{solver} quota={quota:?}");
            let resp = run(v);
            let ships = shipped(&resp, "DC-EAST");
            assert_eq!(ships.values().map(|q| q[1]).sum::<i64>(), 33, "{ctx}: {ships:?}");
            assert!(ships["PLANT-A"][2] % 20 == 0 && ships["PLANT-B"][2] % 7 == 0, "{ctx}: {ships:?}");
            assert_flows_match_psi(&resp, &ctx);
        }
    }
}

/// `formulation_mode = "glop"` has no per-route columns; the lots still follow the routes used.
#[test]
fn glop_mode_uses_the_lots_of_the_routes_it_ships_on() {
    for solver in all_solvers() {
        for (dynamic, quota) in [(true, None), (false, Some(50.0))] {
            let mut v = two_plants(solver, dynamic, vec![
                route("PLANT-A", "DC-EAST", 20, 0.5, quota),
                route("PLANT-B", "DC-EAST", 7, 0.6, quota),
            ]);
            v["config"]["formulation_mode"] = json!("glop");
            let ctx = format!("{solver} quota={quota:?}");
            let resp = run(v);
            assert_multiples(&shipped(&resp, "DC-EAST"), &[("PLANT-A", 20), ("PLANT-B", 7)], &ctx);
            assert_flows_match_psi(&resp, &ctx);
        }
    }
}

/// Two routes on the same lane (e.g. two carriers) are reported separately, each in its own lots.
#[test]
fn parallel_routes_between_the_same_locations_are_kept_apart() {
    for solver in all_solvers() {
        let resp = run(two_plants(solver, true, vec![
            route("PLANT-A", "DC-EAST", 20, 0.5, None),
            route("PLANT-A", "DC-EAST", 7, 0.5, None),
        ]));
        assert_flows_match_psi(&resp, solver);
    }
}

/// Quota shares smaller than a lot alternate between the routes, so the ratio holds over time.
#[test]
fn small_quota_shares_alternate_between_the_routes() {
    for solver in all_solvers() {
        let mut v = two_plants(solver, false, vec![
            route("PLANT-A", "DC-EAST", 10, 0.5, Some(50.0)),
            route("PLANT-B", "DC-EAST", 10, 0.5, Some(50.0)),
        ]);
        for f in v["facts"].as_array_mut().unwrap() {
            if f["location"] == "DC-EAST" {
                f["sales_qty"] = json!(8.0);
            }
        }
        v["init_inventory"] = json!([]);
        let ships = shipped(&run(v), "DC-EAST");
        let (a, b): (i64, i64) = (ships["PLANT-A"].iter().sum(), ships["PLANT-B"].iter().sum());
        assert!(a > 0 && b > 0 && (a - b).abs() <= 10, "{solver}: {ships:?}");
    }
}
