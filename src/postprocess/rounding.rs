//! LP solution -> integer plan quantities: lot rounding and restoring firmed cells.

use std::collections::HashMap;

use crate::lookups::{apply_lot_sizing, round_down_to_lot};
use crate::lp_model::{var_idx, LpModel, SLOT_E, SLOT_P, SLOT_R};
use crate::schema::ModelWarning;

use super::makers::round_recipes;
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
        for t in 0..t_len {
            let (p_min, p_lot) = model.production_lots(p, t);
            let (r_min, r_lot) = model.procurement_lots(p, t);
            let prod = model.plan_value(x[var_idx(p, t, SLOT_P, t_len)]);
            let ext = model.plan_value(x[var_idx(p, t, SLOT_E, t_len)]);
            if model.recipes_of(p).is_empty() {
                prod_raw.insert((p, t), apply_lot_sizing(prod, p_min, p_lot));
            } else {
                round_recipes(x, model, p, t, &mut prod_raw);
            }
            let fixed = model.freeze.orders.get(&(p, t)).copied();
            release_out.insert((p, t), fixed.unwrap_or_else(|| apply_lot_sizing(ext, r_min, r_lot)));
        }

        for (t, arrived) in rounded_arrivals(x, model, p).into_iter().enumerate() {
            let received = model
                .order_week(p, t)
                .map(|t_order| *release_out.get(&(p, t_order)).unwrap_or(&0))
                .unwrap_or(0);
            replen_out.insert((p, t), arrived + received);
        }
    }

    (prod_raw, replen_out, release_out)
}

/// Transport arrivals of `p` per week in whole lots. Where supply is shared out by a rule, what rounding up
/// adds in one week is taken off the next ones, so that it does not add up to a different share.
fn rounded_arrivals(x: &[f64], model: &LpModel, p: usize) -> Vec<i64> {
    let (mut planned, mut rounded) = (0.0, 0);
    (0..model.t_len)
        .map(|t| {
            let (min, lot) = model.shipping_lots(p, t);
            let mut qty = model.plan_value(x[var_idx(p, t, SLOT_R, model.t_len)]);
            planned += qty;
            if model.freeze.fair && min <= 1 && lot <= 1 {
                qty = model.plan_value(planned - rounded as f64);
            }
            let q = apply_lot_sizing(qty, min, lot);
            rounded += q;
            q
        })
        .collect()
}

/// Rounding orders up to whole lots can exceed the weekly procurement capacity the LP respected:
/// cut such an order to the largest quantity that fits (whole lots, 0 below the MOQ) together with
/// its arrival. Firm purchases are never cut; the supply clip then adjusts what the material feeds.
pub(super) fn clip_procurement_to_capacity(
    model: &LpModel,
    replen_out: &mut HashMap<PairWeekKey, i64>,
    release_out: &mut HashMap<PairWeekKey, i64>,
    warnings: &mut Vec<ModelWarning>,
) {
    for p in 0..model.n {
        let Some(&cap) = model.lookups.procurement_capacity_map.get(&model.key(p)) else {
            continue;
        };
        for te in 0..model.t_len {
            let (moq, lot) = model.procurement_lots(p, te);
            let ordered = *release_out.get(&(p, te)).unwrap_or(&0);
            if model.protected_e.contains(&(p, te)) || ordered as f64 <= cap + model.zero_tol {
                continue;
            }
            let keep = round_down_to_lot(cap, moq, lot, model.zero_tol);
            release_out.insert((p, te), keep);
            let arrival = model.order_arrival(p, te);
            if let Some(r) = arrival.and_then(|t| replen_out.get_mut(&(p, t))) {
                *r -= ordered - keep;
            }
            let pair = &model.all_pairs[p];
            warnings.push(ModelWarning {
                code: "procurement_clipped_to_capacity".to_string(),
                location: Some(pair.location.clone()),
                sku: Some(pair.sku.clone()),
                week: Some(model.weeks[te].clone()),
                message: format!(
                    "ロットに切り上げた発注 {ordered} が週次調達能力 {cap} を超えるため、{keep} に減らしました。"
                ),
            });
        }
    }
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
        prod_raw.extend(model.recipes_of(p).iter().map(|&m| ((m, t), model.recipe_firm(m, t))));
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
        for (t, q) in rounded_arrivals(x, model, p).into_iter().enumerate() {
            ship_out.insert((p, t), q);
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
