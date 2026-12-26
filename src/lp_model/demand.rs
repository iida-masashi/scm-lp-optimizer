//! Demand split into classes (orders, forecast, customer groups, volume steps) with their own
//! shortage cost or priority, and the latest delivery of backorder items.
//!
//! The shortage column `U` of an item stays the total. Items with a split get one column per segment
//! and week that adds up to `U` and carries the segment's surcharge, so `U` keeps its own cost.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::schema::{DemandClassRow, DemandPriority, ModelWarning, OptimizeRequestPayload, OptimizerError, SolverConfig};

use super::cost::shortage_cost_at;
use super::lp::FormulatedLp;
use super::objective::ObjectiveCoeffs;
use super::options::is_backorder;
use super::soft::{SoftCol, SoftKind};
use super::{var_idx, LpModel, SLOT_U};

/// Name reported for demand without a class.
pub const UNCLASSIFIED: &str = "UNCLASSIFIED";

/// The part of an item's demand that belongs to one row of `demand_classes`.
#[derive(Debug, Clone)]
pub struct Segment {
    pub class: String,
    /// Lower quantity bound of the step within the class and week.
    pub above_qty: f64,
    /// Multiplier on the item's shortage and backlog cost.
    pub factor: f64,
    /// Lower is served first (`config.demand_priority: strict`).
    pub priority: i64,
    /// Demand per week.
    pub qty: Vec<f64>,
}

#[derive(Debug, Clone, Default)]
pub struct DemandModel {
    /// Pairs whose demand is split, or whose open demand expires.
    pub segments: HashMap<usize, Vec<Segment>>,
    /// Weeks after which open demand of a backorder item is lost.
    pub max_delay: HashMap<usize, usize>,
    /// Penalty per unit and week of open backlog, instead of `config.backlog_penalty_per_week`.
    pub backlog_penalty: HashMap<usize, f64>,
    pub strict: bool,
}

impl DemandModel {
    /// Demand of segment `s` still open at the end of week `t` can be no older than the maximum delay.
    fn still_deliverable(&self, p: usize, s: &Segment, t: usize) -> f64 {
        let from = self.max_delay.get(&p).map_or(0, |&d| (t + 1).saturating_sub(d));
        s.qty[from..=t].iter().sum()
    }

    /// Demand of segment `s` that is lost at the end of week `t` if it is not delivered by then.
    fn expiring(&self, p: usize, s: &Segment, t: usize) -> Option<(usize, f64)> {
        let week = t.checked_sub(*self.max_delay.get(&p)?)?;
        (s.qty[week] > 0.0).then_some((week, s.qty[week]))
    }
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(m));
    let bad = |v: f64| !v.is_finite() || v < 0.0;
    let mut steps: HashSet<(&str, u64)> = HashSet::new();
    for c in &req.demand_classes {
        let name = c.demand_class.trim();
        if name.is_empty() || name == UNCLASSIFIED {
            return err(format!("demand_classes.demand_class に空文字と {UNCLASSIFIED} は使えません。"));
        }
        if bad(c.above_qty) || c.shortage_penalty_factor.is_some_and(bad) {
            return err(format!("demand_classes の above_qty と shortage_penalty_factor には 0 以上の値を指定してください（{name}）。"));
        }
        if !steps.insert((name, c.above_qty.to_bits())) {
            return err(format!("demand_classes に同じ above_qty の行が重複しています（{name}）。"));
        }
        if req.config.demand_priority == DemandPriority::Strict && c.priority.is_none() {
            return err(format!("demand_priority = \"strict\" では demand_classes.priority が必要です（{name}）。"));
        }
    }
    let sales: HashMap<(&str, &str, &str), f64> = req
        .facts
        .iter()
        .map(|f| ((f.location.as_str(), f.sku.as_str(), f.week_start.as_str()), f.sales_qty))
        .collect();
    let mut total: BTreeMap<(&str, &str, &str), f64> = BTreeMap::new();
    for d in &req.demand_details {
        let at = format!("{}/{} {}", d.location, d.sku, d.week_start);
        if bad(d.qty) {
            return err(format!("demand_details.qty には 0 以上の値を指定してください（{at}）。"));
        }
        if !steps.contains(&(d.demand_class.trim(), 0.0f64.to_bits())) {
            return err(format!("demand_details の区分 {} について、above_qty が 0 の行が demand_classes にありません（{at}）。", d.demand_class));
        }
        *total.entry((&d.location, &d.sku, &d.week_start)).or_insert(0.0) += d.qty;
    }
    for (key, qty) in total {
        let at = format!("{}/{} {}", key.0, key.1, key.2);
        match sales.get(&key) {
            None => return err(format!("demand_details に対応する facts の行がありません（{at}）。")),
            Some(&s) if qty > s + 1e-6 => {
                return err(format!("demand_details の合計 {qty} が facts.sales_qty {s} を超えています（{at}）。"));
            }
            _ => {}
        }
    }
    let backorder: HashSet<&str> = req.backorder_skus.iter().map(String::as_str).collect();
    for i in &req.item_locations {
        let at = format!("{}/{}", i.location, i.sku);
        if i.backlog_penalty_per_week.is_some_and(bad) || i.max_delay_weeks.is_some_and(|w| w < 0) {
            return err(format!("item_locations の backlog_penalty_per_week と max_delay_weeks には 0 以上の値を指定してください（{at}）。"));
        }
        if (i.backlog_penalty_per_week.is_some() || i.max_delay_weeks.is_some()) && !is_backorder(i, backorder.contains(i.sku.as_str())) {
            return err(format!("backlog_penalty_per_week と max_delay_weeks は、backorder_skus に入れた品目か、demand_policy が backorder の行で使えます（{at}）。"));
        }
    }
    let used = !req.demand_classes.is_empty()
        || !req.demand_details.is_empty()
        || req.config.demand_priority != DemandPriority::default()
        || req.item_locations.iter().any(|i| i.backlog_penalty_per_week.is_some() || i.max_delay_weeks.is_some());
    if used && req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では、需要の区分と品目別の遅延ペナルティ・最大遅延を使えません。".into());
    }
    Ok(())
}

