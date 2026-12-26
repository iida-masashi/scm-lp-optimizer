//! Flags in the master rows that choose how an item is planned (`docs/design_master_flags.md`).

use crate::common;
use common::*;
use scm_lp_optimizer::schema::OptimizeResponsePayload;
use serde_json::{json, Value};

const SKUS: [&str; 2] = ["A", "B"];

/// Two items made in two plants for a DC. The plant that is a week closer is the dearer one, the capacity is
/// short, lots do not fit the demand, and what the DC holds expires.
fn network(solver: &str) -> Value {
    let mut facts_rows = Vec::new();
    let (mut routes, mut items, mut bom, mut inventory) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for (i, sku) in SKUS.into_iter().enumerate() {
        facts_rows.extend(facts("DC", sku, &[0.0, 21.0, 34.0, 47.0, 62.0, 25.0]));
        items.push(json!({"location": "DC", "sku": sku, "safety_stock_weeks": 1.0, "shelf_life_weeks": 2}));
        inventory.push(json!({"location": "DC", "sku": sku, "qty": 80.0}));
        for (plant, lt, cost) in [("NEAR", 1, 9.0), ("FAR", 2, 1.0)] {
            facts_rows.extend(facts(plant, sku, &[0.0; 6]));
            facts_rows.extend(facts(plant, "RAW", &[0.0; 6]).into_iter().filter(|_| i == 0));
            routes.push(json!({"from_location": plant, "to_location": "DC", "sku": sku, "transport_lt": lt,
                "transport_cost_per_unit": cost, "min_shipping_qty": 10, "shipping_lot_size": 10}));
            items.push(json!({"location": plant, "sku": sku, "min_production_qty": 15, "production_lot_size": 15, "max_production_qty": 60}));
            bom.push(json!({"target_location": plant, "parent_sku": sku, "child_sku": "RAW", "quantity": 1.0, "line_id": "L"}));
        }
    }
    json!({
        "config": {"solver": solver, "milp_relative_gap": 0.0},
        "facts": facts_rows, "transport_routes": routes, "item_locations": items, "bom": bom, "init_inventory": inventory,
        "locations": [{"location": "DC", "holding_cost": 1.0}, {"location": "NEAR", "holding_cost": 0.4}, {"location": "FAR", "holding_cost": 0.4}],
        "lines": [{"location": "NEAR", "line_id": "L", "max_capacity": 40.0}, {"location": "FAR", "line_id": "L", "max_capacity": 45.0}]
    })
}

fn rows<const N: usize>(parts: [Vec<Value>; N]) -> Value {
    parts.concat().into()
}

/// Set `field` in the rows of `table` that `keep` accepts.
fn set(v: &mut Value, table: &str, field: &str, value: Value, keep: impl Fn(&Value) -> bool) {
    let mut found = false;
    for row in v[table].as_array_mut().unwrap().iter_mut().filter(|r| keep(r)) {
        row[field] = value.clone();
        found = true;
    }
    assert!(found, "no row of {table}");
}

fn at(location: &'static str, sku: &'static str) -> impl Fn(&Value) -> bool {
    move |r| r["location"] == location && r["sku"] == sku
}

/// The response without what differs between two runs.
fn plan(r: &OptimizeResponsePayload) -> Value {
    let mut v = serde_json::to_value(r).unwrap();
    v["elapsed_ms"] = Value::Null;
    v["run_stats"] = Value::Null;
    v
}

fn warned(r: &OptimizeResponsePayload, code: &str) -> Vec<(String, String)> {
    let of = |w: &scm_lp_optimizer::schema::ModelWarning| (w.location.clone().unwrap(), w.sku.clone().unwrap());
    r.warnings.iter().filter(|w| w.code == code).map(of).collect()
}

fn from(r: &OptimizeResponsePayload, plant: &str, sku: &str) -> i64 {
    r.transport_flows.iter().filter(|f| f.from_location == plant && f.sku == sku).map(|f| f.qty).sum()
}

