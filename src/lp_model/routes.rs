//! Flow per transport route, where the solver may split the arrivals of an item between routes.

use std::collections::BTreeSet;

use crate::schema::SolverConfig;

use super::lp::FormulatedLp;
use super::{var_idx, LpModel, SLOT_R};

/// The LP has a flow column per route (`TR`). Quota destinations keep their fixed shares of `R`; the
/// others may be split per route. With quotas in the model, `TR` is only needed for dynamic sourcing
/// (openSCM never uses it then).
pub fn uses_network_design(model: &LpModel, cfg: &SolverConfig) -> bool {
    cfg.formulation_mode != "glop"
        && !model.transport_edges.is_empty()
        && (!model.has_quota_split || (!model.legacy && !model.dynamic_transport_edges.is_empty()))
}

/// `TR[e, t]`: arrivals per route, with `R = sum(TR)` and the route cost on `TR`. The columns of
/// quota destinations are fixed to 0: those draw fixed shares of `R` and keep their cost on `R`.
pub(super) fn add_network_design_vars(model: &LpModel, transport_weight: f64, lp: &mut FormulatedLp) {
    let n = model.n;
    let t_len = model.t_len;
    let tr_base = lp.add_block(model.transport_edges.len() * t_len);
    lp.tr_base = Some(tr_base);

    for (e_idx, &(src_p, dst_p, _, cost)) in model.transport_edges.iter().enumerate() {
        if model.quota_dsts.contains(&dst_p) {
            for t in 0..t_len {
                lp.bounds[tr_base + e_idx * t_len + t] = (0.0, 0.0);
            }
            continue;
        }
        for t in (0..t_len).filter(|&t| model.ship_week(e_idx, t).is_none()) {
            if lp.bounds[var_idx(dst_p, t, SLOT_R, t_len)].0 <= 0.0 {
                lp.bounds[tr_base + e_idx * t_len + t] = (0.0, 0.0);
            }
        }
        for t in 0..t_len {
            let tr_var_idx = tr_base + e_idx * t_len + t;
            lp.c[tr_var_idx] = transport_weight * cost;
            let row_idx = src_p * t_len + model.ship_start(e_idx, t).max(0) as usize;
            lp.eq_rows[row_idx].terms.push((tr_var_idx, -1.0));
        }
    }

    // Move R costs to TR
    for p in (0..n).filter(|p| !model.quota_dsts.contains(p)) {
        for t in 0..t_len {
            lp.c[var_idx(p, t, SLOT_R, t_len)] = 0.0;
        }
    }

    // R[dst_p, t] - sum(TR[src_p, dst_p, t]) == 0
    let mut dst_set: BTreeSet<usize> = BTreeSet::new();
    for &(_, dst_p, _, _) in &model.transport_edges {
        if !model.quota_dsts.contains(&dst_p) {
            dst_set.insert(dst_p);
        }
    }
    for p in dst_set {
        for t in 0..t_len {
            let mut terms = vec![(var_idx(p, t, SLOT_R, t_len), 1.0)];
            terms.extend(model.edge_index.into[p].iter().map(|&e| (tr_base + e * t_len + t, -1.0)));
            lp.add_eq_row(terms, 0.0);
        }
    }
}
