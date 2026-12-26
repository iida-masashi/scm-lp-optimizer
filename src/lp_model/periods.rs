//! Parameters that change over time: lead times (`lead_time_periods`), and production rates and yields
//! (BOM rows with validity windows).
//!
//! The week in which production, a shipment or an order STARTS decides which values apply.

use std::collections::{BTreeMap, HashMap, HashSet};

use chrono::{Duration, NaiveDate};

use crate::schema::{LeadTimePeriodRow, ModelWarning, OptimizeRequestPayload, OptimizerError, SourceType};

use super::{drawn_weeks, LpModel};

/// Start week of what finishes or arrives in each week, for one item or route.
#[derive(Debug, Clone)]
pub struct Starts {
    /// Negative: before the horizon.
    start: Vec<i64>,
    /// No start week leads to this one (the lead time grows).
    gap: Vec<bool>,
}

impl Starts {
    /// `lead_time(start week)` may be asked for weeks before the horizon. Of several starts that arrive
    /// together the latest one counts.
    fn new(t_len: usize, longest: i64, lead_time: impl Fn(i64) -> i64) -> Self {
        let mut out = Self { start: vec![-longest; t_len], gap: vec![true; t_len] };
        let arrivals: Vec<(i64, i64)> = (-longest..t_len as i64).map(|s| (s, s + lead_time(s))).collect();
        for t in 0..t_len {
            if let Some(a) = arrivals.iter().rev().find(|a| a.1 == t as i64) {
                (out.start[t], out.gap[t]) = (a.0, false);
            } else if let Some(a) = arrivals.iter().rev().find(|a| a.1 < t as i64) {
                // A firm quantity in a gap left with the last start that is in time.
                out.start[t] = a.0;
            }
        }
        out
    }
}

/// The item's or route's own `Starts` where its lead time changes; everything else keeps the master value.
#[derive(Debug, Clone, Default)]
pub struct LeadTimes {
    production: HashMap<usize, Starts>,
    /// By `(source pair, destination pair)`.
    transport: HashMap<(usize, usize), Starts>,
    procurement: HashMap<usize, Starts>,
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(format!("lead_time_periods: {m}")));
    if !req.lead_time_periods.is_empty() && req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では使えません。".into());
    }
    for r in &req.lead_time_periods {
        let at = format!("{}/{}", r.location, r.sku);
        if !(0..=520).contains(&r.lead_time_weeks) {
            return err(format!("lead_time_weeks には 0 以上 520 以下の週数を指定してください（{at}）。"));
        }
        if r.source_type == SourceType::Transport && r.from_location.is_none() {
            return err(format!("transport の行には from_location が必要です（{at}）。"));
        }
        for d in [&r.valid_from, &r.valid_to].into_iter().flatten().map(|d| d.trim()).filter(|d| !d.is_empty()) {
            if NaiveDate::parse_from_str(d, "%Y-%m-%d").is_err() {
                return err(format!("日付は YYYY-MM-DD で指定してください（{at}: {d}）。"));
            }
        }
    }
    Ok(())
}

fn date(d: &Option<String>) -> Option<NaiveDate> {
    NaiveDate::parse_from_str(d.as_deref()?.trim(), "%Y-%m-%d").ok()
}

