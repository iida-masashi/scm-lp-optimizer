// =========================================================================
// SCREEN 1 RENDERERS
// =========================================================================
function renderSummaryScreen() {
  const psi = currentResponse.sku_psi_details || [];
  const lineUtils = currentResponse.line_utilizations || [];
  const flows = currentResponse.transport_flows || [];
  const bottlenecks = currentResponse.bottlenecks || [];

  const totalDemand = psi.reduce((s, r) => s + r.sales_demand_qty, 0);
  const totalShortage = totalUnmetDemand(psi);
  const totalSsDef = psi.reduce((s, r) => s + r.safety_stock_deficit, 0);
  const fillRate = totalDemand > 0 ? Math.max(0, ((totalDemand - totalShortage) / totalDemand) * 100) : 100.0;

  const maxUtil = lineUtils.length > 0 ? Math.max(...lineUtils.map(l => l.utilization_pct)) : 0;
  const avgUtil = lineUtils.length > 0 ? (lineUtils.reduce((s, l) => s + l.utilization_pct, 0) / lineUtils.length) : 0;
  const totalTransport = flows.reduce((s, f) => s + f.qty, 0);
  const totalOrderRelease = psi.reduce((s, r) => s + r.order_release_qty, 0);
  const totalProd = psi.reduce((s, r) => s + r.production_qty, 0);

  const hasShortage = totalShortage > 0;
  const hasMaxUtil = maxUtil >= 99.5;

  document.getElementById('summaryKpiGrid').innerHTML = `
    <div class="kpi-card">
      <div class="kpi-label">顧客販売需要 / 充足率 (Fill Rate)</div>
      <div class="kpi-val" style="color:${fillRate < 99.9 ? 'var(--danger)' : 'var(--text-main)'};">${fillRate.toFixed(1)}%</div>
      <div class="kpi-sub">総需要: ${totalDemand.toLocaleString()} 個 / 充足: ${(totalDemand - totalShortage).toLocaleString()} 個</div>
    </div>
    <div class="kpi-card ${hasShortage ? 'alert-critical' : ''}">
      <div class="kpi-label">総欠品量 (Shortage Qty)</div>
      <div class="kpi-val" style="color:${hasShortage ? 'var(--danger)' : 'var(--text-main)'};">${totalShortage.toLocaleString()} 個</div>
      <div class="kpi-sub">安全在庫目標割れ合計: ${totalSsDef.toLocaleString()} 個</div>
    </div>
    ${currentResponse.cost_summary ? `<div class="kpi-card">
      <div class="kpi-label">費用の小計（最終計画）</div>
      <div class="kpi-val">${currentResponse.cost_summary.final_plan.operating_total.toLocaleString()}</div>
      <div class="kpi-sub">ペナルティ: ${currentResponse.cost_summary.final_plan.penalty_total.toLocaleString()} / 合計: ${currentResponse.cost_summary.final_plan.total.toLocaleString()}</div>
    </div>` : ''}
    <div class="kpi-card ${hasMaxUtil ? 'alert-critical' : ''}">
      <div class="kpi-label">工場ライン最大 / 平均稼働率</div>
      <div class="kpi-val" style="color:${hasMaxUtil ? 'var(--danger)' : 'var(--text-main)'};">${maxUtil.toFixed(1)}% <span style="font-size:13px; font-weight:500; color:var(--text-muted);">/ 平均 ${avgUtil.toFixed(1)}%</span></div>
      <div class="kpi-sub">総生産入庫量: ${totalProd.toLocaleString()} 個</div>
    </div>
    <div class="kpi-card">
      <div class="kpi-label">拠点間 総輸送量 (Transport)</div>
      <div class="kpi-val">${totalTransport.toLocaleString()} 個</div>
      <div class="kpi-sub">対象輸送ルート数: ${new Set(flows.map(f => f.from_location + '->' + f.to_location + ':' + f.sku)).size} ルート</div>
    </div>
    <div class="kpi-card">
      <div class="kpi-label">外部サプライヤー 総発注量</div>
      <div class="kpi-val">${totalOrderRelease.toLocaleString()} 個</div>
      <div class="kpi-sub">調達リリース (order_release_qty) 合計</div>
    </div>
    <div class="kpi-card ${bottlenecks.length > 0 ? 'alert-critical' : ''}">
      <div class="kpi-label">能力ボトルネック週数 (Shadow Price)</div>
      <div class="kpi-val" style="color:${bottlenecks.length > 0 ? 'var(--danger)' : 'var(--text-main)'};">${bottlenecks.length} 箇所</div>
      <div class="kpi-sub">${bottlenecks.length > 0 ? '最大限界価値: ' + Math.max(...bottlenecks.map(b => Math.abs(b.marginal_value))).toFixed(1) : '能力上限の超過圧なし'}</div>
    </div>
  `;

  renderCostSection();
  renderLineUtilizationSection();
  renderTransportSection();
  renderProcurementSection();
  renderShortageSection();
  renderDetailSection();
}

