//! Deterministic upstream root-cause tracer: explains why a shortage or safety-stock violation
//! occurred by tracing upstream across transport lead times, production lines, BOM components,
//! procurement limits and frozen fences, and proposes What-If actions.

use std::collections::HashMap;

use crate::lp_model::LpModel;
use crate::schema::{
    CausalFactor, LineUtilizationRow, OptimizeRequestPayload, RootCauseDiagnostic, SkuPsiDetailRow,
    TransportRouteRow, WhatIfAction,
};

/// Read-only lookups shared by every diagnosis.
struct DiagnosisContext<'a> {
    psi_map: HashMap<(String, String, String), &'a SkuPsiDetailRow>,
    line_util_map: HashMap<(String, String, String), &'a LineUtilizationRow>,
    week_idx_map: HashMap<&'a str, usize>,
    model: &'a LpModel,
    req: &'a OptimizeRequestPayload,
}

impl DiagnosisContext<'_> {
    fn line_util(&self, loc: &str, line: &str, week: &str) -> Option<&LineUtilizationRow> {
        self.line_util_map
            .get(&(loc.to_string(), line.to_string(), week.to_string()))
            .copied()
    }
}

/// A causal factor before it gets its step number.
struct Factor<'a> {
    category: &'a str,
    location: &'a str,
    target_id: &'a str,
    week_start: &'a str,
    summary: String,
    metric_label: &'a str,
    metric_value: f64,
    limit_value: Option<f64>,
}

/// The chain being built for one diagnosis.
struct Trace {
    primary_cause: String,
    factors: Vec<CausalFactor>,
    actions: Vec<WhatIfAction>,
}

impl Trace {
    fn add(&mut self, f: Factor<'_>) {
        self.factors.push(CausalFactor {
            step: self.factors.len() + 1,
            category: f.category.to_string(),
            location: f.location.to_string(),
            target_id: f.target_id.to_string(),
            week_start: f.week_start.to_string(),
            summary: f.summary,
            metric_label: f.metric_label.to_string(),
            metric_value: f.metric_value,
            limit_value: f.limit_value,
        });
    }
}

/// Trace shortages and safety stock deficits upstream to identify root causes and generate What-If actions.
pub fn compute_root_causes(
    psi_rows: &[SkuPsiDetailRow],
    line_utils: &[LineUtilizationRow],
    model: &LpModel,
    req: &OptimizeRequestPayload,
) -> Vec<RootCauseDiagnostic> {
    let ctx = DiagnosisContext {
        psi_map: psi_rows
            .iter()
            .map(|r| ((r.location.clone(), r.sku.clone(), r.week_start.clone()), r))
            .collect(),
        line_util_map: line_utils
            .iter()
            .map(|r| ((r.location.clone(), r.line_id.clone(), r.week_start.clone()), r))
            .collect(),
        week_idx_map: model.weeks.iter().enumerate().map(|(i, w)| (w.as_str(), i)).collect(),
        model,
        req,
    };

    psi_rows
        .iter()
        .filter(|row| row.shortage_qty > 1e-4 || row.safety_stock_deficit > 1e-4)
        .map(|row| diagnose_single_row(&ctx, row))
        .collect()
}

