//! Several recipes for one item (`recipes`, `bom.recipe_id`).

use std::collections::HashMap;

use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizeResponsePayload};
use serde_json::{json, Value};

use crate::common::{all_solvers, brief, close, facts, for_seeds, run, try_run, weekly, W};

/// `FG` at `P`: one `M1` on `L1` (15 per unit), or with recipe `B` one `M2` on `L2` (11 per unit).
fn two_recipes(solver: &str) -> Value {
    let rows = [("FG", 100.0), ("M1", 0.0), ("M2", 0.0)].iter().flat_map(|(sku, d)| facts("P", sku, &[*d; 4]));
    json!({
        "config": {"solver": solver, "production_cost": 0.0, "terminal_inventory_value_ratio": 0.0},
        "facts": rows.collect::<Vec<_>>(),
        "lines": [{"location": "P", "line_id": "L1", "max_capacity": 1000.0}, {"location": "P", "line_id": "L2", "max_capacity": 1000.0}],
        "bom": [
            {"target_location": "P", "parent_sku": "FG", "child_sku": "M1", "quantity": 1.0, "line_id": "L1"},
            {"target_location": "P", "parent_sku": "FG", "child_sku": "M2", "quantity": 1.0, "recipe_id": "B"}],
        "recipes": [{"location": "P", "sku": "FG", "recipe_id": "B", "line_id": "L2", "variable_manufacturing_cost": 3.0}],
        "item_locations": [
            {"location": "P", "sku": "FG", "variable_manufacturing_cost": 5.0, "can_procure": false},
            {"location": "P", "sku": "M1", "procurement_unit_cost": 10.0},
            {"location": "P", "sku": "M2", "procurement_unit_cost": 8.0}]
    })
}

/// Production of recipe `id` per week.
fn by_recipe(r: &OptimizeResponsePayload, id: &str) -> Vec<f64> {
    let of = |w: &&str| r.recipe_production.iter().filter(|x| x.recipe_id == id && x.week_start == **w).map(|x| x.qty as f64).sum();
    let weeks = r.sku_psi_details.iter().map(|x| x.week_start.as_str()).collect::<std::collections::BTreeSet<_>>().len();
    W.iter().take(weeks).map(of).collect()
}

fn bom_use(r: &OptimizeResponsePayload, sku: &str) -> Vec<f64> {
    weekly(r, "P", sku, |x| x.bom_demand_qty)
}

fn codes(r: &OptimizeResponsePayload) -> Vec<&str> {
    r.warnings.iter().map(|w| w.code.as_str()).collect()
}

#[test]
fn the_cheaper_recipe_is_used() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        let r = run(&v);
        assert_eq!(by_recipe(&r, "B"), [100.0; 4], "{solver}{}", brief(&r));
        assert_eq!((bom_use(&r, "M1"), bom_use(&r, "M2")), (vec![0.0; 4], vec![100.0; 4]), "{solver}");
        assert!(codes(&r).contains(&"recipe_split_not_persisted"));
        let costs = r.cost_summary.as_ref().unwrap();
        assert!((costs.final_plan.production - 1200.0).abs() < 0.01, "{costs:?}");
        assert!((costs.final_plan.total - costs.solver_solution.total).abs() < 0.1, "{costs:?}");
        let on_l2: Vec<_> = r.line_utilizations.iter().filter(|u| u.line_id == "L2").flat_map(|u| &u.sku_breakdown).collect();
        assert!(on_l2.iter().all(|b| (b.recipe_id.as_deref(), b.production_qty) == (Some("B"), 100)), "{on_l2:?}");
        assert!(r.line_utilizations.iter().filter(|u| u.line_id == "L1").all(|u| u.used_quantity == 0));

        v["item_locations"][2]["procurement_unit_cost"] = json!(20.0);
        let r = run(&v);
        assert!(r.recipe_production.is_empty() && !codes(&r).contains(&"recipe_split_not_persisted"), "{solver}");
        assert_eq!(bom_use(&r, "M1"), [100.0; 4]);
    }
}

