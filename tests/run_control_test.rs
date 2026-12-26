//! Run statistics, the run log, and cancelling a run.

#[cfg(feature = "highs")]
use std::sync::Arc;
#[cfg(feature = "highs")]
use std::time::{Duration, Instant};

#[cfg(feature = "highs")]
use scm_lp_optimizer::run::Phase;
use scm_lp_optimizer::run::{LogLevel, RunControl, RunLog};
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizerError};
use scm_lp_optimizer::run_optimization_with;
use serde_json::{json, Value};

/// `items` items on one tight line over 26 weeks, with setup costs: easy as an LP, hard as a MILP.
fn lot_sizing(solver: &str, items: usize, time_limit: f64) -> OptimizeRequestPayload {
    let (mut facts, mut bom, mut masters) = (Vec::new(), Vec::new(), Vec::new());
    for i in 0..items {
        let sku = format!("ITEM-{i}");
        for t in 0..26i64 {
            let day = chrono::NaiveDate::from_ymd_opt(2026, 1, 5).unwrap() + chrono::Duration::weeks(t);
            let sold = 1000 + (i as i64 * 37 + t * 53) % 71;
            facts.push(json!({"location": "PLANT", "sku": sku, "week_start": day.to_string(), "sales_qty": sold, "safety_stock_weeks": 0.0}));
        }
        bom.push(json!({"target_location": "PLANT", "parent_sku": sku, "child_sku": "M", "quantity": 0.0, "line_id": "L"}));
        masters.push(json!({"location": "PLANT", "sku": sku, "can_procure": false, "setup_cost": 3000.0 + 170.0 * i as f64, "setup_time_hours": 2.0}));
    }
    serde_json::from_value(json!({
        "config": {"solver": solver, "milp_time_limit_secs": time_limit, "milp_relative_gap": 0.0},
        "facts": facts, "bom": bom, "item_locations": masters,
        "lines": [{"location": "PLANT", "line_id": "L", "max_capacity": 1100.0 * items as f64}]
    }))
    .unwrap()
}

#[test]
fn statistics_describe_the_run() {
    let solvers: &[&str] = if cfg!(feature = "highs") { &["lp", "highs"] } else { &["lp"] };
    for solver in solvers {
        let control = RunControl::default();
        // Waiting for the start is not part of the run.
        std::thread::sleep(std::time::Duration::from_millis(200));
        let r = run_optimization_with(&lot_sizing(solver, 20, 5.0), &control).unwrap();
        let s = r.run_stats.unwrap();
        assert_eq!((s.run_id.as_str(), s.solver.as_str(), s.solver_status.as_str(), s.solves), (control.id(), *solver, "optimal", 1));
        assert!(s.variables > 20 * 26 && s.constraints > 20 * 26 && s.integer_variables == 0, "{s:?}");
        assert!(!s.time_limit_reached && s.mip_gap.is_none());
        let sum = s.formulation_ms + s.solve_ms + s.postprocess_ms;
        assert!((sum - r.elapsed_ms as f64).abs() <= 5.0 + 0.05 * sum, "{s:?} {}", r.elapsed_ms);
        assert!(s.solve_ms > 0.0 && s.formulation_ms > 0.0 && s.postprocess_ms > 0.0, "{s:?}");
        if cfg!(any(windows, target_os = "linux")) {
            assert!(s.peak_memory_mb.unwrap() > 1.0, "{s:?}");
        }
    }
}

#[test]
#[cfg(feature = "highs")]
fn a_milp_cut_off_by_the_time_limit_can_be_told() {
    let r = run_optimization_with(&lot_sizing("milp", 15, 3.0), &RunControl::default()).unwrap();
    let s = r.run_stats.unwrap();
    assert!(s.time_limit_reached && s.solver_status == "time_limit", "{s:?}");
    assert!(s.mip_gap.unwrap() > 0.0 && s.integer_variables > 0, "{s:?}");

    let mut easy = lot_sizing("milp", 1, 30.0);
    easy.facts.truncate(4);
    let s = run_optimization_with(&easy, &RunControl::default()).unwrap().run_stats.unwrap();
    assert!(!s.time_limit_reached && s.solver_status == "optimal" && s.mip_gap.unwrap() < 1e-6, "{s:?}");
}