/// The same value in every row plans like the value in `config`, whatever `config` says itself.
#[test]
fn a_flag_in_every_row_equals_the_config() {
    let dc = |r: &Value| r["location"] == "DC";
    for solver in all_solvers() {
        let mut base = network(solver);
        base["config"]["constraints"] = json!({"lot_sizes": true});
        let flags = [
            ("sourcing_mode", "dynamic_sourcing", [("fixed", json!(false)), ("dynamic", json!(true))]),
            ("expired_stock", "expired_stock", [("dispose", json!("dispose")), ("continue", json!("continue"))]),
            ("safety_stock_basis", "safety_stock_basis", [("quantity", json!("quantity")), ("ratio", json!("ratio"))]),
            ("holding_cost_basis", "holding_cost_basis", [("ending", json!("ending")), ("average", json!("average"))]),
            ("lot_sizing", "lot_sizes", [("enforce", json!(true)), ("ignore", json!(false))]),
        ];
        for (flag, name, values) in flags {
            let with = |value: &Value| {
                let mut v = base.clone();
                if name == "lot_sizes" {
                    v["config"]["constraints"][name] = value.clone();
                } else {
                    v["config"][name] = value.clone();
                }
                v
            };
            let plans: Vec<Value> = values.iter().map(|(_, value)| plan(&run(&with(value)))).collect();
            assert_ne!(plans[0], plans[1], "{solver} {flag}: the test does not tell the values apart");
            for (i, (word, _)) in values.iter().enumerate() {
                // The config says the opposite.
                let mut v = with(&values[1 - i].1);
                match flag {
                    "holding_cost_basis" => set(&mut v, "locations", flag, json!(word), |_| true),
                    "lot_sizing" => {
                        set(&mut v, "item_locations", flag, json!(word), |_| true);
                        set(&mut v, "transport_routes", flag, json!(word), |_| true);
                    }
                    _ => set(&mut v, "item_locations", flag, json!(word), dc),
                }
                assert_eq!(plan(&run(&v)), plans[i], "{solver} {flag} {word}");
            }
        }
    }
}

#[test]
fn each_item_follows_its_own_flag() {
    for solver in all_solvers() {
        // A stays with the closest plant, B may come from the cheap one.
        let mut v = network(solver);
        set(&mut v, "item_locations", "sourcing_mode", json!("dynamic"), at("DC", "B"));
        let r = run(&v);
        assert_eq!(from(&r, "FAR", "A"), 0, "{solver}");
        assert!(from(&r, "FAR", "B") > 0, "{solver}: {}", brief(&r));

        // 80 in stock, usable for two weeks, 21 of them are sold.
        let mut v = network(solver);
        set(&mut v, "item_locations", "expired_stock", json!("continue"), at("DC", "B"));
        let r = run(&v);
        let total = |sku: &str, f: fn(&scm_lp_optimizer::schema::SkuPsiDetailRow) -> f64| weekly(&r, "DC", sku, f).iter().sum::<f64>();
        assert!(total("A", |r| r.expired_qty) >= 59.0 && total("A", |r| r.over_age_qty) == 0.0, "{solver}: {}", brief(&r));
        assert!(total("B", |r| r.expired_qty) == 0.0 && total("B", |r| r.over_age_qty) > 0.0, "{solver}: {}", brief(&r));

        // The flags of the item count for production, those of the route for transport.
        let mut v = network(solver);
        set(&mut v, "item_locations", "lot_sizing", json!("ignore"), at("NEAR", "B"));
        set(&mut v, "transport_routes", "lot_sizing", json!("ignore"), |r| r["sku"] == "B");
        set(&mut v, "transport_routes", "min_shipping_qty", json!(7), |_| true);
        set(&mut v, "transport_routes", "shipping_lot_size", json!(7), |_| true);
        let r = run(&v);
        let whole = |loc: &str, sku: &str, lot: f64, f: fn(&scm_lp_optimizer::schema::SkuPsiDetailRow) -> f64| {
            weekly(&r, loc, sku, f).iter().all(|q| q % lot == 0.0)
        };
        assert!(whole("NEAR", "A", 15.0, |r| r.production_qty as f64) && whole("DC", "A", 7.0, |r| r.transport_in_qty as f64), "{solver}");
        assert!(!whole("NEAR", "B", 15.0, |r| r.production_qty as f64), "{solver}: {}", brief(&r));
        assert!(!whole("DC", "B", 7.0, |r| r.transport_in_qty as f64), "{solver}: {}", brief(&r));
    }
}