#[test]
fn a_short_line_or_component_moves_production_to_the_other_recipe() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["lines"][1]["max_capacity"] = json!(40.0);
        let r = run(&v);
        assert_eq!(by_recipe(&r, "B"), [40.0; 4], "{solver}{}", brief(&r));
        assert_eq!(bom_use(&r, "M1"), [60.0; 4]);

        let mut v = two_recipes(solver);
        v["item_locations"][2]["weekly_procurement_capacity"] = json!(30.0);
        let r = run(&v);
        assert_eq!(by_recipe(&r, "B"), [30.0; 4], "{solver}{}", brief(&r));
        assert_eq!(weekly(&r, "P", "FG", |x| x.shortage_qty), [0.0; 4]);

        // The choice does not depend on the capacity being on.
        v["config"]["constraints"] = json!({"production_capacity": false});
        assert_eq!(by_recipe(&run(&v), "B"), [30.0; 4], "{solver}");
    }
}

/// On one line, the capacity is worth more to the faster recipe.
#[test]
fn recipes_share_a_line() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["lines"] = json!([{"location": "P", "line_id": "L1", "max_capacity": 1000.0, "available_hours_per_week": 10.0}]);
        v["bom"][0]["rate_per_hour"] = json!(20.0);
        v["recipes"][0]["line_id"] = json!(null);
        v["recipes"][0]["rate_per_hour"] = json!(5.0);
        let r = run(&v);
        // s / 20 + b / 5 = 10 hours, s + b = 100
        assert!(close(&by_recipe(&r, "B"), &[33.0; 4]), "{solver} {:?}{}", by_recipe(&r, "B"), brief(&r));
        assert_eq!(weekly(&r, "P", "FG", |x| x.production_qty as f64), [100.0; 4]);
        assert!(r.line_utilizations.iter().all(|u| u.used_hours <= 10.0 && u.sku_breakdown.len() == 2), "{solver}");
    }
}

#[test]
fn yields_and_scrap_belong_to_the_recipe() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["item_locations"][1]["procurement_unit_cost"] = json!(100.0);
        v["bom"][0]["yield_rate"] = json!(0.5);
        v["bom"][1]["scrap_rate"] = json!(0.5);
        assert_eq!(bom_use(&run(&v), "M2"), [400.0; 4], "{solver}: the yield of the standard recipe");
        v["recipes"][0]["yield_rate"] = json!(0.8);
        assert_eq!(bom_use(&run(&v), "M2"), [250.0; 4], "{solver}");
    }
}

#[test]
fn minimum_lot_and_maximum_are_those_of_the_recipe() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["recipes"][0]["production_lot_size"] = json!(30);
        v["recipes"][0]["max_production_qty"] = json!(75);
        let r = run(&v);
        assert!(by_recipe(&r, "B").iter().all(|q| *q <= 60.0 && q % 30.0 == 0.0), "{solver} {:?}", by_recipe(&r, "B"));
        assert!(weekly(&r, "P", "FG", |x| x.shortage_qty).iter().all(|q| *q == 0.0), "{solver}{}", brief(&r));

        // The limit of the item counts both.
        v["item_locations"][0]["max_production_qty"] = json!(80);
        let r = run(&v);
        assert!(weekly(&r, "P", "FG", |x| x.production_qty as f64).iter().all(|q| *q <= 80.0), "{solver}{}", brief(&r));

        v["config"]["constraints"] = json!({"lot_sizes": false});
        assert_eq!(by_recipe(&run(&v), "B"), [100.0; 4], "{solver}");
    }
}

