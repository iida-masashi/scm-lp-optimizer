//! Post-processing of the LP solution into an integer plan (`solver._extract_results`):
//! lot rounding -> firmed cells -> capacity clip -> transport/BOM supply clip -> excess clip ->
//! write-back to the facts rows.

mod capacity_clip;
mod excess_clip;
mod lanes;
mod rounding;
mod transport_clip;

use std::collections::HashMap;

use crate::lp_model::{FormulatedLp, LpModel};
use crate::schema::{FactRow, ModelWarning, OptimizeRequestPayload, PlanEditRow};

pub use capacity_clip::clip_by_capacity;
pub use excess_clip::clip_excess_inventory;
pub(crate) use excess_clip::{bom_out_qty, transport_out_qty};
pub use lanes::Lanes;
pub(crate) use lanes::split_by_weight;
pub use rounding::round_lp_solution;
pub use transport_clip::clip_transport_to_supply;

pub type PairWeekKey = (usize, usize);

/// Projected inventory may exceed the safety-stock target by this factor before excess lots are
/// shaved (`excess_inventory_buffer_ratio` overrides it per item).
pub const DEFAULT_EXCESS_BUFFER_RATIO: f64 = 1.2;

pub struct PostprocessOutput {
    pub updated_facts: Vec<FactRow>,
    pub edits: Vec<PlanEditRow>,
    pub prod_raw: HashMap<PairWeekKey, i64>,
    pub replen_out: HashMap<PairWeekKey, i64>,
    pub release_out: HashMap<PairWeekKey, i64>,
    pub ship_out: HashMap<PairWeekKey, i64>,
    /// Per-lane shipments of dynamic-sourcing destinations.
    pub lanes: Lanes,
    pub warnings: Vec<ModelWarning>,
}

/// Full post-processing pipeline returning intermediate clipped maps for analytics.
///
/// `lp` (the formulation `x` solves) gives access to the per-route `TR` flows of dynamic
/// sourcing; without it every destination is treated as single-source / quota.
pub fn extract_postprocess_output(
    x: &[f64],
    lp: Option<&FormulatedLp>,
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> PostprocessOutput {
    let (mut prod_raw, mut replen_out, mut release_out) = round_lp_solution(x, model);
    rounding::restore_firmed_cells(model, &mut prod_raw, &mut replen_out, &mut release_out);
    clip_by_capacity(&mut prod_raw, model);

    let mut ship_out = rounding::build_initial_ship_out(x, model);
    let mut lanes = Lanes::build(x, lp, model, req.config.legacy_openscm_parity, &ship_out);
    let mut warnings: Vec<ModelWarning> = Vec::new();
    clip_transport_to_supply(&mut prod_raw, &mut replen_out, &mut ship_out, &mut lanes, x, model, &mut warnings);
    clip_excess_inventory(&mut prod_raw, &replen_out, &ship_out, &lanes, model, DEFAULT_EXCESS_BUFFER_RATIO);

    let (updated_facts, edits) =
        write_back_facts_and_edits(model, req, &prod_raw, &replen_out, &release_out);

    PostprocessOutput {
        updated_facts,
        edits,
        prod_raw,
        replen_out,
        release_out,
        ship_out,
        lanes,
        warnings,
    }
}

/// Full post-processing pipeline (`solver._extract_results` + `solver._write_back_to_facts`).
pub fn extract_and_write_back(
    x: &[f64],
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> (Vec<FactRow>, Vec<PlanEditRow>) {
    let out = extract_postprocess_output(x, None, model, req);
    (out.updated_facts, out.edits)
}

/// Unconstrained Pass-1 requests: `(location, sku, week) -> qty` and `(location, sku) -> kind`.
pub(crate) struct RequestLookup<'a> {
    qty: HashMap<(String, String, String), f64>,
    kind: HashMap<(String, String), &'a str>,
}

impl<'a> RequestLookup<'a> {
    pub(crate) fn new(req: &'a OptimizeRequestPayload) -> Self {
        Self {
            qty: req
                .request_map
                .iter()
                .map(|e| ((e.location.clone(), e.sku.clone(), e.week_start.clone()), e.qty))
                .collect(),
            kind: req
                .request_kind_map
                .iter()
                .map(|e| ((e.location.clone(), e.sku.clone()), e.kind.as_str()))
                .collect(),
        }
    }

    /// `(kind, rounded qty)` of the request for this cell, if both are given.
    pub(crate) fn get(&self, loc: &str, sku: &str, week: &str) -> Option<(&'a str, i64)> {
        let kind = *self.kind.get(&(loc.to_string(), sku.to_string()))?;
        let q = self.qty.get(&(loc.to_string(), sku.to_string(), week.to_string()))?;
        Some((kind, q.round() as i64))
    }
}


/// Write the plan into a copy of every facts row and list the rows whose plan changed.
fn write_back_facts_and_edits(
    model: &LpModel,
    req: &OptimizeRequestPayload,
    prod_raw: &HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    release_out: &HashMap<PairWeekKey, i64>,
) -> (Vec<FactRow>, Vec<PlanEditRow>) {
    let t_len = model.t_len;
    let mut opt_map: HashMap<(String, String, String), (i64, i64, i64)> =
        HashMap::with_capacity(model.n * t_len);
    for (p, pair) in model.all_pairs.iter().enumerate() {
        for (t, w) in model.weeks.iter().enumerate() {
            opt_map.insert(
                (pair.location.clone(), pair.sku.clone(), w.clone()),
                (
                    *prod_raw.get(&(p, t)).unwrap_or(&0),
                    *replen_out.get(&(p, t)).unwrap_or(&0),
                    *release_out.get(&(p, t)).unwrap_or(&0),
                ),
            );
        }
    }

    let requests = RequestLookup::new(req);
    let mut updated_facts = Vec::with_capacity(req.facts.len());
    let mut edits = Vec::new();

    for row in &req.facts {
        let key = (row.location.clone(), row.sku.clone(), row.week_start.clone());
        if let Some(&(prod, replen, release)) = opt_map.get(&key) {
            let mut prod_request = prod;
            let mut replen_request = replen;
            if let Some((kind, rounded)) = requests.get(&row.location, &row.sku, &row.week_start) {
                if kind == "production_qty" {
                    prod_request = rounded;
                } else {
                    replen_request = rounded;
                }
            }

            let orig_prod = row.production_qty;
            let orig_replen = row.replenishment_qty;
            let orig_release = row.order_release_qty.unwrap_or(0);
            if prod != orig_prod || replen != orig_replen || release != orig_release {
                edits.push(PlanEditRow {
                    location: row.location.clone(),
                    sku: row.sku.clone(),
                    week_start: row.week_start.clone(),
                    production_qty: prod,
                    replenishment_qty: replen,
                    production_request: prod_request,
                    replenishment_request: replen_request,
                    order_release_qty: release,
                });
            }

            let mut new_row = row.clone();
            new_row.production_qty = prod;
            new_row.replenishment_qty = replen;
            new_row.production_request = Some(prod_request);
            new_row.replenishment_request = Some(replen_request);
            new_row.order_release_qty = Some(release);
            updated_facts.push(new_row);
        } else {
            let mut new_row = row.clone();
            if new_row.order_release_qty.is_none() {
                new_row.order_release_qty = Some(0);
            }
            updated_facts.push(new_row);
        }
    }

    (updated_facts, edits)
}