#[test]
#[cfg(feature = "highs")]
fn an_lp_cut_off_before_a_feasible_solution_is_an_error_not_a_plan() {
    let mut staged = lot_sizing("highs", 20, 0.0);
    staged.config.demand_priority = serde_json::from_value(json!("strict")).unwrap();
    staged.demand_classes = serde_json::from_value(json!([{"demand_class": "A", "priority": 1}])).unwrap();
    for req in [lot_sizing("highs", 20, 0.0), staged] {
        let res = run_optimization_with(&req, &RunControl::default());
        assert!(
            matches!(res, Err(OptimizerError::SolverError { status: 4, .. })),
            "{:?}",
            res.map(|r| (r.run_stats, r.facts.iter().map(|f| f.production_qty).sum::<i64>()))
        );
    }
}

#[test]
#[cfg(feature = "highs")]
fn a_long_milp_can_be_cancelled() {
    let control = Arc::new(RunControl::default());
    let (watched, req) = (control.clone(), lot_sizing("milp", 15, 60.0));
    let run = std::thread::spawn(move || run_optimization_with(&req, &control));
    std::thread::sleep(Duration::from_millis(1500));
    assert_eq!(watched.phase(), Phase::Solving);
    let t = Instant::now();
    watched.cancel();
    assert!(matches!(run.join().unwrap(), Err(OptimizerError::Cancelled)));
    assert!(t.elapsed() < Duration::from_secs(15), "{:?}", t.elapsed());
}

#[test]
fn a_run_cancelled_early_never_solves() {
    let control = RunControl::default();
    control.cancel();
    assert!(matches!(run_optimization_with(&lot_sizing("lp", 2, 5.0), &control), Err(OptimizerError::Cancelled)));
    assert_eq!(control.stats().solves, 0);
}

fn logged(level: LogLevel, name: &str, req: &OptimizeRequestPayload) -> Vec<Value> {
    let path = std::env::temp_dir().join(format!("scm-lp-{}-{name}.log", RunControl::default().id()));
    let log = RunLog { level, file: Some(path.to_string_lossy().into_owned()), source: "test" };
    let control = RunControl::default();
    log.started(&control, req);
    let result = run_optimization_with(req, &control);
    log.finished(&control, req, &result);
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    text.lines().map(|l| serde_json::from_str(l).unwrap()).collect()
}

#[test]
fn every_run_leaves_a_line_without_business_data() {
    let good = lot_sizing("lp", 2, 5.0);
    let mut bad = good.clone();
    bad.item_locations[0].fixed_procurement_cost = Some(-1.0);

    let lines = logged(LogLevel::Info, "info", &good);
    assert_eq!(lines.len(), 1);
    let l = &lines[0];
    for key in ["time", "run_id", "solver_status", "variables", "constraints", "warnings", "elapsed_ms", "peak_memory_mb", "mip_gap"] {
        assert!(l.get(key).is_some(), "{key}: {l}");
    }
    assert_eq!((&l["level"], &l["event"], &l["status"], &l["item_locations"], &l["weeks"]),
               (&json!("info"), &json!("run_finished"), &json!("optimal"), &json!(2), &json!(26)));

    let failed = logged(LogLevel::Error, "error", &bad);
    assert_eq!((failed.len(), &failed[0]["status"], &failed[0]["level"]), (1, &json!("invalid_input"), &json!("error")));
    for line in lines.iter().chain(&failed) {
        let text = line.to_string();
        assert!(!text.contains("ITEM-") && !text.contains("PLANT") && line.get("cost").is_none(), "{text}");
    }

    assert!(logged(LogLevel::Warn, "warn", &good).is_empty());
    assert!(logged(LogLevel::Off, "off", &bad).is_empty());
    let debug = logged(LogLevel::Debug, "debug", &bad);
    assert_eq!(debug.len(), 2, "start and end");
    assert!(debug[1]["error"].as_str().unwrap().contains("ITEM-0"));
    assert_eq!(LogLevel::parse(" WARN "), Some(LogLevel::Warn));
    assert_eq!(LogLevel::parse("loud"), None);
}
