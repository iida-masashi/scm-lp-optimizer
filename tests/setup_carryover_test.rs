//! A line that is still set up for an item from the week before needs no new setup
//! (`lines.setup_carryover`, MILP).

use crate::common;

use common::{facts, try_run};
use serde_json::{json, Value};

/// Plant `P` makes the items from `R` on line `L`: 40 hours, one unit per hour.
fn case(demand: &[(&str, &[f64])]) -> Value {
    let mut rows = facts("P", "R", &vec![0.0; demand[0].1.len()]);
    let (mut bom, mut items) = (Vec::new(), vec![json!({"location": "P", "sku": "R", "can_procure": true})]);
    for (sku, sales) in demand {
        rows.extend(facts("P", sku, sales));
        bom.push(json!({"target_location": "P", "parent_sku": sku, "child_sku": "R", "quantity": 1, "line_id": "L", "rate_per_hour": 1}));
        items.push(json!({"location": "P", "sku": sku, "setup_cost": 100}));
    }
    json!({
        "config": {"solver": "milp", "milp_relative_gap": 0.0, "holding_cost": 1.0, "terminal_inventory_value_ratio": 0.0},
        "facts": rows, "bom": bom, "item_locations": items,
        "lines": [{"location": "P", "line_id": "L", "max_capacity": 40, "available_hours_per_week": 40, "setup_carryover": true}],
    })
}

#[test]
fn solvers_without_setups_warn_and_wrong_input_is_rejected() {
    let mut v = case(&[("A", &[20.0, 20.0])]);
    v["config"]["solver"] = json!("lp");
    let resp = try_run(&v).unwrap();
    let hits: Vec<_> = resp.warnings.iter().filter(|w| w.code == "milp_only_setting").collect();
    assert!(hits.len() == 1 && hits[0].location.as_deref() == Some("P") && hits[0].message.contains("setup_carryover"), "{hits:?}");
    // Otherwise the plan is the one without the flag.
    let mut off = v.clone();
    off["lines"][0].as_object_mut().unwrap().remove("setup_carryover");
    let off = try_run(&off).unwrap();
    assert_eq!((&resp.facts.len(), &resp.sku_psi_details, &resp.cost_summary), (&off.facts.len(), &off.sku_psi_details, &off.cost_summary));

    v["config"]["legacy_openscm_parity"] = json!(true);
    assert!(try_run(&v).unwrap_err().contains("legacy_openscm_parity"));

    // The item of the start needs a line that keeps its setup.
    let mut v = case(&[("A", &[20.0, 20.0])]);
    v["config"]["solver"] = json!("lp");
    v["lines"][0]["setup_item"] = json!("A");
    assert!(try_run(&v).is_ok());
    v["lines"][0]["setup_carryover"] = json!(false);
    let e = try_run(&v).unwrap_err();
    assert!(e.contains("lines.setup_item") && e.contains("P/L"), "{e}");
    v["lines"][0]["setup_item"] = json!(" ");
    assert!(try_run(&v).is_ok(), "an empty cell of a table");
}

#[cfg(feature = "highs")]
mod milp {
    use super::*;
    use common::{brief, for_seeds, run, weekly, W};
    use scm_lp_optimizer::schema::{CostBreakdown, OptimizeResponsePayload};
    use std::collections::HashMap;

    fn made(r: &OptimizeResponsePayload, sku: &str) -> Vec<f64> {
        weekly(r, "P", sku, |r| r.production_qty as f64)
    }

    /// Weeks in which a setup of the item starts.
    fn starts(r: &OptimizeResponsePayload, sku: &str) -> Vec<bool> {
        let rows = r.line_utilizations.iter().filter(|u| u.line_id == "L");
        rows.map(|u| u.sku_breakdown.iter().any(|b| b.sku == sku && b.setup_start)).collect()
    }

    fn setup_cost(r: &OptimizeResponsePayload) -> (f64, f64) {
        let s = r.cost_summary.as_ref().unwrap();
        (s.solver_solution.setup, s.final_plan.setup)
    }

    fn same_cost(r: &OptimizeResponsePayload) {
        let s = r.cost_summary.as_ref().unwrap();
        assert!((s.solver_solution.total - s.final_plan.total).abs() < 0.05, "{s:?}{}", brief(r));
    }

    /// Set a field of the item (rows of `item_locations` after `R`, in the order of `case`).
    fn item(v: &mut Value, i: usize, field: &str, value: Value) {
        v["item_locations"][i + 1][field] = value;
    }

    fn firm(v: &mut Value, sku: &str, week: usize, qty: i64) {
        let rows = v["facts"].as_array_mut().unwrap();
        let row = rows.iter_mut().find(|f| f["sku"] == sku && f["week_start"] == W[week]).unwrap();
        row["production_qty"] = json!(qty);
        row["is_fixed"] = json!(true);
    }

