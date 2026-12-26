//! Measures where the time goes on generated plans, and prints a Markdown table.
//!
//! ```text
//! cargo run --release --example benchmark                  # small and medium, all solvers
//! cargo run --release --example benchmark -- --size large --solver highs
//! cargo run --release --example benchmark -- --items 200 --plants 3 --dcs 12 --weeks 26 --routes 2 --classes 3
//! ```
//!
//! `--classes N` plans with N demand classes in strict priority, `--seconds N` limits the search of `milp`.
//! `--window N` solves `milp` in windows of N weeks and keeps `--fixed N` weeks of each.
//! `--threads N` sets `highs_threads`.
//! `--save FILE` writes the request instead of solving it. The same options always give the same data.

use std::collections::HashMap;

use scm_lp_optimizer::schema::OptimizeRequestPayload;
use scm_lp_optimizer::{available_solvers, run_optimization};
use serde_json::{json, Value};

#[derive(Clone, Copy)]
struct Size {
    items: usize,
    plants: usize,
    dcs: usize,
    weeks: usize,
    /// Plants that can supply a warehouse with an item.
    routes: usize,
    classes: usize,
}

const SIZES: [(&str, Size); 3] = [
    ("small", Size { items: 20, plants: 2, dcs: 4, weeks: 13, routes: 1, classes: 0 }),
    ("medium", Size { items: 100, plants: 3, dcs: 8, weeks: 26, routes: 2, classes: 0 }),
    ("large", Size { items: 300, plants: 4, dcs: 12, weeks: 26, routes: 2, classes: 0 }),
];

/// Pseudo-random numbers (SplitMix64) with a fixed start.
struct Random(u64);