fn diagnose_single_row(ctx: &DiagnosisContext<'_>, row: &SkuPsiDetailRow) -> RootCauseDiagnostic {
    let is_shortage = row.shortage_qty > 1e-4;
    let t = *ctx.week_idx_map.get(row.week_start.as_str()).unwrap_or(&0);
    let deficit_amount = if is_shortage { row.shortage_qty } else { row.safety_stock_deficit };

    let mut trace = Trace {
        primary_cause: "複合的な供給制約".to_string(),
        factors: Vec::new(),
        actions: Vec::new(),
    };

    add_local_balance(&mut trace, row, is_shortage, deficit_amount);
    check_frozen_fence(ctx, &mut trace, row, t);

    // Case A: Node is replenished via transport routes (e.g. DC receiving from Plant)
    for route in ctx
        .req
        .transport_routes
        .iter()
        .filter(|r| r.to_location == row.location && r.sku == row.sku)
    {
        inspect_incoming_route(ctx, &mut trace, row, route, t, deficit_amount);
    }

    // Case B: Node produces directly (e.g. Plant SKU has direct demand or shortage)
    check_own_line(ctx, &mut trace, row, deficit_amount);

    if trace.actions.is_empty() {
        push_init_inv_action(
            &mut trace.actions,
            ctx.model,
            &row.location,
            &row.sku,
            deficit_amount,
            "増強",
            "不足分を期首在庫の積み増しでカバーするシミュレーションを実行します。",
        );
    }

    let narrative = trace
        .factors
        .iter()
        .map(|f| format!("[Step {}] {}", f.step, f.summary))
        .collect::<Vec<_>>()
        .join(" ➔ ");

    RootCauseDiagnostic {
        issue_type: if is_shortage { "shortage" } else { "safety_stock_deficit" }.to_string(),
        severity: if is_shortage { "critical" } else { "warning" }.to_string(),
        location: row.location.clone(),
        sku: row.sku.clone(),
        week_start: row.week_start.clone(),
        shortage_qty: row.shortage_qty,
        ss_deficit_qty: row.safety_stock_deficit,
        primary_cause: trace.primary_cause,
        narrative,
        factors: trace.factors,
        actions: trace.actions,
    }
}

/// Step 1: the local symptom at `(location, sku, week_start)`.
fn add_local_balance(trace: &mut Trace, row: &SkuPsiDetailRow, is_shortage: bool, deficit_amount: f64) {
    let total_dem = row.sales_demand_qty + row.bom_demand_qty + row.transport_out_qty;
    let total_sup = row.opening_inv
        + (row.production_qty as f64)
        + (row.transport_in_qty as f64)
        + (row.procurement_in_qty as f64)
        + row.scheduled_receipt_qty;
    let summary = if is_shortage {
        format!(
            "{} の {}（{}週）にて総需要 {:.0} に対し総供給 {:.0}（期首在庫 {:.0} + 入庫 {:.0}）となり、{:.0} 個の欠品が発生。",
            row.location,
            row.sku,
            row.week_start,
            total_dem,
            total_sup,
            row.opening_inv,
            total_sup - row.opening_inv,
            row.shortage_qty
        )
    } else {
        format!(
            "{} の {}（{}週）にて期末在庫 {:.0} が安全在庫目標 {:.0} を {:.0} 個下回っています。",
            row.location, row.sku, row.week_start, row.ending_inv, row.safety_stock_target, row.safety_stock_deficit
        )
    };
    trace.add(Factor {
        category: "local_balance",
        location: &row.location,
        target_id: &row.sku,
        week_start: &row.week_start,
        summary,
        metric_label: if is_shortage { "欠品量" } else { "安全在庫不足量" },
        metric_value: deficit_amount,
        limit_value: Some(total_dem),
    });
}

/// The week lies inside this node's production / replenishment fence.
fn check_frozen_fence(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, t: usize) {
    let Some(f_row) = ctx
        .model
        .facts_lookup
        .get(&(row.location.clone(), row.sku.clone(), row.week_start.clone()))
    else {
        return;
    };
    let p_fence = f_row.production_fence_weeks.unwrap_or(0);
    let r_fence = f_row.replenishment_fence_weeks.unwrap_or(0);
    if (row.can_produce && (t as i64) < p_fence) || ((row.can_replenish || row.can_procure) && (t as i64) < r_fence) {
        trace.primary_cause = "確定期間フェンス（Frozen Fence）による計画固定".to_string();
        trace.add(Factor {
            category: "frozen_fence",
            location: &row.location,
            target_id: &row.sku,
            week_start: &row.week_start,
            summary: format!(
                "第 {} 週（{}）は確定期間フェンス内のため、生産・補充数量の上積み変更がロックされています。",
                t + 1,
                row.week_start
            ),
            metric_label: "フェンス週数",
            metric_value: p_fence.max(r_fence) as f64,
            limit_value: None,
        });
    }
}

