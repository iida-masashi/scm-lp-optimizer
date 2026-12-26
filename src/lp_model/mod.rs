pub mod balance;
pub mod builder;
pub mod capacity;
pub mod carryover;
pub mod cost;
pub mod demand;
pub mod formulator;
pub mod freeze;
pub mod discrete;
pub mod limits;
pub mod logistics;
pub mod lp;
pub mod objective;
pub mod options;
pub mod periods;
pub mod recipes;
pub mod routes;
pub mod shelf_life;
pub mod soft;
pub mod sourcing;
pub mod substitution;
pub mod tiers;

use crate::graph::BomWindows;
use crate::lookups::{CapacityCalendar, MasterLookups};
use crate::schema::{FactRow, ModelWarning, SolverConfig};
use chrono::{Duration, NaiveDate};
use std::collections::{HashMap, HashSet};

pub use builder::build_lp_model;
pub use cost::{
    compute_pair_cost, compute_supply_unit_costs, compute_value_added_costs, profit_warnings,
    shortage_penalty_warnings, PairCost,
};
pub use limits::Limits;
pub use soft::SoftLimits;
pub use formulator::{apply_relax_firm, formulate_lp};
pub use lp::{CarryCols, FormulatedLp, LineSetup, SetupTime, SparseRow};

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

/// Route behind a `transport_edges` entry.
#[derive(Debug, Clone, Copy)]
pub struct EdgeRoute {
    /// Index in the request's `transport_routes`.
    pub route: usize,
    /// Fixed share of the destination's arrivals (quota share; 1 for the single-source winner,
    /// 0 for the other routes of a dynamic destination).
    pub mult: f64,
    /// `(moq, lot_size)` of the route.
    pub lots: (i64, i64),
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

/// Indices in `transport_edges` by pair and by route, in ascending order.
#[derive(Debug, Clone, Default)]
pub struct EdgeIndex {
    /// `[dst_p]` -> routes that arrive there.
    pub into: Vec<Vec<usize>>,
    /// `[src_p]` -> routes that leave from there.
    pub from: Vec<Vec<usize>>,
    /// Row of `transport_routes` -> its route.
    of_route: HashMap<usize, usize>,
}

impl EdgeIndex {
    fn new(n: usize, edges: &[(usize, usize, i64, f64)], routes: &[EdgeRoute]) -> Self {
        let mut index = Self { into: vec![Vec::new(); n], from: vec![Vec::new(); n], of_route: HashMap::new() };
        for (e, (&(src, dst, _, _), route)) in edges.iter().zip(routes).enumerate() {
            index.from[src].push(e);
            index.into[dst].push(e);
            index.of_route.entry(route.route).or_insert(e);
        }
        index
    }

    /// The route that row `route` of `transport_routes` became, if any.
    pub fn of_route(&self, route: usize) -> Option<usize> {
        self.of_route.get(&route).copied()
    }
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
    /// Facts row of pair `p` in week `t` at `p * t_len + t`, see [`LpModel::fact`].
    pub facts: Vec<Option<FactRow>>,
    pub demand: Vec<Vec<f64>>,
    pub target_inv: Vec<Vec<f64>>,
    pub receipts: Option<Vec<Vec<f64>>>,
    pub calendar: CapacityCalendar,
    /// `config.constraints.production_capacity`: when false, line and location capacity only show
    /// in the reported utilization.
    pub production_capacity_on: bool,
    pub backorder_pairs: HashSet<usize>,
    /// What the flags in the master rows and `config` choose, per pair.
    pub options: Vec<options::ItemOptions>,
    /// Destinations whose routes are all `usage: manual`: only firm quantities arrive.
    pub closed_dsts: HashSet<usize>,
    /// Weekly limits other than production capacity.
    pub limits: Limits,
    /// Limits and targets that may be missed at a cost.
    pub soft: SoftLimits,
    /// Demand classes and the latest delivery of backorders.
    pub demand_model: demand::DemandModel,
    pub handling: Vec<logistics::Handling>,
    pub vehicles: Vec<logistics::VehicleLane>,
    /// Target shares of the sources (soft).
    pub quotas: Vec<sourcing::QuotaGroup>,
    pub cost_tiers: Vec<tiers::CostTiers>,
    /// Items with a shelf life, by pair.
    pub shelf_life: std::collections::BTreeMap<usize, shelf_life::ShelfLife>,
    pub substitution: substitution::Substitution,
    /// Quantities this run must not change.
    pub freeze: freeze::Freeze,
    /// Lead times that change over time.
    pub lead_times: periods::LeadTimes,
    /// `pair -> (good units per hour, factor on component quantities)` per completion week, for items
    /// whose BOM rows have validity windows.
    pub weekly_rates: HashMap<usize, Vec<(Option<f64>, f64)>>,
    /// `supplier_p -> Vec<(parent_p, effective_bom_qty, prod_lt)>`
    pub bom_consumers: HashMap<usize, Vec<(usize, f64, i64)>>,
    /// Component quantity per production run, parallel to `bom_consumers` (MILP only; suppliers
    /// without any are absent).
    pub bom_fixed: HashMap<usize, Vec<f64>>,
    /// Cost per purchase order.
    pub fixed_order_cost: HashMap<usize, f64>,
    pub discrete: discrete::DiscreteWeeks,
    /// Lines that keep their setup from week to week (MILP).
    pub carryover: carryover::Carryover,
    /// Validity windows parallel to `bom_consumers`.
    pub bom_windows: BomWindows,
    /// `supplier_p -> Vec<(dst_p, trans_lt, mult)>`
    pub transport_consumers: HashMap<usize, Vec<(usize, i64, f64)>>,
    /// `Vec<(src_p, dst_p, trans_lt, cost)>` for Network Design formulation
    pub transport_edges: Vec<(usize, usize, i64, f64)>,
    /// Route of each `transport_edges` entry (same order).
    pub edge_routes: Vec<EdgeRoute>,
    /// Where to find the routes of a pair in `transport_edges`.
    pub edge_index: EdgeIndex,
    pub has_quota_split: bool,
    /// Destinations whose arrivals are split over their routes by `quota_pct`.
    pub quota_dsts: HashSet<usize>,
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
    /// Recipes besides the standard one of each item.
    pub recipes: recipes::Recipes,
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
    /// `(pair, completion week)` of made items without a BOM row that is valid in the start week.
    pub without_bom: HashSet<(usize, usize)>,
    /// Retry mode after infeasibility: protected cells become `[0, qty]` with a large reward.
    pub relax_firm: bool,
    /// LP values at or below this are solver noise and read as 0 when building the integer plan
    /// ([`PLAN_ZERO_TOL`], or [`ZERO_TOL`] in `legacy_openscm_parity` mode).
    pub zero_tol: f64,
    /// `legacy_openscm_parity` mode: openSCM's behaviour is reproduced as is.
    pub legacy: bool,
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