/// The item's minimum applies to every recipe; the larger one counts.
#[test]
#[cfg(feature = "highs")]
fn every_recipe_in_use_keeps_the_larger_minimum() {
    let mut v = two_recipes("milp");
    v["item_locations"][0]["min_production_qty"] = json!(50);
    v["recipes"][0]["min_production_qty"] = json!(20);
    v["lines"][1]["max_capacity"] = json!(40.0);
    assert_eq!(by_recipe(&run(&v), "B"), [0.0; 4]);
    v["item_locations"][0]["min_production_qty"] = json!(10);
    v["lines"][1]["max_capacity"] = json!(95.0);
    let r = run(&v);
    let made: Vec<(f64, f64)> =
        by_recipe(&r, "B").into_iter().zip(weekly(&r, "P", "FG", |x| x.production_qty as f64)).map(|(b, all)| (b, all - b)).collect();
    assert!(made.iter().all(|&(b, s)| (b == 0.0 || b >= 20.0) && (s == 0.0 || s >= 10.0)), "{made:?}");
    assert!(weekly(&r, "P", "FG", |x| x.shortage_qty).iter().all(|q| *q == 0.0));
}

#[test]
#[cfg(feature = "highs")]
fn setups_are_paid_per_recipe() {
    let mut v = two_recipes("milp");
    // The saving of 4 per unit is worth a setup of 300, but not one of 500.
    v["config"]["holding_cost"] = json!(100.0);
    v["item_locations"][0]["setup_cost"] = json!(0.0);
    for (cost, expected) in [(300.0, 100.0), (500.0, 0.0)] {
        v["recipes"][0]["setup_cost"] = json!(cost);
        let r = run(&v);
        assert_eq!(by_recipe(&r, "B"), [expected; 4], "{cost}");
        let setup = r.cost_summary.unwrap().final_plan.setup;
        assert_eq!(setup, if expected > 0.0 { 4.0 * cost } else { 0.0 });
    }
    // The setup of `B` takes half of its line.
    v["recipes"][0]["setup_cost"] = json!(0.0);
    v["recipes"][0]["setup_time_hours"] = json!(60.0);
    v["lines"][1]["max_capacity"] = json!(80.0);
    assert_eq!(by_recipe(&run(&v), "B"), [40.0; 4]);
    // Material per run only counts for the recipe that uses it.
    let mut v = two_recipes("milp");
    v["config"]["holding_cost"] = json!(100.0);
    v["bom"][1]["fixed_quantity"] = json!(7.0);
    let r = run(&v);
    assert_eq!((bom_use(&r, "M2"), bom_use(&r, "M1")), (vec![107.0; 4], vec![0.0; 4]));
}

#[test]
fn a_recipe_is_used_only_while_it_is_valid() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["config"]["holding_cost"] = json!(100.0);
        // B from the second start week to the third, which are the third and fourth completion weeks.
        v["item_locations"][0]["production_lt"] = json!(1);
        v["init_inventory"] = json!([{"location": "P", "sku": "FG", "qty": 100.0}]);
        (v["recipes"][0]["valid_from"], v["recipes"][0]["valid_to"]) = (json!(W[1]), json!(W[1]));
        let r = run(&v);
        assert_eq!(by_recipe(&r, "B"), [0.0, 0.0, 100.0, 0.0], "{solver}{}", brief(&r));

        // The standard recipe runs out: the other one makes everything, although it is dearer.
        let mut v = two_recipes(solver);
        v["config"]["holding_cost"] = json!(100.0);
        v["item_locations"][2]["procurement_unit_cost"] = json!(20.0);
        v["bom"][0]["valid_to"] = json!(W[1]);
        let r = run(&v);
        assert_eq!(by_recipe(&r, "B"), [0.0, 0.0, 100.0, 100.0], "{solver}{}", brief(&r));
        assert!(!codes(&r).contains(&"bom_not_valid"));

        v["recipes"][0]["valid_to"] = json!(W[2]);
        let r = run(&v);
        assert_eq!(weekly(&r, "P", "FG", |x| x.production_qty as f64)[3], 0.0, "{solver}");
        assert!(codes(&r).contains(&"bom_not_valid"), "{solver}");
    }
}

