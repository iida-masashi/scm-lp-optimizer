pub mod builder;
pub mod cost;
pub mod formulator;

use crate::graph::BomWindows;
use crate::lookups::{CapacityCalendar, MasterLookups};
use crate::schema::{FactRow, ModelWarning, SolverConfig};
use chrono::{Duration, NaiveDate};
use std::collections::{HashMap, HashSet};

pub use builder::build_lp_model;
pub use cost::{
    compute_pair_cost, compute_supply_unit_costs, compute_value_added_costs, profit_warnings,
    PairCost,
};
pub use formulator::{apply_relax_firm, formulate_lp, FormulatedLp, SparseRow};

pub const V_SLOTS: usize = 6;
pub const SLOT_P: usize = 0;
pub const SLOT_R: usize = 1;
pub const SLOT_I: usize = 2;
pub const SLOT_U: usize = 3;
pub const SLOT_E: usize = 4;
pub const SLOT_SS: usize = 5;

#[inline]
pub fn var_idx(p: usize, t: usize, v: usize, t_len: usize) -> usize {
    p * t_len * V_SLOTS + t * V_SLOTS + v
}

/// Tuple describing a `(location, sku)` planning node (`all_pairs[p]`).
#[derive(Debug, Clone)]
pub struct PairNode {
    pub location: String,
    pub sku: String,
    pub can_produce: bool,
    pub can_replenish: bool,
    pub can_procure: bool,
}

/// Assembled backend-agnostic LP model (`solver_lp_model._build_lp_model`).
#[derive(Debug, Clone)]
pub struct LpModel {
    pub lookups: MasterLookups,
    pub all_pairs: Vec<PairNode>,
    pub pair_idx_map: HashMap<(String, String), usize>,
    pub n: usize,
    pub t_len: usize,
    pub weeks: Vec<String>,
    pub facts_lookup: HashMap<(String, String, String), FactRow>,
    pub demand: Vec<Vec<f64>>,
    pub target_inv: Vec<Vec<f64>>,
    pub receipts: Option<Vec<Vec<f64>>>,
    pub calendar: CapacityCalendar,
    pub backorder_pairs: HashSet<usize>,
    /// `supplier_p -> Vec<(parent_p, effective_bom_qty, prod_lt)>`
    pub bom_consumers: HashMap<usize, Vec<(usize, f64, i64)>>,
    /// Validity windows parallel to `bom_consumers`.
    pub bom_windows: BomWindows,
    /// `supplier_p -> Vec<(dst_p, trans_lt, mult)>`
    pub transport_consumers: HashMap<usize, Vec<(usize, i64, f64)>>,
    /// `Vec<(src_p, dst_p, trans_lt, cost)>` for Network Design formulation
    pub transport_edges: Vec<(usize, usize, i64, f64)>,
    pub has_quota_split: bool,
    pub supply_p_lt: HashMap<usize, i64>,
    pub supply_r_lt: HashMap<usize, i64>,
    /// `dst_p -> sum(mult * route_unit_cost)` over active inbound routes (openSCM `replen_cost_by_dst`).
    pub replen_cost_by_dst: HashMap<usize, f64>,
    /// `(location, parent_sku) -> max(0, standard_cost - material_cost)` (value-added production cost).
    pub value_added_map: HashMap<(String, String), f64>,
    /// Supplier-only pairs absent from `facts` (appended after the facts pairs; no P/R/E).
    pub ghost_pairs: HashSet<usize>,
    /// Projected FEFO expiry of initial lots per `(pair, week)` (added to the balance RHS).
    pub projected_expiries: Option<Vec<Vec<f64>>>,
    /// Alternate-line spillover edges.
    pub alt_line_edges: Vec<AltLineEdge>,
    /// All routes of destinations that use dynamic sourcing (subset of `transport_edges`).
    pub dynamic_transport_edges: Vec<(usize, usize, i64, f64)>,
    /// Firm purchase arrival `A` per protected replenishment cell `(pair, week)`.
    pub firm_purchase: HashMap<(usize, usize), f64>,
    /// Firm purchases whose order week falls before the horizon (subtracted from the balance RHS).
    pub firm_purchase_rhs: HashMap<(usize, usize), f64>,
    pub protected_p: HashSet<(usize, usize)>,
    pub protected_r: HashSet<(usize, usize)>,
    pub protected_e: HashSet<(usize, usize)>,
    pub has_firm_cells: bool,
    /// Retry mode after infeasibility: protected cells become `[0, qty]` with a large reward.
    pub relax_firm: bool,
    /// LP values at or below this are solver noise and read as 0 when building the integer plan
    /// ([`PLAN_ZERO_TOL`], or [`ZERO_TOL`] in `legacy_openscm_parity` mode).
    pub zero_tol: f64,
    pub warnings: Vec<ModelWarning>,
}