    /// Some route into `dst` has a shipping lot or minimum.
    pub fn has_route_lots(&self, dst: usize) -> bool {
        self.edge_index.into[dst].iter().any(|&e| {
            let lots = self.edge_routes[e].lots;
            lots.0 > 0 || lots.1 > 1
        })
    }

    /// `(location, sku)` of pair `p`.
    pub fn key(&self, p: usize) -> (String, String) {
        let pair = &self.all_pairs[p];
        (pair.location.clone(), pair.sku.clone())
    }

    /// The facts row of pair `p` in week `t`, if any.
    pub fn fact(&self, p: usize, t: usize) -> Option<&FactRow> {
        self.facts[p * self.t_len + t].as_ref()
    }

    /// Production (or receipts) of the cell keep the quantity in `facts`.
    pub fn is_protected(&self, p: usize, t: usize, replenishment: bool) -> bool {
        let frozen = if replenishment { &self.freeze.receipts } else { &self.freeze.production };
        frozen.contains(&(p, t)) || cell_protected(self.fact(p, t), t, replenishment)
    }

    /// Quantity of the fixed order of `p` in week `te`.
    pub fn firm_order(&self, p: usize, te: usize) -> f64 {
        if let Some(&q) = self.freeze.orders.get(&(p, te)) {
            return q as f64;
        }
        self.order_arrival(p, te).and_then(|t| self.firm_purchase.get(&(p, t))).copied().unwrap_or(0.0)
    }

    /// Receipts of week `t` decided before the horizon: scheduled receipts and firm purchases
    /// ordered earlier.
    pub fn fixed_receipts(&self, p: usize, t: usize) -> f64 {
        self.receipts.as_ref().map_or(0.0, |r| r[p][t]) + self.firm_purchase_rhs.get(&(p, t)).copied().unwrap_or(0.0)
    }

    /// `(moq, lot_size)` for production of maker `p` in week `t` (default `(0, 1)`). Where runs go on
    /// over several weeks, a single week has none, see [`LpModel::run_lots`].
    pub fn production_lots(&self, p: usize, t: usize) -> (i64, i64) {
        if self.carries_setup(p, t) {
            return (0, 1);
        }
        self.run_lots(p, t)
    }

    /// `(moq, lot_size)` for a whole production run of maker `p` that ends in week `t`.
    pub fn run_lots(&self, p: usize, t: usize) -> (i64, i64) {
        discrete::lots_at(self.master_lots(p), t < self.discrete.setups, t < self.discrete.production_lots)
    }

