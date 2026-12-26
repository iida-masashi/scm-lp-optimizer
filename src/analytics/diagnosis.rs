//! Deterministic upstream root-cause tracer: explains why a shortage or safety-stock violation
//! occurred by tracing upstream across transport lead times, production lines, BOM components,
//! procurement limits and frozen fences, and proposes What-If actions.

use std::collections::HashMap;

use crate::lp_model::cost::weighted_supply_unit_costs;
use crate::lp_model::objective::{objective_coeffs, ObjectiveCoeffs};
use crate::lp_model::LpModel;
use crate::schema::{
    BomRow, CausalFactor, HandlingLoadRow, LineUtilizationRow, OptimizeRequestPayload, RootCauseDiagnostic, SkuPsiDetailRow,
    TransportRouteRow, WhatIfAction,
};

use super::logistics::handling_loads;

/// Read-only lookups shared by every diagnosis.
struct DiagnosisContext<'a> {
    psi_map: HashMap<(&'a str, &'a str, &'a str), &'a SkuPsiDetailRow>,
    line_util_map: HashMap<(&'a str, &'a str, &'a str), &'a LineUtilizationRow>,
    /// `transport_routes` by `(to_location, sku)`, and `bom` by `(target_location, parent_sku)`.
    routes: HashMap<(&'a str, &'a str), Vec<&'a TransportRouteRow>>,
    bom: HashMap<(&'a str, &'a str), Vec<&'a BomRow>>,
    week_idx_map: HashMap<&'a str, usize>,
    model: &'a LpModel,
    req: &'a OptimizeRequestPayload,
    /// Weighted objective coefficients, and the cheapest cost of supplying a unit of each pair.
    costs: ObjectiveCoeffs,
    supply: Vec<f64>,
    handling: Vec<HandlingLoadRow>,
}

impl DiagnosisContext<'_> {
    /// Utilization of a line, or `None` when line capacity does not limit the plan.
    fn line_util(&self, loc: &str, line: &str, week: &str) -> Option<&LineUtilizationRow> {
        if !self.model.production_capacity_on {
            return None;
        }
        self.line_util_map
            .get(&(loc, line, week))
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
    let costs = objective_coeffs(model, &req.config);
    let supply = weighted_supply_unit_costs(model, &costs.pairs, req.config.cost_weights);
    let mut routes: HashMap<_, Vec<_>> = HashMap::new();
    for r in &req.transport_routes {
        routes.entry((r.to_location.as_str(), r.sku.as_str())).or_default().push(r);
    }
    let mut bom: HashMap<_, Vec<_>> = HashMap::new();
    for b in &req.bom {
        bom.entry((b.target_location.as_str(), b.parent_sku.as_str())).or_default().push(b);
    }
    let ctx = DiagnosisContext {
        routes,
        bom,
        costs,
        supply,
        handling: handling_loads(model, psi_rows),
        psi_map: psi_rows
            .iter()
            .map(|r| ((r.location.as_str(), r.sku.as_str(), r.week_start.as_str()), r))
            .collect(),
        line_util_map: line_utils
            .iter()
            .map(|r| ((r.location.as_str(), r.line_id.as_str(), r.week_start.as_str()), r))
            .collect(),
        week_idx_map: model.weeks.iter().enumerate().map(|(i, w)| (w.as_str(), i)).collect(),
        model,
        req,
    };

    psi_rows
        .iter()
        .filter(|row| row.shortage_qty > 1e-4 || row.lost_qty > 1e-4 || row.safety_stock_deficit > 1e-4)
        .map(|row| diagnose_single_row(&ctx, row))
        .collect()
}

fn diagnose_single_row(ctx: &DiagnosisContext<'_>, row: &SkuPsiDetailRow) -> RootCauseDiagnostic {
    let short = row.shortage_qty + row.lost_qty;
    let is_shortage = short > 1e-4;
    let t = *ctx.week_idx_map.get(row.week_start.as_str()).unwrap_or(&0);
    let deficit_amount = if is_shortage { short } else { row.safety_stock_deficit };

    let mut trace = Trace {
        primary_cause: "複合的な供給制約".to_string(),
        factors: Vec::new(),
        actions: Vec::new(),
    };

    add_local_balance(&mut trace, row, is_shortage, deficit_amount);
    check_frozen_fence(ctx, &mut trace, row, t);

    // Case A: Node is replenished via transport routes (e.g. DC receiving from Plant)
    for route in ctx.routes.get(&(row.location.as_str(), row.sku.as_str())).into_iter().flatten() {
        inspect_incoming_route(ctx, &mut trace, row, route, t, deficit_amount);
    }

    // Case B: Node produces directly (e.g. Plant SKU has direct demand or shortage)
    check_own_lines(ctx, &mut trace, row, deficit_amount);
    check_limits(ctx, &mut trace, row, t);
    check_handling(ctx, &mut trace, row, t);
    if is_shortage {
        check_cost_choice(ctx, &mut trace, row, t, short);
    }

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
        shortage_qty: short,
        ss_deficit_qty: row.safety_stock_deficit,
        primary_cause: trace.primary_cause,
        narrative,
        factors: trace.factors,
        actions: trace.actions,
    }
}

