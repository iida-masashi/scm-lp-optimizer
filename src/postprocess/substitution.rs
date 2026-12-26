//! Substitution flows of the final plan.

use std::collections::HashMap;

use crate::lp_model::{FormulatedLp, LpModel};

use super::{bom_out_qty, transport_out_qty, Lanes, PairWeekKey, Runs};

/// What leaves (or, if negative, enters) the stock of each pair per week in the LP solution besides demand,
/// draws and receipts: substitution, scrapped stock and uncovered need of fixed orders.
pub(super) fn extra_outflow(x: &[f64], lp: Option<&FormulatedLp>, model: &LpModel) -> Vec<Vec<f64>> {
    let mut out = vec![vec![0.0; model.t_len]; model.n];
    let Some(lp) = lp else { return out };
    for (&(i, t), &col) in &lp.soft.substituted {
        let (e, q) = (&model.substitution.edges[i], model.plan_value(x[col]));
        out[e.demand][t] -= q;
        out[e.used][t] += e.ratio * q;
    }
    for (&(p, t), &col) in &lp.soft.disposed {
        out[p][t] += model.plan_value(x[col]);
    }
    for (&(p, t), &col) in &lp.soft.uncovered {
        out[p][t] -= model.plan_value(x[col]);
    }
    out
}

/// Demand covered per edge of `model.substitution` and week. The solver is indifferent between using up the
/// old item now or later, so the flows are moved to later weeks as far as the old item's stock allows.
#[allow(clippy::too_many_arguments)]
pub(super) fn plan_flows(
    x: &[f64],
    lp: Option<&FormulatedLp>,
    model: &LpModel,
    prod_raw: &HashMap<PairWeekKey, i64>,
    replen_out: &HashMap<PairWeekKey, i64>,
    ship_out: &HashMap<PairWeekKey, i64>,
    lanes: &Lanes,
    runs: &Runs,
) -> Vec<Vec<f64>> {
    let (sub, t_len) = (&model.substitution, model.t_len);
    let mut flows = vec![vec![0.0; t_len]; sub.edges.len()];
    let Some(lp) = lp else { return flows };
    for (&(i, t), &col) in &lp.soft.substituted {
        flows[i][t] = model.plan_value(x[col]);
    }
    // Two items never cover each other in the same week.
    for (i, e) in sub.edges.iter().enumerate().filter(|(_, e)| e.forward) {
        let back = |(_, b): &(usize, &crate::lp_model::substitution::Edge)| !b.forward && (b.demand, b.used) == (e.used, e.demand);
        if let Some((j, _)) = sub.edges.iter().enumerate().find(back) {
            let mut forward = std::mem::take(&mut flows[i]);
            for (f, b) in forward.iter_mut().zip(&mut flows[j]) {
                let both = f.min(*b / e.ratio);
                *f -= both;
                *b -= both * e.ratio;
            }
            flows[i] = forward;
        }
    }
    for (i, e) in sub.edges.iter().enumerate().filter(|(_, e)| e.forward) {
        let (p, end) = (e.demand, sub.discontinued[&e.demand].use_end);
        if end <= e.start {
            continue;
        }
        let covered = |flows: &[Vec<f64>], t: usize| -> f64 {
            sub.edges.iter().zip(flows).filter(|(o, _)| o.demand == p).map(|(_, f)| f[t]).sum()
        };
        let need: Vec<f64> =
            (0..t_len).map(|t| model.demand[p][t] + bom_out_qty(model, prod_raw, runs, p, t)).collect();
        let mut stock = Vec::with_capacity(t_len);
        let mut inv = model.lookups.init_inv_map.get(&model.key(p)).copied().unwrap_or(0.0);
        for t in 0..t_len {
            let get = |m: &HashMap<PairWeekKey, i64>| m.get(&(p, t)).copied().unwrap_or(0) as f64;
            inv += get(prod_raw) + get(replen_out) + model.receipts.as_ref().map_or(0.0, |r| r[p][t])
                - model.projected_expiries.as_ref().map_or(0.0, |x| x[p][t])
                - need[t]
                - transport_out_qty(model, lanes, ship_out, p, t)
                - sub.net_draw(&flows, p, t);
            inv = inv.max(0.0);
            stock.push(inv);
        }
        for t in e.start..end {
            // Later weeks whose need the old item covers itself, then stock that nobody uses.
            for u in t + 1..=t_len {
                let mut free = flows[i][t].min(stock[t..u].iter().copied().fold(f64::INFINITY, f64::min));
                if u < t_len {
                    if u >= e.end {
                        continue;
                    }
                    free = free.min((need[u] - covered(&flows, u)).max(0.0));
                }
                if free > 0.0 {
                    flows[i][t] -= free;
                    stock[t..u].iter_mut().for_each(|s| *s -= free);
                    if u < t_len {
                        flows[i][u] += free;
                    }
                }
            }
        }
    }
    flows
}