function detailTable(title, heads, rows, note) {
  if (rows.length === 0) return '';
  const cls = i => heads[i][1] ? ' class="left"' : '';
  return `<h4 style="margin:14px 0 6px; font-size:12.5px;">${title}</h4>
    ${note ? `<div class="card-desc" style="margin-bottom:6px;">${note}</div>` : ''}
    <div class="table-wrap" style="max-height:320px; overflow:auto;"><table><thead><tr>${heads.map((h, i) => `<th${cls(i)}>${h[0]}</th>`).join('')}</tr></thead><tbody>
    ${rows.map(r => `<tr>${r.map((c, i) => `<td${cls(i)}>${typeof c === 'number' ? c.toLocaleString() : escapeHtml(c)}</td>`).join('')}</tr>`).join('')}
    </tbody></table></div>`;
}

// Tables that only have rows when the request uses the matching master.
function renderDetailSection() {
  const r = currentResponse;
  const req = currentRequest || {};
  const source = { production: '生産', transport: '輸送', procurement: '調達' };
  const L = 1;
  const html =
    detailTable('需要区分別の充足',
      [['拠点', L], ['品目', L], ['週', L], ['需要区分', L], ['この量を超える分'], ['需要'], ['納入'], ['未納'], ['納入を断念']],
      (r.demand_fulfillment || []).map(d => [d.location, d.sku, d.week_start, d.demand_class === 'UNCLASSIFIED' ? '区分なし' : d.demand_class,
        d.above_qty, d.demand_qty, d.delivered_qty, d.shortage_qty, d.lost_qty]),
      '繰り越す品目の「未納」は、その週末に残っている受注残です。')
    + detailTable('追加の製法による生産', [['拠点', L], ['品目', L], ['製法', L], ['ライン', L], ['完成週', L], ['数量']],
      (r.recipe_production || []).map(p => [p.location, p.sku, p.recipe_id, p.line_id || '-', p.week_start, p.qty]),
      '品目の生産量のうち、ここに無い分は標準の製法で作ります。')
    + detailTable('荷役量', [['拠点', L], ['週', L], ['入庫'], ['出庫'], ['合計'], ['能力']],
      (r.handling_loads || []).map(h => [h.location, h.week_start, h.inbound, h.outbound, Math.round((h.inbound + h.outbound) * 100) / 100,
        h.max_capacity === null || h.max_capacity === undefined ? '-' : h.max_capacity]))
    + detailTable('輸送手段の台数', [['発拠点', L], ['着拠点', L], ['出荷週', L], ['車種', L], ['台数'], ['区間の積載量'], ['この車種の積載能力'], ['固定費']],
      (r.vehicle_usage || []).map(v => [v.from_location, v.to_location, v.ship_week, v.vehicle_type || '-', v.vehicles, v.lane_load, v.capacity, v.fixed_cost]))
    + detailTable('品目の代替', [['拠点', L], ['週', L], ['需要の品目', L], ['需要の数量'], ['使った品目', L], ['使った数量']],
      (r.substitution_flows || []).map(f => [f.location, f.week_start, f.demand_sku, f.demand_qty, f.used_sku, f.used_qty]))
    + ((req.sourcing_quotas || []).length ? detailTable('供給元の配分（実績）', [['種別', L], ['拠点', L], ['品目', L], ['供給元', L], ['週', L], ['数量'], ['比率 (%)']],
      (r.sourcing_shares || []).map(s => [source[s.type] || s.type, s.location, s.sku, s.from_location || '-', s.valid_from, s.qty, s.share_pct])) : '');
  document.getElementById('detailCard').style.display = html ? '' : 'none';
  document.getElementById('detailContainer').innerHTML = html;
}