/// Weekly limits and maximum lots that leave no room for more supply of `row`, at the node itself and at
/// the plants that ship to it.
fn check_limits(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, t: usize) {
    let m = ctx.model;
    let l = &m.limits;
    let Some(&p) = m.pair_idx_map.get(&(row.location.clone(), row.sku.clone())) else { return };
    let psi = |p: usize, t: usize| {
        let pair = &m.all_pairs[p];
        ctx.psi_map.get(&(pair.location.as_str(), pair.sku.as_str(), m.weeks[t].as_str()))
    };
    // `(what, pair, week, quantity, limit, smallest step up)`.
    let mut full: Vec<(&str, usize, usize, f64, f64, f64)> = Vec::new();
    let mut production = |p: usize, t: usize| {
        if let (Some(&max), Some(r)) = (l.production.get(&(p, t)), psi(p, t)) {
            full.push(("生産数量", p, t, r.production_qty as f64, max, m.production_lots(p, t).1 as f64));
        }
    };
    production(p, t);
    let sources: Vec<(usize, usize)> = m.edge_index.into[p]
        .iter()
        .filter_map(|&e| Some((e, m.ship_week(e, t)?)))
        .collect();
    for &(e, ship) in &sources {
        production(m.transport_edges[e].0, ship);
    }
    if let Some(te) = m.order_week(p, t) {
        if let (Some(&max), Some(r)) = (l.order.get(&(p, te)), psi(p, te)) {
            full.push(("発注数量", p, te, r.order_release_qty as f64, max, m.procurement_lots(p, te).1 as f64));
        }
    }
    if let Some(&max) = l.receipt.get(&(p, t)) {
        let receipts = (row.production_qty + row.transport_in_qty + row.procurement_in_qty) as f64 + row.scheduled_receipt_qty;
        full.push(("総入庫数量", p, t, receipts, max, 1.0));
    }
    for &(e, ship) in &sources {
        let share = |e: usize, r: &SkuPsiDetailRow| m.edge_routes[e].mult * r.transport_in_qty as f64;
        if l.free_edges.contains(&e) {
            // The split over the routes is not in the PSI rows: only a closed route is certain.
            if l.edge.get(&(e, t)) == Some(&0.0) {
                full.push(("輸送数量", p, t, 0.0, 0.0, 1.0));
            }
            continue;
        }
        if let Some(&max) = l.edge.get(&(e, t)) {
            full.push(("輸送数量", p, t, share(e, row), max, m.route_lots(e, t).1 as f64));
        }
        for s in l.shared.iter().filter(|s| s.edges.iter().any(|x| x.0 == e)) {
            let Some(cap) = s.cap[ship] else { continue };
            let load: f64 = s
                .edges
                .iter()
                .filter_map(|&(e, coeff)| {
                    let r = psi(m.transport_edges[e].1, m.arrival_week(e, ship)?)?;
                    Some(coeff * share(e, r))
                })
                .sum();
            let step = s.edges.iter().find(|x| x.0 == e).map_or(1.0, |x| x.1) * m.route_lots(e, t).1 as f64;
            full.push(("輸送能力", p, ship, load, cap, step));
        }
    }
    let before = t.checked_sub(1).and_then(|before| Some((before, m.soft.prebuild.get(&p)?, psi(p, before)?)));
    if let Some((before, limit, r)) = before.filter(|(before, limit, r)| r.ending_inv + 1.0 > limit.max[*before]) {
        let max = limit.max[before];
        trace.add(Factor {
            category: "quantity_limit",
            location: &row.location,
            target_id: &row.sku,
            week_start: &m.weeks[before],
            summary: format!(
                "{} の {}（{}週）の在庫 {:.0} が、前倒しの上限 {max:.0}（prebuild_max_weeks = {}）に達しているため、これ以上早く用意できません。",
                row.location, row.sku, m.weeks[before], r.ending_inv, limit.weeks
            ),
            metric_label: "在庫",
            metric_value: r.ending_inv,
            limit_value: Some(max),
        });
    }
    for (what, at, week, qty, limit, step) in full {
        if qty + step <= limit + 1e-6 {
            continue;
        }
        let (pair, w) = (&m.all_pairs[at], &m.weeks[week]);
        trace.primary_cause = format!("{} の {} {what}の上限（{w}週 {limit:.0}）への到達", pair.location, pair.sku);
        trace.add(Factor {
            category: "quantity_limit",
            location: &pair.location,
            target_id: &pair.sku,
            week_start: w,
            summary: format!(
                "{} の {}（{w}週）の{what}は {qty:.0} で、上限 {limit:.0}（最大ロット・数量上限・輸送能力・休業・計画変動幅）のためこれ以上増やせません。",
                pair.location, pair.sku
            ),
            metric_label: what,
            metric_value: qty,
            limit_value: Some(limit),
        });
    }
}

