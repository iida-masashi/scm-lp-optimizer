//! Solution-level warnings and side tables that are not part of the written-back plan.

use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_E, SLOT_P, SLOT_R};
use crate::schema::{AltLineUsageRow, ModelWarning};

fn warning(code: &str, message: &str) -> ModelWarning {
    ModelWarning {
        code: code.to_string(),
        location: None,
        sku: None,
        week: None,
        message: message.to_string(),
    }
}

/// Warnings that a part of the solution lives only in a side table, not in the facts columns.
pub fn persistence_warnings(model: &LpModel, alt_line_usage: &[AltLineUsageRow]) -> Vec<ModelWarning> {
    let mut out = Vec::new();
    if !model.dynamic_transport_edges.is_empty() {
        out.push(warning(
            "lane_split_not_persisted",
            "複数経路の出荷内訳は計画列に保存されません。内訳は transport_flows を参照してください。",
        ));
    }
    if !alt_line_usage.is_empty() {
        out.push(warning(
            "alt_line_split_not_persisted",
            "代替ラインへの割当は計画列に保存されません。内訳は alt_line_usage を参照してください。",
        ));
    }
    out
}

/// `_check_firm_shortfall`: protected cells that the relaxed solution could not honour.
pub fn firm_shortfall_warnings(model: &LpModel, x: &[f64]) -> Vec<ModelWarning> {
    let t_len = model.t_len;
    let mut out = Vec::new();
    let mut push = |p: usize, t: usize, kind: &str, firm: f64, got: f64| {
        if firm - got > 1e-6 {
            out.push(ModelWarning {
                code: "firm_qty_not_feasible".to_string(),
                location: Some(model.all_pairs[p].location.clone()),
                sku: Some(model.all_pairs[p].sku.clone()),
                week: Some(model.weeks[t].chars().take(10).collect()),
                message: format!(
                    "確定数量を満たす部品・供給元・能力が足りません。({kind}: 確定 {firm:.4} / 実行可能 {got:.4})"
                ),
            });
        }
    };
    let sorted = |cells: &std::collections::HashSet<(usize, usize)>| {
        let mut v: Vec<(usize, usize)> = cells.iter().copied().collect();
        v.sort();
        v
    };
    for (p, t) in sorted(&model.protected_p) {
        let firm = model.fact(p, t).map(|r| r.production_qty as f64).unwrap_or(0.0);
        push(p, t, "production", firm, x[var_idx(p, t, SLOT_P, t_len)]);
    }
    for (p, t) in sorted(&model.protected_r) {
        let fp = model.firm_purchase.get(&(p, t)).copied().unwrap_or(0.0);
        let firm = (model.fact(p, t).map(|r| r.replenishment_qty as f64).unwrap_or(0.0) - fp).max(0.0);
        push(p, t, "replenishment", firm, x[var_idx(p, t, SLOT_R, t_len)]);
    }
    for (p, te) in sorted(&model.protected_e) {
        let e_lt = model.procurement_lt(p) as usize;
        let firm = model.firm_purchase.get(&(p, te + e_lt)).copied().unwrap_or(0.0);
        push(p, te, "procurement", firm, x[var_idx(p, te, SLOT_E, t_len)]);
    }
    out
}

/// Alternate-line spillover quantities (`PA` columns) above noise, rounded to 4 decimals.
pub fn alt_line_usage_rows(model: &LpModel, lp: &FormulatedLp, x: &[f64]) -> Vec<AltLineUsageRow> {
    let Some(base) = lp.pa_base else { return Vec::new() };
    let t_len = model.t_len;
    let mut out = Vec::new();
    for (e_idx, e) in model.alt_line_edges.iter().enumerate() {
        for t in 0..t_len {
            let q = x[base + e_idx * t_len + t];
            if q > 1e-6 {
                out.push(AltLineUsageRow {
                    location: e.location.clone(),
                    sku: e.sku.clone(),
                    alt_line: e.alt_line.clone(),
                    week_start: model.weeks[t].clone(),
                    qty: (q * 10000.0).round() / 10000.0,
                });
            }
        }
    }
    out
}
