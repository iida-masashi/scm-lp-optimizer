//! Production per maker in the integer plan. The plan holds the total of each pair, and of it the quantity of each
//! further recipe under its maker; the rest is made by the standard recipe.

use std::collections::HashMap;

use crate::lp_model::LpModel;

use super::lanes::round_parts_to_lots;
use super::PairWeekKey;

/// Quantity of maker `m` in week `t`.
pub(crate) fn made(model: &LpModel, prod_raw: &HashMap<PairWeekKey, i64>, m: usize, t: usize) -> i64 {
    let get = |m: usize| prod_raw.get(&(m, t)).copied().unwrap_or(0);
    let others: i64 = if m < model.n { model.recipes_of(m).iter().map(|&r| get(r)).sum() } else { 0 };
    get(m) - others
}

/// Set the quantity of maker `m`; the total of its pair changes with it.
pub(super) fn set_made(model: &LpModel, prod_raw: &mut HashMap<PairWeekKey, i64>, m: usize, t: usize, qty: i64) {
    let change = qty - made(model, prod_raw, m, t);
    *prod_raw.entry((m, t)).or_insert(0) += change;
    if m >= model.n {
        *prod_raw.entry((model.maker_pair(m), t)).or_insert(0) += change;
    }
}

/// Whole lots of every recipe of `p` that together cover the solver's total.
pub(super) fn round_recipes(x: &[f64], model: &LpModel, p: usize, t: usize, prod_raw: &mut HashMap<PairWeekKey, i64>) {
    let makers: Vec<usize> = model.makers(p).collect();
    let flows: Vec<f64> = makers.iter().map(|&m| model.maker_value(x, m, t)).collect();
    let lots: Vec<(i64, i64)> = makers.iter().map(|&m| model.production_lots(m, t)).collect();
    let parts = round_parts_to_lots(&flows, &lots, &vec![0.0; makers.len()], model.zero_tol);
    prod_raw.insert((p, t), parts.iter().sum());
    prod_raw.extend(makers.iter().zip(&parts).skip(1).map(|(&m, &q)| ((m, t), q)));
}
