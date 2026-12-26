//! Unit costs that depend on the weekly quantity (`cost_tiers`): dearer above a quantity (overtime rates)
//! or cheaper (discounts). Each tier's unit cost applies to the quantity above its threshold.

use std::collections::{BTreeMap, HashSet};

use crate::schema::{CostTierRow, ModelWarning, OptimizeRequestPayload, OptimizerError, SolverConfig, SourceType};

use super::lp::FormulatedLp;
use super::objective::ObjectiveCoeffs;
use super::limits::edge_flow;
use super::soft::SoftKind;
use super::sourcing::Source;
use super::{var_idx, LpModel, SLOT_E, SLOT_P};

/// The tiers of one item's production or purchase, or of one route.
#[derive(Debug, Clone)]
pub struct CostTiers {
    pub p: usize,
    pub source: Source,
    /// `(threshold, unit cost above it)`, ascending.
    pub tiers: Vec<(f64, f64)>,
}

impl CostTiers {
    pub fn kind(&self) -> SoftKind {
        match self.source {
            Source::Production => SoftKind::TierProduction,
            Source::Route(_) => SoftKind::TierTransport,
            Source::Purchase => SoftKind::TierProcurement,
        }
    }

    /// `(threshold, change of the unit cost there)`; `k` holds the unit costs before weights.
    fn steps(&self, model: &LpModel, k: &ObjectiveCoeffs) -> Vec<(f64, f64)> {
        let mut below = match self.source {
            Source::Production => k.pairs[self.p].prod,
            Source::Route(e) => model.transport_edges[e].3,
            Source::Purchase => k.pairs[self.p].procure,
        };
        self.tiers
            .iter()
            .map(|&(above, cost)| (above, cost - std::mem::replace(&mut below, cost)))
            .filter(|s| s.1.abs() > 1e-12)
            .collect()
    }

    /// What the tiers add to (or take off) quantity x unit cost.
    pub fn surcharge(&self, model: &LpModel, k: &ObjectiveCoeffs, qty: f64) -> f64 {
        self.steps(model, k).iter().map(|&(above, change)| change * (qty - above).max(0.0)).sum()
    }
}

pub fn validate(req: &OptimizeRequestPayload) -> Result<(), OptimizerError> {
    let err = |m: String| Err(OptimizerError::InvalidInput(format!("cost_tiers: {m}")));
    if !req.cost_tiers.is_empty() && req.config.legacy_openscm_parity {
        return err("legacy_openscm_parity では使えません。".into());
    }
    let mut seen = HashSet::new();
    for r in &req.cost_tiers {
        let at = format!("{}/{}", r.location, r.sku);
        if !r.above_qty.is_finite() || r.above_qty < 0.0 || !r.unit_cost.is_finite() || r.unit_cost < 0.0 {
            return err(format!("above_qty と unit_cost には 0 以上の値を指定してください（{at}）。"));
        }
        if r.source_type == SourceType::Transport && r.from_location.is_none() {
            return err(format!("transport の行には from_location が必要です（{at}）。"));
        }
        let from = r.from_location.as_deref().filter(|_| r.source_type == SourceType::Transport);
        if !seen.insert((r.source_type, &r.location, &r.sku, from, r.above_qty.to_bits())) {
            return err(format!("同じ above_qty の行が重複しています（{at}、{}）。", r.above_qty));
        }
    }
    Ok(())
}

pub fn apply(model: &mut LpModel, req: &OptimizeRequestPayload) {
    let mut found: BTreeMap<(usize, Source), Vec<(f64, f64)>> = BTreeMap::new();
    for r in &req.cost_tiers {
        match find(model, r) {
            Some(key) => found.entry(key).or_default().push((r.above_qty, r.unit_cost)),
            None => model.warnings.push(ModelWarning {
                code: "cost_tier_not_applied".to_string(),
                location: Some(r.location.clone()),
                sku: Some(r.sku.clone()),
                week: None,
                message: "対象の生産・輸送ルート・調達が計画に無いため、この区間別の単価を無視しました。".to_string(),
            }),
        }
    }
    for ((p, source), mut tiers) in found {
        tiers.sort_by(|a, b| a.0.total_cmp(&b.0));
        model.cost_tiers.push(CostTiers { p, source, tiers });
    }
}

