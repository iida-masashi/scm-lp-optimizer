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
    pub warnings: Vec<ModelWarning>,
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