/// The location, or one that ships to it, cannot move more goods.
fn check_handling(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, t: usize) {
    let m = ctx.model;
    let key = (row.location.clone(), row.sku.clone());
    let Some(&p) = m.pair_idx_map.get(&key) else { return };
    // Here, and where the goods are shipped from.
    let mut places = vec![(row.location.as_str(), t)];
    for &e in &m.edge_index.into[p] {
        if let Some(ship) = m.ship_week(e, t) {
            places.push((m.all_pairs[m.transport_edges[e].0].location.as_str(), ship));
        }
    }
    for (location, week) in places {
        for h in ctx.handling.iter().filter(|h| h.location == location && h.week_start == m.weeks[week]) {
            let (Some(cap), load) = (h.max_capacity, h.inbound + h.outbound) else { continue };
            if load + 1.0 <= cap {
                continue;
            }
            trace.primary_cause = format!("{location} の荷役能力の上限（{}週 {cap:.0}）への到達", h.week_start);
            trace.add(Factor {
                category: "handling_capacity",
                location,
                target_id: &row.sku,
                week_start: &h.week_start,
                summary: format!("{location}（{}週）の入出庫量 {load:.0} が荷役能力 {cap:.0} に達しているため、これ以上動かせません。", h.week_start),
                metric_label: "入出庫量",
                metric_value: load,
                limit_value: Some(cap),
            });
        }
    }
}