/// Resolve `lead_time_periods` and the dated BOM rows. Needs the pairs and routes of `model`.
pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    if model.legacy {
        return;
    }
    let mut rows: BTreeMap<(SourceType, usize, Option<usize>), Vec<&LeadTimePeriodRow>> = BTreeMap::new();
    for r in &req.lead_time_periods {
        let pair = |loc: &str| model.pair_idx_map.get(&(loc.to_string(), r.sku.clone())).copied();
        let p = pair(&r.location);
        let from = r.from_location.as_deref().filter(|_| r.source_type == SourceType::Transport).map(pair);
        let known = match (r.source_type, p, from) {
            (SourceType::Production, Some(p), _) => model.all_pairs[p].can_produce,
            (SourceType::Procurement, Some(p), _) => model.all_pairs[p].can_procure,
            (SourceType::Transport, Some(p), Some(Some(s))) => model.transport_edges.iter().any(|e| (e.0, e.1) == (s, p)),
            _ => false,
        };
        if known {
            rows.entry((r.source_type, p.expect("known"), from.flatten())).or_default().push(r);
        } else {
            model.warnings.push(ModelWarning {
                code: "lead_time_not_applied".to_string(),
                location: Some(r.location.clone()),
                sku: Some(r.sku.clone()),
                week: r.valid_from.clone(),
                message: "対象の生産・輸送ルート・調達が計画に無いため、このリードタイムを無視しました。".to_string(),
            });
        }
    }
    let first = NaiveDate::parse_from_str(&model.weeks[0], "%Y-%m-%d").ok();
    for ((kind, p, src), rows) in rows {
        let base = match kind {
            SourceType::Production => model.lookups.prod_lt_map.get(&model.key(p)).copied().unwrap_or(0),
            SourceType::Procurement => model.master_procurement_lt(p),
            SourceType::Transport => {
                model.transport_edges.iter().find(|e| (Some(e.0), e.1) == (src, p)).map_or(0, |e| e.2)
            }
        }
        .max(0);
        let longest = rows.iter().map(|r| r.lead_time_weeks).max().unwrap_or(0).max(base);
        let lead_time = |s: i64| {
            let day = first.map(|f| f + Duration::weeks(s));
            let covers = |r: &&&LeadTimePeriodRow| {
                date(&r.valid_from).is_none_or(|f| day.is_some_and(|d| f <= d))
                    && date(&r.valid_to).is_none_or(|t| day.is_some_and(|d| d <= t))
            };
            // The last matching row wins.
            rows.iter().rev().find(covers).map_or(base, |r| r.lead_time_weeks)
        };
        let starts = Starts::new(model.t_len, longest, lead_time);
        match (kind, src) {
            (SourceType::Production, _) => drop(model.lead_times.production.insert(p, starts)),
            (SourceType::Procurement, _) => drop(model.lead_times.procurement.insert(p, starts)),
            (SourceType::Transport, s) => drop(model.lead_times.transport.insert((s.unwrap_or(p), p), starts)),
        }
    }
    apply_rates(model);
}

/// Of the items whose BOM rows have validity windows: rate and yield per completion week (those of the first
/// row valid in the start week that gives a value, otherwise the item's general ones), and the weeks without
/// a valid row.
fn apply_rates(model: &mut LpModel) {
    let mut out = HashMap::new();
    let mut without_bom = HashSet::new();
    for (p, pair) in model.all_pairs.iter().enumerate().filter(|(_, pair)| pair.can_produce) {
        let own = |r: &&crate::lookups::EnrichedBomRow| r.target_location == pair.location && r.parent_sku == pair.sku;
        let rows: Vec<_> = model.lookups.bom_list.iter().filter(own).collect();
        if rows.iter().all(|r| r.valid_from.is_none() && r.valid_to.is_none()) {
            continue;
        }
        let general = model.lookups.sku_production_rate.get(&model.key(p));
        let general_yield = model.lookups.yield_map.get(&model.key(p)).copied().unwrap_or(1.0);
        let weekly: Vec<(Option<f64>, f64)> = (0..model.t_len)
            .map(|t| {
                let start = model.production_start(p, t).max(0) as usize;
                let day = model.weeks[start].as_str();
                let valid = |r: &&&crate::lookups::EnrichedBomRow| {
                    let cut = |d: &str| d[..10.min(d.len())].to_string();
                    r.valid_from.as_ref().is_none_or(|f| cut(f).as_str() <= day)
                        && r.valid_to.as_ref().is_none_or(|t| cut(t).as_str() >= day)
                };
                if !rows.iter().any(|r| valid(&r)) {
                    without_bom.insert((p, t));
                }
                let find = |f: fn(&crate::lookups::EnrichedBomRow) -> Option<f64>| rows.iter().filter(valid).find_map(|r| f(r));
                let yield_rate = find(|r| r.yield_rate);
                let rate = find(|r| r.rate_per_hour)
                    .map(|rate| rate * yield_rate.unwrap_or(general_yield))
                    .or_else(|| general.map(|g| g.rate_per_hour * yield_rate.unwrap_or(g.yield_rate)));
                (rate, general_yield / yield_rate.unwrap_or(general_yield))
            })
            .collect();
        out.insert(p, weekly);
    }
    model.weekly_rates = out;
    model.without_bom = without_bom;
}