/// Read the request's settings into `model.demand_model`.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    let mut out = DemandModel { strict: req.config.demand_priority == DemandPriority::Strict, ..Default::default() };
    let profit = req.config.profit_maximization;
    for i in &req.item_locations {
        let Some(&p) = model.pair_idx_map.get(&(i.location.clone(), i.sku.clone())) else { continue };
        if let Some(b) = i.backlog_penalty_per_week {
            out.backlog_penalty.insert(p, b);
        }
        if let Some(w) = i.max_delay_weeks {
            out.max_delay.insert(p, w as usize);
        }
    }

    // Steps of each class, by lower bound.
    let mut classes: BTreeMap<&str, Vec<&DemandClassRow>> = BTreeMap::new();
    for c in &req.demand_classes {
        classes.entry(c.demand_class.trim()).or_default().push(c);
    }
    classes.values_mut().for_each(|s| s.sort_by(|a, b| a.above_qty.total_cmp(&b.above_qty)));
    let week_idx: HashMap<&str, usize> = model.weeks.iter().enumerate().map(|(t, w)| (w.as_str(), t)).collect();
    // `(pair, class) -> demand per week`.
    let mut detail: BTreeMap<(usize, &str), Vec<f64>> = BTreeMap::new();
    for d in &req.demand_details {
        let pair = model.pair_idx_map.get(&(d.location.clone(), d.sku.clone()));
        if let (Some(&p), Some(&t)) = (pair, week_idx.get(d.week_start.as_str())) {
            detail.entry((p, d.demand_class.trim())).or_insert_with(|| vec![0.0; model.t_len])[t] += d.qty;
        }
    }
    let mut rest: HashMap<usize, Vec<f64>> = out.max_delay.keys().map(|&p| (p, model.demand[p].clone())).collect();
    for ((p, class), qty) in &detail {
        let rest = rest.entry(*p).or_insert_with(|| model.demand[*p].clone());
        rest.iter_mut().zip(qty).for_each(|(r, q)| *r = (*r - q).max(0.0));
        let steps = &classes[class];
        for (i, s) in steps.iter().enumerate() {
            let width = steps.get(i + 1).map_or(f64::INFINITY, |n| n.above_qty - s.above_qty);
            out.segments.entry(*p).or_default().push(Segment {
                class: class.to_string(),
                above_qty: s.above_qty,
                // A factor is not money, so it would distort the profit objective.
                factor: if profit { 1.0 } else { s.shortage_penalty_factor.unwrap_or(1.0) },
                priority: s.priority.unwrap_or(i64::MAX),
                qty: qty.iter().map(|q| (q - s.above_qty).clamp(0.0, width)).collect(),
            });
        }
    }
    for (p, qty) in rest {
        out.segments.entry(p).or_default().push(Segment {
            class: UNCLASSIFIED.to_string(),
            above_qty: 0.0,
            factor: 1.0,
            priority: i64::MAX,
            qty,
        });
    }
    if profit && req.demand_classes.iter().any(|c| c.shortage_penalty_factor.is_some()) {
        model.warnings.push(ModelWarning {
            code: "class_factor_ignored".to_string(),
            location: None,
            sku: None,
            week: None,
            message: "利益最大化では shortage_penalty_factor を使いません。需要の区分で優先するには demand_priority = \"strict\" を指定してください。".to_string(),
        });
    }
    model.demand_model = out;
}

