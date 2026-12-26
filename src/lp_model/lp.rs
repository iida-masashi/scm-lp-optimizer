//! The linear program that the solvers take, and how columns and rows are added to it.

use std::collections::HashMap;

use crate::schema::CostWeights;

use super::soft::{SoftCol, SoftCols, SoftKind};

/// Sparse linear constraint row: `sum(coeff * x[var_idx]) == rhs` or `<= rhs`.
#[derive(Debug, Clone)]
pub struct SparseRow {
    pub terms: Vec<(usize, f64)>,
    pub rhs: f64,
    /// Optional human-readable description if this inequality constraint is a capacity/storage bottleneck candidate.
    pub bottleneck_desc: Option<String>,
}

/// Binary that is 1 when a line is set up for an item in week `t`.
#[derive(Debug, Clone, Copy)]
pub struct LineSetup {
    pub p: usize,
    /// Index in `alt_line_edges`; `None`: the primary line.
    pub alternate: Option<usize>,
    pub t: usize,
    pub col: usize,
}

/// A setup that takes time from the capacity of a line if its binary `col` is 1.
#[derive(Debug, Clone, Copy)]
pub struct SetupTime {
    pub maker: usize,
    /// As in [`LineSetup`].
    pub alternate: Option<usize>,
    pub t: usize,
    pub col: usize,
    pub hours: f64,
}

/// Setup state of an item on a line with `setup_carryover`.
#[derive(Debug, Clone)]
pub struct CarryCols {
    pub p: usize,
    /// Per week: 1 when a setup starts.
    pub start: Vec<usize>,
    /// Per week, and one more: 1 when the line is still set up from the week before.
    pub carried: Vec<usize>,
}

/// Complete assembled matrix problem ready for an LP solver.
#[derive(Debug, Clone, Default)]
pub struct FormulatedLp {
    pub num_vars: usize,
    pub c: Vec<f64>,
    /// Variable bounds `(lb, ub)` where `ub = f64::INFINITY` means unbounded above.
    pub bounds: Vec<(f64, f64)>,
    pub eq_rows: Vec<SparseRow>,
    pub ub_rows: Vec<SparseRow>,
    /// First column of the alternate-line `PA` block (`alt_line_edges.len() * t_len` columns).
    pub pa_base: Option<usize>,
    /// `(location, line, week) -> index into ub_rows` of the line capacity row (used by the MILP setup-time term).
    pub line_row_idx: HashMap<(String, String, usize), usize>,
    /// `(location, line) -> (time_based, line_hours, max_qty_capacity)`.
    pub line_mode: HashMap<(String, String), (bool, f64, f64)>,
    /// First column of the Network-Design `TR` block (`transport_edges.len() * t_len` columns).
    pub tr_base: Option<usize>,
    /// First column of the plan-stability `D` block (`2 * n * t_len` columns).
    pub stability_base: Option<usize>,
    /// `(pair, column)` of the terminal inventory value `V`.
    pub terminal_cols: Vec<(usize, usize)>,
    /// `(maker, week, column)` of the setup binaries that carry a setup cost (MILP).
    pub setup_cols: Vec<(usize, usize, usize)>,
    /// `config.cost_weights.setup` for the MILP's setup binaries.
    pub setup_weight: f64,
    /// `config.cost_weights.procurement` for the MILP's order binaries.
    pub procurement_weight: f64,
    /// `(pair, order week, column)` of the binaries that carry a fixed order cost (MILP).
    pub order_cols: Vec<(usize, usize, usize)>,
    /// `(week, group)` of each integer column of the MILP, in the order of its `integer_cols`. The columns of a
    /// group (an item at a location) depend on each other and have to be decided together.
    pub integer_cells: Vec<(usize, usize)>,
    /// `(column, week, pair)` of every quantity made, moved (by destination) or bought (MILP).
    pub flow_cells: Vec<(usize, usize, usize)>,
    /// `(column, week, pair)` of what the standard recipe makes, for items with further recipes (MILP).
    pub standard_cols: Vec<(usize, usize, usize)>,
    /// `(week, pair, [stock at its end, shortage, safety stock missed])` (MILP).
    pub stock_cells: Vec<(usize, usize, [usize; 3])>,
    /// Setup binaries per line, for items that also run on alternate lines (MILP).
    pub line_setups: Vec<LineSetup>,
    /// Setup states on lines with `setup_carryover` (MILP).
    pub carryover: Vec<CarryCols>,
    /// Columns of the limits that may be missed at a cost.
    pub soft: SoftCols,
    /// `(location, week) -> index into ub_rows` of the location capacity row.
    pub location_row_idx: HashMap<(String, usize), usize>,
    /// Shortage cost `(column, cost)` per strict priority level, most important first.
    pub priority_levels: Vec<Vec<(usize, f64)>>,
}

impl FormulatedLp {
    /// Append a column `0..=ub` with objective coefficient `cost`.
    pub(crate) fn add_col(&mut self, ub: f64, cost: f64) -> usize {
        self.bounds.push((0.0, ub));
        self.c.push(cost);
        self.num_vars += 1;
        self.num_vars - 1
    }

    /// Append `n` columns `0..` without cost and return the first one.
    pub(super) fn add_block(&mut self, n: usize) -> usize {
        let base = self.num_vars;
        self.num_vars += n;
        self.bounds.resize(self.num_vars, (0.0, f64::INFINITY));
        self.c.resize(self.num_vars, 0.0);
        base
    }

    /// Append `sum(terms) <= rhs`.
    pub(crate) fn add_ub_row(&mut self, terms: Vec<(usize, f64)>, rhs: f64) {
        self.ub_rows.push(SparseRow { terms, rhs, bottleneck_desc: None });
    }

    /// Append a capacity `sum(terms) <= rhs` that is reported as a bottleneck when it binds.
    pub(super) fn add_capacity_row(&mut self, terms: Vec<(usize, f64)>, rhs: f64, desc: String) {
        self.ub_rows.push(SparseRow { terms, rhs, bottleneck_desc: Some(desc) });
    }

    /// Append `sum(terms) == rhs`.
    pub(super) fn add_eq_row(&mut self, terms: Vec<(usize, f64)>, rhs: f64) {
        self.eq_rows.push(SparseRow { terms, rhs, bottleneck_desc: None });
    }

    /// Append a column whose cost is part of `cost_summary`.
    pub(super) fn add_soft_col(&mut self, kind: SoftKind, ub: f64, cost: f64, weights: &CostWeights) -> usize {
        let col = self.add_col(ub, cost * kind.weight(weights));
        self.soft.cols.push(SoftCol { kind, col, cost });
        col
    }
}
