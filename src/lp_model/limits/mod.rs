//! Weekly upper limits (and soft minimums) that are not production capacity: `quantity_limits`,
//! `transport_capacities`, maximum lots and `calendar_closures`, resolved to cells of the model.
//!
//! Everything here is an upper limit per cell, so the LP (column bounds and rows) and the integer
//! plan (`postprocess::limit_clip`) read the same numbers. Limits on a single quantity are already
//! rounded down to its lot size, and a limit below a firm quantity is raised to it with a warning.
//!
//! `validate` rejects rows that cannot be meant, `read` resolves the rows to cells, `fit` matches them with
//! lots and firm quantities, and `rows` puts them into the LP.

mod fit;
mod read;
mod rows;
mod validate;

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::schema::{OptimizeRequestPayload, OptimizerError};

use super::routes::uses_network_design;
use super::{var_idx, LpModel, SLOT_R};

use read::LimitBuilder;

pub(super) use fit::firm_receipts;
pub use rows::relax_inventory_limits;
pub(super) use rows::add_limits;
pub use validate::validate;

/// `(pair, week) -> limit`.
pub type CellLimits = HashMap<(usize, usize), f64>;

#[derive(Debug, Clone, Default)]
pub struct Limits {
    pub production: CellLimits,
    /// Purchase orders, by order week.
    pub order: CellLimits,
    /// `(transport_edges index, arrival week) -> limit`.
    pub edge: CellLimits,
    /// Ending inventory.
    pub inventory: CellLimits,
    /// Production, transport arrivals, purchase arrivals and scheduled receipts together.
    pub receipt: CellLimits,
    /// Soft minimum of the same total.
    pub receipt_min: CellLimits,
    /// Minimums that `plan_change_limits` derives from the previous plan; missing them costs
    /// [`super::soft::plan_change_penalty`]. `replenishment_min`: transport and purchase arrivals.
    pub production_min: BTreeMap<(usize, usize), f64>,
    pub order_min: BTreeMap<(usize, usize), f64>,
    pub replenishment_min: BTreeMap<(usize, usize), f64>,
    pub shared: Vec<SharedLimit>,
    /// Edges whose flow the LP chooses freely (dynamic sourcing with `TR` columns); the other edges
    /// carry a fixed share of the destination's arrivals.
    pub free_edges: HashSet<usize>,
}

/// A weekly limit that several route flows share.
#[derive(Debug, Clone)]
pub struct SharedLimit {
    pub name: String,
    pub location: String,
    pub sku: Option<String>,
    /// `(transport_edges index, capacity units per base unit)`.
    pub edges: Vec<(usize, f64)>,
    /// Limit per ship week.
    pub cap: Vec<Option<f64>>,
}

impl Limits {
    pub fn is_empty(&self) -> bool {
        self.production.is_empty()
            && self.order.is_empty()
            && self.edge.is_empty()
            && self.inventory.is_empty()
            && self.receipt.is_empty()
            && self.receipt_min.is_empty()
            && self.production_min.is_empty()
            && self.order_min.is_empty()
            && self.replenishment_min.is_empty()
            && self.shared.is_empty()
    }

    /// Some route into `dst` has a limit of its own or shares one.
    pub fn on_routes_into(&self, model: &LpModel, dst: usize) -> bool {
        let into = |e: usize| model.transport_edges[e].1 == dst;
        self.edge.keys().any(|&(e, _)| into(e)) || self.shared.iter().any(|s| s.edges.iter().any(|&(e, _)| into(e)))
    }
}

/// Column and share that hold what route `e` delivers in week `td`: its own column, or a fixed share of
/// the destination's arrivals `R`.
pub(super) fn edge_flow(model: &LpModel, tr_base: Option<usize>, e: usize, td: usize) -> (usize, f64) {
    match tr_base {
        Some(base) if model.limits.free_edges.contains(&e) => (base + e * model.t_len + td, 1.0),
        _ => (var_idx(model.transport_edges[e].1, td, SLOT_R, model.t_len), model.edge_routes[e].mult),
    }
}

/// Resolve the request's limits to cells of `model` (`model.limits`). A minimum inventory raises the
/// safety-stock target.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let on = req.config.constraints;
    let mut b = LimitBuilder { model, out: Limits::default(), warnings: Vec::new() };
    if uses_network_design(b.model, &req.config) {
        let dynamic: HashSet<usize> = b.model.dynamic_transport_edges.iter().map(|e| e.1).collect();
        b.out.free_edges =
            (0..b.model.transport_edges.len()).filter(|&e| dynamic.contains(&b.model.transport_edges[e].1)).collect();
    }
    let mut inventory_min = CellLimits::new();
    if on.quantity_limits {
        inventory_min = b.add_quantity_limits(req)?;
    }
    b.add_max_lots(req);
    if on.transport_capacity {
        b.add_transport_capacities(req);
        b.add_vehicle_limits();
    }
    if on.calendar {
        b.add_closures(req);
    }
    b.add_change_limits(req);
    b.fit_to_lots_and_firm();

    let LimitBuilder { out, warnings, .. } = b;
    model.limits = out;
    model.warnings.extend(warnings);
    for ((p, t), min) in inventory_min {
        model.target_inv[p][t] = model.target_inv[p][t].max(min);
    }
    Ok(())
}
