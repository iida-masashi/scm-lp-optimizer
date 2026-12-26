//! All integration tests in one program: linking and starting one for each file took most of the time of
//! `cargo test`. Run one file's tests with `cargo test limits_test::`.

mod common;

mod clarabel_fixed_columns_test;
mod cost_summary_test;
mod cost_tiers_test;
mod demand_priority_test;
mod fixed_costs_test;
mod golden_test;
mod limits_test;
mod logistics_test;
mod master_flags_test;
mod milp_solver_test;
mod openscm_sync_clip_bom_test;
mod openscm_sync_features_test;
mod openscm_sync_milp_test;
mod openscm_sync_objective_test;
mod parity_test;
mod partial_planning_test;
mod periods_test;
mod planning_options_test;
mod profit_objective_test;
mod psi_balance_test;
mod recipes_test;
mod route_lots_and_caps_test;
mod run_control_test;
mod scm_fixes_test;
mod setup_carryover_test;
mod shelf_life_test;
mod soft_limits_test;
mod substitution_test;
mod time_decomposition_test;

#[test]
fn every_test_file_is_listed() {
    let listed = include_str!("all.rs");
    let files = std::fs::read_dir(concat!(env!("CARGO_MANIFEST_DIR"), "/tests")).unwrap();
    for name in files.map(|f| f.unwrap().file_name().into_string().unwrap()) {
        if let Some(module) = name.strip_suffix("_test.rs") {
            assert!(listed.contains(&format!("\nmod {module}_test;")), "add `mod {module}_test;` to tests/all.rs");
        }
    }
}