fn find(model: &LpModel, r: &CostTierRow) -> Option<(usize, Source)> {
    let p = *model.pair_idx_map.get(&(r.location.clone(), r.sku.clone()))?;
    let source = super::sourcing::sources(model, p)
        .into_iter()
        .find(|&s| super::sourcing::matches(model, s, r.source_type, r.from_location.as_deref()))?;
    Some((p, source))
}

/// Discounts that the LP solvers cannot plan for.
pub fn warnings(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs) -> Vec<ModelWarning> {
    if cfg.solver.eq_ignore_ascii_case("milp") {
        return Vec::new();
    }
    let falling = |t: &&CostTiers| t.steps(model, k).iter().any(|s| s.1 < 0.0);
    model
        .cost_tiers
        .iter()
        .filter(falling)
        .map(|t| ModelWarning {
            code: "milp_only_setting".to_string(),
            location: Some(model.all_pairs[t.p].location.clone()),
            sku: Some(model.all_pairs[t.p].sku.clone()),
            week: None,
            message: "数量が増えると下がる単価（cost_tiers）を考えて計画するのは solver = \"milp\" だけです。費用の内訳（final_plan）には含めています。".to_string(),
        })
        .collect()
}

/// Minimums and lots of all recipes of `p` together.
fn all_lots(model: &LpModel, p: usize, t: usize) -> (i64, i64) {
    model.makers(p).map(|m| model.run_lots(m, t)).reduce(|a, b| (a.0 + b.0, a.1 + b.1)).unwrap_or((0, 1))
}

/// A column per tier and week for the quantity above the threshold. A rising cost keeps it at the least
/// value; a falling one needs a binary, so that it cannot be above the real quantity (MILP only).
pub(super) fn add_tier_columns(model: &LpModel, cfg: &SolverConfig, k: &ObjectiveCoeffs, lp: &mut FormulatedLp) {
    if model.cost_tiers.is_empty() {
        return;
    }
    let is_milp = cfg.solver.eq_ignore_ascii_case("milp");
    let most = if is_milp { crate::milp::compute_milp_pair_ub(model) } else { Vec::new() };
    let tr_base = lp.tr_base;
    for tiers in &model.cost_tiers {
        let kind = tiers.kind();
        for t in 0..model.t_len {
            let ((col, share), lots) = match tiers.source {
                Source::Production => ((var_idx(tiers.p, t, SLOT_P, model.t_len), 1.0), all_lots(model, tiers.p, t)),
                Source::Route(e) => (edge_flow(model, tr_base, e, t), model.route_lots(e, t)),
                Source::Purchase => ((var_idx(tiers.p, t, SLOT_E, model.t_len), 1.0), model.procurement_lots(tiers.p, t)),
            };
            if share <= 0.0 {
                continue;
            }
            for (above, change) in tiers.steps(model, k) {
                if change < 0.0 && !is_milp {
                    continue;
                }
                let over = lp.add_soft_col(kind, f64::INFINITY, change, &cfg.cost_weights);
                lp.add_ub_row(vec![(col, share), (over, -1.0)], above);
                if change < 0.0 {
                    // Firm quantities, lots and discounts can go beyond the demand.
                    let firm = model.fact(tiers.p, t).map_or(0, |r| {
                        r.production_qty.max(r.replenishment_qty).max(r.order_release_qty.unwrap_or(0))
                    });
                    let top = most[tiers.p].max(firm as f64).max(lots.0 as f64) + lots.1.max(1) as f64;
                    let reached = lp.add_col(1.0, 0.0);
                    lp.soft.binaries.push((t, reached));
                    lp.add_ub_row(vec![(over, 1.0), (reached, -(top - above).max(0.0))], 0.0);
                    lp.add_ub_row(vec![(over, 1.0), (col, -share), (reached, above)], 0.0);
                }
            }
        }
    }
}