/// The largest quantity is part of what `lot_sizing` switches.
#[test]
fn the_maximum_lot_is_switched_per_item_and_route() {
    for solver in all_solvers() {
        let mut v = json!({
            "config": {"solver": solver},
            "facts": rows([facts("P", "RAW", &[0.0; 3]), facts("P", "A", &[0.0, 50.0, 50.0]), facts("P", "B", &[0.0, 50.0, 50.0])]),
            "lines": [{"location": "P", "line_id": "L", "max_capacity": 1000.0}],
            "bom": SKUS.map(|s| json!({"target_location": "P", "parent_sku": s, "child_sku": "RAW", "quantity": 1.0, "line_id": "L"})),
            "item_locations": SKUS.map(|s| json!({"location": "P", "sku": s, "max_production_qty": 20}))
        });
        set(&mut v, "item_locations", "lot_sizing", json!("ignore"), at("P", "B"));
        let r = run(&v);
        assert_eq!(weekly(&r, "P", "A", |r| r.production_qty as f64), [20.0; 3], "{solver}");
        assert_eq!(weekly(&r, "P", "B", |r| r.shortage_qty), [0.0; 3], "{solver}");
    }
}

/// Demand of the last two weeks can only be met in part. Lost sales are given up, backorders wait.
#[test]
fn the_demand_policy_is_set_per_location() {
    for solver in all_solvers() {
        let mut v = json!({
            "config": {"solver": solver},
            "facts": rows([facts("EAST", "A", &[60.0, 10.0, 10.0]), facts("WEST", "A", &[60.0, 10.0, 10.0])]),
            "item_locations": [
                {"location": "EAST", "sku": "A", "weekly_procurement_capacity": 40.0, "demand_policy": "backorder", "max_delay_weeks": 2},
                {"location": "WEST", "sku": "A", "weekly_procurement_capacity": 40.0}]
        });
        let check = |v: &Value| {
            let r = run(v);
            assert_eq!(weekly(&r, "EAST", "A", |r| r.backlog_qty), [20.0, 0.0, 0.0], "{solver}: {}", brief(&r));
            assert_eq!(weekly(&r, "WEST", "A", |r| r.procurement_in_qty as f64), [40.0, 10.0, 10.0], "{solver}: {}", brief(&r));
        };
        check(&v);
        // The other way round: the item is listed, and one location is taken out.
        v["backorder_skus"] = json!(["A"]);
        v["item_locations"][0]["demand_policy"] = Value::Null;
        v["item_locations"][1]["demand_policy"] = json!("lost");
        check(&v);
        v["item_locations"][1]["max_delay_weeks"] = json!(1);
        assert!(try_run(&v).unwrap_err().contains("demand_policy"));
    }
}