/// Weeks in which a BOM without a valid row keeps an item from being made, and firm quantities in such weeks.
/// Needs the protected cells.
pub(super) fn missing_bom_warnings(model: &LpModel) -> Vec<ModelWarning> {
    let mut cells: Vec<(usize, usize)> = model.without_bom.iter().copied().collect();
    cells.sort_unstable();
    let firm = |&(p, t): &(usize, usize)| model.protected_p.contains(&(p, t));
    let made = |&(p, t): &(usize, usize)| model.firm_made(p, t) > 0;
    let (firm_cells, open): (Vec<_>, Vec<_>) = cells.into_iter().partition(firm);
    let firm_cells: Vec<_> = firm_cells.into_iter().filter(made).collect();
    let open: Vec<_> = open.into_iter().filter(|&(p, t)| !model.start_blocked(p, t) && model.production_blocked(p, t)).collect();
    let mut out = Vec::new();
    for (code, cells, text) in [
        ("bom_not_valid", open, "生産開始週に有効な部品表（bom の valid_from / valid_to）の行がないため、生産しない計画にしました"),
        ("firm_production_without_bom", firm_cells, "生産開始週に有効な部品表の行がないため、確定した生産の部材の消費を計上していません"),
    ] {
        for item in cells.chunk_by(|a, b| a.0 == b.0) {
            let (p, first) = item[0];
            out.push(ModelWarning {
                code: code.to_string(),
                location: Some(model.all_pairs[p].location.clone()),
                sku: Some(model.all_pairs[p].sku.clone()),
                week: Some(model.weeks[first].clone()),
                message: format!("{text}（最初の完成週 {}、合計 {} 週）。", model.weeks[first], item.len()),
            });
        }
    }
    out
}

fn drawn(starts: Option<&Starts>, t: usize, lt: i64, t_len: usize) -> Vec<usize> {
    match starts {
        None => drawn_weeks(t, lt, t_len).collect(),
        Some(s) => (0..t_len).filter(|&td| s.start[td].max(0) as usize == t).collect(),
    }
}

impl LpModel {
    /// Week in which the production finished in week `t` starts (negative: before the horizon).
    pub fn production_start(&self, p: usize, t: usize) -> i64 {
        match self.lead_times.production.get(&p) {
            Some(s) => s.start[t],
            None => t as i64 - self.lookups.prod_lt_map.get(&self.key(p)).copied().unwrap_or(0).max(0),
        }
    }

    /// Nothing can be planned to finish in week `t`: no valid BOM, inside the lead time, or no start leads there.
    pub fn production_blocked(&self, p: usize, t: usize) -> bool {
        self.makers(p).all(|m| self.maker_blocked(m, t))
    }

    /// [`LpModel::production_blocked`] for other reasons than the BOM.
    pub(super) fn start_blocked(&self, p: usize, t: usize) -> bool {
        if self.substitution.supply_blocked(p, t) {
            return true;
        }
        let blocked_lt = *self.supply_p_lt.get(&p).unwrap_or(&0);
        match self.lead_times.production.get(&p) {
            Some(s) => {
                // `safety_lt_weeks` shortens the blocked weeks.
                let master = self.lookups.prod_lt_map.get(&self.key(p)).copied().unwrap_or(0);
                s.gap[t] || s.start[t] + (master - blocked_lt).max(0) < 0
            }
            None => (t as i64) < blocked_lt,
        }
    }

    /// Completion weeks of `parent` that draw their components in week `t`.
    pub(super) fn completions_drawn(&self, parent: usize, lt: i64, t: usize) -> Vec<usize> {
        drawn(self.lead_times.production.get(&parent), t, lt, self.t_len)
    }

    /// Arrival weeks at `dst` of what `src` ships in week `t`; what left before the horizon is drawn in week 0.
    pub fn arrivals_shipped(&self, src: usize, dst: usize, lt: i64, t: usize) -> Vec<usize> {
        drawn(self.lead_times.transport.get(&(src, dst)), t, lt, self.t_len)
    }