/// Penalty per unit and week of open backlog of `p`.
pub fn backlog_penalty(model: &LpModel, cfg: &SolverConfig, p: usize) -> f64 {
    model.demand_model.backlog_penalty.get(&p).copied().unwrap_or(cfg.backlog_penalty_per_week)
}

/// Columns of [`DemandModel::segments`]; `k` holds unweighted costs. With strict priorities, also sets
/// the shortage cost of each level.
pub(super) fn add_demand_columns(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    let dm = &model.demand_model;
    let t_len = model.t_len;
    let mut levels: BTreeMap<i64, BTreeMap<usize, f64>> = BTreeMap::new();
    let mut pairs: Vec<_> = dm.segments.iter().collect();
    pairs.sort_by_key(|&(p, _)| *p);
    for (&p, segments) in pairs {
        let backorder = model.backorder_pairs.contains(&p);
        let base = |t: usize| shortage_cost_at(model, p, t, cfg, k.pairs[p].shortage);
        let mut lost_cols: Vec<(usize, usize)> = Vec::new();
        let mut open_cols: Vec<Vec<(usize, f64)>> = vec![Vec::new(); t_len];
        for s in segments {
            let mut charge = |kind: SoftKind, col: usize, cost: f64, full: f64, lp: &mut FormulatedLp| {
                if cost != 0.0 {
                    lp.c[col] += cost * kind.weight(&cfg.cost_weights);
                    lp.soft.cols.push(SoftCol { kind, col, cost });
                }
                if dm.strict && s.priority < i64::MAX {
                    *levels.entry(s.priority).or_default().entry(col).or_insert(0.0) += full;
                }
            };
            let extra = s.factor - 1.0;
            let mut previous: Option<usize> = None;
            for (t, open_at) in open_cols.iter_mut().enumerate() {
                let ub = if backorder { dm.still_deliverable(p, s, t) } else { s.qty[t] };
                let open = lp.add_col(ub, 0.0);
                open_at.push((open, 1.0));
                if !backorder {
                    charge(SoftKind::ClassShortage, open, base(t) * extra, base(t) * s.factor, lp);
                    continue;
                }
                let weekly = k.backlog[p];
                charge(SoftKind::ClassBacklog, open, weekly * extra, weekly * s.factor, lp);
                if t + 1 == t_len {
                    charge(SoftKind::ClassShortage, open, base(t) * extra, base(t) * s.factor, lp);
                }
                // open[t] + lost[t] <= open[t-1] + demand[t]
                let mut terms = vec![(open, 1.0)];
                terms.extend(previous.map(|o| (o, -1.0)));
                if let Some((week, qty)) = dm.expiring(p, s, t) {
                    let lost = lp.add_col(qty, 0.0);
                    charge(SoftKind::LostDemand, lost, base(week) * s.factor, base(week) * s.factor, lp);
                    terms.push((lost, 1.0));
                    lost_cols.push((t, lost));
                    lp.eq_rows[p * t_len + t].terms.push((lost, 1.0));
                }
                lp.add_ub_row(terms, s.qty[t]);
                previous = Some(open);
            }
        }
        for (t, col) in lost_cols {
            lp.soft.lost.entry((p, t)).or_default().push(col);
        }
        for (t, mut terms) in open_cols.into_iter().enumerate() {
            terms.push((var_idx(p, t, SLOT_U, t_len), -1.0));
            lp.add_eq_row(terms, 0.0);
        }
    }
    // The prebuild limit also holds for the demand served first.
    let prebuild: Vec<(usize, f64)> =
        lp.soft.cols.iter().filter(|s| s.kind == SoftKind::Prebuild).map(|s| (s.col, s.cost)).collect();
    lp.priority_levels = levels.into_values().map(|l| l.into_iter().chain(prebuild.iter().copied()).collect()).collect();
}
