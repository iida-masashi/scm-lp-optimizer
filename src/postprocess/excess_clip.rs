//! L-10: shave rounding-induced excess production lot by lot (`solver_base._clip_excess_inventory`).

use std::collections::HashMap;

use crate::graph::supplier_to_consumer_order;
use crate::lp_model::LpModel;

use super::PairWeekKey;

/// For lot-sized production, remove whole lots while the projected ending inventory stays above
/// `safety_stock_target * buffer_ratio` (never below 0 within the week, never a firmed cell).
pub fn clip_excess_inventory(
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    ship_out: &HashMap<PairWeekKey, i64>,
    model: &LpModel,
    default_buffer_ratio: f64,
) {
    let order = supplier_to_consumer_order(model.n, &model.bom_consumers, &model.transport_consumers);

    for p in order {
        if !model.all_pairs[p].can_produce {
            continue;
        }
        let key = model.key(p);
        let (p_moq, p_lot) = model.production_lots(p);
        if p_lot <= 1 {
            continue;
        }
        let pair_ratio = *model.lookups.buffer_ratio_map.get(&key).unwrap_or(&default_buffer_ratio);
        let mut inv = *model.lookups.init_inv_map.get(&key).unwrap_or(&0.0);

        for t in 0..model.t_len {
            let sales = model.fact(p, t).map(|r| r.sales_qty).unwrap_or(0.0);
            let transport_out = transport_out_qty(model, ship_out, p, t);
            let bom_out = bom_out_qty(model, prod_raw, p, t);
            let mut replen = *replen_out.get(&(p, t)).unwrap_or(&0) as f64;
            if let Some(ref rec) = model.receipts {
                replen += rec[p][t];
            }
            let flows = WeekFlows { replen, sales, transport_out, bom_out };

            let mut prod = *prod_raw.get(&(p, t)).unwrap_or(&0);
            let target = model.target_inv[p][t];
            if target > 0.0 && !model.protected_p.contains(&(p, t)) {
                prod = shave_lots(prod, inv, &flows, target * pair_ratio, p_moq, p_lot);
            }
            prod_raw.insert((p, t), prod);
            inv = inv + (prod as f64) + replen - sales - transport_out - bom_out;
            if inv < 0.0 {
                inv = 0.0;
            }
        }
    }
}

/// Week-`t` flows of a pair other than its own production.
struct WeekFlows {
    replen: f64,
    sales: f64,
    transport_out: f64,
    bom_out: f64,
}

/// Remove whole lots from `prod` while the projected ending inventory exceeds `ceiling`. Stops
/// before the week would go negative; a remainder below the MOQ is dropped only if the week is
/// covered without it.
fn shave_lots(mut prod: i64, inv: f64, f: &WeekFlows, ceiling: f64, moq: i64, lot: i64) -> i64 {
    let lot_f = lot as f64;
    while prod >= lot {
        let projected = inv + (prod as f64) + f.replen - f.sales - f.transport_out - f.bom_out;
        if projected <= ceiling || projected - lot_f < 0.0 {
            break;
        }
        if prod - lot < moq {
            if inv + f.replen - f.sales - f.transport_out - f.bom_out >= 0.0 {
                prod = 0;
            }
            break;
        }
        prod -= lot;
    }
    prod
}

/// Quantity shipped out of supplier `p` in week `t` (destination arrivals shifted by lead time).
pub(crate) fn transport_out_qty(model: &LpModel, ship_out: &HashMap<PairWeekKey, i64>, p: usize, t: usize) -> f64 {
    let mut out = 0.0;
    for (dst_p, td, mult) in model.transport_draws(p, t) {
        out += mult * (*ship_out.get(&(dst_p, td)).unwrap_or(&0) as f64);
    }
    out
}

/// Component quantity BOM parents draw on supplier `p` in week `t`.
pub(crate) fn bom_out_qty(model: &LpModel, prod_raw: &HashMap<PairWeekKey, i64>, p: usize, t: usize) -> f64 {
    let mut out = 0.0;
    for (parent_p, tp, qty) in model.bom_draws(p, t) {
        out += qty * (*prod_raw.get(&(parent_p, tp)).unwrap_or(&0) as f64);
    }
    out
}