// [key of CostBreakdown, label, 'total' for sum rows]
const COST_ROWS = [
  ['production', '生産'], ['alternate_line', '代替ラインの追加費用'], ['overtime', '生産能力の拡張（残業など）'], ['setup', '段取り'], ['procurement', '調達'], ['procurement_fixed', '発注の固定費'],
  ['transport', '輸送'], ['transport_fixed', '輸送手段の固定費'], ['handling', '荷役'], ['holding', '在庫保管'], ['storage_overflow', '保管能力の超過'], ['operating_total', '費用の小計', 'total'],
  ['shortage_penalty', '欠品'], ['backlog_penalty', '受注残の繰り越し'], ['safety_stock_penalty', '安全在庫の未達'],
  ['min_usage_penalty', '最低稼働の未達'], ['excess_inventory_penalty', '最大在庫の超過'], ['quota_penalty', '供給元の配分からのずれ'],
  ['shelf_life_penalty', '有効期限切れ'], ['fixed_demand_penalty', '固定した計画の不足'],
  ['plan_stability_penalty', '計画の変更'], ['penalty_total', 'ペナルティの小計', 'total'],
  ['terminal_inventory_credit', '期末在庫の評価（控除）'], ['total', '合計', 'total']];

function renderCostSection() {
  const cs = currentResponse.cost_summary;
  document.getElementById('costCard').style.display = cs ? '' : 'none';
  if (!cs) return;
  const st = currentResponse.run_stats;
  document.getElementById('runInfo').textContent = st ?
    `${st.time_limit_reached ? '制限時間で打ち切り。計画に改善の余地があります。' : ''}`
    + (st.mip_gap === null || st.mip_gap === undefined ? '' : `最良値との差 ${(st.mip_gap * 100).toFixed(2)}% / `)
    + `変数 ${st.variables.toLocaleString()}（整数 ${st.integer_variables.toLocaleString()}）/ 制約 ${st.constraints.toLocaleString()} / 求解 ${st.solves} 回・${Math.round(st.solve_ms).toLocaleString()} ms` : '';
  const fmt = v => v.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits: 2 });
  const rows = COST_ROWS
    .filter(([k, , total]) => total || cs.final_plan[k] !== 0 || cs.solver_solution[k] !== 0)
    .map(([k, label, total]) => {
      const plan = cs.final_plan[k], lp = cs.solver_solution[k];
      const cells = [label, fmt(plan), fmt(lp), fmt(plan - lp)].map(c => total ? `<b>${c}</b>` : c);
      return `<tr><td style="text-align:left;">${cells[0]}</td><td>${cells[1]}</td><td>${cells[2]}</td><td>${cells[3]}</td></tr>`;
    }).join('');
  document.getElementById('costTableContainer').innerHTML =
    `<table><thead><tr><th style="text-align:left;">種別</th><th>最終計画</th><th>ソルバーの解</th><th>差</th></tr></thead><tbody>${rows}</tbody></table>`;
  document.getElementById('costNote').textContent =
    '単位はマスタの単価と同じです。未設定の単価は既定値で計算し、ペナルティは実際の支出ではありません。'
    + (cs.objective === 'profit' ? '利益最大化では、欠品は失った純売上を表します。' : '');
}

