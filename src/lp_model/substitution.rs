//! Replacement of an item by its successor (`substitutions`).
//!
//! From the switch on, the old item is no longer made or bought. A substitution flow covers its demand and
//! its use as a component from the balance of the new item; stock of the old item is used up first unless
//! `use_up` is false.

use std::collections::{BTreeMap, HashMap};

use chrono::NaiveDate;

use crate::schema::{OptimizeRequestPayload, OptimizerError};

use super::lp::{FormulatedLp, SparseRow};
use super::objective::ObjectiveCoeffs;
use super::{var_idx, LpModel, SLOT_U};

/// `used` covers demand of `demand` in the weeks `start..end`.
#[derive(Debug, Clone)]
pub struct Edge {
    pub demand: usize,
    pub used: usize,
    /// Units of `used` per unit of `demand`.
    pub ratio: f64,
    pub start: usize,
    pub end: usize,
    /// From the old item to the new one; otherwise the old item serves demand of the new one.
    pub forward: bool,
}

/// Weeks in which an item is out of the plan.
#[derive(Debug, Clone, Copy)]
pub struct Discontinued {
    /// First week without new supply.
    pub from: usize,
    /// First week in which leftover stock may no longer be used.
    pub use_end: usize,
    /// First week in which the item is planned again (it replaces another one later).
    pub until: usize,
}

#[derive(Debug, Clone, Default)]
pub struct Substitution {
    pub edges: Vec<Edge>,
    pub discontinued: BTreeMap<usize, Discontinued>,
}

impl Substitution {
    /// No production and no purchase may arrive.
    pub fn supply_blocked(&self, p: usize, t: usize) -> bool {
        self.discontinued.get(&p).is_some_and(|d| (d.from..d.until).contains(&t))
    }

    /// The item may not be used, so it is not shipped here either.
    pub fn use_blocked(&self, p: usize, t: usize) -> bool {
        self.discontinued.get(&p).is_some_and(|d| (d.use_end..d.until).contains(&t))
    }

    /// Move demand per week from old items to their successors, for the stock targets: from the switch on,
    /// or (`after_use_up`) from the week in which the old item may no longer be used.
    pub fn move_demand(&self, demand: &mut [Vec<f64>], after_use_up: bool) {
        let before: Vec<(usize, Vec<f64>)> = self.discontinued.keys().map(|&p| (p, demand[p].clone())).collect();
        for (p, row) in before {
            for (t, qty) in row.into_iter().enumerate().filter(|&(_, q)| q > 0.0) {
                let (mut at, mut moved, mut seen) = (p, qty, vec![p]);
                while self.discontinued.get(&at).is_some_and(|d| {
                    (if after_use_up { d.use_end } else { d.from }..d.until).contains(&t)
                }) {
                    let next = self.edges.iter().find(|e| {
                        e.forward && e.demand == at && (e.start..e.end).contains(&t) && !seen.contains(&e.used)
                    });
                    let Some(e) = next else { break };
                    (at, moved) = (e.used, moved * e.ratio);
                    seen.push(at);
                }
                if at != p {
                    demand[p][t] -= qty;
                    demand[at][t] += moved;
                }
            }
        }
    }

    /// Flows of week `t` as extra demand of `p` (negative: its demand is covered by others).
    pub fn net_draw(&self, flows: &[Vec<f64>], p: usize, t: usize) -> f64 {
        self.edges.iter().zip(flows).map(|(e, f)| {
            (if e.used == p { e.ratio * f[t] } else { 0.0 }) - if e.demand == p { f[t] } else { 0.0 }
        }).sum()
    }
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    if !req.substitutions.is_empty() && req.config.legacy_openscm_parity {
        return Err(OptimizerError::InvalidInput("legacy_openscm_parity では、製品の後継（substitutions）を使えません。".into()));
    }
    Ok(())
}

