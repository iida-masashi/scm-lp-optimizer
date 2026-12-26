// =========================================================================
// SCREEN 4: マスタ・トランザクション入力
// =========================================================================
// [key, type, flag] type: s=text n=number i=integer b=boolean, or the list of choices / flag: r=required p=profit only
const DATA_TABLES = [
  { key: 'item_locations', group: 'マスタ', label: '拠点×品目', cols: [
    ['location','s','r'], ['sku','s','r'], ['can_procure','b'], ['production_lt','i'], ['safety_lt_weeks','i'],
    ['min_production_qty','i'], ['production_lot_size','i'], ['max_production_qty','i'], ['min_procurement_qty','i'], ['purchase_lot_size','i'],
    ['weekly_procurement_capacity','n'], ['procurement_lt_weeks','i'], ['safety_stock_weeks','n'], ['safety_stock_qty','n'], ['safety_stock_penalty','n'],
    ['max_inventory_qty','n'], ['excess_inventory_penalty','n'],
    ['excess_inventory_buffer_ratio','n'], ['price','n'], ['shortage_penalty','n'], ['variable_selling_cost','n','p'], ['cost','n'],
    ['variable_cost','n','p'], ['procurement_unit_cost','n'], ['fixed_procurement_cost','n'], ['variable_manufacturing_cost','n'],
    ['terminal_inventory_value','n','p'], ['setup_cost','n'], ['setup_time_hours','n'],
    ['min_remaining_shelf_life_weeks','i'], ['backlog_penalty_per_week','n'], ['max_delay_weeks','i'],
    ['goods_receipt_days','n'], ['goods_issue_days','n'],
    ['shelf_life_weeks','i'], ['expired_stock_penalty','n'],
    ['sourcing_mode',['fixed','dynamic']], ['expired_stock',['dispose','continue']], ['lot_sizing',['enforce','ignore']],
    ['safety_stock_basis',['quantity','ratio']], ['demand_policy',['lost','backorder']], ['prebuild_max_weeks','i']] },
  { key: 'locations', group: 'マスタ', label: '拠点', cols: [
    ['location','s','r'], ['holding_cost','n'], ['holding_cost_rate','n'], ['max_storage_capacity','n'], ['storage_overflow_cost','n'], ['max_storage_overflow','n'],
    ['allocation_priority','i'], ['storage_capacity_uom','s'], ['inbound_handling_cost','n'], ['outbound_handling_cost','n'],
    ['holding_cost_basis',['ending','average']]] },
  { key: 'lines', group: 'マスタ', label: '製造ライン', cols: [
    ['location','s','r'], ['line_id','s','r'], ['max_capacity','n','r'], ['available_hours_per_week','n'],
    ['overtime_cost','n'], ['max_overtime','n'], ['min_usage','n'], ['min_usage_penalty','n'], ['setup_carryover','b'], ['setup_item','s']] },
  { key: 'bom', group: 'マスタ', label: 'BOM', cols: [
    ['target_location','s','r'], ['parent_sku','s','r'], ['child_sku','s','r'], ['quantity','n','r'], ['fixed_quantity','n'], ['line_id','s'],
    ['rate_per_hour','n'], ['yield_rate','n'], ['scrap_rate','n'], ['valid_from','s'], ['valid_to','s'], ['recipe_id','s']] },
  { key: 'recipes', group: 'マスタ', label: '追加の製法', cols: [
    ['location','s','r'], ['sku','s','r'], ['recipe_id','s','r'], ['line_id','s'], ['rate_per_hour','n'], ['yield_rate','n'],
    ['variable_manufacturing_cost','n'], ['setup_cost','n'], ['setup_time_hours','n'], ['min_production_qty','i'], ['production_lot_size','i'],
    ['max_production_qty','i'], ['valid_from','s'], ['valid_to','s'], ['usage',['auto','manual']]] },
  { key: 'transport_routes', group: 'マスタ', label: '輸送ルート', cols: [
    ['from_location','s','r'], ['to_location','s','r'], ['sku','s','r'], ['transport_lt','i'],
    ['transport_cost_per_unit','n'], ['min_shipping_qty','i'], ['shipping_lot_size','i'], ['max_shipping_qty','i'], ['quota_pct','n'],
    ['lot_sizing',['enforce','ignore']], ['usage',['auto','manual']]] },
  { key: 'line_eligibility', group: 'マスタ', label: '代替ライン', cols: [
    ['location','s','r'], ['sku','s','r'], ['line_id','s','r'], ['efficiency_rate','n'], ['usage',['auto','manual']]] },
  { key: 'uom_factors', group: 'マスタ', label: '単位換算', cols: [
    ['sku','s','r'], ['uom','s','r'], ['factor','n','r']] },
  { key: 'demand_classes', group: 'マスタ', label: '需要区分', cols: [
    ['demand_class','s','r'], ['above_qty','n'], ['priority','i'], ['shortage_penalty_factor','n']] },
  { key: 'transport_vehicles', group: 'マスタ', label: '輸送手段', cols: [
    ['from_location','s','r'], ['to_location','s','r'], ['vehicle_type','s'], ['capacity','n','r'], ['uom','s'], ['fixed_cost','n'], ['max_vehicles','i']] },
  { key: 'sourcing_quotas', group: 'マスタ', label: '供給元の配分', cols: [
    ['type','s','r'], ['location','s','r'], ['sku','s','r'], ['from_location','s'], ['share_pct','n','r'], ['valid_from','s'], ['valid_to','s'],
    ['over_penalty','n'], ['under_penalty','n']] },
  { key: 'lead_time_periods', group: 'マスタ', label: '期間別リードタイム', cols: [
    ['type','s','r'], ['location','s','r'], ['sku','s','r'], ['from_location','s'], ['valid_from','s'], ['valid_to','s'], ['lead_time_weeks','i','r']] },
  { key: 'cost_tiers', group: 'マスタ', label: '数量別の単価', cols: [
    ['type','s','r'], ['location','s','r'], ['sku','s','r'], ['from_location','s'], ['above_qty','n','r'], ['unit_cost','n','r']] },
  { key: 'substitutions', group: 'マスタ', label: '後継品', cols: [
    ['location','s'], ['from_sku','s','r'], ['to_sku','s','r'], ['valid_from','s','r'], ['ratio','n'],
    ['use_up','b'], ['use_up_until','s'], ['both_directions','b']] },
  { key: 'facts', group: 'トランザクション', label: '週次計画・需要', cols: [
    ['location','s','r'], ['sku','s','r'], ['week_start','s','r'], ['sales_qty','n'], ['unit_price','n','p'],
    ['dependent_demand_qty','n'], ['production_qty','i'], ['replenishment_qty','i'], ['order_release_qty','i'],
    ['safety_stock_weeks','n'], ['production_fence_weeks','i'], ['replenishment_fence_weeks','i'], ['is_fixed','b']] },
  { key: 'firm_recipe_production', group: 'トランザクション', label: '確定した製法別の生産', cols: [
    ['location','s','r'], ['sku','s','r'], ['recipe_id','s','r'], ['week_start','s','r'], ['qty','i','r']] },
  { key: 'init_inventory', group: 'トランザクション', label: '期首在庫', cols: [
    ['location','s','r'], ['sku','s','r'], ['qty','n','r']] },
  { key: 'init_lots', group: 'トランザクション', label: '期首ロット', cols: [
    ['location','s','r'], ['sku','s','r'], ['qty','n','r'], ['expiry_week','s']] },
  { key: 'scheduled_receipts', group: 'トランザクション', label: '入荷予定', cols: [
    ['location','s','r'], ['sku','s','r'], ['due_week','s','r'], ['qty','n','r']] },
  { key: 'capacity_overrides', group: 'トランザクション', label: '週別能力', cols: [
    ['location','s','r'], ['line_id','s','r'], ['week_start','s','r'], ['max_capacity','n','r']] },
  { key: 'quantity_limits', group: 'トランザクション', label: '数量の上下限', cols: [
    ['type','s','r'], ['location','s','r'], ['sku','s','r'], ['from_location','s'], ['week_start','s'], ['max_qty','n'], ['min_qty','n']] },
  { key: 'transport_capacities', group: 'トランザクション', label: '輸送能力', cols: [
    ['from_location','s','r'], ['to_location','s','r'], ['week_start','s'], ['max_capacity','n','r'], ['uom','s']] },
  { key: 'calendar_closures', group: 'トランザクション', label: '休業週', cols: [
    ['type','s','r'], ['location','s'], ['from_location','s'], ['to_location','s'], ['week_start','s','r']] },
  { key: 'demand_details', group: 'トランザクション', label: '需要の内訳', cols: [
    ['location','s','r'], ['sku','s','r'], ['week_start','s','r'], ['demand_class','s','r'], ['qty','n','r']] },
  { key: 'plan_change_limits', group: 'トランザクション', label: '変動幅の上限', cols: [
    ['type','s','r'], ['location','s'], ['sku','s'], ['from_week','i'], ['to_week','i'], ['max_change_qty','n'], ['max_change_pct','n']] },
  { key: 'handling_capacities', group: 'トランザクション', label: '荷役能力', cols: [
    ['location','s','r'], ['week_start','s'], ['max_capacity','n','r'], ['uom','s']] },
];
const STORAGE_KEY = 'scm-lp-optimizer.request';
const PAGE_SIZE = 200;
let dataTableKey = 'item_locations';
let dataPage = 0;