impl Random {
    fn next(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        ((z ^ (z >> 31)) >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Whole number from `low` to `high`.
    fn int(&mut self, low: i64, high: i64) -> i64 {
        low + (self.next() * (high - low + 1) as f64) as i64
    }
}

/// Raw materials are bought and made into items at the plants, which supply the warehouses. Capacity is about
/// 10 % above the average demand, so that peaks have to be made in advance.
fn request(s: Size, solver: &str, seconds: usize) -> Value {
    let mut r = Random(42);
    let monday = chrono::NaiveDate::from_ymd_opt(2026, 1, 5).unwrap();
    let weeks: Vec<String> = (0..s.weeks).map(|t| (monday + chrono::Duration::weeks(t as i64)).to_string()).collect();
    let (mut facts, mut masters, mut bom, mut routes, mut stock, mut details) =
        (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
    let mut load = vec![[0.0; 2]; s.plants];
    let raw = |i: usize| format!("RAW-{:03}", i % (s.items / 4).max(1));
    let mut used: Vec<(usize, String)> = Vec::new();
    for i in 0..s.items {
        let sku = format!("ITEM-{i:03}");
        let price = r.int(20, 80) as f64;
        let sources: Vec<usize> = (0..s.routes.min(s.plants)).map(|k| (i + k) % s.plants).collect();
        for &p in &sources {
            let plant = format!("PLANT-{p}");
            facts.extend(weeks.iter().map(|w| json!({"location": plant, "sku": sku, "week_start": w, "sales_qty": 0.0})));
            masters.push(json!({"location": plant, "sku": sku, "can_procure": false, "production_lt": 1, "cost": price * 0.4,
                "price": price, "min_production_qty": 20, "production_lot_size": 10, "setup_cost": 50.0}));
            bom.push(json!({"target_location": plant, "parent_sku": sku, "child_sku": raw(i), "quantity": 1.0 + (i % 3) as f64,
                "line_id": format!("LINE-{}", i % 2)}));
            stock.push(json!({"location": plant, "sku": sku, "qty": 60.0}));
            if !used.contains(&(p, raw(i))) {
                used.push((p, raw(i)));
            }
        }
        for d in (0..s.dcs).filter(|d| (i + d) % 2 == 0) {
            let dc = format!("DC-{d:02}");
            let base = r.int(5, 40) as f64;
            for w in &weeks {
                let qty = (base * (0.6 + 0.8 * r.next())).round();
                facts.push(json!({"location": dc, "sku": sku, "week_start": w, "sales_qty": qty}));
                for c in 0..s.classes {
                    details.push(json!({"location": dc, "sku": sku, "week_start": w, "demand_class": format!("C{c}"),
                        "qty": qty / s.classes as f64}));
                }
                for &p in &sources {
                    load[p][i % 2] += qty / (sources.len() * s.weeks) as f64;
                }
            }
            masters.push(json!({"location": dc, "sku": sku, "can_procure": false, "price": price, "safety_stock_weeks": 1.0}));
            stock.push(json!({"location": dc, "sku": sku, "qty": (base * 2.0).round()}));
            for &p in &sources {
                routes.push(json!({"from_location": format!("PLANT-{p}"), "to_location": dc, "sku": sku, "transport_lt": 1,
                    "transport_cost_per_unit": r.int(5, 30) as f64 / 10.0}));
            }
        }
    }
    for (p, sku) in used {
        let plant = format!("PLANT-{p}");
        facts.extend(weeks.iter().map(|w| json!({"location": plant, "sku": sku, "week_start": w, "sales_qty": 0.0})));
        masters.push(json!({"location": plant, "sku": sku, "can_procure": true, "procurement_lt_weeks": 1,
            "procurement_unit_cost": 2.0, "purchase_lot_size": 50}));
        stock.push(json!({"location": plant, "sku": sku, "qty": 2000.0}));
    }
    let lines: Vec<Value> = load.iter().enumerate()
        .flat_map(|(p, l)| l.iter().enumerate().map(move |(k, q)| {
            json!({"location": format!("PLANT-{p}"), "line_id": format!("LINE-{k}"), "max_capacity": (q * 1.1).ceil().max(20.0)})
        }))
        .collect();
    let classes: Vec<Value> = (0..s.classes).map(|c| json!({"demand_class": format!("C{c}"), "priority": c + 1})).collect();
    json!({
        "config": {"solver": solver, "milp_time_limit_secs": seconds, "dynamic_sourcing": s.routes > 1,
            "demand_priority": if s.classes > 0 { "strict" } else { "cost" }},
        "facts": facts, "item_locations": masters, "bom": bom, "transport_routes": routes, "lines": lines,
        "init_inventory": stock, "demand_classes": classes, "demand_details": details,
    })
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut options: HashMap<&str, &str> = HashMap::new();
    for pair in args.chunks(2) {
        match pair {
            [name, value] if name.starts_with("--") => drop(options.insert(&name[2..], value)),
            _ => panic!("options come in pairs: --name value"),
        }
    }
    let named: Vec<&str> = options.get("size").map_or(vec!["small", "medium"], |s| s.split(',').collect());
    let mut sizes: Vec<(&str, Size)> = SIZES.iter().copied().filter(|(n, _)| named.contains(n)).collect();
    assert!(!sizes.is_empty(), "--size: small, medium, large");
    let number = |name: &str| options.get(name).map(|v| v.parse::<usize>().expect("a whole number"));
    if ["items", "plants", "dcs", "weeks", "routes"].iter().any(|n| options.contains_key(n)) {
        let d = sizes[0].1;
        let get = |name, default| number(name).unwrap_or(default);
        sizes = vec![("custom", Size {
            items: get("items", d.items), plants: get("plants", d.plants), dcs: get("dcs", d.dcs),
            weeks: get("weeks", d.weeks), routes: get("routes", d.routes), classes: 0,
        })];
    }
    let solvers: Vec<&str> = options.get("solver").map_or(available_solvers().to_vec(), |s| s.split(',').collect());

    println!("| Size | Solver | Items × locations | Weeks | Variables | Constraints | Model (ms) | Solve (ms) | Post-processing (ms) | Solution cost | Plan cost |");
    println!("| :--- | :--- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |");
    for (name, mut size) in sizes {
        size.classes = number("classes").unwrap_or(0);
        for solver in &solvers {
            let mut v = request(size, solver, number("seconds").unwrap_or(60));
            if let Some(threads) = number("threads") {
                v["config"]["highs_threads"] = json!(threads);
            }
            if let Some(weeks) = number("window") {
                v["config"]["time_decomposition"] = json!({"window_weeks": weeks, "fixed_weeks": number("fixed"), "improve": number("improve").is_some_and(|n| n > 0)});
            }
            if let Some(file) = options.get("save") {
                std::fs::write(file, v.to_string()).unwrap();
                return;
            }
            let req: OptimizeRequestPayload = serde_json::from_value(v).unwrap();
            let pairs = req.facts.len() / size.weeks;
            match run_optimization(&req) {
                Ok(r) => {
                    let (s, cost) = (r.run_stats.unwrap(), r.cost_summary.unwrap());
                    println!(
                        "| {name} | {solver}{} | {pairs} | {} | {} | {} | {:.0} | {:.0} | {:.0} | {:.0} | {:.0} |",
                        if s.time_limit_reached { " (time limit)" } else { "" },
                        size.weeks, s.variables, s.constraints, s.formulation_ms, s.solve_ms, s.postprocess_ms,
                        cost.solver_solution.total, cost.final_plan.total
                    );
                }
                Err(e) => println!("| {name} | {solver} | {pairs} | {} | | | | | | | {e} |", size.weeks),
            }
        }
    }
}