#[test]
fn manual_recipes_are_left_out() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["recipes"][0]["usage"] = json!("manual");
        assert!(run(&v).recipe_production.is_empty(), "{solver}");
        v["lines"][0]["max_capacity"] = json!(50.0);
        let r = run(&v);
        assert!(r.warnings.iter().any(|w| w.code == "manual_source_could_help" && w.message.contains("製法 B")), "{solver}");
    }
}

/// Firm production uses the components of the recipes it is split into.
#[test]
fn firm_production_is_split_as_given() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["facts"][0]["is_fixed"] = json!(true);
        v["facts"][0]["production_qty"] = json!(100);
        assert_eq!(bom_use(&run(&v), "M1")[0], 100.0, "{solver}: without a split it is the standard recipe");
        let firm = |week: &str, qty: i64| json!({"location": "P", "sku": "FG", "recipe_id": "B", "week_start": week, "qty": qty});
        v["firm_recipe_production"] = json!([firm(W[0], 70), firm(W[1], 1)]);
        for usage in ["auto", "manual"] {
            v["recipes"][0]["usage"] = json!(usage);
            let r = run(&v);
            assert_eq!((bom_use(&r, "M1")[0], bom_use(&r, "M2")[0]), (30.0, 70.0), "{solver}{}", brief(&r));
            assert_eq!(by_recipe(&r, "B")[0], 70.0);
            assert_eq!(by_recipe(&r, "B")[1], if usage == "auto" { 100.0 } else { 0.0 }, "{solver}: week 2 is free");
        }
        v["firm_recipe_production"] = json!([firm(W[0], 70), firm(W[0], 31)]);
        let e = try_run(&v).unwrap_err();
        assert!(e.contains("firm_recipe_production の合計 101"), "{e}");
    }
}

/// The split of the last plan, passed on for the firm weeks, gives the same plan.
#[test]
fn a_plan_can_be_made_firm() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["lines"][1]["max_capacity"] = json!(40.0);
        let first = run(&v);
        v["facts"] = serde_json::to_value(&first.facts).unwrap();
        v["facts"].as_array_mut().unwrap().iter_mut().for_each(|f| f["is_fixed"] = json!(true));
        v["firm_recipe_production"] = serde_json::to_value(&first.recipe_production).unwrap();
        let again = run(&v);
        assert_eq!(again.recipe_production, first.recipe_production, "{solver}");
        assert_eq!(again.sku_psi_details, first.sku_psi_details, "{solver}");
    }
}

#[test]
fn wrong_input_is_refused() {
    let refused = |change: &dyn Fn(&mut Value), text: &str| {
        let mut v = two_recipes("milp");
        change(&mut v);
        if !cfg!(feature = "highs") {
            v["config"]["solver"] = json!("lp");
        }
        let e = try_run(&v).expect_err(text);
        assert!(e.contains(text), "{e}");
    };
    refused(&|v| v["bom"] = json!([v["bom"][0]]), "recipes の製法に部材がありません");
    refused(&|v| v["recipes"] = json!([]), "対応する recipes の行がありません");
    refused(&|v| v["bom"] = json!([v["bom"][1]]), "標準の製法");
    if cfg!(feature = "highs") {
        refused(&|v| v["lines"][0]["setup_carryover"] = json!(true), "段取りを引き継ぐライン");
        refused(&|v| v["lines"][1]["setup_carryover"] = json!(true), "段取りを引き継ぐライン");
    }
    refused(&|v| v["config"]["legacy_openscm_parity"] = json!(true), "legacy_openscm_parity");
    refused(&|v| v["recipes"] = json!([v["recipes"][0], v["recipes"][0]]), "2つ以上");
    refused(&|v| v["recipes"][0]["line_id"] = json!("L9"), "lines にありません");
    refused(&|v| v["recipes"][0]["yield_rate"] = json!(1.5), "yield_rate");
    refused(&|v| v["recipes"][0]["setup_cost"] = json!(-1.0), "0 以上");
    refused(&|v| v["recipes"][0]["valid_from"] = json!("2026/01/05"), "YYYY-MM-DD");
    refused(&|v| (v["recipes"][0]["max_production_qty"], v["recipes"][0]["production_lot_size"]) = (json!(5), json!(10)), "生産できません");
    let firm = json!([{"location": "P", "sku": "FG", "recipe_id": "C", "week_start": W[0], "qty": 1}]);
    refused(&|v| v["firm_recipe_production"] = firm.clone(), "recipes にありません");
}

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self {
        let mut r = Rng(seed * 7919 + 4321);
        (0..20).for_each(|_| _ = r.next(1));
        r
    }
    /// `0..=max`.
    fn next(&mut self, max: u64) -> f64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        ((self.0 >> 11) % (max + 1)) as f64
    }
}

