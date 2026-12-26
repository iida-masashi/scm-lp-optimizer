// =========================================================================
// SCREEN 3 RENDERERS (NATURAL LANGUAGE Q&A & ROOT-CAUSE CHAINS)
// =========================================================================
async function askPreset(questionText, switchToQa = false) {
  if (switchToQa) switchTab('qa');
  document.getElementById('qaQuestionInput').value = questionText;
  await submitQuestion();
}

async function submitQuestion() {
  const q = document.getElementById('qaQuestionInput').value.trim();
  if (!q || !currentRequest) return;
  const ansEl = document.getElementById('qaAnswerContainer');
  ansEl.innerHTML = '<div style="color:var(--text-muted);">上流サプライチェーンの因果グラフを解析中...</div>';

  const apiKey = document.getElementById('geminiApiKeyInput').value.trim();

  try {
    const res = await fetch('/ask', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({
        question: q,
        request: currentRequest,
        response: currentResponse,
        gemini_api_key: apiKey || null
      })
    });
    const data = await res.json();
    renderWhatIfButtons(data.suggested_actions || []);
    ansEl.innerHTML = `<div style="margin-bottom:10px; display:flex; justify-content:space-between; align-items:center;">
        <span class="badge badge-blue">推論エンジン: ${data.engine}</span>
        <span style="font-size:12px; color:var(--text-muted);">質問: 「${escapeHtml(q)}」</span>
      </div>` + simpleMarkdownToHtml(data.answer_markdown || '');
  } catch (err) {
    ansEl.innerHTML = `<div class="val-danger">問い合わせエラー: ${escapeHtml(err.message)}</div>`;
  }
}

function renderWhatIfButtons(actions) {
  const el = document.getElementById('qaWhatIfContainer');
  if (!actions || actions.length === 0) {
    el.innerHTML = '';
    return;
  }
  let html = `<div style="background:var(--bg-card-sub); border:1px solid var(--border); border-left:3px solid var(--primary); border-radius:3px; padding:12px 15px;">
    <div style="font-size:12.5px; font-weight:700; color:var(--text-main); margin-bottom:8px;">
      解消シミュレーション（What-If 処方箋を適用して再最適化）
    </div>
    <div style="display:flex; flex-wrap:wrap; gap:8px;">`;
  actions.forEach((act, idx) => {
    const encoded = encodeURIComponent(JSON.stringify(act));
    html += `<button class="btn btn-sm btn-primary" onclick="applyWhatIfAction('${encoded}')" title="${escapeHtml(act.description)}">
      処方箋 ${idx + 1}: ${escapeHtml(act.label)} を適用して再計算
    </button>`;
  });
  html += `</div></div>`;
  el.innerHTML = html;
}

async function applyWhatIfAction(encodedAct) {
  const act = JSON.parse(decodeURIComponent(encodedAct));
  if (!currentRequest) return;

  if (act.action_type === 'increase_line_hours') {
    const line = (currentRequest.lines || []).find(
      l => l.location === act.target_location && l.line_id === act.target_id
    );
    if (line) {
      const oldHrs = line.available_hours_per_week || 80;
      line.available_hours_per_week = act.new_value;
      if (line.max_capacity && oldHrs > 0) {
        line.max_capacity = Math.round(line.max_capacity * (act.new_value / oldHrs));
      }
    }
  } else if (act.action_type === 'increase_line_capacity') {
    const line = (currentRequest.lines || []).find(
      l => l.location === act.target_location && l.line_id === act.target_id
    );
    if (line) {
      line.max_capacity = act.new_value;
    }
  } else if (act.action_type === 'increase_init_inventory') {
    if (!currentRequest.init_inventory) currentRequest.init_inventory = [];
    const existing = currentRequest.init_inventory.find(
      r => r.location === act.target_location && r.sku === act.target_id
    );
    if (existing) {
      existing.qty = act.new_value;
    } else {
      currentRequest.init_inventory.push({
        location: act.target_location,
        sku: act.target_id,
        qty: act.new_value
      });
    }
  } else if (act.action_type === 'increase_shortage_penalty') {
    currentRequest.item_locations = currentRequest.item_locations || [];
    let item = currentRequest.item_locations.find(r => r.location === act.target_location && r.sku === act.target_id);
    if (!item) {
      item = { location: act.target_location, sku: act.target_id };
      currentRequest.item_locations.push(item);
    }
    item.shortage_penalty = act.new_value;
  }

  document.getElementById('requestJsonArea').value = JSON.stringify(currentRequest, null, 2);
  await runOptimization();
}