/// Values at or below this are interior-point noise around 0 and are read as exactly 0
/// (openSCM's tolerance; kept for `legacy_openscm_parity`).
pub const ZERO_TOL: f64 = 1e-7;

/// Noise tolerance when turning LP values into an integer plan (base units). Clarabel leaves
/// columns that should be 0 at up to ~1e-4 (tolerances are relative to the problem scale), and
/// lot rounding would turn any positive value into a whole unit or lot; a quantity below a
/// thousandth of a unit is never a real plan quantity.
pub const PLAN_ZERO_TOL: f64 = 1e-3;

/// `x` with interior-point noise around 0 (and negatives) clamped to 0.
#[inline]
pub fn clamp_noise(x: f64) -> f64 {
    if x > ZERO_TOL {
        x
    } else {
        0.0
    }
}

/// Weeks whose consumer quantity is drawn from a supplier's balance in week `t`.
///
/// A consumer in week `tc` (parent completion / transport arrival) draws its supplier at
/// `tc - lt`. Draws that would fall before the horizon are lumped into week 0 (openSCM parity),
/// so week 0 covers consumers `0..=lt` and every later week `t` covers only `t + lt`.
pub fn drawn_weeks(t: usize, lt: i64, t_len: usize) -> std::ops::RangeInclusive<usize> {
    let lt = lt.max(0) as usize;
    if t == 0 {
        0..=lt.min(t_len.saturating_sub(1))
    } else if t + lt < t_len {
        (t + lt)..=(t + lt)
    } else {
        #[allow(clippy::reversed_empty_ranges)]
        {
            1..=0
        }
    }
}

impl LpModel {
    /// `x` with solver noise around 0 (and negatives) clamped to 0, using [`LpModel::zero_tol`].
    #[inline]
    pub fn plan_value(&self, x: f64) -> f64 {
        if x > self.zero_tol {
            x
        } else {
            0.0
        }
    }

    /// `(location, sku)` of pair `p`.
    pub fn key(&self, p: usize) -> (String, String) {
        let pair = &self.all_pairs[p];
        (pair.location.clone(), pair.sku.clone())
    }

    /// The facts row of pair `p` in week `t`, if any.
    pub fn fact(&self, p: usize, t: usize) -> Option<&FactRow> {
        let pair = &self.all_pairs[p];
        self.facts_lookup
            .get(&(pair.location.clone(), pair.sku.clone(), self.weeks[t].clone()))
    }

    /// Procurement lead time of pair `p` in weeks (0 when not set).
    pub fn procurement_lt(&self, p: usize) -> i64 {
        self.lookups
            .procurement_lt_map
            .get(&self.key(p))
            .copied()
            .unwrap_or(0)
    }

    /// Order (release) week of a purchase that arrives in week `t`, if it lies inside the horizon.
    pub fn order_week(&self, p: usize, t: usize) -> Option<usize> {
        let te = t as i64 - self.procurement_lt(p);
        (te >= 0).then_some(te as usize)
    }

    /// `(moq, lot_size)` for production of pair `p` (default `(0, 1)`).
    pub fn production_lots(&self, p: usize) -> (i64, i64) {
        self.lookups.production_lot_map.get(&self.key(p)).copied().unwrap_or((0, 1))
    }

    /// `(moq, lot_size)` for inbound shipping of pair `p` (default `(0, 1)`).
    pub fn shipping_lots(&self, p: usize) -> (i64, i64) {
        self.lookups.shipping_lot_map.get(&self.key(p)).copied().unwrap_or((0, 1))
    }

    /// `(moq, lot_size)` for procurement of pair `p` (default `(0, 1)`).
    pub fn procurement_lots(&self, p: usize) -> (i64, i64) {
        self.lookups.procurement_lot_map.get(&self.key(p)).copied().unwrap_or((0, 1))
    }

    /// Line quantity capacity in week `t`: weekly override, else the static line capacity, else 0.
    pub fn line_cap_at(&self, loc: &str, line: &str, t: usize) -> f64 {
        self.calendar
            .line_cap_t
            .get(&(loc.to_string(), line.to_string(), t))
            .copied()
            .or_else(|| self.lookups.line_capacity.get(&(loc.to_string(), line.to_string())).copied())
            .unwrap_or(0.0)
    }

    /// Available line hours in week `t`: weekly override, else the static line hours, else 0.
    pub fn line_hours_at(&self, loc: &str, line: &str, t: usize) -> f64 {
        self.calendar
            .hours_t
            .get(&(loc.to_string(), line.to_string(), t))
            .copied()
            .or_else(|| self.lookups.line_hours.get(&(loc.to_string(), line.to_string())).copied())
            .unwrap_or(0.0)
    }