#[test]
fn a_manual_line_is_left_out_with_a_warning() {
    for solver in all_solvers() {
        let mut v = json!({
            "config": {"solver": solver},
            "facts": rows([facts("P", "RAW", &[0.0; 2]), facts("P", "A", &[50.0, 50.0]), facts("P", "B", &[10.0, 10.0])]),
            "lines": [{"location": "P", "line_id": "L1", "max_capacity": 30.0}, {"location": "P", "line_id": "L2", "max_capacity": 30.0}],
            "bom": [{"target_location": "P", "parent_sku": "A", "child_sku": "RAW", "quantity": 1.0, "line_id": "L1"},
                    {"target_location": "P", "parent_sku": "B", "child_sku": "RAW", "quantity": 1.0, "line_id": "L2"}],
            "line_eligibility": [{"location": "P", "sku": "A", "line_id": "L2", "usage": "auto"}]
        });
        let r = run(&v);
        assert!(!r.alt_line_usage.is_empty(), "{solver}");
        assert!(warned(&r, "manual_source_could_help").is_empty());
        v["line_eligibility"][0]["usage"] = json!("manual");
        let r = run(&v);
        assert!(r.alt_line_usage.is_empty(), "{solver}");
        assert_eq!(weekly(&r, "P", "A", |r| r.production_qty as f64), [30.0; 2], "{solver}: {}", brief(&r));
        assert_eq!(warned(&r, "manual_source_could_help"), [("P".to_string(), "A".to_string())], "{solver}");
        // As if the row were not there.
        let mut without = v.clone();
        without["line_eligibility"] = json!([]);
        assert_eq!(plan(&run(&without))["sku_psi_details"], plan(&r)["sku_psi_details"], "{solver}");
        // Nothing is short: nothing to report.
        set(&mut v, "facts", "sales_qty", json!(5.0), |r| r["sku"] == "A");
        assert!(warned(&run(&v), "manual_source_could_help").is_empty(), "{solver}");
    }
}

/// The shortage shows at the DC, but the line that could help is at the plant, or further up at its supplier.
#[test]
fn a_manual_source_upstream_of_the_shortage_is_reported() {
    for solver in all_solvers() {
        let mut v = json!({
            "config": {"solver": solver},
            "facts": rows([facts("S", "RAW", &[0.0; 4]), facts("S", "PART", &[0.0; 4]), facts("P", "PART", &[0.0; 4]),
                           facts("P", "A", &[0.0; 4]), facts("DC", "A", &[0.0, 0.0, 50.0, 50.0]), facts("DC", "B", &[1.0; 4])]),
            "lines": [{"location": "S", "line_id": "S1", "max_capacity": 500.0}, {"location": "S", "line_id": "S2", "max_capacity": 500.0},
                      {"location": "P", "line_id": "L1", "max_capacity": 10.0}, {"location": "P", "line_id": "L2", "max_capacity": 500.0}],
            "bom": [{"target_location": "S", "parent_sku": "PART", "child_sku": "RAW", "quantity": 1.0, "line_id": "S1"},
                    {"target_location": "P", "parent_sku": "A", "child_sku": "PART", "quantity": 1.0, "line_id": "L1"}],
            "transport_routes": [{"from_location": "S", "to_location": "P", "sku": "PART", "transport_lt": 0},
                                 {"from_location": "P", "to_location": "DC", "sku": "A", "transport_lt": 0}],
            "init_inventory": [{"location": "DC", "sku": "B", "qty": 4.0}],
            "line_eligibility": [{"location": "P", "sku": "A", "line_id": "L2", "usage": "manual"},
                                 {"location": "S", "sku": "PART", "line_id": "S2", "usage": "manual"},
                                 {"location": "P", "sku": "B", "line_id": "L2", "usage": "manual"}]
        });
        let r = run(&v);
        // Not B: it is not short.
        let expected = [("P".to_string(), "A".to_string()), ("S".to_string(), "PART".to_string())];
        assert_eq!(warned(&r, "manual_source_could_help"), expected, "{solver}: {}", brief(&r));
        assert!(r.warnings.iter().any(|w| w.code == "manual_source_could_help" && w.message.contains("DC / A")), "{solver}");
        set(&mut v, "facts", "sales_qty", json!(1.0), |r| r["sku"] == "A");
        assert!(warned(&run(&v), "manual_source_could_help").is_empty(), "{solver}");
    }
}