const LT: usize = 1;

/// Items with two recipes that use scarce components and hours, and the same problem with the second recipe as
/// items of another location without distance (`F2`).
fn as_recipes_and_as_locations(seed: u64, solver: &str, weeks: usize) -> (Value, Value) {
    let mut r = Rng::new(seed);
    let (n, comps) = (3, 3);
    let (mut facts, mut facts2, mut bom, mut bom2) = (vec![], vec![], vec![], vec![]);
    let (mut items, mut items2, mut routes, mut recipes) = (vec![], vec![], vec![], vec![]);
    let mut need = vec![0.0; comps];
    let (milp, mut hours) = (solver == "milp", 0.0);
    for i in 0..n {
        let sku = format!("P{i}");
        let mut demand = 0.0;
        for w in &W[..weeks] {
            let d = r.next(60);
            demand += d;
            facts.push(json!({"location": "F", "sku": sku, "week_start": w, "sales_qty": d}));
            facts2.push(json!({"location": "F2", "sku": sku, "week_start": w}));
        }
        for x in 0..2 {
            let rate = 5.0 + r.next(10);
            hours += demand / rate / 2.0;
            let yield_rate = if r.next(2) == 0.0 { 0.8 } else { 1.0 };
            for _ in 0..2 {
                let (k, q) = (r.next(comps as u64 - 1) as usize, 1.0 + r.next(2));
                need[k] += demand * q / 2.0;
                let fixed = if r.next(3) == 0.0 { 5.0 } else { 0.0 };
                let row = |loc: &str| json!({"target_location": loc, "parent_sku": sku, "child_sku": format!("C{k}"), "quantity": q,
                    "fixed_quantity": fixed, "line_id": if x == 0 { "L1" } else { "L2" }, "rate_per_hour": rate, "yield_rate": yield_rate});
                if x == 0 {
                    bom.push(row("F"));
                } else {
                    let mut own = row("F");
                    own["recipe_id"] = json!("B");
                    bom.push(own);
                    bom2.push(row("F2"));
                }
            }
            let own = |loc: &str, r: [f64; 5]| json!({"location": loc, "sku": sku, "variable_manufacturing_cost": r[0], "min_production_qty": r[1] as i64,
                "production_lot_size": 1 + 4 * (r[2] as i64), "setup_cost": r[3], "setup_time_hours": r[4]});
            let values = [5.0 + r.next(5), r.next(20), r.next(1), r.next(100), r.next(3) / 10.0];
            let mut row = own(if x == 0 { "F" } else { "F2" }, values);
            if x == 1 {
                let mut recipe = own("F", values);
                recipe["min_production_qty"] = json!(values[1]);
                (recipe["recipe_id"], recipe["line_id"], recipe["rate_per_hour"], recipe["yield_rate"]) =
                    (json!("B"), json!("L2"), json!(rate), json!(yield_rate));
                recipe["min_production_qty"] = json!(values[1] as i64);
                recipes.push(recipe);
            }
            (row["production_lt"], row["can_procure"]) = (json!(LT), json!(false));
            if x == 0 { items.push(row) } else { items2.push(row) }
        }
        routes.push(json!({"from_location": "F2", "to_location": "F", "sku": sku, "transport_lt": 0}));
    }
    // The minimum of the item counts for both recipes, so it is given to the second one as well.
    for ((item, recipe), other) in items.iter().zip(&mut recipes).zip(&mut items2) {
        let min = item["min_production_qty"].as_i64().max(recipe["min_production_qty"].as_i64());
        (recipe["min_production_qty"], other["min_production_qty"]) = (json!(min), json!(min));
    }
    for (k, need) in need.iter().enumerate() {
        let c = format!("C{k}");
        for w in &W[..weeks] {
            facts.push(json!({"location": "F", "sku": c, "week_start": w}));
            facts2.push(json!({"location": "F2", "sku": c, "week_start": w}));
        }
        items.push(json!({"location": "F", "sku": c, "can_procure": true, "procurement_unit_cost": 1.0 + r.next(4),
            "weekly_procurement_capacity": (need / weeks as f64 * 1.1).round()}));
        items2.push(json!({"location": "F2", "sku": c, "can_procure": false}));
        routes.push(json!({"from_location": "F", "to_location": "F2", "sku": c, "transport_lt": 0}));
    }
    let config = json!({"solver": solver, "replenishment_cost": 0.0, "production_cost": 0.0, "terminal_inventory_value_ratio": 0.0,
        "shortage_penalty": 500.0, "milp_relative_gap": 0.0, "constraints": {"lot_sizes": milp}});
    let line = |loc: &str, id: &str| json!({"location": loc, "line_id": id, "max_capacity": 1e6, "available_hours_per_week": hours / weeks as f64 * 0.7});
    let both = |a: &[Value], b: &[Value]| [a, b].concat();
    let place = |loc: &str| json!({"location": loc, "holding_cost": 0.5});
    let standard: Vec<Value> = bom.iter().filter(|b| b["recipe_id"].is_null()).cloned().collect();
    (
        json!({"config": config, "facts": facts, "lines": [line("F", "L1"), line("F", "L2")], "bom": bom, "recipes": recipes,
            "item_locations": items, "locations": [place("F")]}),
        json!({"config": config, "facts": both(&facts, &facts2), "lines": [line("F", "L1"), line("F2", "L2")],
            "bom": both(&standard, &bom2), "item_locations": both(&items, &items2),
            "locations": [place("F"), place("F2")], "transport_routes": routes}),
    )
}