function renderRootCauseChains() {
  const diags = currentResponse.root_causes || [];
  const el = document.getElementById('rootCauseChainsContainer');
  if (diags.length === 0) {
    el.innerHTML = `<div style="color:var(--text-secondary); font-weight:600; font-size:12.5px;">
      [正常] 現在の計画には欠品や安全在庫割れが存在しないため、異常因果チェーンは 0 件です。
    </div>`;
    return;
  }

  let html = '';
  diags.forEach((d, idx) => {
    const isCrit = d.issue_type === 'shortage';
    html += `<div style="background:var(--bg-card); border:1px solid var(--border); border-radius:3px; padding:14px; margin-bottom:12px;">
      <div style="display:flex; justify-content:space-between; align-items:center; margin-bottom:8px;">
        <div style="font-weight:700; font-size:13px;">
          [${isCrit ? '重大異常: 欠品' : '注意: 安全在庫割れ'}] 診断 #${idx + 1}: <code>${d.location}</code> / <code>${d.sku}</code> （${d.week_start}週）
          — ${isCrit ? `<span class="val-danger">欠品 ${d.shortage_qty} 個</span>` : `<span style="color:var(--text-secondary);">安全在庫不足 ${d.ss_deficit_qty} 個</span>`}
        </div>
        <span class="badge ${isCrit ? 'badge-red' : 'badge-amber'}">主因: ${escapeHtml(d.primary_cause)}</span>
      </div>
      <div class="causal-chain">`;
    (d.factors || []).forEach(f => {
      html += `<div class="causal-step ${isCrit ? 'crit' : 'warn'}">
        <div style="font-size:11px; color:var(--text-muted); font-weight:700;">
          Step ${f.step} [${escapeHtml(f.category)}] — 対象: ${escapeHtml(f.location)} / ${escapeHtml(f.target_id)} (${escapeHtml(f.week_start)}週)
        </div>
        <div style="margin-top:2px;">${escapeHtml(f.summary)}</div>
      </div>`;
    });
    html += `</div></div>`;
  });
  el.innerHTML = html;
}

function escapeHtml(str) {
  return String(str || '')
    .replace(/&/g, '&amp;')
    .replace(/</g, '&lt;')
    .replace(/>/g, '&gt;');
}

function simpleMarkdownToHtml(md) {
  const lines = md.split('\n');
  let html = '';
  let inTable = false;
  let tableRows = [];

  const flushTable = () => {
    if (!inTable || tableRows.length === 0) return;
    html += '<div class="table-wrap" style="margin:10px 0;"><table>';
    tableRows.forEach((row, rIdx) => {
      if (rIdx === 1 && row.every(c => /^[:\-]+$/.test(c))) return;
      const tag = rIdx === 0 ? 'th' : 'td';
      html += '<tr>' + row.map((c, cIdx) => `<${tag} class="${cIdx < 3 ? 'left' : ''}">${formatInlineMd(c)}</${tag}>`).join('') + '</tr>';
    });
    html += '</table></div>';
    inTable = false;
    tableRows = [];
  };

  lines.forEach(line => {
    const trimmed = line.trim();
    if (trimmed.startsWith('|') && trimmed.endsWith('|')) {
      inTable = true;
      const cells = trimmed.slice(1, -1).split('|').map(c => c.trim());
      tableRows.push(cells);
      return;
    } else {
      flushTable();
    }

    if (trimmed === '---') {
      html += '<hr/>';
    } else if (trimmed.startsWith('### ')) {
      html += `<h3>${formatInlineMd(trimmed.slice(4))}</h3>`;
    } else if (trimmed.startsWith('#### ')) {
      html += `<h4>${formatInlineMd(trimmed.slice(5))}</h4>`;
    } else if (trimmed.startsWith('- ') || trimmed.startsWith('  - ')) {
      const indent = line.startsWith('  -') ? 'margin-left:20px;' : '';
      html += `<div style="${indent} margin:3px 0;">• ${formatInlineMd(trimmed.slice(2))}</div>`;
    } else if (/^\d+\.\s/.test(trimmed)) {
      html += `<div style="margin:4px 0; font-weight:600;">${formatInlineMd(trimmed)}</div>`;
    } else if (trimmed.startsWith('> ')) {
      html += `<div style="background:#f4f4f5; border-left:3px solid #18181b; padding:8px 12px; margin:8px 0; border-radius:2px;">${formatInlineMd(trimmed.slice(2))}</div>`;
    } else if (trimmed.length > 0) {
      html += `<p style="margin:6px 0;">${formatInlineMd(trimmed)}</p>`;
    }
  });
  flushTable();
  return html;
}

function formatInlineMd(text) {
  return escapeHtml(text)
    .replace(/\*\*(.+?)\*\*/g, '<b>$1</b>')
    .replace(/`(.+?)`/g, '<code>$1</code>');
}
