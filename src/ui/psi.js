// =========================================================================
// SCREEN 2 RENDERERS (SKU-LEVEL PSI MATRIX & CHART)
// =========================================================================
function populatePsiFilters() {
  const psi = currentResponse.sku_psi_details || [];
  const locs = Array.from(new Set(psi.map(r => r.location)));
  const skus = Array.from(new Set(psi.map(r => r.sku)));

  const locSel = document.getElementById('psiFilterLoc');
  const prevLoc = locSel.value;
  locSel.innerHTML = '<option value="ALL">すべての拠点</option>' +
    locs.map(l => `<option value="${l}">${l}</option>`).join('');
  if (locs.includes(prevLoc)) locSel.value = prevLoc;

  const skuSel = document.getElementById('psiFilterSku');
  const prevSku = skuSel.value;
  skuSel.innerHTML = '<option value="ALL">すべての品目 (SKU)</option>' +
    skus.map(s => `<option value="${s}">${s}</option>`).join('');
  if (skus.includes(prevSku)) skuSel.value = prevSku;
}

function renderPsiScreen() {
  const psi = currentResponse.sku_psi_details || [];
  const locFilter = document.getElementById('psiFilterLoc').value;
  const skuFilter = document.getElementById('psiFilterSku').value;
  const statusFilter = document.getElementById('psiFilterStatus').value;

  // Group by (location, sku)
  const groups = {};
  psi.forEach(r => {
    if (locFilter !== 'ALL' && r.location !== locFilter) return;
    if (skuFilter !== 'ALL' && r.sku !== skuFilter) return;
    const k = `${r.location}::${r.sku}`;
    if (!groups[k]) groups[k] = [];
    groups[k].push(r);
  });

  const container = document.getElementById('psiCardsContainer');
  let html = '';

  Object.entries(groups).forEach(([key, rows]) => {
    const hasShortage = rows.some(r => r.shortage_qty > 0);
    const hasSsDef = rows.some(r => r.safety_stock_deficit > 0);
    const hasExpiry = rows.some(r => (r.expired_qty || 0) > 0);
    const has = value => rows.some(r => (value(r) || 0) > 0);
    const hasBacklog = rows.some(r => (r.backlog_qty || 0) > 0);
    if (statusFilter === 'shortage' && !hasShortage) return;
    if (statusFilter === 'ss_deficit' && !hasSsDef) return;

    const first = rows[0];
    const weeks = rows.map(r => r.week_start);

    const roleBadges = [
      first.can_produce ? `<span class="badge badge-blue">製造品 (Line: ${first.line_id || 'DEFAULT'})</span>` : '',
      first.can_replenish ? `<span class="badge badge-green">拠点間補充対象</span>` : '',
      first.can_procure ? `<span class="badge badge-purple">外部サプライヤー調達品</span>` : '',
      hasShortage ? `<span class="badge badge-red">欠品発生あり</span>` : `<span class="badge badge-green">欠品ゼロ</span>`
    ].filter(Boolean).join(' ');

    // Build visual bar + inventory combo chart (Monotone + Dark Red only for shortage)
    const maxScale = Math.max(
      10,
      ...rows.map(r => Math.max(
        r.opening_inv + r.production_qty + r.transport_in_qty + r.procurement_in_qty + r.scheduled_receipt_qty,
        r.sales_demand_qty + r.bom_demand_qty + r.transport_out_qty + (r.expired_qty || 0) + r.shortage_qty,
        r.ending_inv,
        r.safety_stock_target
      ))
    );

    let comboChart = `<div style="background:var(--bg-card-sub); border:1px solid var(--border); border-radius:3px; padding:12px 14px; margin-bottom:14px;">
      <div style="display:flex; flex-wrap:wrap; justify-content:space-between; font-size:11.5px; color:var(--text-muted); margin-bottom:10px;">
        <span style="font-weight:600;">週次 PSI バランス推移（供給 / 需要 / 期末在庫 / 欠品）</span>
        <div style="display:flex; gap:14px; font-weight:600;">
          <span style="color:#18181b;">■ 入庫(生産/輸送/調達)</span>
          <span style="color:#71717a;">■ 需要(販売/BOM/出荷)</span>
          <span style="color:#a1a1aa;">■ 期末在庫</span>
          <span style="color:#991b1b;">■ 欠品量</span>
        </div>
      </div>
      <div style="display:flex; gap:16px; align-items:flex-end; height:120px; padding-top:12px; border-bottom:1px solid var(--border);">`;

    rows.forEach(r => {
      const supply = r.production_qty + r.transport_in_qty + r.procurement_in_qty + r.scheduled_receipt_qty;
      const demand = r.sales_demand_qty + r.bom_demand_qty + r.transport_out_qty;
      const hSup = Math.min(100, (supply / maxScale) * 100);
      const hDem = Math.min(100, (demand / maxScale) * 100);
      const hInv = Math.min(100, (r.ending_inv / maxScale) * 100);
      const hShort = Math.min(100, (r.shortage_qty / maxScale) * 100);

      comboChart += `<div style="flex:1; display:flex; flex-direction:column; align-items:center; height:100%; justify-content:flex-end;">
        <div style="display:flex; align-items:flex-end; gap:4px; height:100%; width:100%; justify-content:center;">
          <div style="width:15px; height:${Math.max(2, hSup)}%; background:#18181b; border-radius:2px 2px 0 0;" title="総入庫: ${supply}"></div>
          <div style="width:15px; height:${Math.max(2, hDem)}%; background:#71717a; border-radius:2px 2px 0 0;" title="総需要: ${demand}"></div>
          <div style="width:15px; height:${Math.max(2, hInv)}%; background:#d4d4d8; border:1px solid #a1a1aa; border-bottom:none; border-radius:2px 2px 0 0;" title="期末在庫: ${r.ending_inv} (安全在庫目標: ${r.safety_stock_target})"></div>
          ${r.shortage_qty > 0 ? `<div style="width:15px; height:${Math.max(6, hShort)}%; background:#991b1b; border-radius:2px 2px 0 0;" title="欠品: ${r.shortage_qty}"></div>` : ''}
        </div>
      </div>`;
    });
    comboChart += `</div><div style="display:flex; gap:16px; margin-top:6px;">`;
    rows.forEach(r => {
      comboChart += `<div style="flex:1; text-align:center; font-size:11px; color:var(--text-muted);">
        <b style="color:var(--text-secondary);">${r.week_start}</b><br/>在庫:${r.ending_inv} ${r.shortage_qty > 0 ? `<span class="val-danger">(欠品:${r.shortage_qty})</span>` : ''}
      </div>`;
    });
    comboChart += `</div></div>`;

    // Helper to render a PSI matrix row
    const sumOf = (fn) => rows.reduce((s, r) => s + fn(r), 0);
    const fmtCell = (val, cls = '') => {
      const v = Math.round(val * 100) / 100;
      if (v === 0) return `<td class="val-zero">0</td>`;
      return `<td class="${cls}">${v.toLocaleString()}</td>`;
    };

    const byRecipe = (currentResponse.recipe_production || []).filter(p => p.location === first.location && p.sku === first.sku);
    const recipeIds = [...new Set(byRecipe.map(p => p.recipe_id))];
    const recipeQty = (id, week) => byRecipe.filter(p => p.recipe_id === id && p.week_start === week).reduce((s, p) => s + p.qty, 0);

    html += `<div class="card">
      <div class="card-header">
        <div>
          <div class="card-title">拠点: <code>${first.location}</code> × 品目: <code>${first.sku}</code></div>
          <div style="margin-top:6px;">${roleBadges}</div>
        </div>
        <div>
          <button class="btn btn-sm btn-outline" onclick="jumpToQaFor('${first.location}','${first.sku}','${rows[0].week_start}')">このSKUを要因診断</button>
        </div>
      </div>
      ${comboChart}
      <div class="table-wrap">
        <table>
          <thead>
            <tr>
              <th class="left">PSI 項目 (単位: 個)</th>
              ${weeks.map(w => `<th>${w}</th>`).join('')}
              <th>期間合計 / 期末</th>
            </tr>
          </thead>
          <tbody>
            <tr>
              <td class="left"><b>1. 期首在庫 (Opening Inventory)</b></td>
              ${rows.map(r => fmtCell(r.opening_inv)).join('')}
              <td>${rows[0].opening_inv.toLocaleString()} (期首)</td>
            </tr>
            <tr>
              <td class="left">2. 生産入庫量 (Production In)</td>
              ${rows.map(r => fmtCell(r.production_qty, 'val-pos-supply')).join('')}
              <td class="val-pos-supply">${sumOf(r => r.production_qty).toLocaleString()}</td>
            </tr>
            ${recipeIds.map(id => `<tr>
              <td class="left" style="padding-left:24px; color:var(--text-muted);">└ うち製法 ${escapeHtml(id)}</td>
              ${rows.map(r => fmtCell(recipeQty(id, r.week_start))).join('')}
              <td>${sumOf(r => recipeQty(id, r.week_start)).toLocaleString()}</td>
            </tr>`).join('')}
            <tr>
              <td class="left">3. 拠点間輸送入荷 (Transport In)</td>
              ${rows.map(r => fmtCell(r.transport_in_qty, 'val-pos-supply')).join('')}
              <td class="val-pos-supply">${sumOf(r => r.transport_in_qty).toLocaleString()}</td>
            </tr>
            <tr>
              <td class="left">4. 外部調達入荷 (Procurement In)</td>
              ${rows.map(r => fmtCell(r.procurement_in_qty, 'val-pos-supply')).join('')}
              <td class="val-pos-supply">${sumOf(r => r.procurement_in_qty).toLocaleString()}</td>
            </tr>
            <tr>
              <td class="left" style="padding-left:24px; color:var(--text-muted);">└ 発注リリース量 (Order Release Qty)</td>
              ${rows.map(r => fmtCell(r.order_release_qty)).join('')}
              <td>${sumOf(r => r.order_release_qty).toLocaleString()}</td>
            </tr>
            <tr>
              <td class="left">5. 確定入荷予定 (Scheduled Receipts)</td>
              ${rows.map(r => fmtCell(r.scheduled_receipt_qty, 'val-pos-supply')).join('')}
              <td>${sumOf(r => r.scheduled_receipt_qty).toLocaleString()}</td>
            </tr>
            ${hasExpiry ? `<tr>
              <td class="left">└ 期限切れ (Expired Lots)</td>
              ${rows.map(r => fmtCell(r.expired_qty || 0, 'val-neg-demand')).join('')}
              <td class="val-neg-demand">${sumOf(r => r.expired_qty || 0).toLocaleString()}</td>
            </tr>` : ''}
            ${has(r => r.external_supply_qty) ? `<tr>
              <td class="left">└ 計画対象外の拠点からの供給 (External Supply)</td>
              ${rows.map(r => fmtCell(r.external_supply_qty || 0, 'val-pos-supply')).join('')}
              <td class="val-pos-supply">${sumOf(r => r.external_supply_qty || 0).toLocaleString()}</td>
            </tr>` : ''}
            ${has(r => r.substituted_qty) ? `<tr>
              <td class="left">└ 後継品などによる代替 (Substituted)</td>
              ${rows.map(r => fmtCell(r.substituted_qty || 0, 'val-pos-supply')).join('')}
              <td class="val-pos-supply">${sumOf(r => r.substituted_qty || 0).toLocaleString()}</td>
            </tr>` : ''}
            ${has(r => r.uncovered_fixed_qty) ? `<tr>
              <td class="left">└ 固定した計画の不足 (Uncovered Fixed)</td>
              ${rows.map(r => fmtCell(r.uncovered_fixed_qty || 0, 'val-danger')).join('')}
              <td class="val-danger">${sumOf(r => r.uncovered_fixed_qty || 0).toLocaleString()}</td>
            </tr>` : ''}
            <tr>
              <td class="left">6. 顧客販売需要 (Sales Demand)</td>
              ${rows.map(r => fmtCell(r.sales_demand_qty, 'val-neg-demand')).join('')}
              <td class="val-neg-demand">${sumOf(r => r.sales_demand_qty).toLocaleString()}</td>
            </tr>
            <tr>
              <td class="left">7. BOM従属消費 (Dependent BOM Demand)</td>
              ${rows.map(r => fmtCell(r.bom_demand_qty, 'val-neg-demand')).join('')}
              <td class="val-neg-demand">${sumOf(r => r.bom_demand_qty).toLocaleString()}</td>
            </tr>
            <tr>
              <td class="left">8. 他拠点への輸送出荷 (Transport Out)</td>
              ${rows.map(r => fmtCell(r.transport_out_qty, 'val-neg-demand')).join('')}
              <td class="val-neg-demand">${sumOf(r => r.transport_out_qty).toLocaleString()}</td>
            </tr>
            ${has(r => r.substitute_out_qty) ? `<tr>
              <td class="left">└ 他品目の需要に使用 (Used as Substitute)</td>
              ${rows.map(r => fmtCell(r.substitute_out_qty || 0, 'val-neg-demand')).join('')}
              <td class="val-neg-demand">${sumOf(r => r.substitute_out_qty || 0).toLocaleString()}</td>
            </tr>` : ''}
            <tr class="psi-row-inv">
              <td class="left"><b>9. 期末在庫 (Ending Inventory)</b></td>
              ${rows.map(r => `<td>${r.ending_inv.toLocaleString()}${r.excess_inventory_qty > 0 ? ` <span class="badge badge-amber" title="最大在庫の超過">+${r.excess_inventory_qty}</span>` : ''}${r.over_age_qty > 0 ? ` <span class="badge badge-amber" title="期限を過ぎて持っている量">期限超過 ${r.over_age_qty}</span>` : ''}</td>`).join('')}
              <td>${rows[rows.length - 1].ending_inv.toLocaleString()} (期末)</td>
            </tr>
            <tr class="psi-row-ss">
              <td class="left">10. 安全在庫目標 (Safety Stock Target)</td>
              ${rows.map(r => `<td>${r.safety_stock_target.toLocaleString()}${r.safety_stock_deficit > 0 ? ` <span class="badge badge-amber">-${r.safety_stock_deficit}</span>` : ''}</td>`).join('')}
              <td>-</td>
            </tr>
            ${hasBacklog ? `<tr class="psi-row-shortage">
              <td class="left"><b>11. 受注残 (Backlog, 週末時点)</b></td>
              ${rows.map(r => fmtCell(r.backlog_qty || 0, 'val-danger')).join('')}
              <td class="val-danger">${(rows[rows.length - 1].backlog_qty || 0).toLocaleString()} (期末)</td>
            </tr>` : `<tr class="psi-row-shortage">
              <td class="left"><b>11. 欠品量 (Shortage / Unfulfilled Demand)</b></td>
              ${rows.map(r => fmtCell(r.shortage_qty, 'val-danger')).join('')}
              <td class="val-danger">${sumOf(r => r.shortage_qty).toLocaleString()}</td>
            </tr>`}
            ${has(r => r.lost_qty) ? `<tr>
              <td class="left">└ 最大遅延を過ぎて納入を断念 (Lost)</td>
              ${rows.map(r => fmtCell(r.lost_qty || 0, 'val-danger')).join('')}
              <td class="val-danger">${sumOf(r => r.lost_qty || 0).toLocaleString()}</td>
            </tr>` : ''}
          </tbody>
        </table>
      </div>
    </div>`;
  });

  container.innerHTML = html || '<div class="card">条件に一致する拠点×SKUがありません。</div>';
}
