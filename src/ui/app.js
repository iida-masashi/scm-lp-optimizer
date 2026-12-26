let EXAMPLES = {};
let currentRequest = null;
let currentResponse = null;

async function initApp() {
  try {
    const res = await fetch('/examples');
    EXAMPLES = await res.json();
    // Saved input wins over the sample scenario, so that editing cannot overwrite it unseen.
    let saved = null;
    try { saved = localStorage.getItem(STORAGE_KEY); } catch (e) { /* storage unavailable */ }
    if (saved) await loadSavedDataset();
    else await loadSelectedScenario();
  } catch (e) {
    console.error('Initialization error:', e);
  }
}

function toggleJsonDrawer() {
  document.getElementById('jsonDrawer').classList.toggle('open');
}

async function loadSelectedScenario() {
  const key = document.getElementById('scenarioSelect').value;
  if (!EXAMPLES[key]) return;
  currentRequest = JSON.parse(JSON.stringify(EXAMPLES[key]));
  syncSelectors(currentRequest);
  document.getElementById('requestJsonArea').value = JSON.stringify(currentRequest, null, 2);
  renderDataTab();
  await runOptimization();
}

function uploadJsonFile(event) {
  const file = event.target.files[0];
  if (!file) return;
  const reader = new FileReader();
  reader.onload = async (e) => {
    try {
      const parsed = JSON.parse(e.target.result);
      currentRequest = parsed;
      syncSelectors(parsed);
      document.getElementById('requestJsonArea').value = JSON.stringify(parsed, null, 2);
      saveDataset();
      renderDataTab();
      await runOptimization();
    } catch (err) {
      alert('JSONのパースに失敗しました: ' + err.message);
    }
  };
  reader.readAsText(file);
}

function downloadCurrentJson() {
  const blob = new Blob([document.getElementById('requestJsonArea').value], { type: 'application/json' });
  const a = document.createElement('a');
  a.href = URL.createObjectURL(blob);
  a.download = 'optimize_request.json';
  a.click();
}

function switchTab(tabId) {
  if (tabId === 'data') {
    try {
      currentRequest = JSON.parse(document.getElementById('requestJsonArea').value);
    } catch (err) {
      alert('入力JSONの構文エラー: ' + err.message);
      return;
    }
    renderDataTab();
  }
  ['summary', 'psi', 'qa', 'data'].forEach(id => {
    document.getElementById('screen-' + id).classList.toggle('active', id === tabId);
    document.getElementById('tabBtn-' + id).classList.toggle('active', id === tabId);
  });
}

let currentRunId = null;

// The server stops the run at the next check; the pending request then returns `cancelled`.
async function cancelOptimization() {
  if (!currentRunId) return;
  document.getElementById('solverStatusPill').textContent = '取り消し中...';
  try {
    await fetch('/runs/' + currentRunId, { method: 'DELETE' });
  } catch (err) {
    console.error(err);
  }
}

async function runOptimization() {
  const pill = document.getElementById('solverStatusPill');
  if (currentRunId) {
    alert('計算中です。終わるまで待つか、取り消してから実行してください。');
    return;
  }
  pill.textContent = 'SOLVING...';
  try {
    currentRequest = JSON.parse(document.getElementById('requestJsonArea').value);
  } catch (err) {
    alert('入力JSONの構文エラー: ' + err.message);
    pill.textContent = 'JSON ERROR';
    return;
  }

  currentRequest.config = currentRequest.config || {};
  currentRequest.config.solver = document.getElementById('solverSelect').value;
  currentRequest.config.profit_maximization = document.getElementById('objectiveSelect').value === 'profit';
  const missing = findMissingRequired(currentRequest);
  if (missing) {
    alert('必須項目が未入力です: ' + missing);
    pill.textContent = 'INPUT ERROR';
    return;
  }
  document.getElementById('requestJsonArea').value = JSON.stringify(currentRequest, null, 2);

  currentRunId = Array.from(crypto.getRandomValues(new Uint8Array(16)), b => b.toString(16).padStart(2, '0')).join('');
  document.getElementById('cancelButton').style.display = '';
  try {
    const res = await fetch('/optimize', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json', 'X-Run-Id': currentRunId },
      body: JSON.stringify(currentRequest)
    });
    const data = await res.json();
    if (data.status === 'cancelled') {
      pill.textContent = 'CANCELLED（前回の結果を表示）';
      return;
    }
    if (!res.ok || data.status === 'error') {
      pill.textContent = 'ERROR';
      alert('最適化エラー: ' + (data.error_msg || JSON.stringify(data)));
      return;
    }
    currentResponse = data;
    const cut = data.run_stats && data.run_stats.time_limit_reached;
    pill.textContent = `${cut ? 'TIME LIMIT' : 'OPTIMAL'} (${data.elapsed_ms} ms) ${currentRequest.config.profit_maximization ? '利益最大化' : 'コスト最小化'}`;
    renderAllScreens();
  } catch (err) {
    pill.textContent = 'NET ERROR';
    console.error(err);
  } finally {
    currentRunId = null;
    document.getElementById('cancelButton').style.display = 'none';
  }
}

// Unmet demand over the horizon. Lost sales count once per week; for backorder SKUs the weekly
// shortage is the open backlog (cumulative), so only the backlog still open at the end counts, plus
// the demand given up after `max_delay_weeks`.
function totalUnmetDemand(psi) {
  const groups = {};
  psi.forEach(r => {
    const k = `${r.location}::${r.sku}`;
    (groups[k] = groups[k] || []).push(r);
  });
  return Object.values(groups).reduce((s, rows) => {
    const lost = rows.reduce((a, r) => a + (r.lost_qty || 0), 0);
    const isBackorder = lost > 0 || rows.some(r => (r.backlog_qty || 0) > 0);
    if (isBackorder) return s + lost + (rows[rows.length - 1].backlog_qty || 0);
    return s + rows.reduce((a, r) => a + (r.shortage_qty || 0), 0);
  }, 0);
}

function renderAllScreens() {
  if (!currentResponse) return;
  const psi = currentResponse.sku_psi_details || [];
  const totalShortage = totalUnmetDemand(psi);
  const uniqueSkus = new Set(psi.map(r => `${r.location}::${r.sku}`)).size;
  const diagCount = (currentResponse.root_causes || []).length;

  const sb = document.getElementById('badgeShortageCount');
  sb.textContent = totalShortage > 0 ? `欠品 ${Math.round(totalShortage)}` : '欠品 0';
  sb.className = 'tab-badge' + (totalShortage > 0 ? ' danger' : '');

  document.getElementById('badgeSkuCount').textContent = `${uniqueSkus} 拠点×SKU`;
  const db = document.getElementById('badgeDiagCount');
  db.textContent = `${diagCount} 件`;
  db.className = 'tab-badge' + (totalShortage > 0 ? ' danger' : '');

  renderWarnings();
  renderSummaryScreen();
  populatePsiFilters();
  renderPsiScreen();
  renderRootCauseChains();
  askPreset('なぜ欠品が発生するのか？上流のボトルネックやリードタイムも含めて原因を教えて', false);
}
