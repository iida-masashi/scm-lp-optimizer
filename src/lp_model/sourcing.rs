//! Target shares of an item's sources (`sourcing_quotas`): own production, routes and purchases.
//!
//! The shares are soft. Within the weeks a set of rows is valid for, the cumulative quantity of every
//! source is compared with its share of the cumulative total, and each unit of difference costs a
//! penalty per week. Counting cumulatively lets shipping lots alternate between the routes.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::schema::{ModelWarning, OptimizeRequestPayload, OptimizerError, SolverConfig, SourceType, SourcingQuotaRow, TransportRouteRow, UndefinedSource};

use super::discrete::is_milp;
use super::lp::FormulatedLp;
use super::objective::ObjectiveCoeffs;
use super::options::{is_manual, route_lots_on};
use super::limits::edge_flow;
use super::soft::SoftKind;
use super::{var_idx, LpModel, SLOT_E, SLOT_P};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Source {
    Production,
    /// Index in `transport_edges`.
    Route(usize),
    Purchase,
}

#[derive(Debug, Clone, Copy)]
pub struct Quota {
    pub source: Source,
    /// Share of the group's total, 0..=1.
    pub share: f64,
    /// `None`: see [`quota_penalty`].
    pub over_penalty: Option<f64>,
    pub under_penalty: Option<f64>,
}

/// The quotas of one pair over consecutive weeks with the same shares.
#[derive(Debug, Clone)]
pub struct QuotaGroup {
    pub p: usize,
    pub weeks: std::ops::Range<usize>,
    pub quotas: Vec<Quota>,
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(format!("sourcing_quotas: {m}")));
    if !req.sourcing_quotas.is_empty() && req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では使えません。".into());
    }
    for r in &req.sourcing_quotas {
        let at = format!("{}/{}", r.location, r.sku);
        let bad = |v: f64| !v.is_finite() || v < 0.0;
        if bad(r.share_pct) || r.over_penalty.is_some_and(bad) || r.under_penalty.is_some_and(bad) {
            return err(format!("share_pct とペナルティには 0 以上の値を指定してください（{at}）。"));
        }
        if r.source_type == SourceType::Transport {
            if r.from_location.is_none() {
                return err(format!("transport の行には from_location が必要です（{at}）。"));
            }
            if req.config.formulation_mode == "glop" {
                return err(format!("transport の配分は formulation_mode = \"glop\" では使えません（{at}）。"));
            }
        }
    }
    Ok(())
}

/// Destinations whose routes the LP splits by soft quotas instead of fixed shares: those with
/// transport rows in `sourcing_quotas`, and in the MILP those that have `quota_pct` and shipping lots.
pub(super) fn soft_destinations(req: &OptimizeRequestPayload) -> HashSet<(String, String)> {
    let mut out: HashSet<(String, String)> = req
        .sourcing_quotas
        .iter()
        .filter(|r| r.source_type == SourceType::Transport)
        .map(|r| (r.location.clone(), r.sku.clone()))
        .collect();
    out.extend(lot_quota_routes(req).into_iter().map(|r| (r.location, r.sku)));
    out
}

/// `quota_pct` of destinations with shipping lots as soft quotas (MILP).
fn lot_quota_routes(req: &OptimizeRequestPayload) -> Vec<SourcingQuotaRow> {
    let cfg = &req.config;
    if !is_milp(req) || cfg.legacy_openscm_parity || cfg.formulation_mode == "glop" {
        return Vec::new();
    }
    let mut routes: BTreeMap<(&str, &str), Vec<&TransportRouteRow>> = BTreeMap::new();
    for r in &req.transport_routes {
        routes.entry((&r.to_location, &r.sku)).or_default().push(r);
    }
    routes
        .into_values()
        .map(|mut rs| {
            // As in `MasterLookups::in_plan`.
            if rs.iter().any(|r| !is_manual(r.usage)) {
                rs.retain(|r| !is_manual(r.usage));
            }
            rs
        })
        .filter(|rs| rs.len() >= 2 && rs.iter().all(|r| r.quota_pct.is_some()))
        .filter(|rs| {
            let lots = |r: &TransportRouteRow| r.min_shipping_qty.unwrap_or(0) > 0 || r.shipping_lot_size.unwrap_or(1) > 1;
            rs.iter().any(|r| lots(r) && route_lots_on(r, cfg))
        })
        .flatten()
        .map(|r| SourcingQuotaRow {
            source_type: SourceType::Transport,
            location: r.to_location.clone(),
            sku: r.sku.clone(),
            from_location: Some(r.from_location.clone()),
            share_pct: r.quota_pct.unwrap_or(0.0),
            valid_from: None,
            valid_to: None,
            over_penalty: None,
            under_penalty: None,
        })
        .collect()
}