    /// What must hold on line `L` in any plan without firm quantities. `items`: `(sku, setup hours, minimum, lot)`.
    fn check_line(v: &Value, r: &OptimizeResponsePayload, items: &[(&str, f64, f64, f64)], weeks: usize) {
        let plan: Vec<_> = items.iter().map(|i| (made(r, i.0), starts(r, i.0))).collect();
        let at = || format!("{v}{}\n{plan:?}", brief(r));
        // The item the line is set up for, what its run has made, and the least it has to make.
        let least = |i: usize| items[i].2.max(1.0);
        let mut state: Option<(usize, f64, f64)> = items.iter().position(|i| v["lines"][0]["setup_item"] == i.0).map(|i| (i, 0.0, 0.0));
        let finished = |state: Option<(usize, f64, f64)>| {
            if let Some((i, q, least)) = state {
                assert!(q >= least && q % items[i].3 == 0.0, "run of {} makes {q}: {}", items[i].0, at());
            }
        };
        for (t, u) in r.line_utilizations.iter().filter(|u| u.line_id == "L").enumerate().take(weeks) {
            let new: Vec<usize> = (0..items.len()).filter(|&i| plan[i].1[t]).collect();
            assert!(new.len() <= 1, "two setups in week {t}: {}", at());
            let used: f64 = plan.iter().map(|p| p.0[t]).sum::<f64>() + new.iter().map(|&i| items[i].1).sum::<f64>();
            assert!(used <= u.max_capacity_quantity + 1e-6, "week {t} uses {used}: {}", at());
            for (i, p) in plan.iter().enumerate().filter(|(i, p)| p.0[t] > 0.0 && !new.contains(i)) {
                let Some(s) = state.as_mut().filter(|s| s.0 == i) else { panic!("{} without a setup in week {t}: {}", items[i].0, at()) };
                s.1 += p.0[t];
            }
            if let Some(&i) = new.first() {
                finished(state);
                state = Some((i, plan[i].0[t], least(i)));
            }
        }
        finished(state);
    }

    #[test]
    fn a_run_over_two_weeks_needs_one_setup() {
        let mut v = case(&[("A", &[36.0, 40.0])]);
        item(&mut v, 0, "setup_time_hours", json!(4));
        let on = run(&v);
        assert_eq!((made(&on, "A"), starts(&on, "A")), (vec![36.0, 40.0], vec![true, false]));
        assert_eq!(setup_cost(&on), (100.0, 100.0));
        same_cost(&on);

        v["lines"][0]["setup_carryover"] = json!(false);
        let off = run(&v);
        assert_eq!(made(&off, "A"), [36.0, 36.0], "the second setup takes time as well");
        assert_eq!(setup_cost(&off), (200.0, 200.0));
        assert_eq!(starts(&off, "A"), [false, false], "only reported with the setting");
        assert!(!serde_json::to_string(&off).unwrap().contains("setup_start"));
    }

