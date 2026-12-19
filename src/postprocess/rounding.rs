//! LP solution -> integer plan quantities: lot rounding and restoring firmed cells.

use std::collections::HashMap;

use crate::lookups::apply_lot_sizing;
use crate::lp_model::{var_idx, LpModel, SLOT_E, SLOT_P, SLOT_R};

use super::PairWeekKey;

/// Round the LP's continuous P/R/E variables UP to their lot sizes (`solver._round_lp_solution`).
///
/// Returns `(production, replenishment, order_release)`. The replenishment column holds transport
/// arrivals plus purchase arrivals (orders released `procurement_lt` weeks earlier), as in openSCM.
pub fn round_lp_solution(
    x: &[f64],
    model: &LpModel,
) -> (
    HashMap<PairWeekKey, i64>,
    HashMap<PairWeekKey, i64>,
    HashMap<PairWeekKey, i64>,
) {
    let t_len = model.t_len;
    let mut prod_raw: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);
    let mut replen_out: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);
    let mut release_out: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);

    // Interior-point noise around 0 must not be rounded up to a whole MOQ / lot.
    for p in 0..model.n {
        let (p_min, p_lot) = model.production_lots(p);
        let (s_min, s_lot) = model.shipping_lots(p);
        let (r_min, r_lot) = model.procurement_lots(p);

        for t in 0..t_len {
            let prod = model.plan_value(x[var_idx(p, t, SLOT_P, t_len)]);
            let ext = model.plan_value(x[var_idx(p, t, SLOT_E, t_len)]);
            prod_raw.insert((p, t), apply_lot_sizing(prod, p_min, p_lot));
            release_out.insert((p, t), apply_lot_sizing(ext, r_min, r_lot));
        }

        for t in 0..t_len {
            let replen = model.plan_value(x[var_idx(p, t, SLOT_R, t_len)]);
            let received = model
                .order_week(p, t)
                .map(|t_order| *release_out.get(&(p, t_order)).unwrap_or(&0))
                .unwrap_or(0);
            let shipped = apply_lot_sizing(replen, s_min, s_lot);
            replen_out.insert((p, t), shipped + received);
        }
    }

    (prod_raw, replen_out, release_out)
}

/// Firmed cells keep their committed quantities, whatever the LP rounding produced.
pub(super) fn restore_firmed_cells(
    model: &LpModel,
    prod_raw: &mut HashMap<PairWeekKey, i64>,
    replen_out: &mut HashMap<PairWeekKey, i64>,
    release_out: &mut HashMap<PairWeekKey, i64>,
) {
    for &(p, t) in &model.protected_p {
        let q = model.fact(p, t).map(|r| r.production_qty).unwrap_or(0);
        prod_raw.insert((p, t), q);
    }
    let mut restore_r: Vec<(usize, usize)> = model.protected_r.iter().copied().collect();
    restore_r.extend(model.firm_purchase.keys().copied());
    for (p, t) in restore_r {
        let q = model.fact(p, t).map(|r| r.replenishment_qty).unwrap_or(0);
        replen_out.insert((p, t), q);
    }
    for (&(p, t), &a) in &model.firm_purchase {
        if let Some(te) = model.order_week(p, t) {
            release_out.insert((p, te), a.round() as i64);
        }
    }
}

/// Lot-rounded transport arrivals per destination cell (the shipping part of replenishment).
pub(super) fn build_initial_ship_out(x: &[f64], model: &LpModel) -> HashMap<PairWeekKey, i64> {
    let t_len = model.t_len;
    let mut ship_out: HashMap<PairWeekKey, i64> = HashMap::with_capacity(model.n * t_len);
    for p in 0..model.n {
        let (s_min, s_lot) = model.shipping_lots(p);
        for t in 0..t_len {
            let r_pos = model.plan_value(x[var_idx(p, t, SLOT_R, t_len)]);
            ship_out.insert((p, t), apply_lot_sizing(r_pos, s_min, s_lot));
        }
    }
    // Firmed receipts: shipping part = committed quantity minus the firm purchase arrival.
    for &(p, t) in model.protected_r.iter().chain(model.firm_purchase.keys()) {
        let q = model.fact(p, t).map(|r| r.replenishment_qty).unwrap_or(0) as f64;
        let a = model.firm_purchase.get(&(p, t)).copied().unwrap_or(0.0);
        ship_out.insert((p, t), (q - a).max(0.0).round() as i64);
    }
    ship_out
}
