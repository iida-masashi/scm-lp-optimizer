//! Solution-level warnings and side tables that are not part of the written-back plan.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use crate::lp_model::{var_idx, FormulatedLp, LpModel, SLOT_E, SLOT_P, SLOT_R};
use crate::lp_model::options::is_manual;
use crate::schema::{AltLineUsageRow, ModelWarning, OptimizeRequestPayload, RecipeProductionRow, SkuPsiDetailRow};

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
pub fn persistence_warnings(model: &LpModel, alt_line_usage: &[AltLineUsageRow], recipes_used: bool) -> Vec<ModelWarning> {
    let mut out = Vec::new();
    if !model.dynamic_transport_edges.is_empty() {
        out.push(warning(
            "lane_split_not_persisted",
            "複数経路の出荷内訳は計画列に保存されません。内訳は transport_flows を参照してください。",
        ));
    }
    if recipes_used {
        out.push(warning(
            "recipe_split_not_persisted",
            "追加の製法で作る数量は計画列に保存されません。内訳は recipe_production を参照し、確定した週の分は次の計画の firm_recipe_production に渡してください。",
        ));
    }
    if !alt_line_usage.is_empty() {
        out.push(warning(
            "alt_line_split_not_persisted",
            "代替ラインへの割当は計画列に保存されません。最終計画の内訳は line_utilizations（ライン別の稼働率）、丸める前の割当は alt_line_usage を参照してください。",
        ));
    }
    out
}

/// Sources listed with `usage: manual` for an item that runs short, or for what supplies it: along the routes
/// in use and through the BOM. The plan is not solved again, so the source may still not help.
pub fn manual_source_warnings(model: &LpModel, req: &OptimizeRequestPayload, psi: &[SkuPsiDetailRow]) -> Vec<ModelWarning> {
    let mut sources: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for r in req.transport_routes.iter().filter(|r| is_manual(r.usage)) {
        sources.entry((&r.to_location, &r.sku)).or_default().push(format!("{} からの輸送", r.from_location));
    }
    for e in req.line_eligibility.iter().filter(|e| is_manual(e.usage)) {
        let made_on = model.lookups.sku_to_line.get(&(e.location.clone(), e.sku.clone()));
        if made_on != Some(&e.line_id) {
            sources.entry((&e.location, &e.sku)).or_default().push(format!("ライン {}", e.line_id));
        }
    }
    for r in req.recipes.iter().filter(|r| is_manual(r.usage)) {
        sources.entry((&r.location, &r.sku)).or_default().push(format!("製法 {}", r.recipe_id));
    }
    if sources.is_empty() {
        return Vec::new();
    }
    let mut feeds: HashMap<(&str, &str), Vec<(&str, &str)>> = HashMap::new();
    for r in req.transport_routes.iter().filter(|r| !is_manual(r.usage)) {
        feeds.entry((&r.to_location, &r.sku)).or_default().push((&r.from_location, &r.sku));
    }
    for b in &req.bom {
        feeds.entry((&b.target_location, &b.parent_sku)).or_default().push((&b.target_location, &b.child_sku));
    }
    let short: BTreeSet<(&str, &str)> = psi
        .iter()
        .filter(|r| r.shortage_qty > 1e-4 || r.lost_qty > 1e-4)
        .map(|r| (r.location.as_str(), r.sku.as_str()))
        .collect();
    // The short items that each source could help.
    let mut helps: BTreeMap<(&str, &str), Vec<String>> = BTreeMap::new();
    for &item in &short {
        let (mut seen, mut open) = (HashSet::from([item]), vec![item]);
        while let Some(at) = open.pop() {
            if sources.contains_key(&at) {
                helps.entry(at).or_default().push(format!("{} / {}", item.0, item.1));
            }
            open.extend(feeds.get(&at).into_iter().flatten().copied().filter(|&next| seen.insert(next)));
        }
    }
    helps
        .into_iter()
        .map(|((location, sku), items)| {
            let more = if items.len() > 3 { format!(" ほか{}件", items.len() - 3) } else { String::new() };
            ModelWarning {
                code: "manual_source_could_help".to_string(),
                location: Some(location.to_string()),
                sku: Some(sku.to_string()),
                week: None,
                message: format!(
                    "{}{more} に欠品がありますが、usage: manual の供給元（{}）は計画に使っていません。使ってよければ usage を auto にしてください。",
                    items[..items.len().min(3)].join("、"),
                    sources[&(location, sku)].join("、")
                ),
            }
        })
        .collect()
}

/// Items with more stock than `prebuild_max_weeks` allows, because a fixed quantity left no choice.
pub fn prebuild_warnings(model: &LpModel, psi: &[SkuPsiDetailRow]) -> Vec<ModelWarning> {
    let over = |(&p, limit): (&usize, &crate::lp_model::soft::Prebuild)| {
        let rows = &psi[p * model.t_len..(p + 1) * model.t_len];
        let (t, r) = rows.iter().enumerate().find(|(t, r)| limit.excess(*t, r.ending_inv) > 0.0)?;
        Some(ModelWarning {
            code: "prebuild_limit_exceeded".to_string(),
            location: Some(r.location.clone()),
            sku: Some(r.sku.clone()),
            week: Some(r.week_start.clone()),
            message: format!(
                "在庫 {:.0} が、前倒しの上限 {:.0}（prebuild_max_weeks = {}）を超えています。確定数量やロットの丸めを確認してください。",
                r.ending_inv, limit.max[t], limit.weeks
            ),
        })
    };
    model.soft.prebuild.iter().filter_map(over).collect()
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
        let firm = model.firm_order(p, te);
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

/// Production of the further recipes in the final plan.
pub fn recipe_production_rows(model: &LpModel, prod_raw: &HashMap<(usize, usize), i64>) -> Vec<RecipeProductionRow> {
    let mut out = Vec::new();
    for m in model.n..model.maker_count() {
        let (Some(recipe), pair) = (model.recipe(m), &model.all_pairs[model.maker_pair(m)]) else { continue };
        for (t, week) in model.weeks.iter().enumerate() {
            let qty = prod_raw.get(&(m, t)).copied().unwrap_or(0);
            if qty > 0 {
                out.push(RecipeProductionRow {
                    location: pair.location.clone(),
                    sku: pair.sku.clone(),
                    recipe_id: recipe.id.clone(),
                    week_start: week.clone(),
                    qty,
                    line_id: recipe.line.clone(),
                });
            }
        }
    }
    out
}