    /// `(moq, lot_size)` for inbound shipping of pair `p` arriving in week `t` (default `(0, 1)`): those of its
    /// single-source route. Quota and dynamic destinations ship per route, see
    /// [`LpModel::route_lots`]. In `legacy_openscm_parity` mode the last route with a lot wins.
    pub fn shipping_lots(&self, p: usize, t: usize) -> (i64, i64) {
        let lots = self.lookups.shipping_lot_map.get(&self.key(p)).copied().unwrap_or((0, 1));
        let discrete = t < self.discrete.shipping;
        discrete::lots_at(lots, discrete, discrete)
    }

    /// `(moq, lot_size)` of route `e` (index in `transport_edges`) for arrivals in week `t`.
    pub fn route_lots(&self, e: usize, t: usize) -> (i64, i64) {
        let discrete = t < self.discrete.shipping;
        discrete::lots_at(self.edge_routes[e].lots, discrete, discrete)
    }

    /// `(moq, lot_size)` for orders of pair `p` in week `te` (default `(0, 1)`).
    pub fn procurement_lots(&self, p: usize, te: usize) -> (i64, i64) {
        let lots = self.lookups.procurement_lot_map.get(&self.key(p)).copied().unwrap_or((0, 1));
        let discrete = te < self.discrete.procurement;
        discrete::lots_at(lots, discrete, discrete)
    }

    /// The setups in `lp` that take time from a line. Those of firm production take none.
    pub fn setup_times(&self, lp: &FormulatedLp) -> Vec<SetupTime> {
        let per_line: HashSet<(usize, usize)> = lp.line_setups.iter().map(|s| (s.p, s.t)).collect();
        let own = lp.setup_cols.iter().filter(|&&(m, t, _)| {
            !per_line.contains(&(m, t)) && !self.production_is_firm(m, t) && self.maker_line(m).is_some()
        });
        let own = own.map(|&(maker, t, col)| SetupTime { maker, alternate: None, t, col, hours: self.setup_time(maker) });
        let shared = lp.line_setups.iter();
        let shared = shared.map(|s| SetupTime { maker: s.p, alternate: s.alternate, t: s.t, col: s.col, hours: self.setup_time(s.p) });
        own.chain(shared).filter(|s| s.hours > 0.0).collect()
    }

    /// Units of a line's capacity that take `hours`.
    pub fn setup_units(&self, loc: &str, line: &str, hours: f64) -> f64 {
        let key = (loc.to_string(), line.to_string());
        let of = |m: &HashMap<(String, String), f64>| m.get(&key).copied().unwrap_or(0.0);
        crate::milp::setup_time_coeff(Some((false, of(&self.lookups.line_hours), of(&self.lookups.line_capacity))), hours)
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

    /// A line runs in hours mode when it has hours and every maker on it has a production rate.
    pub fn line_is_time_based(&self, loc: &str, line: &str, makers: &[usize]) -> bool {
        let hours = self
            .lookups
            .line_hours
            .get(&(loc.to_string(), line.to_string()))
            .copied()
            .unwrap_or(0.0);
        hours > 0.0
            && makers.iter().all(|&m| match self.recipe_hours(m, 0) {
                Some(hours) => hours.is_some(),
                None => self.lookups.sku_production_rate.contains_key(&self.key(m)),
            })
    }

    /// BOM draws on supplier `p` in week `t`: `(maker of the parent, parent completion week, effective qty)`,
    /// restricted to BOM rows whose validity window covers the parent's start week.
    pub fn bom_draws(&self, p: usize, t: usize) -> Vec<(usize, usize, f64)> {
        let mut out = Vec::new();
        if let Some(edges) = self.bom_consumers.get(&p) {
            for (k, &(parent_p, qty, prod_lt)) in edges.iter().enumerate() {
                for tp in self.completions_drawn(parent_p, prod_lt, t) {
                    if self.bom_windows.active(p, k, tp, tp as i64 - self.production_start(parent_p, tp)) {
                        out.push((parent_p, tp, qty * self.yield_factor(parent_p, tp)));
                    }
                }
            }
        }
        out.extend(self.recipe_draws(p, t, false));
        out
    }

    /// Fixed BOM draws on supplier `p` in week `t`: `(maker of the parent, parent completion week, quantity if the
    /// parent is produced)`.
    pub fn bom_fixed_draws(&self, p: usize, t: usize) -> Vec<(usize, usize, f64)> {
        let mut out = self.recipe_draws(p, t, true);
        let (Some(fixed), Some(edges)) = (self.bom_fixed.get(&p), self.bom_consumers.get(&p)) else {
            return out;
        };
        for (k, (&qty, &(parent_p, _, prod_lt))) in fixed.iter().zip(edges).enumerate() {
            for tp in self.completions_drawn(parent_p, prod_lt, t) {
                let lt = tp as i64 - self.production_start(parent_p, tp);
                if qty > 0.0 && tp < self.discrete.setups && self.bom_windows.active(p, k, tp, lt) {
                    out.push((parent_p, tp, qty));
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
                for td in self.arrivals_shipped(p, dst_p, trans_lt, t) {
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