// Capacity used beyond, or missing to, the limits that may be missed at a cost.
function deviationTable() {
  const rows = currentResponse.capacity_deviations || [];
  if (rows.length === 0) return '';
  const label = { overtime: '能力の拡張（残業など）', storage_overflow: '保管能力の超過', min_usage_shortfall: '最低稼働の未達' };
  const unit = { hours: 'h', quantity: '個', BASE: '個' };
  return `<h4 style="margin:14px 0 6px; font-size:12.5px;">能力の拡張・超過・未達</h4>
    <table><thead><tr><th class="left">種別</th><th class="left">拠点</th><th class="left">ライン</th><th class="left">週</th><th>量</th><th>費用・ペナルティ</th></tr></thead><tbody>
    ${rows.map(r => `<tr><td class="left">${label[r.deviation_type]}</td><td class="left"><b>${r.location}</b></td>
      <td class="left">${r.line_id ? `<code>${r.line_id}</code>` : '-'}</td><td class="left">${r.week_start}</td>
      <td>${r.qty.toLocaleString()} ${unit[r.unit] || r.unit}</td><td>${r.cost.toLocaleString()}</td></tr>`).join('')}
    </tbody></table>`;
}

function renderLineUtilizationSection() {
  const lineUtils = currentResponse.line_utilizations || [];
  const chartEl = document.getElementById('lineUtilChartContainer');
  const tableEl = document.getElementById('lineUtilTableContainer');

  if (lineUtils.length === 0) {
    chartEl.innerHTML = '<div style="color:var(--text-muted); font-size:12.5px;">製造ライン定義がありません。</div>';
    tableEl.innerHTML = deviationTable();
    return;
  }

  // Group by (location, line_id)
  const groups = {};
  lineUtils.forEach(r => {
    const key = `${r.location} / ${r.line_id}`;
    if (!groups[key]) groups[key] = [];
    groups[key].push(r);
  });

  // Visual Bar Cards per Line (Monotone + Dark Red for 100% bottleneck)
  let chartHtml = '<div style="display:grid; grid-template-columns:repeat(auto-fit, minmax(420px, 1fr)); gap:12px;">';
  Object.entries(groups).forEach(([lineKey, rows]) => {
    chartHtml += `<div style="background:var(--bg-card-sub); border:1px solid var(--border); border-radius:3px; padding:12px 14px;">
      <div style="font-weight:700; font-size:12.5px; margin-bottom:10px; display:flex; justify-content:space-between;">
        <span>ライン: ${lineKey}</span>
        <span style="color:var(--text-muted); font-size:11.5px; font-weight:500;">基準: ${rows[0].capacity_mode === 'hours' ? '稼働時間 (h)' : '数量 (個)'}</span>
      </div>
      <div style="display:flex; align-items:flex-end; gap:14px; height:125px; padding-top:18px; border-bottom:1px solid var(--border);">`;
    rows.forEach(r => {
      const pct = Math.min(100, r.utilization_pct);
      const isCrit = r.is_bottleneck || r.utilization_pct >= 99.5;
      const barColor = isCrit ? '#991b1b' : (r.utilization_pct >= 80 ? '#27272a' : '#71717a');
      const textColor = isCrit ? '#991b1b' : '#18181b';
      const subText = r.capacity_mode === 'hours'
        ? `${r.used_hours}h / ${r.available_hours}h`
        : `${r.used_quantity} / ${r.max_capacity_quantity}`;
      chartHtml += `
        <div style="flex:1; display:flex; flex-direction:column; align-items:center; height:100%; justify-content:flex-end;">
          <div style="font-size:11px; font-weight:700; color:${textColor}; margin-bottom:3px;">${r.utilization_pct.toFixed(1)}%</div>
          <div style="width:100%; max-width:52px; height:${Math.max(4, pct)}%; background:${barColor}; border-radius:2px 2px 0 0; position:relative;" title="${subText} (生産: ${r.used_quantity}個)"></div>
        </div>`;
    });
    chartHtml += `</div><div style="display:flex; gap:14px; margin-top:6px;">`;
    rows.forEach(r => {
      chartHtml += `<div style="flex:1; text-align:center; font-size:11px; color:var(--text-muted);">
        <div style="font-weight:600; color:var(--text-secondary);">${r.week_start.slice(5)}</div>
        <div style="font-size:10.5px;">${r.used_quantity}個</div>
      </div>`;
    });
    chartHtml += `</div></div>`;
  });
  chartHtml += '</div>';
  chartEl.innerHTML = chartHtml;

  // Detailed Table
  let tbl = `<table>
    <thead>
      <tr>
        <th class="left">工場拠点</th>
        <th class="left">製造ライン</th>
        <th class="left">週 (week_start)</th>
        <th>稼働率 (%)</th>
        <th>使用時間 / 可能時間 (h)</th>
        <th>生産数量 / 能力上限 (個)</th>
        <th class="left">生産SKU内訳</th>
        <th class="center">状態</th>
        <th>潜在価格 (Shadow Price)</th>
      </tr>
    </thead>
    <tbody>`;
  lineUtils.forEach(r => {
    const isCrit = r.is_bottleneck || r.utilization_pct >= 99.5;
    const barColor = isCrit ? '#991b1b' : (r.utilization_pct >= 80 ? '#27272a' : '#71717a');
    const textColor = isCrit ? '#991b1b' : '#18181b';
    const badge = isCrit
      ? '<span class="badge badge-red">ボトルネック上限</span>'
      : (r.utilization_pct >= 80 ? '<span class="badge badge-amber">高負荷</span>' : '<span class="badge badge-green">適正</span>');
    const breakdownStr = (r.sku_breakdown || [])
      .map(b => `<span class="badge badge-blue" style="cursor:pointer; margin-right:4px;" onclick="jumpToSkuPsi('${r.location}','${b.sku}')">${b.sku}${b.recipe_id ? ` [製法 ${escapeHtml(b.recipe_id)}]` : ''}: ${b.production_qty}個 (${b.used_hours}h${b.setup_hours ? `、うち段取り ${b.setup_hours}h` : ''})${b.alternate ? ' 代替ライン' : ''}${b.setup_start ? ' 段取り開始' : ''}</span>`)
      .join('');
    tbl += `<tr class="${isCrit ? 'row-critical' : ''}">
      <td class="left"><b>${r.location}</b></td>
      <td class="left"><code>${r.line_id}</code></td>
      <td class="left">${r.week_start}</td>
      <td>
        <div class="util-bar-bg"><div class="util-bar-fill" style="width:${Math.min(100, r.utilization_pct)}%; background:${barColor};"></div></div>
        <b style="color:${textColor};">${r.utilization_pct.toFixed(1)}%</b>
      </td>
      <td>${r.used_hours.toFixed(1)} h / ${r.available_hours.toFixed(1)} h${r.setup_hours ? `<br><small>うち段取り ${r.setup_hours.toFixed(1)} h</small>` : ''}</td>
      <td><b>${r.used_quantity.toLocaleString()}</b> / ${r.max_capacity_quantity.toLocaleString()}</td>
      <td class="left">${breakdownStr || '-'}</td>
      <td class="center">${badge}</td>
      <td>${r.shadow_price > 0 ? `<b class="val-danger">${r.shadow_price.toFixed(2)}</b>` : '<span class="val-zero">0.00</span>'}</td>
    </tr>`;
  });
  tbl += '</tbody></table>';
  tableEl.innerHTML = tbl + deviationTable();
}

