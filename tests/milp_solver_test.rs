#![cfg(feature = "highs")]
//! HiGHS solves requested from many short-lived threads (the test harness, a server's blocking pool)
//! must all finish. On the MinGW build, running HiGHS directly on such threads left one of them
//! spinning inside winpthreads, before branch & bound, where `milp_time_limit_secs` cannot stop it.

use std::fs;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use scm_lp_optimizer::run_optimization;
use scm_lp_optimizer::schema::{OptimizeRequestPayload, OptimizerError};

fn p6_request() -> OptimizeRequestPayload {
    let path = format!("{}/tests/parity/p6_milp_lots_setup.json", env!("CARGO_MANIFEST_DIR"));
    let doc: serde_json::Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    serde_json::from_value(doc["request"].clone()).unwrap()
}

#[test]
fn time_limit_without_incumbent_is_an_error_not_an_empty_plan() {
    let mut req = p6_request();
    req.config.milp_time_limit_secs = 0.0;
    let res = run_optimization(&req);
    assert!(
        matches!(res, Err(OptimizerError::SolverError { status: 4, .. })),
        "{:?}",
        res.map(|r| (r.status, r.facts.iter().map(|f| f.production_qty).sum::<i64>()))
    );
}

#[test]
fn concurrent_solves_from_short_lived_threads_all_finish() {
    let req = p6_request();

    const ROUNDS: usize = 40;
    const THREADS: usize = 8;
    for round in 0..ROUNDS {
        let (tx, rx) = mpsc::channel();
        for _ in 0..THREADS {
            let (tx, req) = (tx.clone(), req.clone());
            thread::spawn(move || tx.send(run_optimization(&req).is_ok()));
        }
        for _ in 0..THREADS {
            let ok = rx
                .recv_timeout(Duration::from_secs(30))
                .unwrap_or_else(|e| panic!("round {round}: a solve did not finish ({e})"));
            assert!(ok, "round {round}: solve failed");
        }
    }
}