/// Every source the plan can use for `p`.
pub fn sources(model: &LpModel, p: usize) -> Vec<Source> {
    let pair = &model.all_pairs[p];
    let mut out = Vec::new();
    if pair.can_produce {
        out.push(Source::Production);
    }
    if pair.can_replenish {
        out.extend(model.edge_index.into[p].iter().copied().map(Source::Route));
    }
    if pair.can_procure {
        out.push(Source::Purchase);
    }
    out
}

/// `source` is the one a request row names.
pub(super) fn matches(model: &LpModel, source: Source, kind: SourceType, from_location: Option<&str>) -> bool {
    match (kind, source) {
        (SourceType::Production, Source::Production) | (SourceType::Procurement, Source::Purchase) => true,
        (SourceType::Transport, Source::Route(e)) => {
            Some(model.all_pairs[model.transport_edges[e].0].location.as_str()) == from_location
        }
        _ => false,
    }
}

/// Resolve the request's quotas to `model.quotas`.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    let own: HashSet<(&str, &str)> = req
        .sourcing_quotas
        .iter()
        .filter(|r| r.source_type == SourceType::Transport)
        .map(|r| (r.location.as_str(), r.sku.as_str()))
        .collect();
    let from_routes = lot_quota_routes(req);
    let rows = req
        .sourcing_quotas
        .iter()
        .chain(from_routes.iter().filter(|r| !own.contains(&(r.location.as_str(), r.sku.as_str()))));
    let mut by_pair: BTreeMap<usize, Vec<(&SourcingQuotaRow, Source)>> = BTreeMap::new();
    for r in rows {
        let pair = model.pair_idx_map.get(&(r.location.clone(), r.sku.clone())).copied();
        let source = pair.and_then(|p| {
            sources(model, p).into_iter().find(|&s| matches(model, s, r.source_type, r.from_location.as_deref()))
        });
        match (pair, source) {
            (Some(p), Some(s)) => by_pair.entry(p).or_default().push((r, s)),
            _ => model.warnings.push(ModelWarning {
                code: "quota_not_applied".to_string(),
                location: Some(r.location.clone()),
                sku: Some(r.sku.clone()),
                week: None,
                message: "対象の生産・輸送ルート・調達が計画に無いため、この配分を無視しました。".to_string(),
            }),
        }
    }

    let valid = |r: &SourcingQuotaRow, w: &str| {
        let open = |v: &Option<String>| v.as_deref().map(str::trim).filter(|v| !v.is_empty()).map(str::to_string);
        open(&r.valid_from).is_none_or(|f| f.as_str() <= w) && open(&r.valid_to).is_none_or(|t| w <= t.as_str())
    };
    let mut groups: Vec<QuotaGroup> = Vec::new();
    for (p, rows) in by_pair {
        let mut previous: Vec<usize> = Vec::new();
        for (t, w) in model.weeks.iter().enumerate() {
            let active: Vec<usize> = (0..rows.len()).filter(|&i| valid(rows[i].0, w)).collect();
            let total: f64 = active.iter().map(|&i| rows[i].0.share_pct).sum();
            if total <= 0.0 {
                previous.clear();
                continue;
            }
            if active == previous {
                groups.last_mut().expect("the group of the week before").weeks.end = t + 1;
                continue;
            }
            // Several rows for one source add up; the last one's penalties count.
            let mut quotas: BTreeMap<Source, Quota> = BTreeMap::new();
            for &i in &active {
                let (r, source) = rows[i];
                let q = quotas.entry(source).or_insert(Quota { source, share: 0.0, over_penalty: None, under_penalty: None });
                q.share += r.share_pct / total;
                q.over_penalty = r.over_penalty.or(q.over_penalty);
                q.under_penalty = r.under_penalty.or(q.under_penalty);
            }
            if req.config.undefined_source_quota == UndefinedSource::Zero {
                for source in sources(model, p) {
                    quotas.entry(source).or_insert(Quota { source, share: 0.0, over_penalty: None, under_penalty: None });
                }
            }
            groups.push(QuotaGroup { p, weeks: t..t + 1, quotas: quotas.into_values().collect() });
            previous = active;
        }
    }
    model.quotas = groups;
}

