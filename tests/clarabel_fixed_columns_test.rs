//! `solve_lp_clarabel` takes columns with a single possible value out of the problem.

use scm_lp_optimizer::lp_model::{FormulatedLp, SparseRow};
use scm_lp_optimizer::schema::OptimizerError;
use scm_lp_optimizer::solver_clarabel::solve_lp_clarabel;

fn row(terms: &[(usize, f64)], rhs: f64, desc: Option<&str>) -> SparseRow {
    SparseRow { terms: terms.to_vec(), rhs, bottleneck_desc: desc.map(String::from) }
}

fn lp(c: &[f64], bounds: &[(f64, f64)], eq_rows: Vec<SparseRow>, ub_rows: Vec<SparseRow>) -> FormulatedLp {
    FormulatedLp { num_vars: c.len(), c: c.to_vec(), bounds: bounds.to_vec(), eq_rows, ub_rows, ..Default::default() }
}

fn assert_infeasible(problem: &FormulatedLp) {
    let result = solve_lp_clarabel(problem).map(|r| r.x);
    assert!(matches!(result, Err(OptimizerError::SolverError { status: 2, .. })), "{result:?}");
}

const FREE: (f64, f64) = (0.0, f64::INFINITY);

/// The rows before the binding one lose all their columns, so its number changes.
#[test]
fn the_solution_and_the_bottleneck_keep_their_places() {
    let problem = lp(
        &[5.0, -2.0, 7.0, 0.0],
        &[(3.0, 3.0), FREE, (4.0, 4.0), FREE],
        vec![row(&[(0, 1.0), (2, 1.0)], 7.0, None), row(&[(1, 1.0), (0, 1.0), (3, -1.0)], 1.0, None)],
        vec![row(&[(0, 1.0)], 3.0, Some("fixed")), row(&[(0, 1.0), (1, 1.0)], 10.0, Some("binding")), row(&[(1, 1.0)], 50.0, Some("loose"))],
    );
    let solved = solve_lp_clarabel(&problem).unwrap();
    for (x, expected) in solved.x.iter().zip([3.0, 7.0, 4.0, 9.0]) {
        assert!((x - expected).abs() < 1e-5, "{:?}", solved.x);
    }
    let found: Vec<_> = solved.bottlenecks.iter().map(|b| (b.description.as_str(), b.marginal_value)).collect();
    assert_eq!(found, [("binding", -2.0)]);
}

#[test]
fn every_column_fixed() {
    let problem = |eq, ub| lp(&[1.0, 1.0], &[(3.0, 3.0), (4.0, 4.0)], vec![row(&[(0, 1.0), (1, 1.0)], eq, None)], vec![row(&[(1, 2.0)], ub, None)]);
    assert_eq!(solve_lp_clarabel(&problem(7.0, 8.0)).unwrap().x, [3.0, 4.0]);
    assert_infeasible(&problem(6.0, 8.0));
    assert_infeasible(&problem(8.0, 8.0));
    assert_infeasible(&problem(7.0, 7.0));
}

#[test]
fn a_fixed_column_that_breaks_a_row_is_reported() {
    let bounds = [(3.0, 3.0), FREE];
    // No free column in the row, and one that cannot repair it.
    assert_infeasible(&lp(&[0.0, 1.0], &bounds, vec![], vec![row(&[(0, 1.0)], 2.0, None)]));
    assert_infeasible(&lp(&[0.0, 1.0], &bounds, vec![], vec![row(&[(0, 1.0), (1, 1.0)], 2.0, None)]));
}