/// The integer plan against the masters, without the program's own numbers for what the recipes take.
fn assert_plan_is_possible(v: &Value, r: &OptimizeResponsePayload) {
    let req: OptimizeRequestPayload = serde_json::from_value(v.clone()).unwrap();
    let milp = req.config.solver == "milp";
    let weeks: Vec<&str> = r.sku_psi_details.iter().filter(|x| x.sku == "C0").map(|x| x.week_start.as_str()).collect();
    let mut made: HashMap<(&str, &str, usize), f64> = HashMap::new();
    for x in &r.recipe_production {
        made.insert((&x.sku, "B", weeks.iter().position(|w| *w == x.week_start).unwrap()), x.qty as f64);
    }
    for x in r.sku_psi_details.iter().filter(|x| x.can_produce) {
        let t = weeks.iter().position(|w| *w == x.week_start).unwrap();
        let other = made.get(&(x.sku.as_str(), "B", t)).copied().unwrap_or(0.0);
        assert!(x.production_qty as f64 >= other, "{x:?}");
        made.insert((&x.sku, "", t), x.production_qty as f64 - other);
    }
    let mut used: HashMap<(&str, usize), f64> = HashMap::new();
    let mut hours: HashMap<(&str, usize), f64> = HashMap::new();
    let setup_weeks = req.config.discrete_weeks.setups.unwrap_or(usize::MAX as _) as usize;
    let mut counted = std::collections::HashSet::new();
    for b in &req.bom {
        let id = b.recipe_id.as_deref().unwrap_or("");
        for t in 0..weeks.len() {
            let qty = made[&(b.parent_sku.as_str(), "", t)] * (id.is_empty() as u8 as f64)
                + made.get(&(b.parent_sku.as_str(), id, t)).filter(|_| !id.is_empty()).copied().unwrap_or(0.0);
            let per_run = if milp && qty > 0.0 { b.fixed_quantity.unwrap_or(0.0) } else { 0.0 };
            let yield_rate = b.yield_rate.unwrap_or(1.0);
            if qty > 0.0 {
                assert!(t >= LT);
                *used.entry((&b.child_sku, t - LT)).or_default() += qty * b.quantity / yield_rate + per_run;
            }
            if counted.insert((&b.parent_sku, id, t)) && qty > 0.0 {
                let line = b.line_id.as_deref().unwrap();
                *hours.entry((line, t)).or_default() += qty / (b.rate_per_hour.unwrap() * yield_rate);
                let item = req.item_locations.iter().find(|i| i.sku == b.parent_sku).unwrap();
                let recipe = req.recipes.iter().find(|x| x.sku == b.parent_sku).unwrap();
                let (min, lot) = if id.is_empty() {
                    (item.min_production_qty, item.production_lot_size)
                } else {
                    (recipe.min_production_qty, recipe.production_lot_size)
                };
                if req.config.constraints.lot_sizes {
                    assert!(qty >= min.unwrap() as f64 && qty % lot.unwrap() as f64 == 0.0, "{} {id} week {t}: {qty}", b.parent_sku);
                }
                if milp && t < setup_weeks {
                    let time = if id.is_empty() { item.setup_time_hours } else { recipe.setup_time_hours };
                    *hours.entry((line, t)).or_default() += time.unwrap();
                }
            }
        }
    }
    for x in r.sku_psi_details.iter().filter(|x| x.can_procure) {
        let t = weeks.iter().position(|w| *w == x.week_start).unwrap();
        let expected = used.get(&(x.sku.as_str(), t)).copied().unwrap_or(0.0);
        assert!((x.bom_demand_qty - expected).abs() < 0.02 && x.shortage_qty == 0.0, "{expected}: {x:?}{}", brief(r));
    }
    let available = req.lines[0].available_hours_per_week.unwrap();
    for ((line, t), h) in hours {
        assert!(h <= available + 0.01, "{line} week {t}: {h} of {available}{}", brief(r));
        let u = r.line_utilizations.iter().find(|u| u.line_id == line && u.week_start == weeks[t]).unwrap();
        assert!((u.used_hours - h).abs() < 0.03, "{line} week {t}: {h} {u:?}");
    }
}