/// `SLOW` is cheap and slow, `FAST` fast.
fn two_routes(solver: &str) -> Value {
    json!({
        "config": {"solver": solver},
        "facts": rows([facts("DC", "A", &[10.0; 5]), facts("SLOW", "A", &[0.0; 5]), facts("FAST", "A", &[0.0; 5])]),
        "init_inventory": [{"location": "DC", "sku": "A", "qty": 10.0}],
        "item_locations": [{"location": "SLOW", "sku": "A", "can_procure": true}, {"location": "FAST", "sku": "A", "can_procure": true}],
        "transport_routes": [
            {"from_location": "SLOW", "to_location": "DC", "sku": "A", "transport_lt": 2, "transport_cost_per_unit": 1.0},
            {"from_location": "FAST", "to_location": "DC", "sku": "A", "transport_lt": 1, "transport_cost_per_unit": 5.0}]
    })
}

#[test]
fn a_manual_route_is_left_out() {
    for solver in all_solvers() {
        for dynamic in [false, true] {
            for quota in [false, true] {
                let mut v = two_routes(solver);
                v["config"]["dynamic_sourcing"] = json!(dynamic);
                if quota {
                    set(&mut v, "transport_routes", "quota_pct", json!(50.0), |_| true);
                    set(&mut v, "transport_routes", "shipping_lot_size", json!(2), |_| true);
                }
                v["transport_routes"][1]["usage"] = json!("manual");
                let r = run(&v);
                assert_eq!((from(&r, "SLOW", "A"), from(&r, "FAST", "A")), (30, 0), "{solver} {dynamic} {quota}: {}", brief(&r));
                assert_eq!(weekly(&r, "DC", "A", |r| r.shortage_qty), [0.0, 10.0, 0.0, 0.0, 0.0], "{solver}");
                assert_eq!(warned(&r, "manual_source_could_help"), [("DC".to_string(), "A".to_string())], "{solver}");
                assert!(warned(&r, "cheaper_route_not_used").is_empty());
                let mut without = v.clone();
                without["transport_routes"].as_array_mut().unwrap().remove(1);
                assert_eq!(plan(&run(&without))["sku_psi_details"], plan(&r)["sku_psi_details"], "{solver} {dynamic} {quota}");
            }
        }
    }
}

/// With manual routes only, nothing new arrives, and the item is not bought instead. What is firm or on its way
/// stays, and is taken from the source.
#[test]
fn firm_arrivals_on_manual_routes_stay_in_the_plan() {
    for solver in all_solvers() {
        for mode in ["scipy", "glop"] {
            for dynamic in [false, true] {
                let mut v = two_routes(solver);
                v["config"]["formulation_mode"] = json!(mode);
                v["config"]["dynamic_sourcing"] = json!(dynamic);
                v["item_locations"].as_array_mut().unwrap().push(json!({"location": "FAST", "sku": "A", "can_procure": true, "safety_stock_weeks": 2.0}));
                set(&mut v, "transport_routes", "usage", json!("manual"), |_| true);
                let r = run(&v);
                let at = format!("{solver} {mode} {dynamic}");
                assert_eq!(weekly(&r, "DC", "A", |r| r.shortage_qty), [0.0, 10.0, 10.0, 10.0, 10.0], "{at}: {}", brief(&r));
                assert!(weekly(&r, "DC", "A", |r| r.procurement_in_qty as f64).iter().all(|&q| q == 0.0), "{at}");
                // The source keeps no safety stock for demand it is not asked to serve.
                assert!(weekly(&r, "FAST", "A", |r| r.safety_stock_target).iter().all(|&q| q == 0.0), "{at}");

                for row in v["facts"].as_array_mut().unwrap().iter_mut().filter(|r| r["location"] == "DC" && r["week_start"] == W[2]) {
                    row["replenishment_qty"] = json!(7);
                    row["is_fixed"] = json!(true);
                }
                v["scheduled_receipts"] = json!([{"location": "DC", "sku": "A", "due_week": W[3], "qty": 4.0}]);
                let r = run(&v);
                assert_eq!(weekly(&r, "DC", "A", |r| r.transport_in_qty as f64), [0.0, 0.0, 7.0, 0.0, 0.0], "{at}: {}", brief(&r));
                assert_eq!(weekly(&r, "DC", "A", |r| r.scheduled_receipt_qty), [0.0, 0.0, 0.0, 4.0, 0.0], "{at}");
                let shipped: f64 = ["SLOW", "FAST"].iter().flat_map(|l| weekly(&r, l, "A", |r| r.transport_out_qty)).sum();
                assert_eq!(shipped, 7.0, "{at}: {}", brief(&r));
            }
        }
    }
}