function renderTransportSection() {
  const flows = currentResponse.transport_flows || [];
  const mode = document.getElementById('transportWeekMode').value;
  const chartEl = document.getElementById('transportChartContainer');
  const tableEl = document.getElementById('transportTableContainer');

  if (flows.length === 0) {
    chartEl.innerHTML = '<div style="color:var(--text-muted); font-size:12.5px;">拠点間輸送データがありません。</div>';
    tableEl.innerHTML = '';
    return;
  }

  let tbl = `<table>
    <thead>
      <tr>
        <th class="left">発拠点 (From)</th>
        <th class="left">着拠点 (To)</th>
        <th class="left">品目 (SKU)</th>
        <th class="left">出荷週 (Ship Week)</th>
        <th class="left">到着週 (Arrival Week)</th>
        <th>輸送LT</th>
        <th>輸送数量 (個)</th>
        <th>輸送費合計</th>
      </tr>
    </thead>
    <tbody>`;
  flows.forEach(f => {
    const highlightArrival = mode === 'arrival';
    tbl += `<tr>
      <td class="left"><b>${f.from_location}</b></td>
      <td class="left"><b>${f.to_location}</b></td>
      <td class="left"><span class="badge badge-blue" style="cursor:pointer;" onclick="jumpToSkuPsi('${f.to_location}','${f.sku}')">${f.sku}</span></td>
      <td class="left" style="${!highlightArrival ? 'color:#18181b;font-weight:700;' : 'color:var(--text-secondary);'}">${f.ship_week}</td>
      <td class="left" style="${highlightArrival ? 'color:#18181b;font-weight:700;' : 'color:var(--text-secondary);'}">${f.arrival_week}</td>
      <td>${f.transport_lt} 週</td>
      <td class="${f.qty > 0 ? 'val-pos-supply' : 'val-zero'}">${f.qty.toLocaleString()}</td>
      <td>${f.total_cost.toFixed(1)}</td>
    </tr>`;
  });
  tbl += '</tbody></table>';
  tableEl.innerHTML = tbl;

  // Mini bar chart by week (Monotone)
  const weekTotals = {};
  flows.forEach(f => {
    const w = mode === 'arrival' ? f.arrival_week : f.ship_week.split(' ')[0];
    weekTotals[w] = (weekTotals[w] || 0) + f.qty;
  });
  const maxQ = Math.max(1, ...Object.values(weekTotals));
  let ch = `<div style="background:var(--bg-card-sub); border:1px solid var(--border); border-radius:3px; padding:12px;">
    <div style="font-size:11.5px; color:var(--text-muted); font-weight:600; margin-bottom:8px;">週別 拠点間輸送量合計 (${mode === 'arrival' ? '着拠点到着週ベース' : '発拠点出荷週ベース'})</div>
    <div style="display:flex; align-items:flex-end; gap:12px; height:86px;">`;
  Object.entries(weekTotals).forEach(([w, q]) => {
    const h = Math.max(4, (q / maxQ) * 100);
    ch += `<div style="flex:1; display:flex; flex-direction:column; align-items:center; height:100%; justify-content:flex-end;">
      <div style="font-size:11px; color:var(--text-main); font-weight:700;">${q}</div>
      <div style="width:100%; max-width:44px; height:${h}%; background:#3f3f46; border-radius:2px 2px 0 0;"></div>
      <div style="font-size:11px; color:var(--text-muted); margin-top:4px;">${w.slice(5)}</div>
    </div>`;
  });
  ch += `</div></div>`;
  chartEl.innerHTML = ch;
}