function syncSelectors(req) {
  const cfg = req.config || {};
  // Like the server: any case, and `lp` for a value it does not know.
  const solver = String(cfg.solver || '').toLowerCase();
  document.getElementById('solverSelect').value = ['lp', 'highs', 'milp'].includes(solver) ? solver : 'lp';
  document.getElementById('objectiveSelect').value = cfg.profit_maximization ? 'profit' : 'cost';
}

function readSelectors(req) {
  req.config = req.config || {};
  req.config.solver = document.getElementById('solverSelect').value;
  req.config.profit_maximization = document.getElementById('objectiveSelect').value === 'profit';
}

// Keep the JSON and the two selectors the same, whichever the user changes. Broken JSON is reported on running.
function applySelectors() {
  const area = document.getElementById('requestJsonArea');
  try {
    const req = JSON.parse(area.value);
    readSelectors(req);
    currentRequest = req;
    area.value = JSON.stringify(req, null, 2);
  } catch (e) { /* still being edited */ }
}

function syncEditedJson() {
  try {
    syncSelectors(JSON.parse(document.getElementById('requestJsonArea').value));
  } catch (e) { /* still being edited */ }
}

function renderWarnings() {
  const list = currentResponse.warnings || [];
  document.getElementById('warningsCard').style.display = list.length ? '' : 'none';
  document.getElementById('warningsTitle').textContent = `警告 ${list.length} 件`;
  document.getElementById('warningsList').innerHTML = list.map(w =>
    `<div>• [${escapeHtml(w.code)}] ${escapeHtml([w.location, w.sku, w.week].filter(Boolean).join(' / '))} ${escapeHtml(w.message)}</div>`
  ).join('');
}