/// 30 per week can be bought; 10, 10, 10, 10 and 100 are needed.
fn peak(solver: &str) -> Value {
    json!({
        "config": {"solver": solver},
        "facts": rows([facts("DC", "A", &[10.0, 10.0, 10.0, 10.0, 100.0]), facts("DC", "B", &[10.0, 10.0, 10.0, 10.0, 100.0])]),
        "item_locations": SKUS.map(|s| json!({"location": "DC", "sku": s, "weekly_procurement_capacity": 30.0}))
    })
}

#[test]
fn stock_is_not_built_up_earlier_than_allowed() {
    for solver in all_solvers() {
        let mut v = peak(solver);
        v["item_locations"][0]["prebuild_max_weeks"] = json!(1);
        let r = run(&v);
        // One week ahead: only the 4th week can buy for the 5th, up to its capacity.
        let stock = weekly(&r, "DC", "A", |r| r.ending_inv);
        assert!(stock[..3].iter().all(|&q| q <= 10.0), "{solver}: {}", brief(&r));
        assert_eq!(weekly(&r, "DC", "A", |r| r.shortage_qty)[4], 40.0, "{solver}: {}", brief(&r));
        let cause = r.root_causes.iter().find(|c| c.sku == "A" && c.shortage_qty > 0.0).unwrap();
        assert!(cause.factors.iter().all(|f| !f.summary.contains("prebuild_max_weeks")), "{solver}: the last week before had room");
        // The other item is free.
        assert_eq!(weekly(&r, "DC", "B", |r| r.shortage_qty), [0.0; 5], "{solver}: {}", brief(&r));
        assert!(warned(&r, "prebuild_limit_exceeded").is_empty(), "{solver}");
        let c = r.cost_summary.unwrap();
        assert_eq!((c.final_plan.excess_inventory_penalty, c.solver_solution.excess_inventory_penalty.round()), (0.0, 0.0), "{solver}");

        // 0: nothing but the safety stock is kept.
        v["item_locations"][0]["prebuild_max_weeks"] = json!(0);
        let r = run(&v);
        assert_eq!(weekly(&r, "DC", "A", |r| r.ending_inv), [0.0; 5], "{solver}: {}", brief(&r));
        assert_eq!(weekly(&r, "DC", "A", |r| r.shortage_qty)[4], 70.0, "{solver}");
        let cause = r.root_causes.iter().find(|c| c.sku == "A" && c.shortage_qty > 0.0).unwrap();
        assert!(cause.factors.iter().any(|f| f.summary.contains("prebuild_max_weeks")), "{solver}: {cause:?}");
        v["item_locations"][0]["safety_stock_qty"] = json!(8.0);
        assert_eq!(weekly(&run(&v), "DC", "A", |r| r.ending_inv)[..4], [8.0; 4], "{solver}");

        // Far enough ahead, the limit changes nothing.
        let mut v = peak(solver);
        let free = plan(&run(&v));
        v["item_locations"][0]["prebuild_max_weeks"] = json!(5);
        assert_eq!(plan(&run(&v))["sku_psi_details"], free["sku_psi_details"], "{solver}");
    }
}