/// The node's own primary line is (nearly) full in the week.
fn check_own_line(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, deficit_amount: f64) {
    if !row.can_produce {
        return;
    }
    let Some(line_id) = row.line_id.as_deref() else { return };
    let Some(lu) = ctx.line_util(&row.location, line_id, &row.week_start) else { return };
    if !(lu.utilization_pct >= 90.0 || lu.is_bottleneck) {
        return;
    }
    trace.primary_cause = format!(
        "工場 {} の製造ライン {} 能力上限到達（{}週 稼働率 {:.1}%）",
        row.location, line_id, row.week_start, lu.utilization_pct
    );
    trace.add(Factor {
        category: "line_capacity_bottleneck",
        location: &row.location,
        target_id: line_id,
        week_start: &row.week_start,
        summary: format!(
            "製造ライン {} の稼働率が {:.1}%（上限到達）のため、不足分 {:.0} 個を追加生産できていません（Shadow Price: {:.2}）。",
            line_id, lu.utilization_pct, deficit_amount, lu.shadow_price
        ),
        metric_label: "ライン稼働率 (%)",
        metric_value: lu.utilization_pct,
        limit_value: Some(100.0),
    });
    push_line_capacity_action(
        &mut trace.actions,
        ctx.model,
        lu,
        LineTarget { location: &row.location, sku: &row.sku, line_id, week_start: &row.week_start },
        deficit_amount,
        "ラインの週間稼働可能時間を引き上げて生産能力ボトルネックを解消します。",
        "ラインの週間最大生産数量を引き上げてボトルネックを解消します。",
    );
}

fn inspect_incoming_route(
    ctx: &DiagnosisContext<'_>,
    trace: &mut Trace,
    row: &SkuPsiDetailRow,
    route: &TransportRouteRow,
    t: usize,
    deficit_amount: f64,
) {
    let trans_lt = route.transport_lt.unwrap_or(0).max(0) as usize;
    if t < trans_lt {
        trace.primary_cause = format!(
            "輸送リードタイム制約（{} ➔ {}: LT {}週）および期首在庫不足",
            route.from_location, route.to_location, trans_lt
        );
        trace.add(Factor {
            category: "lead_time_trap",
            location: &route.from_location,
            target_id: &route.sku,
            week_start: &row.week_start,
            summary: format!(
                "{} から {} への輸送リードタイムが {} 週あるため、{} 週の需要には計画開始前（t < 0）の出荷が必要であり、新規輸送が間に合いません（期首在庫 {:.0} 個のみで対応）。",
                route.from_location, route.to_location, trans_lt, row.week_start, row.opening_inv
            ),
            metric_label: "輸送LT (週)",
            metric_value: trans_lt as f64,
            limit_value: Some(t as f64),
        });
        push_init_inv_action(
            &mut trace.actions,
            ctx.model,
            &row.location,
            &row.sku,
            deficit_amount,
            "増やす",
            "輸送リードタイム期間内の期近需要をカバーするため、下流拠点の期首在庫（または確定入荷予定）を増強します。",
        );
        return;
    }

    let ship_t = t - trans_lt;
    let ship_w = &ctx.model.weeks[ship_t];
    trace.add(Factor {
        category: "upstream_transport",
        location: &route.from_location,
        target_id: &route.sku,
        week_start: ship_w,
        summary: format!(
            "{}（{}週）へ到着するには、上流拠点 {} から {} 週（輸送LT {}週前）に出荷が必要です。",
            row.location, row.week_start, route.from_location, ship_w, trans_lt
        ),
        metric_label: "上流出荷週の輸送入荷量",
        metric_value: row.transport_in_qty as f64,
        limit_value: None,
    });

    let Some(up_psi) = ctx
        .psi_map
        .get(&(route.from_location.clone(), route.sku.clone(), ship_w.clone()))
    else {
        return;
    };
    if let Some(line_id) = up_psi.line_id.as_deref() {
        check_upstream_line(ctx, trace, route, line_id, ship_w, deficit_amount);
    }
    inspect_upstream_bom_children(ctx, trace, &route.from_location, &route.sku, ship_w, ship_t, deficit_amount);
}