/// Resolve the request's rows to pairs and weeks.
pub fn resolve(
    req: &OptimizeRequestPayload,
    weeks: &[String],
    pairs: &HashMap<(String, String), usize>,
) -> Result<Substitution, OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let t_len = weeks.len();
    let mut out = Substitution::default();
    // `(demand pair, used pair, ratio, start, use end, both directions)`
    let mut rows: Vec<(usize, usize, f64, usize, usize, bool)> = Vec::new();
    let mut names: Vec<String> = Vec::new();
    for s in &req.substitutions {
        let at = format!("{} → {}", s.from_sku, s.to_sku);
        let day = |field: &str, v: &str| match v.get(..10).filter(|d| NaiveDate::parse_from_str(d, "%Y-%m-%d").is_ok()) {
            Some(d) => Ok(d.to_string()),
            None => Err(OptimizerError::InvalidInput(format!("substitutions.{field} は YYYY-MM-DD で指定してください（{at}）。"))),
        };
        if s.from_sku == s.to_sku {
            return err(format!("substitutions の from_sku と to_sku には別の品目を指定してください（{at}）。"));
        }
        let ratio = s.ratio.unwrap_or(1.0);
        if !ratio.is_finite() || ratio <= 0.0 {
            return err(format!("substitutions.ratio には 0 より大きい値を指定してください（{at}）。"));
        }
        let use_up = s.use_up.unwrap_or(true);
        if !use_up && (s.use_up_until.is_some() || s.both_directions == Some(true)) {
            return err(format!("use_up = false では use_up_until と both_directions を使えません（{at}）。"));
        }
        let from = day("valid_from", &s.valid_from)?;
        let start = weeks.iter().position(|w| w[..] >= from[..]).unwrap_or(t_len);
        let use_end = match &s.use_up_until {
            _ if !use_up => start,
            None => t_len,
            Some(d) => {
                let last = day("use_up_until", d)?;
                weeks.iter().filter(|w| w[..] <= last[..]).count().max(start)
            }
        };
        let mut locations: Vec<&str> = match s.location.as_deref().filter(|l| !l.trim().is_empty()) {
            Some(l) => vec![l],
            None => pairs.keys().filter(|k| k.1 == s.from_sku).map(|k| k.0.as_str()).collect(),
        };
        locations.sort_unstable();
        let pair = |loc: &str, sku: &str| pairs.get(&(loc.to_string(), sku.to_string())).copied();
        let found: Vec<(usize, usize)> =
            locations.iter().filter_map(|l| Some((pair(l, &s.from_sku)?, pair(l, &s.to_sku)?))).collect();
        if found.is_empty() {
            return err(format!("substitutions の両方の品目の行が facts にある拠点がありません（{at}）。"));
        }
        for (demand, used) in found {
            if rows.iter().any(|r| (r.0, r.1) == (demand, used) || ((r.1, r.0) == (demand, used) && r.3 == start)) {
                return err(format!("substitutions に同じ品目の組み合わせが重複しています（{at}）。双方向の代替には both_directions を使ってください。"));
            }
            rows.push((demand, used, ratio, start, use_end, s.both_directions == Some(true)));
            names.push(at.clone());
        }
    }
    for &(demand, _, _, from, use_end, _) in rows.iter().filter(|r| r.3 < t_len) {
        let until = rows.iter().filter(|r| r.1 == demand && r.3 > from).map(|r| r.3).min().unwrap_or(t_len);
        let new = Discontinued { from, use_end: use_end.min(until), until };
        let d = out.discontinued.entry(demand).or_insert(new);
        if from < d.from {
            *d = new;
        }
    }
    for (demand, used, ratio, start, _, both) in rows.into_iter().filter(|r| r.3 < t_len) {
        let d = out.discontinued[&demand];
        out.edges.push(Edge { demand, used, ratio, start, end: d.until, forward: true });
        if both {
            out.edges.push(Edge { demand: used, used: demand, ratio: 1.0 / ratio, start, end: d.use_end, forward: false });
        }
    }
    Ok(out)
}

/// No stock target for an item that is being phased out.
pub fn apply(model: &mut LpModel) {
    for (&p, d) in &model.substitution.discontinued {
        model.target_inv[p][d.from..d.until].iter_mut().for_each(|t| *t = 0.0);
    }
}

pub(super) fn add_columns(model: &LpModel, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    /// Share of the supply cost that keeps the solver from substituting in circles. Not a real cost, so it
    /// is not part of `cost_summary`.
    const TIE_BREAK: f64 = 1e-3;
    let (sub, t_len) = (&model.substitution, model.t_len);
    if sub.edges.is_empty() {
        return;
    }
    for (i, e) in sub.edges.iter().enumerate() {
        for t in e.start..e.end {
            let col = lp.add_col(f64::INFINITY, TIE_BREAK * k.supply[e.used].max(1.0));
            lp.soft.substituted.insert((i, t), col);
            lp.eq_rows[e.demand * t_len + t].terms.push((col, 1.0));
            lp.eq_rows[e.used * t_len + t].terms.push((col, -e.ratio));
        }
    }
    let mut demands: Vec<usize> = sub.edges.iter().map(|e| e.demand).collect();
    demands.sort_unstable();
    demands.dedup();
    for p in demands {
        let backorder = model.backorder_pairs.contains(&p);
        for t in 0..t_len {
            let covering: Vec<(usize, f64)> = sub.edges.iter().enumerate()
                .filter(|(_, e)| e.demand == p)
                .filter_map(|(i, _)| lp.soft.substituted.get(&(i, t)).map(|&c| (c, 1.0)))
                .collect();
            // covered - (needs other than own demand) <= own demand
            let mut terms = covering.clone();
            terms.extend(sub.edges.iter().enumerate().filter(|(_, e)| e.used == p)
                .filter_map(|(i, e)| lp.soft.substituted.get(&(i, t)).map(|&c| (c, -e.ratio))));
            for (parent, tp, qty) in model.bom_draws(p, t) {
                terms.extend(model.maker_terms(parent, tp).into_iter().map(|(col, v)| (col, -qty * v)));
            }
            if backorder && t > 0 {
                terms.push((var_idx(p, t - 1, SLOT_U, t_len), -1.0));
            }
            if sub.use_blocked(p, t) {
                // Whatever is needed is covered by others or stays short.
                let mut need: Vec<(usize, f64)> = terms.iter().map(|&(c, v)| (c, -v)).collect();
                need.push((var_idx(p, t, SLOT_U, t_len), -1.0));
                need.extend(lp.soft.lost.get(&(p, t)).into_iter().flatten().map(|&c| (c, -1.0)));
                lp.ub_rows.push(SparseRow { terms: need, rhs: -model.demand[p][t], bottleneck_desc: None });
            }
            if !covering.is_empty() {
                lp.ub_rows.push(SparseRow { terms, rhs: model.demand[p][t], bottleneck_desc: None });
            }
        }
    }
}