    /// Ship week of what arrives on route `e` in week `td` (negative: before the horizon).
    pub fn ship_start(&self, e: usize, td: usize) -> i64 {
        let (src, dst, lt, _) = self.transport_edges[e];
        self.lead_times.transport.get(&(src, dst)).map_or(td as i64 - lt.max(0), |s| s.start[td])
    }

    /// [`LpModel::ship_start`] if it lies inside the horizon and leads to `td`.
    pub fn ship_week(&self, e: usize, td: usize) -> Option<usize> {
        let (src, dst, _, _) = self.transport_edges[e];
        let gap = self.lead_times.transport.get(&(src, dst)).is_some_and(|s| s.gap[td]);
        usize::try_from(self.ship_start(e, td)).ok().filter(|_| !gap)
    }

    /// Arrival week of what route `e` ships in week `ship`, if inside the horizon.
    pub fn arrival_week(&self, e: usize, ship: usize) -> Option<usize> {
        let (src, dst, lt, _) = self.transport_edges[e];
        match self.lead_times.transport.get(&(src, dst)) {
            None => Some(ship + lt.max(0) as usize).filter(|&t| t < self.t_len),
            Some(_) => (ship..self.t_len).find(|&td| self.ship_week(e, td) == Some(ship)),
        }
    }

    /// No transport can be planned to arrive at `p` in week `t`.
    pub fn arrivals_blocked(&self, p: usize, t: usize, per_route: bool) -> bool {
        if self.substitution.use_blocked(p, t) || self.closed_dsts.contains(&p) {
            return true;
        }
        let routes = &self.edge_index.into[p];
        let changes = |&e: &usize| self.lead_times.transport.contains_key(&(self.transport_edges[e].0, p));
        if !routes.iter().any(changes) {
            return (t as i64) < *self.supply_r_lt.get(&p).unwrap_or(&0);
        }
        let blocked = |&e: &usize| self.ship_week(e, t).is_none();
        if per_route && !self.quota_dsts.contains(&p) {
            routes.iter().all(blocked)
        } else {
            // Fixed shares: every route takes part.
            routes.iter().filter(|&&e| self.edge_routes[e].mult > 0.0).any(blocked)
        }
    }

    /// `procurement_lt_weeks` of the master (0 when not set).
    pub(super) fn master_procurement_lt(&self, p: usize) -> i64 {
        self.lookups.procurement_lt_map.get(&self.key(p)).copied().unwrap_or(0)
    }

    /// Order (release) week of a purchase that arrives in week `t`, if it lies inside the horizon.
    pub fn order_week(&self, p: usize, t: usize) -> Option<usize> {
        match self.lead_times.procurement.get(&p) {
            Some(s) => usize::try_from(s.start[t]).ok().filter(|_| !s.gap[t]),
            None => usize::try_from(t as i64 - self.master_procurement_lt(p)).ok(),
        }
    }

    /// Arrival week of an order of week `te`, if inside the horizon.
    pub fn order_arrival(&self, p: usize, te: usize) -> Option<usize> {
        match self.lead_times.procurement.get(&p) {
            Some(_) => (te..self.t_len).find(|&t| self.order_week(p, t) == Some(te)),
            None => Some(te + self.master_procurement_lt(p).max(0) as usize).filter(|&t| t < self.t_len),
        }
    }

    /// Hours one good unit of maker `p` finished in week `t` takes on its line (`1 / (rate * yield)`), if it
    /// has a rate.
    pub fn hours_per_unit(&self, p: usize, t: usize) -> Option<f64> {
        if let Some(hours) = self.recipe_hours(p, t) {
            return hours;
        }
        if let Some(weekly) = self.weekly_rates.get(&p) {
            return weekly[t].0.map(|r| 1.0 / r);
        }
        self.lookups.sku_production_rate.get(&self.key(p)).map(|r| 1.0 / (r.rate_per_hour * r.yield_rate))
    }

    /// Factor on the component quantities of `p` for its yield in completion week `t`.
    pub fn yield_factor(&self, p: usize, t: usize) -> f64 {
        self.weekly_rates.get(&p).map_or(1.0, |w| w[t].1)
    }
}