function renderProcurementSection() {
  const psi = (currentResponse.sku_psi_details || []).filter(
    r => r.can_procure || r.order_release_qty > 0 || r.procurement_in_qty > 0
  );
  const chartEl = document.getElementById('procurementChartContainer');
  const tableEl = document.getElementById('procurementTableContainer');

  if (psi.length === 0) {
    chartEl.innerHTML = '<div style="color:var(--text-muted); font-size:12.5px;">外部調達対象の品目がありません。</div>';
    tableEl.innerHTML = '';
    return;
  }

  const maxOrd = Math.max(1, ...psi.map(r => r.order_release_qty));
  let ch = `<div style="background:var(--bg-card-sub); border:1px solid var(--border); border-radius:3px; padding:12px;">
    <div style="font-size:11.5px; color:var(--text-muted); font-weight:600; margin-bottom:8px;">週別 サプライヤー発注リリース量 (order_release_qty)</div>
    <div style="display:flex; align-items:flex-end; gap:12px; height:86px;">`;
  psi.forEach(r => {
    const h = Math.max(4, (r.order_release_qty / maxOrd) * 100);
    ch += `<div style="flex:1; display:flex; flex-direction:column; align-items:center; height:100%; justify-content:flex-end;">
      <div style="font-size:11px; color:var(--text-main); font-weight:700;">${r.order_release_qty}</div>
      <div style="width:100%; max-width:42px; height:${h}%; background:#52525b; border-radius:2px 2px 0 0;" title="${r.location} / ${r.sku}"></div>
      <div style="font-size:10px; color:var(--text-muted); margin-top:4px;">${r.sku} (${r.week_start.slice(5)})</div>
    </div>`;
  });
  ch += `</div></div>`;
  chartEl.innerHTML = ch;

  let tbl = `<table>
    <thead>
      <tr>
        <th class="left">拠点</th>
        <th class="left">調達品目 (SKU)</th>
        <th class="left">週 (week_start)</th>
        <th>発注リリース量 (Order Release)</th>
        <th>当週調達入荷量</th>
        <th>確定入荷予定 (SR)</th>
        <th>BOM従属消費量</th>
        <th>期末在庫</th>
      </tr>
    </thead>
    <tbody>`;
  psi.forEach(r => {
    tbl += `<tr>
      <td class="left"><b>${r.location}</b></td>
      <td class="left"><span class="badge badge-purple" style="cursor:pointer;" onclick="jumpToSkuPsi('${r.location}','${r.sku}')">${r.sku}</span></td>
      <td class="left">${r.week_start}</td>
      <td class="${r.order_release_qty > 0 ? 'val-pos-supply' : 'val-zero'}">${r.order_release_qty.toLocaleString()}</td>
      <td>${r.procurement_in_qty.toLocaleString()}</td>
      <td>${r.scheduled_receipt_qty.toLocaleString()}</td>
      <td class="${r.bom_demand_qty > 0 ? 'val-neg-demand' : 'val-zero'}">${r.bom_demand_qty.toLocaleString()}</td>
      <td><b>${r.ending_inv.toLocaleString()}</b></td>
    </tr>`;
  });
  tbl += '</tbody></table>';
  tableEl.innerHTML = tbl;
}

