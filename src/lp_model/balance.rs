//! Inventory balance: `opening stock + receipts + shortage = demand + draws + ending stock` per item and week.

use std::collections::HashMap;

use super::lp::SparseRow;
use super::{var_idx, LpModel, SLOT_E, SLOT_I, SLOT_P, SLOT_R, SLOT_U};

/// One row per pair and week, in the order `p * t_len + t`. With `use_network_design`, what routes draw is
/// added with their columns.
pub(super) fn build_inventory_balance_rows(model: &LpModel, use_network_design: bool) -> Vec<SparseRow> {
    let n = model.n;
    let t_len = model.t_len;
    let mut eq_rows: Vec<SparseRow> = Vec::with_capacity(n * t_len);

    for (p, pair) in model.all_pairs.iter().enumerate() {
        let init_i = *model.lookups.init_inv_map.get(&model.key(p)).unwrap_or(&0.0);
        for t in 0..t_len {
            let mut coeff_map: HashMap<usize, f64> = HashMap::new();
            let mut rhs = model.demand[p][t] - if t == 0 { init_i } else { 0.0 };
            if let Some(ref rec) = model.receipts {
                rhs -= rec[p][t];
            }
            if let Some(&a) = model.firm_purchase_rhs.get(&(p, t)) {
                rhs -= a;
            }
            if let Some(ref ex) = model.projected_expiries {
                rhs += ex[p][t];
            }

            if t > 0 {
                coeff_map.insert(var_idx(p, t - 1, SLOT_I, t_len), 1.0);
            }
            if pair.can_produce {
                coeff_map.insert(var_idx(p, t, SLOT_P, t_len), 1.0);
            }
            if pair.can_replenish {
                coeff_map.insert(var_idx(p, t, SLOT_R, t_len), 1.0);
            }
            if pair.can_procure {
                if let Some(t_order) = model.order_week(p, t) {
                    coeff_map.insert(var_idx(p, t_order, SLOT_E, t_len), 1.0);
                }
            }
            coeff_map.insert(var_idx(p, t, SLOT_U, t_len), 1.0);
            if model.backorder_pairs.contains(&p) && t > 0 {
                coeff_map.insert(var_idx(p, t - 1, SLOT_U, t_len), -1.0);
            }
            coeff_map.insert(var_idx(p, t, SLOT_I, t_len), -1.0);

            for (parent_p, t_parent, bom_qty) in model.bom_draws(p, t) {
                for (col, v) in model.maker_terms(parent_p, t_parent) {
                    *coeff_map.entry(col).or_insert(0.0) -= bom_qty * v;
                }
            }
            for (dst_p, t_downstream, mult) in model.transport_draws(p, t) {
                if use_network_design && !model.quota_dsts.contains(&dst_p) {
                    continue; // drawn by `TR`
                }
                *coeff_map
                    .entry(var_idx(dst_p, t_downstream, SLOT_R, t_len))
                    .or_insert(0.0) -= mult;
            }

            let mut terms: Vec<(usize, f64)> = coeff_map
                .into_iter()
                .filter(|&(_, v)| v.abs() > 1e-15)
                .collect();
            terms.sort_by_key(|&(col, _)| col);
            eq_rows.push(SparseRow {
                terms,
                rhs,
                bottleneck_desc: None,
            });
        }
    }

    eq_rows
}