fn compare_with_locations(solver: &str, seeds: u64, weeks: usize) {
    let used = for_seeds(seeds, |seed| {
        let (recipes, locations) = as_recipes_and_as_locations(seed, solver, weeks);
        let (a, b) = (run(&recipes), run(&locations));
        let cost = |r: &OptimizeResponsePayload| r.cost_summary.as_ref().unwrap().solver_solution.total;
        assert!((cost(&a) - cost(&b)).abs() < 1e-3 * cost(&b).max(1.0), "{solver} {seed}: {} {}", cost(&a), cost(&b));
        assert_plan_is_possible(&recipes, &a);
        // The masters' lots, rounded afterwards.
        if solver != "milp" {
            let mut v = recipes;
            v["config"]["constraints"]["lot_sizes"] = json!(true);
            assert_plan_is_possible(&v, &run(&v));
        }
        !a.recipe_production.is_empty()
    });
    assert!(used.iter().filter(|u| **u).count() * 2 > used.len());
}

#[test]
fn costs_as_much_as_with_a_second_location_lp() {
    compare_with_locations("lp", 40, 6);
}

#[test]
#[cfg(feature = "highs")]
fn costs_as_much_as_with_a_second_location_highs() {
    compare_with_locations("highs", 40, 6);
}

#[test]
#[cfg(feature = "highs")]
fn costs_as_much_as_with_a_second_location_milp() {
    compare_with_locations("milp", 16, 4);
}