#[test]
fn lots_and_what_is_already_there_may_pass_the_prebuild_limit() {
    for solver in all_solvers() {
        // A lot covers five weeks; it is still bought.
        let mut v = peak(solver);
        set(&mut v, "facts", "sales_qty", json!(10.0), |_| true);
        v["item_locations"][0] = json!({"location": "DC", "sku": "A", "min_procurement_qty": 50, "purchase_lot_size": 50, "prebuild_max_weeks": 1});
        let r = run(&v);
        assert_eq!(weekly(&r, "DC", "A", |r| r.shortage_qty), [0.0; 5], "{solver}: {}", brief(&r));
        if solver == "milp" {
            assert!(warned(&r, "prebuild_limit_exceeded").is_empty(), "{}", brief(&r));
            assert_eq!(weekly(&r, "DC", "A", |r| r.procurement_in_qty as f64), [50.0, 0.0, 0.0, 0.0, 0.0], "{}", brief(&r));
        } else {
            // The LP rounds every order up to a lot, with or without the limit; the warning tells.
            assert_eq!(warned(&r, "prebuild_limit_exceeded").len(), 1, "{solver}");
            v["item_locations"][0]["prebuild_max_weeks"] = Value::Null;
            assert_eq!(weekly(&run(&v), "DC", "A", |r| r.ending_inv), weekly(&r, "DC", "A", |r| r.ending_inv), "{solver}");
        }

        // Opening stock and receipts on their way are not prebuilt.
        let mut v = peak(solver);
        set(&mut v, "facts", "sales_qty", json!(10.0), |_| true);
        v["item_locations"][0]["prebuild_max_weeks"] = json!(0);
        v["init_inventory"] = json!([{"location": "DC", "sku": "A", "qty": 25.0}]);
        v["scheduled_receipts"] = json!([{"location": "DC", "sku": "A", "due_week": W[1], "qty": 20.0}]);
        let r = run(&v);
        assert_eq!(weekly(&r, "DC", "A", |r| r.ending_inv), [15.0, 25.0, 15.0, 5.0, 0.0], "{solver}: {}", brief(&r));
        assert!(warned(&r, "prebuild_limit_exceeded").is_empty(), "{solver}");
        assert_eq!(r.cost_summary.unwrap().final_plan.excess_inventory_penalty, 0.0, "{solver}");
    }
}

/// Opening stock that nobody needs yet stays where it is: it is not shipped or processed to get below the limit.
#[test]
fn the_prebuild_limit_does_not_push_stock_on() {
    for solver in all_solvers() {
        let mut v = json!({
            "config": {"solver": solver},
            "facts": rows([facts("P", "RAW", &[0.0; 5]), facts("P", "A", &[0.0; 5]), facts("DC", "A", &[10.0; 5])]),
            "locations": [{"location": "P", "holding_cost": 1.0}, {"location": "DC", "holding_cost": 2.0}],
            "lines": [{"location": "P", "line_id": "L", "max_capacity": 1000.0}],
            "bom": [{"target_location": "P", "parent_sku": "A", "child_sku": "RAW", "quantity": 1.0, "line_id": "L"}],
            "transport_routes": [{"from_location": "P", "to_location": "DC", "sku": "A", "transport_lt": 1}],
            "init_inventory": [{"location": "P", "sku": "RAW", "qty": 300.0}, {"location": "P", "sku": "A", "qty": 200.0},
                               {"location": "DC", "sku": "A", "qty": 40.0}],
            "item_locations": [{"location": "P", "sku": "RAW", "can_procure": true}, {"location": "P", "sku": "A"}, {"location": "DC", "sku": "A"}]
        });
        let free = run(&v);
        set(&mut v, "item_locations", "prebuild_max_weeks", json!(0), |_| true);
        let r = run(&v);
        assert_eq!(weekly(&r, "P", "A", |r| r.production_qty as f64), [0.0; 5], "{solver}: {}", brief(&r));
        assert_eq!(plan(&r)["sku_psi_details"], plan(&free)["sku_psi_details"], "{solver}: {}{}", brief(&free), brief(&r));
        assert!(warned(&r, "prebuild_limit_exceeded").is_empty(), "{solver}");
        assert_eq!(r.cost_summary.unwrap().solver_solution.excess_inventory_penalty.round(), 0.0, "{solver}");
    }
}