/// The upstream plant's line is (nearly) full in the ship week.
fn check_upstream_line(
    ctx: &DiagnosisContext<'_>,
    trace: &mut Trace,
    route: &TransportRouteRow,
    line_id: &str,
    ship_w: &str,
    deficit_amount: f64,
) {
    let Some(lu) = ctx.line_util(&route.from_location, line_id, ship_w) else { return };
    if !(lu.utilization_pct >= 90.0 || lu.is_bottleneck) {
        return;
    }
    trace.primary_cause = format!(
        "上流工場 {} の製造ライン {} 能力ボトルネック（{}週 稼働率 {:.1}%）",
        route.from_location, line_id, ship_w, lu.utilization_pct
    );
    trace.add(Factor {
        category: "line_capacity_bottleneck",
        location: &route.from_location,
        target_id: line_id,
        week_start: ship_w,
        summary: format!(
            "上流 {} の製造ライン {}（{}週）の稼働率が {:.1}%（使用 {:.1}h / 上限 {:.1}h、生産 {} 個 / 最大 {:.0} 個）に達し、これ以上の増産が制限されています（Shadow Price: {:.2}）。",
            route.from_location,
            line_id,
            ship_w,
            lu.utilization_pct,
            lu.used_hours,
            lu.available_hours,
            lu.used_quantity,
            lu.max_capacity_quantity,
            lu.shadow_price
        ),
        metric_label: "ライン稼働率 (%)",
        metric_value: lu.utilization_pct,
        limit_value: Some(100.0),
    });

    let extra_qty = deficit_amount.ceil();
    let hours_desc = format!(
        "{}週の不足分 {:.0} 個を追加生産できるよう、製造ライン {} の稼働時間上限（残業・休日稼働枠）を引き上げます。",
        ship_w, extra_qty, line_id
    );
    let qty_desc = format!(
        "{}週の不足分 {:.0} 個を追加生産できるよう、ライン能力上限を引き上げます。",
        ship_w, extra_qty
    );
    push_line_capacity_action(
        &mut trace.actions,
        ctx.model,
        lu,
        LineTarget { location: &route.from_location, sku: &route.sku, line_id, week_start: ship_w },
        deficit_amount,
        &hours_desc,
        &qty_desc,
    );
}

fn inspect_upstream_bom_children(
    ctx: &DiagnosisContext<'_>,
    trace: &mut Trace,
    from_location: &str,
    parent_sku: &str,
    ship_w: &str,
    ship_t: usize,
    deficit_amount: f64,
) {
    let bom_children = ctx
        .req
        .bom
        .iter()
        .filter(|b| b.target_location == from_location && b.parent_sku == parent_sku);

    for b in bom_children {
        let Some(child_psi) = ctx
            .psi_map
            .get(&(from_location.to_string(), b.child_sku.clone(), ship_w.to_string()))
        else {
            continue;
        };
        let key = (from_location.to_string(), b.child_sku.clone());
        let child_cap = ctx.model.lookups.procurement_capacity_map.get(&key).copied();
        let child_lt = ctx.model.lookups.procurement_lt_map.get(&key).copied().unwrap_or(0) as usize;

        if ship_t < child_lt && child_psi.ending_inv <= 1e-4 {
            trace.primary_cause = format!(
                "原材料 {} の調達リードタイム制約（調達LT {}週）による親品目 {} 生産制限",
                b.child_sku, child_lt, parent_sku
            );
            trace.add(Factor {
                category: "bom_material_shortage",
                location: from_location,
                target_id: &b.child_sku,
                week_start: ship_w,
                summary: format!(
                    "子品目 {}（員数 {:.1}）の調達LTが {} 週あるため {} 週の増産に必要な原材料が不足（期末在庫 {:.0}）。",
                    b.child_sku, b.quantity, child_lt, ship_w, child_psi.ending_inv
                ),
                metric_label: "原材料期末在庫",
                metric_value: child_psi.ending_inv,
                limit_value: Some(deficit_amount * b.quantity),
            });
        } else if let Some(cap) = child_cap {
            if (child_psi.order_release_qty as f64) >= cap - 1e-4 {
                trace.primary_cause = format!(
                    "原材料 {} の週間調達能力上限（{:.0} 個/週）到達による生産制限",
                    b.child_sku, cap
                );
                trace.add(Factor {
                    category: "procurement_capacity_bottleneck",
                    location: from_location,
                    target_id: &b.child_sku,
                    week_start: ship_w,
                    summary: format!(
                        "子品目 {}（員数 {:.1}）の発注量が週間調達上限 {:.0} に到達しており、親品目 {} をこれ以上生産できません。",
                        b.child_sku, b.quantity, cap, parent_sku
                    ),
                    metric_label: "週間調達量",
                    metric_value: child_psi.order_release_qty as f64,
                    limit_value: Some(cap),
                });
            }
        }
    }
}