/// Without a `cost`, the production cost of the configuration counts for every recipe.
#[test]
fn the_production_cost_of_the_configuration_favours_no_recipe() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["config"]["production_cost"] = json!(5.0);
        v["item_locations"][2]["procurement_unit_cost"] = json!(10.0);
        for (own, made) in [(7.0, 0.0), (4.0, 100.0)] {
            v["recipes"][0]["variable_manufacturing_cost"] = json!(own);
            let r = run(&v);
            assert_eq!(by_recipe(&r, "B"), [made; 4], "{solver} {own}");
            let costs = r.cost_summary.unwrap();
            let expected = 400.0 * (5.0 + if made > 0.0 { own } else { 5.0 });
            assert!((costs.final_plan.production - expected).abs() < 0.1, "{solver} {costs:?}");
        }
        // The `cost` of the item holds its own components, so the recipe states all of its cost.
        v["item_locations"][0]["cost"] = json!(30.0);
        v["recipes"][0]["variable_manufacturing_cost"] = json!(24.0);
        assert_eq!(by_recipe(&run(&v), "B"), [100.0; 4], "{solver}");
        v["recipes"][0]["variable_manufacturing_cost"] = json!(26.0);
        assert!(run(&v).recipe_production.is_empty(), "{solver}");
    }
}

/// An alternate line takes over from the standard recipe only.
#[test]
fn alternate_lines_and_recipes_work_side_by_side() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        (v["lines"][0]["max_capacity"], v["lines"][1]["max_capacity"]) = (json!(30.0), json!(40.0));
        v["lines"].as_array_mut().unwrap().push(json!({"location": "P", "line_id": "L3", "max_capacity": 1000.0}));
        v["line_eligibility"] = json!([{"location": "P", "sku": "FG", "line_id": "L3", "efficiency_rate": 1.0}]);
        let r = run(&v);
        assert_eq!(weekly(&r, "P", "FG", |x| x.production_qty as f64), [100.0; 4], "{solver}{}", brief(&r));
        assert_eq!((by_recipe(&r, "B"), bom_use(&r, "M1")), (vec![40.0; 4], vec![60.0; 4]), "{solver}");
        assert!(codes(&r).iter().all(|c| !c.contains("infeasible")));
    }
}

/// Firm quantities that no longer fit are reduced, with the split that is left.
#[test]
fn firm_production_beyond_the_line_is_reduced() {
    for solver in all_solvers() {
        let mut v = two_recipes(solver);
        v["lines"][1]["max_capacity"] = json!(50.0);
        v["facts"][0]["is_fixed"] = json!(true);
        v["facts"][0]["production_qty"] = json!(100);
        v["firm_recipe_production"] = json!([{"location": "P", "sku": "FG", "recipe_id": "B", "week_start": W[0], "qty": 70}]);
        let r = run(&v);
        let (all, b) = (weekly(&r, "P", "FG", |x| x.production_qty as f64)[0], by_recipe(&r, "B")[0]);
        assert_eq!((bom_use(&r, "M1")[0], bom_use(&r, "M2")[0]), (all - b, b), "{solver}{}", brief(&r));
        assert_eq!(by_recipe(&r, "B")[1..], [50.0; 3], "{solver}");
    }
}

#[test]
#[cfg(feature = "highs")]
fn plans_in_windows_are_possible() {
    let costs = for_seeds(8, |seed| {
        let (mut v, _) = as_recipes_and_as_locations(seed, "milp", 6);
        v["config"]["milp_relative_gap"] = json!(0.01);
        v["config"]["time_decomposition"] = json!({"window_weeks": 3, "fixed_weeks": 2});
        assert_plan_is_possible(&v, &run(&v));
    });
    assert_eq!(costs.len(), 8);
}