/// Strict priorities serve one class after the other, but not by building up stock too early.
#[test]
fn the_prebuild_limit_holds_with_strict_priorities() {
    for solver in all_solvers() {
        let mut v = peak(solver);
        v["config"]["demand_priority"] = json!("strict");
        v["item_locations"][0]["prebuild_max_weeks"] = json!(0);
        v["demand_classes"] = json!([{"demand_class": "KEY", "priority": 1}]);
        v["demand_details"] = json!([{"location": "DC", "sku": "A", "week_start": W[4], "demand_class": "KEY", "qty": 90.0}]);
        let r = run(&v);
        assert_eq!(weekly(&r, "DC", "A", |r| r.ending_inv), [0.0; 5], "{solver}: {}", brief(&r));
    }
}

#[test]
fn flags_that_cannot_be_meant_are_rejected() {
    let item = |field: &'static str, value: Value| {
        let mut v = network("lp");
        set(&mut v, "item_locations", field, value, at("DC", "A"));
        v
    };
    let mut cases: Vec<(Value, &str)> = Vec::new();
    let words = ["sourcing_mode", "expired_stock", "lot_sizing", "safety_stock_basis", "demand_policy"];
    cases.extend(words.map(|f| (item(f, json!("other")), "unknown variant")));
    for (table, field) in [("locations", "holding_cost_basis"), ("transport_routes", "usage"), ("transport_routes", "lot_sizing")] {
        let mut v = network("lp");
        v[table][0][field] = json!("other");
        cases.push((v, "unknown variant"));
    }
    cases.push((item("prebuild_max_weeks", json!(-1)), "prebuild_max_weeks"));
    let mut v = network("lp");
    set(&mut v, "item_locations", "expired_stock", json!("continue"), at("NEAR", "A"));
    cases.push((v, "shelf_life_weeks"));
    let mut v = network("lp");
    set(&mut v, "item_locations", "sourcing_mode", json!("dynamic"), at("NEAR", "A"));
    cases.push((v, "納品先"));
    let mut v = item("sourcing_mode", json!("dynamic"));
    v["config"]["formulation_mode"] = json!("glop");
    cases.push((v, "glop"));
    for (v, text) in cases {
        let e = try_run(&v).unwrap_err();
        assert!(e.contains(text), "{text}: {e}");
    }

    // None of them with the legacy mode.
    let legacy = |v: &mut Value| {
        v["config"]["legacy_openscm_parity"] = json!(true);
        v["item_locations"].as_array_mut().unwrap().iter_mut().for_each(|i| {
            i.as_object_mut().unwrap().remove("shelf_life_weeks");
            i.as_object_mut().unwrap().remove("max_production_qty");
        });
    };
    let mut v = network("lp");
    legacy(&mut v);
    v["line_eligibility"] = json!([{"location": "NEAR", "sku": "A", "line_id": "L"}]);
    try_run(&v).unwrap();
    for (table, field, value) in [
        ("item_locations", "sourcing_mode", json!("fixed")),
        ("item_locations", "expired_stock", json!("dispose")),
        ("item_locations", "lot_sizing", json!("enforce")),
        ("item_locations", "safety_stock_basis", json!("quantity")),
        ("item_locations", "demand_policy", json!("lost")),
        ("item_locations", "prebuild_max_weeks", json!(3)),
        ("transport_routes", "usage", json!("auto")),
        ("transport_routes", "lot_sizing", json!("enforce")),
        ("line_eligibility", "usage", json!("auto")),
        ("locations", "holding_cost_basis", json!("ending")),
    ] {
        let mut v = v.clone();
        v[table][0][field] = value;
        assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"), "{table}.{field}");
    }
}