/// The line (and SKU / week) a capacity action targets.
struct LineTarget<'a> {
    location: &'a str,
    sku: &'a str,
    line_id: &'a str,
    week_start: &'a str,
}

/// Raise line hours (hours mode) or line quantity capacity (quantity mode) by the deficit.
fn push_line_capacity_action(
    actions: &mut Vec<WhatIfAction>,
    model: &LpModel,
    lu: &LineUtilizationRow,
    target: LineTarget<'_>,
    deficit_amount: f64,
    hours_description: &str,
    qty_description: &str,
) {
    let LineTarget { location, sku, line_id, week_start } = target;
    let extra_qty = deficit_amount.ceil();
    if lu.capacity_mode == "hours" {
        let sk = (location.to_string(), sku.to_string());
        let rph = model
            .lookups
            .sku_production_rate
            .get(&sk)
            .map(|r| (r.rate_per_hour * r.yield_rate).max(1e-9))
            .unwrap_or(1.0);
        let extra_hours = (extra_qty / rph).ceil();
        actions.push(WhatIfAction {
            action_type: "increase_line_hours".to_string(),
            label: format!(
                "{} / {} の週間稼働可能時間を +{:.0}h 増強 ({:.0}h ➔ {:.0}h)",
                location,
                line_id,
                extra_hours,
                lu.available_hours,
                lu.available_hours + extra_hours
            ),
            description: hours_description.to_string(),
            target_location: location.to_string(),
            target_id: line_id.to_string(),
            week_start: Some(week_start.to_string()),
            recommended_delta: extra_hours,
            new_value: lu.available_hours + extra_hours,
        });
    } else {
        actions.push(WhatIfAction {
            action_type: "increase_line_capacity".to_string(),
            label: format!(
                "{} / {} の週間能力上限を +{:.0} 個増強 ({:.0} ➔ {:.0})",
                location,
                line_id,
                extra_qty,
                lu.max_capacity_quantity,
                lu.max_capacity_quantity + extra_qty
            ),
            description: qty_description.to_string(),
            target_location: location.to_string(),
            target_id: line_id.to_string(),
            week_start: Some(week_start.to_string()),
            recommended_delta: extra_qty,
            new_value: lu.max_capacity_quantity + extra_qty,
        });
    }
}

/// Raise the opening inventory of `(location, sku)` by the deficit.
fn push_init_inv_action(
    actions: &mut Vec<WhatIfAction>,
    model: &LpModel,
    location: &str,
    sku: &str,
    deficit_amount: f64,
    label_verb: &str,
    description: &str,
) {
    let current_init = model
        .lookups
        .init_inv_map
        .get(&(location.to_string(), sku.to_string()))
        .copied()
        .unwrap_or(0.0);
    let delta = deficit_amount.ceil();
    actions.push(WhatIfAction {
        action_type: "increase_init_inventory".to_string(),
        label: format!(
            "{} の {} 期首在庫を +{:.0} 個{} ({:.0} ➔ {:.0})",
            location, sku, delta, label_verb, current_init, current_init + delta
        ),
        description: description.to_string(),
        target_location: location.to_string(),
        target_id: sku.to_string(),
        week_start: None,
        recommended_delta: delta,
        new_value: current_init + delta,
    });
}