/// Penalty per unit and week away from a quota. The default is the general safety-stock penalty, at most
/// half the cost of a shortage, so that demand comes before the shares.
pub fn quota_penalty(cfg: &SolverConfig, k: &ObjectiveCoeffs, p: usize, own: Option<f64>) -> f64 {
    own.unwrap_or_else(|| cfg.ss_violation_penalty.min(0.5 * k.pairs[p].shortage).min(k.ss_cap))
}

/// Penalty of a group for the quantities `qty(source, week)`.
pub fn group_penalty(cfg: &SolverConfig, k: &ObjectiveCoeffs, g: &QuotaGroup, qty: impl Fn(Source, usize) -> f64) -> f64 {
    let mut sum: HashMap<Source, f64> = HashMap::new();
    let mut cost = 0.0;
    for t in g.weeks.clone() {
        for q in &g.quotas {
            *sum.entry(q.source).or_insert(0.0) += qty(q.source, t);
        }
        let total: f64 = sum.values().sum();
        for q in &g.quotas {
            let off = sum[&q.source] - q.share * total;
            let own = if off > 0.0 { q.over_penalty } else { q.under_penalty };
            cost += quota_penalty(cfg, k, g.p, own) * off.abs();
        }
    }
    cost
}

/// `off[t] = off[t-1] + flow - share * total`, with a column per direction carrying the penalty.
pub(super) fn add_quota_columns(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    let tr_base = lp.tr_base;
    for g in &model.quotas {
        let mut previous: Vec<Option<(usize, usize)>> = vec![None; g.quotas.len()];
        for t in g.weeks.clone() {
            let flow = |s: Source| -> Option<(usize, f64)> {
                match s {
                    Source::Production => Some((var_idx(g.p, t, SLOT_P, model.t_len), 1.0)),
                    Source::Route(e) => Some(edge_flow(model, tr_base, e, t)),
                    Source::Purchase => model.order_week(g.p, t).map(|te| (var_idx(g.p, te, SLOT_E, model.t_len), 1.0)),
                }
            };
            for (i, q) in g.quotas.iter().enumerate() {
                let mut terms: BTreeMap<usize, f64> = BTreeMap::new();
                for other in &g.quotas {
                    if let Some((col, x)) = flow(other.source) {
                        let own = if other.source == q.source { 1.0 } else { 0.0 };
                        *terms.entry(col).or_insert(0.0) += x * (own - q.share);
                    }
                }
                let mut add = |penalty: Option<f64>| {
                    let cost = quota_penalty(cfg, k, g.p, penalty);
                    lp.add_soft_col(SoftKind::Quota, f64::INFINITY, cost, &cfg.cost_weights)
                };
                let (over, under) = (add(q.over_penalty), add(q.under_penalty));
                terms.extend([(over, -1.0), (under, 1.0)]);
                if let Some((o, u)) = previous[i] {
                    terms.extend([(o, 1.0), (u, -1.0)]);
                }
                previous[i] = Some((over, under));
                lp.add_eq_row(terms.into_iter().collect(), 0.0);
            }
        }
    }
}