function attrEscape(v) {
  return String(v === undefined || v === null ? '' : v)
    .replace(/&/g, '&amp;').replace(/"/g, '&quot;').replace(/</g, '&lt;').replace(/>/g, '&gt;');
}

function currentTable() { return DATA_TABLES.find(t => t.key === dataTableKey); }

function tableRows() {
  if (!currentRequest) currentRequest = { facts: [] };
  if (!Array.isArray(currentRequest[dataTableKey])) currentRequest[dataTableKey] = [];
  return currentRequest[dataTableKey];
}

// Returns undefined for an empty cell (the key is then omitted) and null for an invalid value.
function parseCell(type, text) {
  const v = text.trim();
  if (v === '') return undefined;
  if (type === 's') return v;
  if (Array.isArray(type)) return type.includes(v.toLowerCase()) ? v.toLowerCase() : null;
  if (type === 'b') {
    if (['true','1','yes'].includes(v.toLowerCase())) return true;
    if (['false','0','no'].includes(v.toLowerCase())) return false;
    return null;
  }
  const n = Number(v);
  if (!Number.isFinite(n) || (type === 'i' && !Number.isInteger(n))) return null;
  return n;
}

function commitData() {
  document.getElementById('requestJsonArea').value = JSON.stringify(currentRequest, null, 2);
  saveDataset();
  renderDataButtons();
}

function saveDataset() {
  const status = document.getElementById('dataSaveStatus');
  try {
    localStorage.setItem(STORAGE_KEY, document.getElementById('requestJsonArea').value);
    status.textContent = 'ブラウザに保存しました ' + new Date().toLocaleTimeString();
  } catch (e) {
    status.textContent = 'ブラウザ保存に失敗しました。JSON保存を使ってください。';
  }
}

async function loadSavedDataset() {
  let saved = null;
  try { saved = localStorage.getItem(STORAGE_KEY); } catch (e) { /* storage unavailable */ }
  if (!saved) { alert('保存データがありません。'); return; }
  currentRequest = JSON.parse(saved);
  syncSelectors(currentRequest);
  document.getElementById('requestJsonArea').value = saved;
  dataPage = 0;
  renderDataTab();
  await runOptimization();
}

function newDataset() {
  if (!confirm('画面のデータをすべて空にします（ブラウザの保存データは次の編集まで残ります）。よろしいですか？')) return;
  currentRequest = { config: (currentRequest && currentRequest.config) || {}, facts: [] };
  document.getElementById('requestJsonArea').value = JSON.stringify(currentRequest, null, 2);
  dataPage = 0;
  renderDataTab();
}

function renderDataTab() {
  renderDataButtons();
  renderDataGrid();
}

function renderDataButtons() {
  let html = '', group = '';
  DATA_TABLES.forEach(t => {
    if (t.group !== group) { group = t.group; html += `<span class="data-group">${group}:</span>`; }
    const count = ((currentRequest && currentRequest[t.key]) || []).length;
    html += `<button class="btn btn-sm btn-outline data-tbl-btn${t.key === dataTableKey ? ' active' : ''}" onclick="selectDataTable('${t.key}')">${t.label} (${count})</button>`;
  });
  document.getElementById('dataTableButtons').innerHTML = html;
}

function selectDataTable(key) {
  dataTableKey = key;
  dataPage = 0;
  document.getElementById('dataFilter').value = '';
  renderDataTab();
}

function pageData(step) {
  dataPage = Math.max(0, dataPage + step);
  renderDataGrid();
}

function renderDataGrid() {
  const table = currentTable();
  const rows = tableRows();
  const q = document.getElementById('dataFilter').value.trim().toLowerCase();
  const hits = rows.map((row, i) => i)
    .filter(i => !q || table.cols.some(c => String(rows[i][c[0]] ?? '').toLowerCase().includes(q)));
  const pages = Math.max(1, Math.ceil(hits.length / PAGE_SIZE));
  dataPage = Math.min(dataPage, pages - 1);
  document.getElementById('dataPageInfo').textContent = `${hits.length} 行 / ${dataPage + 1} / ${pages} ページ`;

  const head = table.cols.map(c => `<th>${c[0]}${c[2] === 'r' ? ' *' : ''}${c[2] === 'p' ? ' (利益)' : ''}</th>`).join('');
  const body = hits.slice(dataPage * PAGE_SIZE, (dataPage + 1) * PAGE_SIZE).map(i => {
    const cells = table.cols.map(([key, type]) => {
      const v = rows[i][key];
      if (type === 'b') {
        const sel = x => (v === x ? ' selected' : '');
        return `<td><select onchange="editDataCell(${i}, '${key}', this)"><option value=""></option><option value="true"${sel(true)}>true</option><option value="false"${sel(false)}>false</option></select></td>`;
      }
      if (Array.isArray(type)) {
        // A value from a JSON file that is not a choice stays visible.
        const all = v && !type.includes(v) ? type.concat(v) : type;
        const options = all.map(x => `<option value="${attrEscape(x)}"${v === x ? ' selected' : ''}>${attrEscape(x)}</option>`).join('');
        return `<td><select onchange="editDataCell(${i}, '${key}', this)"><option value=""></option>${options}</select></td>`;
      }
      return `<td><input type="text" value="${attrEscape(v)}" onchange="editDataCell(${i}, '${key}', this)" /></td>`;
    }).join('');
    return `<tr>${cells}<td><button class="btn btn-sm btn-outline" onclick="deleteDataRow(${i})">削除</button></td></tr>`;
  }).join('');
  document.getElementById('dataGrid').innerHTML = `<thead><tr>${head}<th></th></tr></thead><tbody>${body}</tbody>`;
}

function editDataCell(i, key, el) {
  const type = currentTable().cols.find(c => c[0] === key)[1];
  const value = parseCell(type, el.value);
  el.classList.toggle('invalid', value === null);
  if (value === null) return;
  if (value === undefined) delete tableRows()[i][key];
  else tableRows()[i][key] = value;
  commitData();
}

function addDataRow() {
  document.getElementById('dataFilter').value = '';
  const row = {};
  currentTable().cols.filter(c => c[2] === 'r' && c[1] === 's').forEach(c => { row[c[0]] = ''; });
  tableRows().push(row);
  dataPage = Math.floor((tableRows().length - 1) / PAGE_SIZE);
  commitData();
  renderDataGrid();
}

function deleteDataRow(i) {
  tableRows().splice(i, 1);
  commitData();
  renderDataGrid();
}

function findMissingRequired(req) {
  for (const table of DATA_TABLES) {
    const rows = req[table.key] || [];
    for (let i = 0; i < rows.length; i++) {
      const col = table.cols.find(c => c[2] === 'r' && (rows[i][c[0]] === undefined || rows[i][c[0]] === ''));
      if (col) return `${table.label} ${i + 1} 行目の ${col[0]}`;
    }
  }
  return null;
}

function parseCsv(text) {
  const out = [];
  let row = [], cell = '', quoted = false;
  const src = text.replace(/^﻿/, '');
  for (let i = 0; i < src.length; i++) {
    const ch = src[i];
    if (quoted) {
      if (ch === '"' && src[i + 1] === '"') { cell += '"'; i++; }
      else if (ch === '"') quoted = false;
      else cell += ch;
    } else if (ch === '"') quoted = true;
    else if (ch === ',') { row.push(cell); cell = ''; }
    else if (ch === '\n' || ch === '\r') {
      if (ch === '\r' && src[i + 1] === '\n') i++;
      row.push(cell); out.push(row); row = []; cell = '';
    } else cell += ch;
  }
  if (cell !== '' || row.length) { row.push(cell); out.push(row); }
  return out.filter(r => r.some(c => c.trim() !== ''));
}

function exportCsv() {
  const table = currentTable();
  const quote = v => {
    const s = v === undefined || v === null ? '' : String(v);
    return /[",\r\n]/.test(s) ? '"' + s.replace(/"/g, '""') + '"' : s;
  };
  const keys = table.cols.map(c => c[0]);
  const lines = [keys.join(',')].concat(tableRows().map(r => keys.map(k => quote(r[k])).join(',')));
  const a = document.createElement('a');
  a.href = URL.createObjectURL(new Blob(['﻿' + lines.join('\r\n') + '\r\n'], { type: 'text/csv' }));
  a.download = table.key + '.csv';
  a.click();
}

function importCsv(event) {
  const input = event.target;
  const file = input.files[0];
  if (!file) return;
  const table = currentTable();
  const reader = new FileReader();
  reader.onload = e => {
    input.value = '';
    const data = parseCsv(e.target.result);
    if (!data.length) { alert('CSVが空です。'); return; }
    const header = data[0].map(h => h.trim());
    const unknown = header.filter(h => !table.cols.some(c => c[0] === h));
    const lacking = table.cols.filter(c => c[2] === 'r' && !header.includes(c[0])).map(c => c[0]);
    if (unknown.length || lacking.length) {
      alert(`CSVの列が「${table.label}」と一致しません。\n不明な列: ${unknown.join(', ') || 'なし'}\n不足している必須列: ${lacking.join(', ') || 'なし'}`);
      return;
    }
    const errors = [];
    const rows = data.slice(1).map((cells, n) => {
      const row = {};
      header.forEach((key, j) => {
        const col = table.cols.find(c => c[0] === key);
        const value = parseCell(col[1], cells[j] || '');
        if (value === null) errors.push(`${n + 2} 行目 ${key}: ${cells[j]}`);
        else if (value !== undefined) row[key] = value;
      });
      return row;
    });
    if (errors.length) { alert('読み込めない値があるため中止しました:\n' + errors.slice(0, 5).join('\n')); return; }
    if (tableRows().length && !confirm(`「${table.label}」の ${tableRows().length} 行を ${rows.length} 行で置き換えます。よろしいですか？`)) return;
    currentRequest[table.key] = rows;
    dataPage = 0;
    commitData();
    renderDataGrid();
  };
  reader.readAsText(file, 'utf-8');
}

window.addEventListener('DOMContentLoaded', initApp);