    #[test]
    fn the_item_set_up_at_the_start_needs_no_setup() {
        let mut v = case(&[("A", &[40.0, 40.0, 0.0]), ("B", &[0.0, 0.0, 36.0])]);
        v["bom"][0]["fixed_quantity"] = json!(7);
        (0..2).for_each(|i| item(&mut v, i, "setup_time_hours", json!(4)));
        v["lines"][0]["setup_item"] = json!("A");
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![40.0, 40.0, 0.0], vec![false; 3]));
        assert_eq!((made(&resp, "B"), starts(&resp, "B")), (vec![0.0, 0.0, 36.0], vec![false, false, true]));
        assert_eq!(setup_cost(&resp), (100.0, 100.0));
        assert_eq!(weekly(&resp, "P", "R", |r| r.bom_demand_qty), [40.0, 40.0, 36.0], "no fixed material either");
        same_cost(&resp);

        // Without it, the first week loses the time of a setup.
        v["lines"][0]["setup_item"] = json!(null);
        let resp = run(&v);
        assert_eq!((made(&resp, "A")[0], setup_cost(&resp)), (36.0, (200.0, 200.0)));

        // The setup of another item ends the state.
        let mut v = case(&[("A", &[0.0, 20.0]), ("B", &[40.0, 0.0])]);
        v["lines"][0]["setup_item"] = json!("A");
        let resp = run(&v);
        assert_eq!((starts(&resp, "A"), starts(&resp, "B")), (vec![false, true], vec![true, false]));
    }

    #[test]
    fn the_run_of_the_start_has_lots_but_no_minimum() {
        // What it has made before the horizon is not known.
        let mut v = case(&[("A", &[10.0, 0.0]), ("B", &[0.0, 40.0])]);
        item(&mut v, 0, "min_production_qty", json!(30));
        item(&mut v, 0, "production_lot_size", json!(5));
        assert_eq!(made(&run(&v), "A"), [30.0, 0.0]);
        v["lines"][0]["setup_item"] = json!("A");
        assert_eq!(made(&run(&v), "A"), [10.0, 0.0]);
        // Nor does it have to make anything.
        v["facts"][2]["sales_qty"] = json!(0);
        assert_eq!((&v["facts"][2]["sku"], &v["facts"][2]["week_start"]), (&json!("A"), &json!(W[0])));
        assert_eq!(made(&run(&v), "A"), [0.0, 0.0]);
        // A later run of the item has its minimum again.
        let mut v = case(&[("A", &[10.0, 0.0, 10.0]), ("B", &[0.0, 40.0, 0.0])]);
        v["config"]["holding_cost"] = json!(20);
        item(&mut v, 0, "min_production_qty", json!(15));
        v["lines"][0]["setup_item"] = json!("A");
        assert_eq!(made(&run(&v), "A"), [10.0, 0.0, 15.0]);
    }

    #[test]
    fn a_setup_item_that_the_line_does_not_make_is_reported() {
        let mut v = case(&[("A", &[20.0, 20.0])]);
        let without = run(&v);
        v["lines"][0]["setup_item"] = json!("R");
        let resp = run(&v);
        let hits: Vec<_> = resp.warnings.iter().filter(|w| w.code == "setup_item_not_on_line").collect();
        assert!(hits.len() == 1 && hits[0].location.as_deref() == Some("P") && hits[0].sku.as_deref() == Some("R"), "{hits:?}");
        assert_eq!((made(&resp, "A"), setup_cost(&resp)), (made(&without, "A"), setup_cost(&without)));
    }

    #[test]
    fn another_items_setup_ends_the_state() {
        let resp = run(&case(&[("A", &[20.0, 0.0, 20.0]), ("B", &[0.0, 10.0, 0.0])]));
        // A must not be cheap to make in advance.
        assert!(setup_cost(&resp).1 <= 300.0);
        let mut v = case(&[("A", &[40.0, 0.0, 40.0]), ("B", &[0.0, 40.0, 0.0])]);
        let resp = run(&v);
        assert_eq!((starts(&resp, "A"), starts(&resp, "B")), (vec![true, false, true], vec![false, true, false]));
        assert_eq!(setup_cost(&resp), (300.0, 300.0));
        // With nothing in between, the state outlasts an idle week.
        v["facts"][7]["sales_qty"] = json!(0);
        assert_eq!((&v["facts"][7]["sku"], &v["facts"][7]["week_start"]), (&json!("B"), &json!(W[1])));
        v["config"]["holding_cost"] = json!(100);
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![40.0, 0.0, 40.0], vec![true, false, false]));
    }

    #[test]
    fn one_setup_per_week_but_two_items() {
        // Three items are needed every week. Without setup costs the line changes once a week, so a week
        // holds the item of the week before and one more.
        let mut v = case(&[("A", &[5.0; 4]), ("B", &[5.0; 4]), ("C", &[5.0; 4])]);
        (0..3).for_each(|i| item(&mut v, i, "setup_cost", json!(0)));
        let resp = run(&v);
        check_line(&v, &resp, &[("A", 0.0, 0.0, 1.0), ("B", 0.0, 0.0, 1.0), ("C", 0.0, 0.0, 1.0)], 4);
        let short = |r: &OptimizeResponsePayload| r.sku_psi_details.iter().map(|r| r.shortage_qty).sum::<f64>();
        assert_eq!(short(&resp), 15.0, "two of the items in the first week and one in the second{}", brief(&resp));
        v["lines"][0]["setup_carryover"] = json!(false);
        assert_eq!(short(&run(&v)), 0.0);
    }

    #[test]
    fn lots_apply_to_the_run() {
        let mut v = case(&[("A", &[25.0, 35.0, 40.0])]);
        v["config"]["holding_cost"] = json!(30);
        item(&mut v, 0, "production_lot_size", json!(50));
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![25.0, 35.0, 40.0], vec![true, false, false]));
        same_cost(&resp);

        // 90 at least: no week can hold it, and a weekly maximum below the minimum is no contradiction.
        let mut v = case(&[("A", &[25.0, 30.0, 26.0])]);
        v["config"]["holding_cost"] = json!(30);
        item(&mut v, 0, "min_production_qty", json!(90));
        item(&mut v, 0, "max_production_qty", json!(35));
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![25.0, 30.0, 35.0], vec![true, false, false]));
        // The same for lots, unless weeks without setups are planned in whole lots.
        item(&mut v, 0, "production_lot_size", json!(45));
        v["config"]["discrete_weeks"] = json!({"setups": 52});
        assert_eq!(made(&run(&v), "A"), [25.0, 30.0, 35.0]);
        v["config"]["discrete_weeks"] = json!({"setups": 2});
        assert!(try_run(&v).unwrap_err().contains("max_production_qty"));
        v["config"]["discrete_weeks"] = json!({});
        v["lines"][0]["setup_carryover"] = json!(false);
        assert!(try_run(&v).unwrap_err().contains("max_production_qty"));
    }

    #[test]
    fn fixed_material_is_consumed_once_per_run() {
        let mut v = case(&[("A", &[40.0, 40.0])]);
        v["bom"][0]["fixed_quantity"] = json!(7);
        let used = |v: &Value| weekly(&run(v), "P", "R", |r| r.bom_demand_qty);
        assert_eq!(used(&v), [47.0, 40.0]);
        v["lines"][0]["setup_carryover"] = json!(false);
        assert_eq!(used(&v), [47.0, 47.0]);

        // Too little material: the setup still takes its share, and nothing is missing.
        v["lines"][0]["setup_carryover"] = json!(true);
        v["item_locations"][0] = json!({"location": "P", "sku": "R", "can_procure": false});
        v["init_inventory"] = json!([{"location": "P", "sku": "R", "qty": 67}]);
        item(&mut v, 0, "production_lot_size", json!(12));
        let resp = run(&v);
        assert_eq!(made(&resp, "A").iter().sum::<f64>(), 60.0);
        assert_eq!(weekly(&resp, "P", "R", |r| r.shortage_qty), [0.0, 0.0]);
    }

    #[test]
    fn firm_quantities_stay_and_take_part() {
        // Three firm items in one week, none a whole lot, and no hour left for setups.
        let firm_week = [("A", 15), ("B", 13), ("C", 12)];
        let mut v = case(&[("A", &[15.0, 40.0]), ("B", &[13.0, 0.0]), ("C", &[12.0, 0.0])]);
        for (i, (sku, qty)) in firm_week.into_iter().enumerate() {
            firm(&mut v, sku, 0, qty);
            item(&mut v, i, "setup_time_hours", json!(3));
            item(&mut v, i, "min_production_qty", json!(20));
            item(&mut v, i, "production_lot_size", json!(10));
        }
        let resp = run(&v);
        for (sku, qty) in firm_week {
            assert_eq!((made(&resp, sku)[0], starts(&resp, sku)[0]), (qty as f64, true));
        }
        // One of them goes on without a new setup: A, whose firm quantity is not part of the lots.
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![15.0, 40.0], vec![true, false]));
        assert_eq!(setup_cost(&resp), (300.0, 300.0));
        same_cost(&resp);
        assert!(!resp.warnings.iter().any(|w| w.code.contains("firm")), "{:?}", resp.warnings);

        // The rest of the run needs no minimum of its own; without a firm quantity it does.
        let mut v = case(&[("A", &[15.0, 10.0])]);
        firm(&mut v, "A", 0, 15);
        item(&mut v, 0, "min_production_qty", json!(20));
        item(&mut v, 0, "production_lot_size", json!(5));
        assert_eq!(made(&run(&v), "A"), [15.0, 10.0]);
        firm(&mut v, "A", 0, 0);
        assert_eq!(made(&run(&v), "A"), [0.0, 20.0]);

        // A firm item takes the setup of its week.
        let mut v = case(&[("A", &[10.0, 0.0]), ("B", &[10.0, 0.0])]);
        firm(&mut v, "A", 0, 10);
        assert_eq!((made(&run(&v), "A"), made(&run(&v), "B")), (vec![10.0, 0.0], vec![0.0, 0.0]));
    }

    #[test]
    fn firm_quantities_beyond_the_capacity_leave_whole_runs() {
        let mut v = case(&[("A", &[30.0, 50.0]), ("B", &[0.0, 30.0])]);
        firm(&mut v, "B", 1, 30);
        v["capacity_overrides"] = json!([{"location": "P", "line_id": "L", "week_start": W[1], "max_capacity": 20}]);
        v["bom"].as_array_mut().unwrap().iter_mut().for_each(|b| b["rate_per_hour"] = json!(null));
        item(&mut v, 0, "production_lot_size", json!(20));
        item(&mut v, 0, "setup_time_hours", json!(2));
        let resp = run(&v);
        assert_eq!(made(&resp, "B"), [0.0, 30.0]);
        let a = made(&resp, "A");
        assert!(a[1] == 0.0 && a[0] == 20.0, "{}", brief(&resp));
        assert!(resp.warnings.iter().any(|w| w.code.contains("firm")), "{:?}", resp.warnings);
    }

    /// Half a unit of material is lost when orders are rounded, after the solver planned whole lots.
    #[test]
    fn cut_runs_go_down_to_whole_lots() {
        let mut v = case(&[("A", &[30.0, 30.0])]);
        v["config"]["holding_cost"] = json!(50);
        v["bom"][0]["quantity"] = json!(0.75);
        v["bom"][0]["fixed_quantity"] = json!(0.001);
        v["item_locations"][0]["weekly_procurement_capacity"] = json!(22.501);
        item(&mut v, 0, "production_lot_size", json!(20));
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![29.0, 11.0], vec![true, false]), "{}", brief(&resp));
        assert_eq!(weekly(&resp, "P", "R", |r| r.shortage_qty), [0.0, 0.0]);
        assert_eq!(setup_cost(&resp), (100.0, 100.0));

        // Nothing is left of a run that has one lot, and no setup either.
        item(&mut v, 0, "production_lot_size", json!(60));
        v["bom"][0]["fixed_quantity"] = json!(3);
        v["item_locations"][0]["weekly_procurement_capacity"] = json!(25.5);
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), starts(&resp, "A")), (vec![0.0, 0.0], vec![false, false]), "{}", brief(&resp));
        assert_eq!(setup_cost(&resp), (100.0, 0.0));
        assert_eq!(weekly(&resp, "P", "R", |r| r.bom_demand_qty), [0.0, 0.0]);
    }

    #[test]
    fn carry_over_ends_with_the_discrete_weeks() {
        let mut v = case(&[("A", &[20.0, 20.0, 25.0, 13.0]), ("B", &[0.0, 0.0, 9.0, 0.0])]);
        v["config"]["holding_cost"] = json!(50);
        item(&mut v, 0, "min_production_qty", json!(40));
        item(&mut v, 1, "setup_time_hours", json!(39));
        v["config"]["discrete_weeks"] = json!({"setups": 2});
        let resp = run(&v);
        assert_eq!(made(&resp, "A"), [20.0, 20.0, 25.0, 13.0]);
        assert_eq!(made(&resp, "B"), [0.0, 0.0, 9.0, 0.0]);
        assert_eq!(starts(&resp, "A"), [true, false, false, false]);
        // Later weeks are not planned with setups but still priced: one each.
        assert_eq!(setup_cost(&resp), (100.0, 400.0));
        v["config"]["discrete_weeks"] = json!({"setups": 0});
        assert_eq!(starts(&run(&v), "A"), [false; 4]);

        // Lots end with their own weeks: a run that ends later is not in whole lots.
        let mut v = case(&[("A", &[20.0, 20.0, 13.0])]);
        v["config"]["holding_cost"] = json!(50);
        item(&mut v, 0, "production_lot_size", json!(40));
        v["config"]["discrete_weeks"] = json!({"production_lots": 2});
        let resp = run(&v);
        assert_eq!((made(&resp, "A"), setup_cost(&resp).1), (vec![20.0, 20.0, 13.0], 100.0));
    }

    #[test]
    fn strict_priorities_keep_the_runs() {
        let mut v = case(&[("A", &[30.0, 30.0, 30.0]), ("B", &[20.0, 20.0, 20.0])]);
        v["config"]["demand_priority"] = json!("strict");
        v["demand_classes"] = json!([{"demand_class": "order", "priority": 1}, {"demand_class": "forecast", "priority": 2}]);
        let detail = |sku: &str, w: &str, class: &str, qty: f64| json!({"location": "P", "sku": sku, "week_start": w, "demand_class": class, "qty": qty});
        v["demand_details"] = W[..3]
            .iter()
            .flat_map(|w| [detail("A", w, "forecast", 30.0), detail("B", w, "order", 20.0)])
            .collect::<Vec<_>>()
            .into();
        for i in 0..2 {
            item(&mut v, i, "setup_time_hours", json!(5));
            item(&mut v, i, "production_lot_size", json!(5));
        }
        let resp = run(&v);
        assert!(weekly(&resp, "P", "B", |r| r.shortage_qty).iter().all(|&q| q == 0.0), "{}", brief(&resp));
        check_line(&v, &resp, &[("A", 5.0, 0.0, 5.0), ("B", 5.0, 0.0, 5.0)], 3);
        assert_eq!(made(&resp, "A").iter().sum::<f64>(), 3.0 * (40.0 - 5.0) - 60.0, "a setup every week{}", brief(&resp));
    }

    #[test]
    fn alternate_lines_are_rejected() {
        let mut v = case(&[("A", &[20.0]), ("B", &[20.0])]);
        v["lines"].as_array_mut().unwrap().push(json!({"location": "P", "line_id": "M", "max_capacity": 40}));
        let eligible = |line: &str| json!([{"location": "P", "sku": "A", "line_id": line}]);
        v["line_eligibility"] = eligible("L");
        assert!(try_run(&v).is_ok(), "its own line is no alternate");
        v["line_eligibility"] = eligible("M");
        let e = try_run(&v).unwrap_err();
        assert!(e.contains("setup_carryover") && e.contains("P/A"), "{e}");
        // The line with the setting as the alternate one.
        v["bom"][0]["line_id"] = json!("M");
        v["line_eligibility"] = eligible("L");
        assert!(try_run(&v).unwrap_err().contains("P/A"));
    }

    #[test]
    fn nothing_changes_without_the_setting() {
        let path = format!("{}/examples/basic_2echelon_request.json", env!("CARGO_MANIFEST_DIR"));
        let mut v: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        v["config"]["solver"] = json!("milp");
        v["item_locations"][1]["setup_cost"] = json!(50);
        let text = |v: &Value| {
            let mut r = serde_json::to_value(run(v)).unwrap();
            r["elapsed_ms"] = json!(null);
            r["run_stats"] = json!(null);
            r.to_string()
        };
        let absent = text(&v);
        v["lines"].as_array_mut().unwrap().iter_mut().for_each(|l| l["setup_carryover"] = json!(false));
        assert_eq!(text(&v), absent);
        assert!(!absent.contains("setup_start"));
    }

    /// Hours, yields, overtime, material with a fixed share, and firm quantities together.
    #[test]
    fn random_plans_match_the_solver() {
        let counts = for_seeds(40, |seed| {
            let (mut firm_runs, mut overtime) = (0, 0);
            let mut x = seed * 104729 + 11;
            let mut below = |n: u64| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((x >> 33) % n) as i64
            };
            let demand: Vec<Vec<f64>> = (0..3).map(|_| (0..5).map(|_| (below(10) * below(10)) as f64 / 2.0).collect()).collect();
            let mut v = case(&[("A", &demand[0]), ("B", &demand[1]), ("C", &demand[2])]);
            let (mut rules, mut per_unit) = (Vec::new(), Vec::new());
            for (i, sku) in ["A", "B", "C"].into_iter().enumerate() {
                let (time, min, lot) = (below(7) as f64 / 2.0, 10 * below(4), 1 + below(12));
                item(&mut v, i, "setup_cost", json!(40 * below(6)));
                item(&mut v, i, "setup_time_hours", json!(time));
                item(&mut v, i, "min_production_qty", json!(min));
                item(&mut v, i, "production_lot_size", json!(lot));
                let (rate, yields) = ([1.0, 1.5, 3.0][below(3) as usize], [1.0, 0.9][below(2) as usize]);
                v["bom"][i]["rate_per_hour"] = json!(rate);
                v["bom"][i]["yield_rate"] = json!(yields);
                v["bom"][i]["fixed_quantity"] = json!(below(3) * 5);
                rules.push((sku, time, min as f64, lot as f64));
                per_unit.push(1.0 / (rate * yields));
            }
            if below(2) == 0 {
                v["lines"][0]["overtime_cost"] = json!(10);
                v["lines"][0]["max_overtime"] = json!(10);
            }
            let is_firm = below(2) == 0;
            let committed = [(["A", "B"][below(2) as usize], below(9)), ("C", 5 + below(9))];
            if is_firm {
                committed.iter().for_each(|&(sku, q)| firm(&mut v, sku, 1, q));
            }
            if below(3) == 0 {
                v["lines"][0]["setup_item"] = json!(["A", "B", "C"][below(3) as usize]);
            }
            v["config"]["milp_relative_gap"] = json!(0.001);
            let resp = run(&v);
            let at = || format!("{seed}: {v}{}", brief(&resp));
            // Only orders of material are rounded.
            let s = resp.cost_summary.as_ref().unwrap();
            let own = |c: &CostBreakdown| c.production + c.setup + c.shortage_penalty + c.overtime;
            assert!((own(&s.solver_solution) - own(&s.final_plan)).abs() < 0.1, "{s:?} {}", at());
            assert!(weekly(&resp, "P", "R", |r| r.shortage_qty).iter().all(|&s| s == 0.0), "{}", at());
            assert!(!resp.warnings.iter().any(|w| w.code.contains("firm")), "{}", at());
            if is_firm {
                for (sku, q) in committed {
                    assert_eq!(made(&resp, sku)[1], q as f64, "{}", at());
                    firm_runs += (q > 0 && !starts(&resp, sku)[1]) as usize;
                }
            }
            for (t, w) in W[..5].iter().enumerate() {
                let extra: f64 = resp.capacity_deviations.iter().filter(|d| d.week_start == *w).map(|d| d.qty).sum();
                overtime += (extra > 0.0) as usize;
                let free = |sku: &str| !is_firm || t != 1 || !committed.iter().any(|c| c.0 == sku);
                let hours: f64 = rules
                    .iter()
                    .zip(&per_unit)
                    .map(|(r, h)| h * made(&resp, r.0)[t] + if starts(&resp, r.0)[t] && free(r.0) { r.1 } else { 0.0 })
                    .sum();
                assert!(hours <= 40.0 + extra + 0.02, "{hours} hours in week {t}, {}", at());
            }
            if !is_firm {
                let mut relaxed = resp.clone();
                relaxed.line_utilizations.iter_mut().for_each(|u| u.max_capacity_quantity = f64::INFINITY);
                check_line(&v, &relaxed, &rules, 5);
            }
            (firm_runs, overtime)
        });
        let (firm_runs, overtime) = counts.into_iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        assert!(firm_runs > 0 && overtime > 0, "{firm_runs} {overtime}");
    }

    struct Item {
        demand: [i64; 4],
        setup_cost: i64,
        setup_time: i64,
        min: i64,
        lot: i64,
    }

    /// Least cost over all plans in whole units, week by week over `(item the line is set up for and what
    /// its run has made, stock)`. The run of the item `set_up` at the start has no minimum.
    fn best_cost(items: &[Item], set_up: Option<usize>, cap: &[i64; 4], holding: i64, shortage: i64) -> i64 {
        /// Item, quantity made and least quantity.
        type Run = Option<(usize, i64, i64)>;
        let done = |run: Run| run.is_none_or(|(i, q, least)| q >= least && q % items[i].lot == 0);
        let start: Run = set_up.map(|i| (i, 0, 0));
        let mut best: HashMap<(Run, Vec<i64>), i64> = HashMap::from([((start, vec![0; items.len()]), 0)]);
        for (t, &cap) in cap.iter().enumerate() {
            let mut next: HashMap<(Run, Vec<i64>), i64> = HashMap::new();
            for ((run, stock), cost) in &best {
                for new in std::iter::once(None).chain((0..items.len()).map(Some)) {
                    if new.is_some() && new == run.map(|r| r.0) {
                        continue;
                    }
                    let left = cap - new.map_or(0, |i| items[i].setup_time);
                    for first in 0..=(if run.is_some() { left } else { left.min(0) }) {
                        for second in 0..=(if new.is_some() { left - first } else { 0 }) {
                            let old = run.map(|(i, q, least)| (i, q + first, least));
                            if new.is_some() && !done(old) {
                                continue;
                            }
                            let mut stock = stock.clone();
                            let mut cost = cost + new.map_or(0, |i| items[i].setup_cost);
                            old.iter().for_each(|o| stock[o.0] += first);
                            new.iter().for_each(|&i| stock[i] += second);
                            for (s, i) in stock.iter_mut().zip(items) {
                                let net = *s - i.demand[t];
                                cost += if net < 0 { -net * shortage } else { net * holding };
                                *s = net.max(0);
                            }
                            let now = new.map(|i| (i, second, items[i].min.max(1))).or(old);
                            for after in [now, None] {
                                if after.is_some() || done(now) {
                                    let c = next.entry((after, stock.clone())).or_insert(i64::MAX);
                                    *c = cost.min(*c);
                                }
                            }
                        }
                    }
                }
            }
            best = next;
        }
        best.into_iter().filter(|((run, _), _)| done(*run)).map(|(_, c)| c).min().unwrap()
    }

    #[test]
    fn random_plans_cost_as_little_as_the_best_enumerated_one() {
        let cases = std::env::var("CARRYOVER_CASES").ok().and_then(|s| s.parse().ok()).unwrap_or(60u64);
        let counts = for_seeds(cases, |seed| {
            let (mut long_runs, mut odd_weeks) = (0, 0);
            let mut x = seed * 7919 + 3;
            let mut below = |n: u64| {
                x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                ((x >> 33) % n) as i64
            };
            let n = 2 + (seed % 3 == 0) as usize;
            let top = if n == 3 { 5 } else { 7 };
            let items: Vec<Item> = (0..n)
                .map(|_| Item {
                    demand: [0; 4].map(|_: i64| below(top as u64 - 1)),
                    setup_cost: 5 * below(5),
                    setup_time: below(3),
                    min: 2 * below(5),
                    lot: 1 + below(4),
                })
                .collect();
            let cap = [0; 4].map(|_: i64| top - below(3) * (below(3) == 0) as i64);
            let (holding, shortage) = (1 + below(3), 20);
            let set_up = (seed % 2 == 0).then(|| below(n as u64) as usize);
            let skus = ["A", "B", "C"];
            let demand: Vec<Vec<f64>> = items.iter().map(|i| i.demand.map(|d| d as f64).to_vec()).collect();
            let mut v = case(&skus.iter().zip(&demand).map(|(s, d)| (*s, &d[..])).collect::<Vec<_>>());
            v["config"]["holding_cost"] = json!(holding);
            v["config"]["shortage_penalty"] = json!(shortage);
            v["config"]["production_cost"] = json!(0);
            v["lines"][0]["max_capacity"] = json!(top);
            v["lines"][0]["available_hours_per_week"] = json!(top);
            v["lines"][0]["setup_item"] = json!(set_up.map(|i| skus[i]));
            v["capacity_overrides"] = cap.iter().zip(W).map(|(c, w)| json!({"location": "P", "line_id": "L", "week_start": w, "max_capacity": c})).collect();
            for (i, x) in items.iter().enumerate() {
                item(&mut v, i, "setup_cost", json!(x.setup_cost));
                item(&mut v, i, "setup_time_hours", json!(x.setup_time));
                item(&mut v, i, "min_production_qty", json!(x.min));
                item(&mut v, i, "production_lot_size", json!(x.lot));
                // Planned in units, and the material is free.
                v["bom"][i]["rate_per_hour"] = json!(null);
                v["bom"][i]["quantity"] = json!(0);
            }
            let resp = run(&v);
            let rules: Vec<_> = items.iter().zip(skus).map(|(i, s)| (s, i.setup_time as f64, i.min as f64, i.lot as f64)).collect();
            check_line(&v, &resp, &rules, 4);
            same_cost(&resp);
            let (best, found) = (best_cost(&items, set_up, &cap, holding, shortage), resp.cost_summary.as_ref().unwrap().final_plan.total);
            assert!((found - best as f64).abs() < 0.01, "{seed}: {found} instead of {best} for {v}{}", brief(&resp));
            for r in &rules {
                let (q, s) = (made(&resp, r.0), starts(&resp, r.0));
                long_runs += (1..4).filter(|&t| q[t] > 0.0 && !s[t]).count();
                odd_weeks += q.iter().filter(|q| *q % r.3 != 0.0).count();
            }
            (long_runs, odd_weeks)
        });
        let (long_runs, odd_weeks) = counts.into_iter().fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1));
        assert!(long_runs as u64 > cases / 4 && odd_weeks as u64 > cases / 10, "{long_runs} {odd_weeks}");
    }

    #[test]
    fn runs_go_on_across_the_windows_of_a_decomposition() {
        let demands: [[&[f64]; 2]; 4] = [
            [&[10.0, 12.0, 0.0, 9.0, 14.0, 6.0], &[0.0, 8.0, 11.0, 5.0, 0.0, 13.0]],
            [&[20.0, 20.0, 20.0, 0.0, 0.0, 0.0], &[0.0, 0.0, 0.0, 20.0, 20.0, 20.0]],
            [&[15.0, 0.0, 15.0, 0.0, 15.0, 0.0], &[0.0, 15.0, 0.0, 15.0, 0.0, 15.0]],
            [&[7.0, 9.0, 16.0, 12.0, 3.0, 8.0], &[5.0, 5.0, 5.0, 5.0, 5.0, 5.0]],
        ];
        let (mut best, mut found) = (0.0, 0.0);
        for (i, [a, b]) in demands.into_iter().enumerate() {
            for lots in [false, true] {
                let mut v = case(&[("A", a), ("B", b)]);
                for item_no in 0..2 {
                    item(&mut v, item_no, "setup_time_hours", json!(2));
                    if lots {
                        item(&mut v, item_no, "min_production_qty", json!(12));
                        item(&mut v, item_no, "production_lot_size", json!(4));
                    }
                }
                if i == 2 {
                    v["lines"][0]["setup_item"] = json!("B");
                }
                let whole = run(&v);
                v["config"]["time_decomposition"] = json!({"window_weeks": 3, "fixed_weeks": 1 + i % 2});
                let windows = run(&v);
                same_cost(&windows);
                let cost = |r: &OptimizeResponsePayload| r.cost_summary.as_ref().unwrap().final_plan.total;
                assert!(cost(&windows) >= cost(&whole) - 0.05, "case {i}: {} {}", cost(&windows), cost(&whole));
                if lots {
                    for sku in ["A", "B"] {
                        // Every run ends with a whole number of lots, so the total is one too.
                        assert_eq!(made(&windows, sku).iter().sum::<f64>() % 4.0, 0.0, "{}", brief(&windows));
                    }
                }
                best += cost(&whole);
                found += cost(&windows);
            }
        }
        assert!(found <= 1.1 * best, "{found} against {best}");
    }
}