    /// Location production capacity in week `t`: weekly override, else the static value, else 0.
    pub fn loc_cap_at(&self, loc: &str, t: usize) -> f64 {
        self.calendar
            .loc_cap_t
            .get(&(loc.to_string(), t))
            .copied()
            .or_else(|| self.lookups.location_capacity.get(loc).copied())
            .unwrap_or(0.0)
    }

    /// Hours one good unit of pair `p` takes on its line (`1 / (rate * yield)`), if it has a rate.
    pub fn hours_per_unit(&self, p: usize) -> Option<f64> {
        self.lookups
            .sku_production_rate
            .get(&self.key(p))
            .map(|r| 1.0 / (r.rate_per_hour * r.yield_rate))
    }

    /// A line runs in hours mode when it has hours and every pair on it has a production rate.
    pub fn line_is_time_based(&self, loc: &str, line: &str, pairs: &[usize]) -> bool {
        let hours = self
            .lookups
            .line_hours
            .get(&(loc.to_string(), line.to_string()))
            .copied()
            .unwrap_or(0.0);
        hours > 0.0
            && pairs
                .iter()
                .all(|&p| self.lookups.sku_production_rate.contains_key(&self.key(p)))
    }

    /// BOM draws on supplier `p` in week `t`: `(parent, parent completion week, effective qty)`,
    /// restricted to BOM rows whose validity window covers the parent's start week.
    pub fn bom_draws(&self, p: usize, t: usize) -> Vec<(usize, usize, f64)> {
        let mut out = Vec::new();
        if let Some(edges) = self.bom_consumers.get(&p) {
            for (k, &(parent_p, qty, prod_lt)) in edges.iter().enumerate() {
                for tp in drawn_weeks(t, prod_lt, self.t_len) {
                    if self.bom_windows.active(p, k, tp, prod_lt) {
                        out.push((parent_p, tp, qty));
                    }
                }
            }
        }
        out
    }

    /// Transport draws on supplier `p` in week `t`: `(destination, arrival week, multiplier)`.
    pub fn transport_draws(&self, p: usize, t: usize) -> Vec<(usize, usize, f64)> {
        let mut out = Vec::new();
        if let Some(edges) = self.transport_consumers.get(&p) {
            for &(dst_p, trans_lt, mult) in edges {
                for td in drawn_weeks(t, trans_lt, self.t_len) {
                    out.push((dst_p, td, mult));
                }
            }
        }
        out
    }
}

/// Alternate production line edge (`alt_line_edges` tuple in openSCM).
#[derive(Debug, Clone)]
pub struct AltLineEdge {
    pub p: usize,
    pub location: String,
    pub sku: String,
    pub alt_line: String,
    pub efficiency: f64,
    pub alt_cost: f64,
}

/// `_cell_protected`: firmed bucket (`is_fixed`) or inside the time fence.
pub fn cell_protected(row: Option<&FactRow>, t: usize, replenishment: bool) -> bool {
    let Some(r) = row else { return false };
    if r.is_fixed {
        return true;
    }
    let fence = if replenishment {
        r.replenishment_fence_weeks
    } else {
        r.production_fence_weeks
    };
    (t as i64) < fence.unwrap_or(0)
}

/// `compute_projected_lot_expiries`: FEFO simulation of initial lots against demand.
/// Returns `week index -> expired qty`.
pub fn compute_projected_lot_expiries(
    lots: &[(f64, NaiveDate)],
    demand: &[f64],
    weeks: &[NaiveDate],
    min_remaining_weeks: i64,
) -> Vec<(usize, f64)> {
    let mut pool: Vec<(NaiveDate, f64)> = lots.iter().map(|&(q, d)| (d, q)).collect();
    pool.sort_by_key(|&(d, _)| d);
    let mut out = Vec::new();
    for (t, w) in weeks.iter().enumerate() {
        let cutoff = *w + Duration::weeks(min_remaining_weeks.max(0));
        let mut expired = 0.0;
        for item in pool.iter_mut() {
            if item.1 > 0.0 && item.0 <= cutoff {
                expired += item.1;
                item.1 = 0.0;
            }
        }
        if expired > 0.0 {
            out.push((t, expired));
        }
        let mut dem = demand.get(t).copied().unwrap_or(0.0);
        for item in pool.iter_mut() {
            if dem <= 0.0 {
                break;
            }
            if item.1 <= 0.0 {
                continue;
            }
            let take = item.1.min(dem);
            item.1 -= take;
            dem -= take;
        }
        if pool.iter().all(|i| i.1 <= 0.0) {
            break;
        }
    }
    out
}

/// `route_unit_cost`: positive route cost, else `config.replenishment_cost`.
pub fn route_unit_cost(route_cost: Option<f64>, cfg: &SolverConfig) -> f64 {
    match route_cost {
        Some(c) if c > 0.0 => c,
        _ => cfg.replenishment_cost,
    }
}