function renderShortageSection() {
  const diags = currentResponse.root_causes || [];
  const tableEl = document.getElementById('shortageTableContainer');

  if (diags.length === 0) {
    tableEl.innerHTML = `<div style="padding:14px; color:var(--text-secondary); font-weight:600;">
      [正常] 全拠点・全SKU・全週において、販売欠品および安全在庫目標割れは 0 件です（需要充足率 100.0%）。
    </div>`;
    return;
  }

  let tbl = `<table>
    <thead>
      <tr>
        <th class="left">重要度 / 種別</th>
        <th class="left">発生拠点</th>
        <th class="left">品目 (SKU)</th>
        <th class="left">発生週</th>
        <th>欠品量 (Shortage)</th>
        <th>安全在庫不足</th>
        <th class="left">特定された上流ボトルネック・主因 (Primary Root Cause)</th>
        <th class="center">詳細・要因診断アクション</th>
      </tr>
    </thead>
    <tbody>`;
  diags.forEach(d => {
    const isShortage = d.issue_type === 'shortage';
    const badge = isShortage
      ? '<span class="badge badge-red">販売欠品</span>'
      : '<span class="badge badge-amber">安全在庫割れ</span>';
    tbl += `<tr class="${isShortage ? 'row-critical' : ''}">
      <td class="left">${badge}</td>
      <td class="left"><b>${d.location}</b></td>
      <td class="left"><code>${d.sku}</code></td>
      <td class="left">${d.week_start}</td>
      <td class="${d.shortage_qty > 0 ? 'val-danger' : 'val-zero'}">${d.shortage_qty.toLocaleString()} 個</td>
      <td style="font-weight:${d.ss_deficit_qty > 0 ? '700' : '400'};">${d.ss_deficit_qty.toLocaleString()} 個</td>
      <td class="left" style="max-width:480px; white-space:normal;"><b>${d.primary_cause}</b></td>
      <td class="center">
        <button class="btn btn-sm btn-outline" onclick="jumpToSkuPsi('${d.location}','${d.sku}')">SKU明細</button>
        <button class="btn btn-sm btn-primary" onclick="jumpToQaFor('${d.location}','${d.sku}','${d.week_start}')">要因診断</button>
      </td>
    </tr>`;
  });
  tbl += '</tbody></table>';
  tableEl.innerHTML = tbl;
}

function jumpToSkuPsi(location, sku) {
  switchTab('psi');
  document.getElementById('psiFilterLoc').value = location;
  document.getElementById('psiFilterSku').value = sku;
  document.getElementById('psiFilterStatus').value = 'all';
  renderPsiScreen();
}

function jumpToQaFor(location, sku, week) {
  switchTab('qa');
  const q = `なぜ ${location} の ${sku}（${week}週）で欠品または不足が発生するのか？上流のライン稼働率やリードタイムも含めて原因と対策を教えて`;
  askPreset(q, true);
}