/// The plan leaves demand open because supplying it costs more than the shortage.
fn check_cost_choice(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, t: usize, short: f64) {
    let m = ctx.model;
    let cfg = &ctx.req.config;
    let Some(&p) = m.pair_idx_map.get(&(row.location.clone(), row.sku.clone())) else { return };
    let supply = ctx.supply[p];
    if supply <= 0.0 {
        return;
    }
    // What is short is the cheapest part of the demand.
    let factor = m.demand_model.segments.get(&p).map_or(1.0, |s| {
        s.iter().filter(|s| s.qty[t] > 0.0).map(|s| s.factor).fold(f64::INFINITY, f64::min)
    });
    let factor = if factor.is_finite() { factor } else { 1.0 };
    let waiting = if m.backorder_pairs.contains(&p) {
        let weeks = m.demand_model.max_delay.get(&p).map_or(m.t_len - t, |&d| d.min(m.t_len - t));
        ctx.costs.backlog[p] * weeks as f64
    } else {
        0.0
    };
    let penalty = factor * (ctx.costs.shortage(m, cfg, p, t) + waiting);
    let limited = trace.factors.iter().any(|f| f.category != "local_balance" && f.category != "upstream_transport");
    let milp = crate::lp_model::discrete::is_milp(ctx.req);
    let fixed = if milp && !limited && row.lp_shortage_qty > 1e-4 {
        ctx.costs.setup[p] + cfg.cost_weights.procurement * m.fixed_order_cost.get(&p).copied().unwrap_or(0.0)
    } else {
        0.0
    };
    let needed = supply + fixed / short;
    if penalty >= needed {
        return;
    }
    let (loss, field) =
        if cfg.profit_maximization { ("売上（販売費用を引いた単価）", "price") } else { ("欠品ペナルティ", "shortage_penalty") };
    trace.primary_cause = format!("{loss} {penalty:.2} が供給コスト {needed:.2} を下回るため、欠品を選択（費用要因）");
    trace.add(Factor {
        category: "cost_tradeoff",
        location: &row.location,
        target_id: &row.sku,
        week_start: &row.week_start,
        summary: format!(
            "1個あたりの{loss}は {penalty:.2}、供給コスト（材料・生産・輸送{}）は {needed:.2} です。供給しない方が安いため、能力の空きに関係なく {short:.0} 個を欠品にしています。",
            if fixed > 0.0 { "・固定費" } else { "" }
        ),
        metric_label: "1個あたりの欠品の費用",
        metric_value: penalty,
        limit_value: Some(needed),
    });
    if cfg.profit_maximization {
        return;
    }
    let raised = (needed * 1.1).ceil();
    trace.actions.insert(
        0,
        WhatIfAction {
            action_type: "increase_shortage_penalty".to_string(),
            label: format!("{} の {} の {field} を {raised:.0} に引き上げ", row.location, row.sku),
            description: "欠品ペナルティを供給コストより高くして、能力の範囲で需要を満たす計画にします。".to_string(),
            target_location: row.location.clone(),
            target_id: row.sku.clone(),
            week_start: None,
            recommended_delta: raised - penalty,
            new_value: raised,
        },
    );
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
            deficit_amount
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
    let pair = ctx.model.pair_idx_map.get(&(row.location.clone(), row.sku.clone()));
    let Some(f_row) = pair.and_then(|&p| ctx.model.fact(p, t)) else { return };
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

/// The lines of the item's recipes.
fn check_own_lines(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, deficit_amount: f64) {
    if !row.can_produce {
        return;
    }
    let m = ctx.model;
    let mut lines: Vec<&str> = row.line_id.as_deref().into_iter().collect();
    if let Some(&p) = m.pair_idx_map.get(&(row.location.clone(), row.sku.clone())) {
        lines.extend(m.recipes_of(p).iter().filter_map(|&r| m.maker_line(r)).map(String::as_str));
    }
    let mut seen = Vec::new();
    for line in lines {
        if !seen.contains(&line) {
            seen.push(line);
            check_own_line(ctx, trace, row, line, deficit_amount);
        }
    }
}

/// The line is (nearly) full in the week.
fn check_own_line(ctx: &DiagnosisContext<'_>, trace: &mut Trace, row: &SkuPsiDetailRow, line_id: &str, deficit_amount: f64) {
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
        .get(&(route.from_location.as_str(), route.sku.as_str(), ship_w.as_str()))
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
    for b in ctx.bom.get(&(from_location, parent_sku)).into_iter().flatten() {
        let Some(child_psi) = ctx
            .psi_map
            .get(&(from_location, b.child_sku.as_str(), ship_w))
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
            .pair_idx_map
            .get(&sk)
            .zip(model.weeks.iter().position(|w| w == week_start))
            .and_then(|(&p, t)| {
                let runs_here = |&m: &usize| model.maker_line(m).is_some_and(|l| l == line_id);
                model.hours_per_unit(model.makers(p).find(runs_here).unwrap_or(p), t)
            })
            .map(|h| (1.0 / h).max(1e-9))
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
