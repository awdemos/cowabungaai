(function () {
  'use strict';

  const KOKORO_VOICES = [
    'af_heart', 'af_alloy', 'af_aoede', 'af_bella', 'af_jessica', 'af_kore', 'af_nicole',
    'af_nova', 'af_river', 'af_sarah', 'af_sky', 'am_adam', 'am_echo', 'am_eric',
    'am_fenrir', 'am_liam', 'am_michael', 'am_onyx', 'am_puck', 'bf_alice', 'bf_emma',
    'bf_isabella', 'bf_lily', 'bm_daniel', 'bm_fable', 'bm_george', 'bm_lewis',
  ];

  const STATIC_ACTIONS = [
    { id: 'new-chat', label: 'New chat', shortcut: '' },
    { id: 'zen', label: 'Toggle Zen mode', shortcut: 'Alt+Z' },
    { id: 'incognito', label: 'Toggle incognito', shortcut: '' },
    { id: 'prefs', label: 'Open preferences', shortcut: '' },
    { id: 'personas', label: 'Personas', shortcut: '' },
    { id: 'compare', label: 'Compare variants', shortcut: '' },
    { id: 'arena', label: 'Model arena', shortcut: '' },
    { id: 'council', label: 'Council mode', shortcut: '' },
    { id: 'mcp', label: 'MCP servers', shortcut: '/mcp' },
    { id: 'openapi', label: 'API tools (OpenAPI)', shortcut: '/openapi' },
    { id: 'schedules', label: 'Schedules', shortcut: '/schedules' },
    { id: 'admin', label: 'Admin dashboard', shortcut: '/admin' },
    { id: 'eval', label: 'Eval harness', shortcut: '/eval' },
    { id: 'backup', label: 'Backup & export', shortcut: '/backup' },
    { id: 'compact', label: 'Compact chat (summarize older messages)', shortcut: '/compact' },
    { id: 'export-md', label: 'Export Markdown with branches', shortcut: '' },
    { id: 'shortcuts', label: 'Keyboard shortcuts', shortcut: '?' },
    { id: 'theme', label: 'Toggle theme (dark, light, contrast)', shortcut: '' },
    { id: 'code-interp', label: 'Toggle code interpreter for this chat', shortcut: '' },
    { id: 'routing', label: 'Model routing & failover rules', shortcut: '/routing' },
    { id: 'prompt-editor', label: 'Prompt editor', shortcut: 'Alt+P' },
    { id: 'sync-chats', label: 'Sync chats now', shortcut: '' },
  ];

  function esc(value) {
    return String(value == null ? '' : value).replace(/[&<>"']/g, (ch) => ({
      '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
    })[ch]);
  }

  function round3(n) {
    return Math.round((Number(n) || 0) * 1000) / 1000;
  }

  function round1(n) {
    return Math.round((Number(n) || 0) * 10) / 10;
  }

  function parseArgsString(input) {
    const s = String(input == null ? '' : input).trim();
    if (!s) return [];
    if (s.startsWith('[')) {
      try {
        const parsed = JSON.parse(s);
        if (Array.isArray(parsed)) return parsed.map((v) => String(v));
      } catch {}
    }
    const out = [];
    let cur = '';
    let started = false;
    let quote = null;
    for (let i = 0; i < s.length; i += 1) {
      const ch = s[i];
      if (quote === "'") {
        if (ch === "'") quote = null;
        else cur += ch;
        continue;
      }
      if (quote === '"') {
        if (ch === '\\' && (s[i + 1] === '"' || s[i + 1] === '\\')) {
          cur += s[i + 1];
          i += 1;
        } else if (ch === '"') quote = null;
        else cur += ch;
        continue;
      }
      if (ch === "'" || ch === '"') { quote = ch; started = true; continue; }
      if (ch === '\\' && i + 1 < s.length) { cur += s[i + 1]; started = true; i += 1; continue; }
      if (/\s/.test(ch)) {
        if (started || cur) out.push(cur);
        cur = '';
        started = false;
      } else {
        cur += ch;
        started = true;
      }
    }
    if (started || cur) out.push(cur);
    return out;
  }

  function parseEnvLines(text) {
    const out = {};
    const lines = String(text == null ? '' : text).split(/\r?\n/);
    for (const line of lines) {
      const t = line.trim();
      if (!t || t.startsWith('#')) continue;
      const eq = t.indexOf('=');
      if (eq <= 0) continue;
      const key = t.slice(0, eq).trim();
      if (!/^[A-Za-z_][A-Za-z0-9_]{0,63}$/.test(key)) continue;
      out[key] = t.slice(eq + 1).slice(0, 1000);
    }
    return out;
  }

  function parseHeadersObject(text) {
    const s = String(text == null ? '' : text).trim();
    if (!s) return { ok: true, value: {}, error: '' };
    let parsed;
    try { parsed = JSON.parse(s); } catch (e) { return { ok: false, value: {}, error: 'Headers must be valid JSON: ' + e.message }; }
    if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return { ok: false, value: {}, error: 'Headers must be a JSON object of string values' };
    const keys = Object.keys(parsed);
    if (keys.length > 20) return { ok: false, value: {}, error: 'Maximum 20 header entries allowed' };
    const out = {};
    for (const k of keys) {
      if (typeof parsed[k] !== 'string') return { ok: false, value: {}, error: 'Header ' + k + ' value must be a string' };
      if (!/^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/.test(k)) return { ok: false, value: {}, error: 'Invalid header name: ' + k };
      if (/[\r\n]/.test(parsed[k])) return { ok: false, value: {}, error: 'Header value for ' + k + ' contains a newline' };
      out[k] = parsed[k];
    }
    return { ok: true, value: out, error: '' };
  }

  function buildPaletteItems(input = {}) {
    const opts = input && typeof input === 'object' ? input : {};
    const items = [];
    const threads = Array.isArray(opts.threads) ? opts.threads : [];
    for (const t of threads.slice(0, 200)) {
      if (!t || typeof t !== 'object' || !t.id) continue;
      items.push({ label: String(t.title || 'Untitled chat'), kind: 'Chat', hint: 'Switch chat', data: { id: t.id } });
    }
    const models = Array.isArray(opts.models) ? opts.models : [];
    for (const m of models) {
      const id = typeof m === 'string' ? m : (m && m.id ? String(m.id) : '');
      if (!id) continue;
      items.push({ label: id, kind: 'Model', hint: 'Switch model', data: { model: id } });
    }
    const presets = opts.paramPresets !== undefined ? opts.paramPresets : opts.presets;
    if (Array.isArray(presets)) {
      for (const p of presets) {
        if (typeof p === 'string' && p.trim()) items.push({ label: p.trim(), kind: 'Preset', hint: 'Parameters', data: { name: p.trim() } });
        else if (p && typeof p === 'object') {
          const name = String(p.name || p.label || p.id || '').trim();
          if (!name) continue;
          items.push({ label: name, kind: 'Preset', hint: 'Parameters', data: { name, id: p.id ? String(p.id) : '' } });
        }
      }
    } else if (presets && typeof presets === 'object') {
      for (const key of Object.keys(presets)) {
        const val = presets[key];
        if (val && typeof val === 'object' || typeof val === 'number') {
          items.push({ label: key, kind: 'Preset', hint: 'Parameters', data: { name: key, id: val && val.id ? String(val.id) : '' } });
        }
      }
    }
    const prompts = opts.prompts;
    const addPrompt = (name, template) => {
      const n = String(name || '').trim();
      if (!n) return;
      items.push({ label: n, kind: 'Prompt', hint: 'Insert prompt', data: { name: n, template: String(template || '') } });
    };
    if (Array.isArray(prompts)) {
      for (const p of prompts) {
        if (typeof p === 'string') addPrompt(p, p);
        else if (p && typeof p === 'object') addPrompt(p.name || p.id, p.template || '');
      }
    } else if (prompts && typeof prompts === 'object') {
      for (const key of Object.keys(prompts)) {
        const val = prompts[key];
        if (typeof val === 'string') addPrompt(key, val);
        else if (val && typeof val === 'object') addPrompt(val.name || key, val.template || '');
      }
    }
    const actions = Array.isArray(opts.actions) ? opts.actions : STATIC_ACTIONS;
    if (opts.includeActions !== false) {
      for (const a of actions) {
        if (!a || !a.label) continue;
        items.push({ label: String(a.label), kind: 'Action', hint: a.shortcut || '', data: { actionId: a.id || a.actionId || '' } });
      }
    }
    return items;
  }

  const SAMPLE_EVAL_ITEMS = [
    { prompt: 'What is 12 * 13? Reply with the number.', mustInclude: ['156'] },
    { prompt: 'Give one word for the capital of France.', keywords: ['Paris'], mustExclude: ['London'] },
  ];

  function parseEvalItems(input) {
    let arr = input;
    if (typeof input === 'string') {
      const s = input.trim();
      if (!s) return { ok: false, items: [], errors: ['Items must be a non-empty JSON array'], error: 'Items must be a non-empty JSON array' };
      try { arr = JSON.parse(s); } catch (e) {
        const msg = 'Invalid JSON: ' + e.message;
        return { ok: false, items: [], errors: [msg], error: msg };
      }
    }
    if (!Array.isArray(arr) || !arr.length) {
      const msg = 'Items must be a non-empty JSON array of objects';
      return { ok: false, items: [], errors: [msg], error: msg };
    }
    if (arr.length > 50) {
      const msg = 'Maximum 50 items allowed per suite';
      return { ok: false, items: [], errors: [msg], error: msg };
    }
    const strArr = (v, fieldName, idx) => {
      if (v === undefined) return undefined;
      if (!Array.isArray(v) || v.some((x) => typeof x !== 'string')) {
        throw new Error('Item ' + (idx + 1) + ': ' + fieldName + ' must be an array of strings');
      }
      const clean = v.map((x) => x.trim()).filter(Boolean).slice(0, 30);
      return clean.length ? clean : undefined;
    };
    const items = [];
    for (let i = 0; i < arr.length; i += 1) {
      const raw = arr[i];
      if (!raw || typeof raw !== 'object' || Array.isArray(raw) || typeof raw.prompt !== 'string' || !raw.prompt.trim()) {
        const msg = 'Item ' + (i + 1) + ' must be an object with a non-empty string prompt';
        return { ok: false, items: [], errors: [msg], error: msg };
      }
      try {
        const clean = { prompt: raw.prompt.trim().slice(0, 20000) };
        const mi = strArr(raw.mustInclude, 'mustInclude', i);
        const me = strArr(raw.mustExclude, 'mustExclude', i);
        const kw = strArr(raw.keywords, 'keywords', i);
        if (mi) clean.mustInclude = mi;
        if (me) clean.mustExclude = me;
        if (kw) clean.keywords = kw;
        if (raw.reference !== undefined) {
          if (typeof raw.reference !== 'string') {
            const msg = 'Item ' + (i + 1) + ': reference must be a string';
            return { ok: false, items: [], errors: [msg], error: msg };
          }
          if (raw.reference.trim()) clean.reference = raw.reference.trim().slice(0, 20000);
        }
        items.push(clean);
      } catch (e) {
        const msg = String(e.message || e);
        return { ok: false, items: [], errors: [msg], error: msg };
      }
    }
    return { ok: true, items, errors: [] };
  }

  function formatEvalSuiteText(items) {
    try { return JSON.stringify(Array.isArray(items) ? items : [], null, 2); } catch { return '[]'; }
  }

  function compareEvalRuns(runA, runB) {
    const a = runA && typeof runA === 'object' ? runA : {};
    const b = runB && typeof runB === 'object' ? runB : {};
    const numOr = (v) => (typeof v === 'number' && Number.isFinite(v) ? v : 0);
    const mapA = new Map();
    const mapB = new Map();
    for (const r of (Array.isArray(a.results) ? a.results : [])) {
      if (r && typeof r.prompt === 'string' && !mapA.has(r.prompt)) mapA.set(r.prompt, r);
    }
    for (const r of (Array.isArray(b.results) ? b.results : [])) {
      if (r && typeof r.prompt === 'string' && !mapB.has(r.prompt)) mapB.set(r.prompt, r);
    }
    const seen = new Set();
    const prompts = [];
    for (const p of mapA.keys()) { if (!seen.has(p)) { seen.add(p); prompts.push(p); } }
    for (const p of mapB.keys()) { if (!seen.has(p)) { seen.add(p); prompts.push(p); } }
    const rows = prompts.map((prompt) => {
      const ra = mapA.get(prompt);
      const rb = mapB.get(prompt);
      const hasA = !!ra && typeof ra.score === 'number';
      const hasB = !!rb && typeof rb.score === 'number';
      const scoreA = hasA ? round3(ra.score) : null;
      const scoreB = hasB ? round3(rb.score) : null;
      const delta = hasA && hasB ? round3(rb.score - ra.score) : null;
      return { prompt, scoreA, scoreB, delta };
    });
    return {
      avgScoreDelta: round3(numOr(b.avgScore) - numOr(a.avgScore)),
      passRateDelta: round1(numOr(b.passRate) - numOr(a.passRate)),
      avgTokPerSecDelta: round1(numOr(b.avgTokPerSec) - numOr(a.avgTokPerSec)),
      rows,
    };
  }

  function formatCostUsd(n) {
    if (n === null || n === undefined || n === '') return '-';
    const v = Number(n);
    if (!Number.isFinite(v)) return '-';
    return '$' + v.toFixed(4);
  }

  function formatMs(n) {
    if (n === null || n === undefined || n === '') return '-';
    const v = Number(n);
    if (!Number.isFinite(v)) return '-';
    return Number.isInteger(v) ? String(v) : v.toFixed(1);
  }

  function circuitBadgeClass(state) {
    const s = String(state == null ? '' : state).trim().toLowerCase();
    if (s === 'open') return 'circuit-badge circuit-open';
    if (s === 'closed') return 'circuit-badge circuit-closed';
    if (s === 'half_open' || s === 'half-open') return 'circuit-badge circuit-half-open';
    return 'circuit-badge circuit-unknown';
  }

  function itemPassedFlag(r) {
    if (!r || typeof r !== 'object') return false;
    if (r.passed !== undefined) return r.passed === true;
    return (Number(r.score) || 0) >= 0.6;
  }

  function evalGateVerdict(run, options) {
    const r = run && typeof run === 'object' ? run : {};
    const opts = options && typeof options === 'object' ? options : {};
    const minPassRate = typeof opts.minPassRate === 'number' && Number.isFinite(opts.minPassRate) ? opts.minPassRate : 0.8;
    const maxRegressions = typeof opts.maxRegressions === 'number' && Number.isFinite(opts.maxRegressions) ? opts.maxRegressions : 0;
    const results = Array.isArray(r.results) ? r.results : [];
    let pr = 0;
    if (typeof r.passRate === 'number' && Number.isFinite(r.passRate)) {
      pr = r.passRate / 100;
    } else if (typeof r.passRateFraction === 'number' && Number.isFinite(r.passRateFraction)) {
      pr = r.passRateFraction;
    } else if (results.length) {
      pr = results.filter(itemPassedFlag).length / results.length;
    }
    pr = Math.max(0, Math.min(1, pr));

    let regressions = 0;
    const base = opts.baseline && typeof opts.baseline === 'object' ? opts.baseline : null;
    if (base && Array.isArray(base.results)) {
      const curByPrompt = new Map();
      for (const row of results) {
        if (row && typeof row.prompt === 'string' && !curByPrompt.has(row.prompt)) curByPrompt.set(row.prompt, row);
      }
      for (const b of base.results) {
        if (!b || typeof b.prompt !== 'string' || !itemPassedFlag(b)) continue;
        const cur = curByPrompt.get(b.prompt);
        if (!cur || !itemPassedFlag(cur)) regressions += 1;
      }
    }

    const passRateRounded = Math.round(pr * 10000) / 10000;
    const reasons = [];
    if (pr + 1e-9 < minPassRate) {
      reasons.push('Pass rate ' + (pr * 100).toFixed(1) + '% below minimum ' + (minPassRate * 100).toFixed(1) + '%');
    }
    if (regressions > maxRegressions) {
      reasons.push(regressions + ' regressions above allowed maximum ' + maxRegressions);
    }
    return { pass: reasons.length === 0, passRate: passRateRounded, regressions, reasons };
  }

  function summarizeObservability(data) {
    const d = data && typeof data === 'object' ? data : {};
    const s = d.summary && typeof d.summary === 'object' ? d.summary : {};
    const num = (v, def) => (typeof v === 'number' && Number.isFinite(v) ? v : def);
    const objArr = (v) => (Array.isArray(v) ? v.filter((x) => x && typeof x === 'object') : []);
    const routingModels = d.routing && d.routing.models && typeof d.routing.models === 'object' && !Array.isArray(d.routing.models)
      ? d.routing.models
      : {};
    return {
      summary: {
        requests: num(s.requests, 0),
        errors: num(s.errors, 0),
        errorRate: num(s.errorRate, 0),
        avgTtftMs: s.avgTtftMs == null ? null : num(s.avgTtftMs, null),
        p50TtftMs: s.p50TtftMs == null ? null : num(s.p50TtftMs, null),
        p95TtftMs: s.p95TtftMs == null ? null : num(s.p95TtftMs, null),
        avgTotalMs: s.avgTotalMs == null ? null : num(s.avgTotalMs, null),
        avgTokensPerSec: s.avgTokensPerSec == null ? null : num(s.avgTokensPerSec, null),
        totalTokens: num(s.totalTokens, 0),
        totalCostUsd: num(s.totalCostUsd, 0),
      },
      byModel: objArr(d.byModel),
      byKey: objArr(d.byKey),
      recentRequests: objArr(d.recentRequests),
      routingModels,
      activeRuns: num(d.activeRuns, 0),
      otlpEnabled: d.otlpEnabled === true,
    };
  }

  globalThis.Pack3AdminPure = {
    parseArgsString,
    parseEnvLines,
    parseHeadersObject,
    buildPaletteItems,
    formatEvalSuiteText,
    parseEvalItems,
    compareEvalRuns,
    esc,
    evalGateVerdict,
    formatCostUsd,
    formatMs,
    circuitBadgeClass,
    summarizeObservability,
    KOKORO_VOICES: KOKORO_VOICES.slice(),
  };

  const ROUTING_RULES_KEY = 'cowabunga:routing-rules:v1';
  let routingRulesCache = null;

  function readLocalStorageJsonSafe(key, fallback) {
    try {
      if (typeof globalThis.localStorage === 'undefined') return fallback;
      const raw = globalThis.localStorage.getItem(key);
      if (!raw) return fallback;
      const parsed = JSON.parse(raw);
      return parsed;
    } catch {
      return fallback;
    }
  }

  function writeLocalStorageJsonSafe(key, value) {
    try {
      if (typeof globalThis.localStorage !== 'undefined') globalThis.localStorage.setItem(key, JSON.stringify(value));
    } catch { /* storage full or unavailable */ }
  }

  function readRoutingRules() {
    if (Array.isArray(routingRulesCache)) return routingRulesCache;
    const local = readLocalStorageJsonSafe(ROUTING_RULES_KEY, []);
    routingRulesCache = Array.isArray(local) ? local.filter((r) => r && typeof r === 'object') : [];
    return routingRulesCache;
  }

  function saveRoutingRulesLocal(rules) {
    routingRulesCache = Array.isArray(rules) ? rules.slice(0, 200) : [];
    writeLocalStorageJsonSafe(ROUTING_RULES_KEY, routingRulesCache);
  }

  function prefsForRouting() {
    try {
      const direct = globalThis.CowabungaCore;
      if (direct && typeof direct.getPrefs === 'function') return direct.getPrefs() || {};
    } catch { /* ignore */ }
    try {
      if (typeof getPrefsSafe === 'function') return getPrefsSafe() || {};
    } catch { /* fall back */ }
    return {};
  }

  function defaultTextFallbackModels(primaryModel) {
    try {
      const c = globalThis.CowabungaCore || core();
      const objs = c && c.getModelObjects ? c.getModelObjects() : [];
      if (Array.isArray(objs) && objs.length) {
        return objs
          .map((m) => m && (m.id || m.name))
          .filter((id) => typeof id === 'string' && id && id !== primaryModel)
          .filter((id) => !/vl|vision/i.test(id) || /vl|vision/i.test(String(primaryModel)))
          .slice(0, 2);
      }
      const ids = c && c.getModels ? c.getModels() : [];
      if (Array.isArray(ids)) return ids.filter((id) => id && id !== primaryModel).slice(0, 2);
    } catch { /* ignore */ }
    return [];
  }

  function getFallbackModelsList(primaryModel) {
    const prefs = prefsForRouting();
    if (Array.isArray(prefs.fallbackModels)) return prefs.fallbackModels.slice(0, 3);
    return defaultTextFallbackModels(primaryModel);
  }

  function pickRoutedModelPure(prompt, thread, currentModel, rules, routingEnabled) {
    if (routingEnabled === false || (thread && thread.routingEnabled === false)) return currentModel;
    const activeRules = (Array.isArray(rules) ? rules : []).filter((r) => r && r.enabled !== false);
    if (!activeRules.length) return currentModel;
    try {
      const pl = globalThis.Pack3Logic;
      if (pl && typeof pl.matchRoutingRule === 'function') {
        const target = pl.matchRoutingRule(activeRules, {
          text: String(prompt || ''),
          tags: thread && Array.isArray(thread.tags) ? thread.tags : [],
          model: currentModel,
        });
        if (typeof target === 'string' && target.trim()) return target.trim();
      }
    } catch { /* fall through to local matcher */ }
    const text = String(prompt || '').toLowerCase();
    const tags = (thread && Array.isArray(thread.tags) ? thread.tags : []).map((t) => String(t).toLowerCase());
    for (const r of activeRules) {
      if (typeof r.targetModel !== 'string' || !r.targetModel.trim()) continue;
      const kws = (Array.isArray(r.keywords) ? r.keywords : String(r.keywords || '').split(',')).map((k) => String(k).trim().toLowerCase()).filter(Boolean);
      const rtags = (Array.isArray(r.tags) ? r.tags : []).map((t) => String(t).toLowerCase());
      if ((kws.length && kws.some((k) => text.includes(k))) || (rtags.length && rtags.some((t) => tags.includes(t)))) {
        return r.targetModel.trim();
      }
    }
    return currentModel;
  }

  const Pack3Routing = {
    pickModel(prompt, thread, currentModel) {
      const prefs = prefsForRouting();
      return pickRoutedModelPure(prompt, thread, currentModel, readRoutingRules(), prefs.routingEnabled !== false);
    },
    fallbacks(primaryModel, thread) {
      const prefs = prefsForRouting();
      if (prefs.fallbackEnabled === false || (thread && thread.fallbackEnabled === false)) return [];
      const list = thread && Array.isArray(thread.fallbackModels) && thread.fallbackModels.length ? thread.fallbackModels : getFallbackModelsList(primaryModel);
      const chain = [];
      for (const m of list) {
        if (typeof m === 'string' && m.trim() && m !== primaryModel && !chain.includes(m)) chain.push(m.trim());
        if (chain.length >= 3) break;
      }
      return chain;
    },
    rules() {
      return readRoutingRules();
    },
    async refreshFromServer() {
      try {
        const j = await apiFetch('/ui-api/kv/routing_rule', 'GET');
        if (Array.isArray(j.items)) {
          saveRoutingRulesLocal(j.items.filter((x) => x && typeof x === 'object'));
          renderRoutingRulesList();
        }
      } catch { /* keep local rules */ }
      return readRoutingRules();
    },
  };

  function renderRoutingRulesList() {
    if (typeof document === 'undefined') return;
    const list = byId('routing-rules-list');
    if (!list) return;
    list.textContent = '';
    const rules = readRoutingRules();
    if (!rules.length) {
      list.appendChild(el('p', 'modal-sub', 'No routing rules yet. Add a rule below (for example keywords "code, python" to a coding model).'));
      return;
    }
    for (const rule of rules) {
      const cb = el('input', 'rr-enabled');
      cb.type = 'checkbox';
      cb.checked = rule.enabled !== false;
      cb.addEventListener('change', async () => {
        const next = readRoutingRules().map((r) => (r.id === rule.id ? { ...r, enabled: cb.checked } : r));
        saveRoutingRulesLocal(next);
        try { await apiFetch('/ui-api/kv/routing_rule/' + encodeURIComponent(rule.id), 'PUT', { ...rule, enabled: cb.checked }); } catch { /* local updated */ }
      });
      const delBtn = makeBtn('Delete', 'secondary-btn rr-delete-btn', null);
      attachTwoStep(delBtn, async () => {
        saveRoutingRulesLocal(readRoutingRules().filter((r) => r.id !== rule.id));
        try { await apiFetch('/ui-api/kv/routing_rule/' + encodeURIComponent(rule.id), 'DELETE'); } catch { /* ignore */ }
        renderRoutingRulesList();
      }, 'Confirm delete');
      const row = el('div', 'schedule-item routing-rule-item');
      row.appendChild(cb);
      row.appendChild(el('strong', '', rule.name || rule.targetModel || 'Rule'));
      row.appendChild(el('span', 'msg-meta-chip', 'to ' + String(rule.targetModel || '')));
      row.appendChild(el('span', 'modal-sub', Array.isArray(rule.keywords) ? rule.keywords.join(', ') : ''));
      row.appendChild(delBtn);
      list.appendChild(row);
    }
  }

  function renderFallbackModelChecks() {
    if (typeof document === 'undefined') return;
    const box = byId('fallback-models-list');
    if (!box) return;
    box.textContent = '';
    let ids = [];
    try { ids = core()?.getModels?.() || []; } catch { ids = []; }
    const prefs = prefsForRouting();
    const chosen = Array.isArray(prefs.fallbackModels) ? prefs.fallbackModels : defaultTextFallbackModels(ids[0]);
    for (const id of ids) {
      const cb = el('input', 'fallback-model-check');
      cb.type = 'checkbox';
      cb.value = id;
      cb.checked = chosen.includes(id);
      cb.addEventListener('change', () => {
        const vals = Array.from(box.querySelectorAll('.fallback-model-check')).filter((x) => x.checked).map((x) => x.value);
        try { core()?.updatePrefs?.({ fallbackModels: vals }); } catch { /* ignore */ }
        const st = byId('routing-status');
        if (st) st.textContent = 'Fallback chain saved: ' + (vals.join(' -> ') || 'none');
      });
      const lbl = el('label', 'check-row');
      lbl.appendChild(cb);
      lbl.appendChild(el('span', '', id));
      box.appendChild(lbl);
    }
  }

  function buildRoutingDialog() {
    if (typeof document === 'undefined') return null;
    const { dlg, body } = ensureDialog('routing-dialog', 'Model routing & failover', true, 'routing-close-btn');
    if (!dlg.dataset.p3Built) {
      dlg.dataset.p3Built = '1';
      body.textContent = '';
      body.appendChild(el('p', 'modal-sub', 'Send specific prompts to specific models and automatically fail over to a backup model when an endpoint errors.'));
      const globalRoutingCb = el('input');
      globalRoutingCb.id = 'routing-global-enabled';
      globalRoutingCb.type = 'checkbox';
      globalRoutingCb.checked = prefsForRouting().routingEnabled !== false;
      globalRoutingCb.addEventListener('change', () => {
        try { core()?.updatePrefs?.({ routingEnabled: globalRoutingCb.checked }); } catch { /* ignore */ }
      });
      const globalFailoverCb = el('input');
      globalFailoverCb.id = 'failover-global-enabled';
      globalFailoverCb.type = 'checkbox';
      globalFailoverCb.checked = prefsForRouting().fallbackEnabled !== false;
      globalFailoverCb.addEventListener('change', () => {
        try { core()?.updatePrefs?.({ fallbackEnabled: globalFailoverCb.checked }); } catch { /* ignore */ }
      });
      const row1 = el('label', 'check-row');
      row1.appendChild(globalRoutingCb);
      row1.appendChild(el('span', '', 'Apply routing rules to matching prompts'));
      const row2 = el('label', 'check-row');
      row2.appendChild(globalFailoverCb);
      row2.appendChild(el('span', '', 'Automatically retry fallback models when primary fails'));
      const checks = el('div', 'prefs-checks');
      checks.appendChild(row1);
      checks.appendChild(row2);
      body.appendChild(checks);

      body.appendChild(el('h3', '', 'Routing rules'));
      const list = el('div', 'files-list');
      list.id = 'routing-rules-list';
      body.appendChild(list);

      const kwInput = el('input');
      kwInput.id = 'rr-keywords';
      kwInput.type = 'text';
      kwInput.placeholder = 'Keywords (comma separated, e.g. code, python)';
      const tagInput = el('input');
      tagInput.id = 'rr-tags';
      tagInput.type = 'text';
      tagInput.placeholder = 'Optional tags (comma separated)';
      const targetSel = el('select');
      targetSel.id = 'rr-target';
      const grid = el('div', 'prefs-grid');
      const l1 = el('label', 'field-wide');
      l1.appendChild(el('span', '', 'Keywords'));
      l1.appendChild(kwInput);
      const l2 = el('label', '');
      l2.appendChild(el('span', '', 'Tags (optional)'));
      l2.appendChild(tagInput);
      const l3 = el('label', '');
      l3.appendChild(el('span', '', 'Route to model'));
      l3.appendChild(targetSel);
      grid.appendChild(l1);
      grid.appendChild(l2);
      grid.appendChild(l3);
      body.appendChild(grid);

      const addBtn = makeBtn('Add rule', '', null);
      addBtn.id = 'rr-add-btn';
      addBtn.addEventListener('click', async () => {
        const keywords = kwInput.value.split(',').map((s) => s.trim()).filter(Boolean).slice(0, 20);
        const tags = tagInput.value.split(',').map((s) => s.trim()).filter(Boolean).slice(0, 10);
        const targetModel = targetSel.value;
        const st = byId('routing-status');
        if (!keywords.length && !tags.length) {
          if (st) st.textContent = 'Enter at least one keyword or tag for the rule.';
          return;
        }
        if (!targetModel) {
          if (st) st.textContent = 'Choose a target model.';
          return;
        }
        const id = ('rr-' + Date.now().toString(36) + Math.random().toString(36).slice(2, 7)).replace(/[^A-Za-z0-9_-]/g, '').slice(0, 40);
        const rule = { id, name: keywords.slice(0, 3).join(', ') || tags.join(', '), keywords, tags, targetModel, enabled: true, createdAt: Date.now(), updatedAt: Date.now() };
        saveRoutingRulesLocal([...readRoutingRules(), rule]);
        kwInput.value = '';
        tagInput.value = '';
        renderRoutingRulesList();
        try {
          await apiFetch('/ui-api/kv/routing_rule/' + encodeURIComponent(id), 'PUT', rule);
          if (st) st.textContent = 'Rule saved and synced to server.';
        } catch {
          if (st) st.textContent = 'Rule saved locally (server sync unavailable).';
        }
      });
      const actions = el('div', 'modal-actions');
      actions.appendChild(addBtn);
      body.appendChild(actions);

      body.appendChild(el('h3', '', 'Automatic failover order'));
      body.appendChild(el('p', 'modal-sub', 'Checked models are tried in order when the primary model returns an upstream error (429 or 5xx) or network failure before producing output. Chat turns fail over automatically; Arena and evaluation runs stay pinned to their selected models.'));
      const fbBox = el('div', 'prefs-checks');
      fbBox.id = 'fallback-models-list';
      body.appendChild(fbBox);
      const stDiv = el('div', 'modal-status');
      stDiv.id = 'routing-status';
      stDiv.setAttribute('role', 'status');
      body.appendChild(stDiv);
    }
    return dlg;
  }

  function openRoutingDialog() {
    if (typeof document === 'undefined') return false;
    const dlg = buildRoutingDialog();
    if (!dlg) return false;
    const sel = byId('rr-target');
    if (sel) {
      const prev = sel.value || core()?.getActiveThread?.()?.model || '';
      sel.textContent = '';
      let ids = [];
      try { ids = core()?.getModels?.() || []; } catch { ids = []; }
      for (const id of ids) {
        const o = el('option', '', id);
        o.value = id;
        sel.appendChild(o);
      }
      if (ids.includes(prev)) sel.value = prev;
    }
    const gr = byId('routing-global-enabled');
    const gf = byId('failover-global-enabled');
    if (gr) gr.checked = prefsForRouting().routingEnabled !== false;
    if (gf) gf.checked = prefsForRouting().fallbackEnabled !== false;
    renderRoutingRulesList();
    renderFallbackModelChecks();
    Pack3Routing.refreshFromServer().then(() => renderRoutingRulesList()).catch(() => {});
    openDlg(dlg);
    return true;
  }

  globalThis.Pack3Routing = Pack3Routing;
  globalThis.Pack3RoutingPure = { pickRoutedModelPure };

  if (typeof window === 'undefined' || typeof document === 'undefined') {
    globalThis.Pack3AdminImpl = globalThis.Pack3AdminImpl || {};
    return;
  }

  const externalCatalog = { mcpTools: [], openApiTools: [], fetchedAt: 0 };
  let catalogPromise = null;
  let coreRef = null;
  let inited = false;
  let vimMode = 'normal';
  let syncPullTimer = null;
  let syncPullInFlight = false;
  let lastPullAt = 0;
  let adminTimer = null;
  let adminLoading = false;
  let deferredInstall = null;
  let mcpEditingId = null;
  let schedEditingId = null;
  let mcpServersCache = [];
  let schedulesCache = [];
  let pendingRestoreNorm = null;
  let pendingRestoreRaw = null;
  let evalSuites = [];
  let evalRuns = [];
  let evalEditingSuiteId = null;
  let evalEditingCreatedAt = null;
  let evalRunning = false;
  let evalAbortController = null;
  let lastViewedRunId = null;
  let pendingApprovalCleanup = null;
  const alwaysAllowedByThread = new Map();
  const artifactsByToolCallId = new Map();
  let artifactObserver = null;
  let artifactObserveTimer = null;
  let paletteAllItems = [];
  let paletteFiltered = [];
  let paletteSelected = 0;

  const byId = (id) => document.getElementById(id);
  const core = () => coreRef || globalThis.CowabungaCore || null;

  function toast(msg, kind) {
    try {
      const c = core();
      if (c && typeof c.showToast === 'function') { c.showToast(String(msg || ''), kind); return; }
    } catch {}
    try {
      let region = byId('toast-region');
      if (!region) {
        region = document.createElement('div');
        region.id = 'toast-region';
        region.className = 'toast-region';
        document.body.appendChild(region);
      }
      const el = document.createElement('div');
      el.className = 'toast toast-' + (kind || 'info');
      el.textContent = String(msg || '');
      region.appendChild(el);
      setTimeout(() => { try { el.remove(); } catch {} }, kind === 'error' ? 6000 : 3500);
    } catch {}
  }

  function getPrefsSafe() {
    try { const c = core(); return (c && typeof c.getPrefs === 'function' ? c.getPrefs() : null) || {}; } catch { return {}; }
  }

  function makeRunCodeSpec() {
    return {
      type: 'function',
      function: {
        name: 'run_code',
        description: 'Run Python code in a sandboxed interpreter with no network access and return stdout, stderr, exit code, and generated plot files. Use for exact calculations, data processing, and generating charts.',
        parameters: {
          type: 'object',
          properties: {
            code: { type: 'string', description: 'Python source code to execute' },
            timeout_secs: { type: 'integer', minimum: 1, maximum: 30, description: 'Optional timeout in seconds (default 15)' },
          },
          required: ['code'],
        },
      },
    };
  }

  function el(tag, className, text) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function makeBtn(label, className, onClick, title) {
    const b = el('button', className || 'secondary-btn', label);
    b.type = 'button';
    if (title) b.title = title;
    if (onClick) b.addEventListener('click', onClick);
    return b;
  }

  function attachTwoStep(btn, action, confirmLabel) {
    let armed = false;
    let timer = null;
    const orig = btn.textContent;
    btn.addEventListener('click', async (e) => {
      e.preventDefault();
      e.stopPropagation();
      if (btn.disabled) return;
      if (!armed) {
        armed = true;
        btn.dataset.confirming = '1';
        btn.textContent = confirmLabel || 'Click again to confirm';
        timer = setTimeout(() => {
          armed = false;
          btn.dataset.confirming = '';
          btn.textContent = orig;
        }, 3000);
        return;
      }
      clearTimeout(timer);
      armed = false;
      btn.dataset.confirming = '';
      btn.disabled = true;
      try { await action(); } catch (err) { toast(String(err && err.message || err), 'error'); }
      finally {
        try { btn.textContent = orig; btn.disabled = false; } catch {}
      }
    });
  }

  async function apiFetch(path, method = 'GET', bodyObj) {
    const opts = { method, headers: { Accept: 'application/json' } };
    if (method !== 'GET' && method !== 'HEAD') {
      opts.headers['Content-Type'] = 'application/json';
      opts.body = JSON.stringify(bodyObj === undefined ? {} : bodyObj);
    }
    const resp = await fetch(path, opts);
    let data = null;
    const text = await resp.text();
    if (text) {
      try { data = JSON.parse(text); } catch { data = { raw: text }; }
    }
    if (!resp.ok) {
      const msg = (data && data.error && data.error.message) || (data && data.message) || (data && data.error && typeof data.error === 'string' ? data.error : '') || (resp.status + ' ' + (data && data.raw ? String(data.raw).slice(0, 160) : ''));
      const err = new Error(String(msg || ('Request failed (HTTP ' + resp.status + ')')));
      err.status = resp.status;
      err.data = data;
      throw err;
    }
    return data || {};
  }

  function openDlg(dlg) {
    if (!dlg) return;
    if (dlg.id !== 'tool-approval-dialog' && typeof document !== 'undefined') {
      try {
        document.querySelectorAll('dialog.modal-card[open]').forEach((other) => {
          if (other !== dlg && other.id !== 'tool-approval-dialog') closeDlg(other);
        });
      } catch {}
    }
    try {
      if (typeof dlg.showModal === 'function') { if (!dlg.open) dlg.showModal(); }
      else { dlg.open = true; dlg.setAttribute('open', ''); }
    } catch {
      try { dlg.open = true; dlg.setAttribute('open', ''); } catch {}
    }
  }

  function closeDlg(dlg) {
    if (!dlg) return;
    try {
      if (typeof dlg.close === 'function') { if (dlg.open || dlg.hasAttribute('open')) dlg.close(); }
      else { dlg.open = false; dlg.removeAttribute('open'); }
    } catch {
      try { dlg.open = false; dlg.removeAttribute('open'); } catch {}
    }
  }

  function isOpenDlg(dlg) {
    return !!(dlg && (dlg.open || dlg.hasAttribute('open')));
  }

  function ensureDialog(id, title, wide, closeBtnId) {
    let dlg = byId(id);
    if (dlg) {
      const existingBody = dlg.querySelector('.modal-body');
      return { dlg, body: existingBody || dlg };
    }
    dlg = el('dialog', wide ? 'modal-card wide-dialog' : 'modal-card');
    dlg.id = id;
    const head = el('div', 'modal-head');
    const h = el('h2', '', title);
    head.appendChild(h);
    const closeBtn = el('button', 'icon-btn', '\u00d7');
    closeBtn.type = 'button';
    closeBtn.setAttribute('aria-label', 'Close ' + title);
    if (closeBtnId) closeBtn.id = closeBtnId;
    closeBtn.addEventListener('click', () => closeDlg(dlg));
    head.appendChild(closeBtn);
    const body = el('div', 'modal-body');
    dlg.appendChild(head);
    dlg.appendChild(body);
    document.body.appendChild(dlg);
    return { dlg, body };
  }

  function ensureButtonIn(parent, id, label, className) {
    if (!parent) return null;
    let btn = byId(id);
    if (!btn) {
      btn = el('button', className || 'secondary-btn', label);
      btn.id = id;
      btn.type = 'button';
      parent.appendChild(btn);
    }
    return btn;
  }

  function randomHex(len) {
    let out = '';
    try {
      const cryptoObj = globalThis.crypto;
      if (cryptoObj && typeof cryptoObj.getRandomValues === 'function') {
        const bytes = new Uint8Array(Math.ceil(len / 2));
        cryptoObj.getRandomValues(bytes);
        for (const b of bytes) out += b.toString(16).padStart(2, '0');
        return out.slice(0, len);
      }
    } catch {}
    while (out.length < len) out += Math.random().toString(16).slice(2);
    return out.slice(0, len);
  }

  function safeResourceId(raw, prefix) {
    const s = String(raw || '');
    if (/^[A-Za-z0-9_-]{1,80}$/.test(s)) return s;
    return prefix + '-' + randomHex(16);
  }

  function downloadBlob(filename, content, mime) {
    const blob = content instanceof Blob ? content : new Blob([content], { type: mime || 'application/octet-stream' });
    const url = URL.createObjectURL(blob);
    const a = el('a');
    a.href = url;
    a.download = filename;
    document.body.appendChild(a);
    a.click();
    a.remove();
    setTimeout(() => { try { URL.revokeObjectURL(url); } catch {} }, 1500);
  }

  function stampForFilename() {
    const d = new Date();
    const pad = (n) => String(n).padStart(2, '0');
    return '' + d.getFullYear() + pad(d.getMonth() + 1) + pad(d.getDate()) + '-' + pad(d.getHours()) + pad(d.getMinutes());
  }

  function fileSlug(title) {
    const s = String(title || 'chat').toLowerCase().replace(/[^a-z0-9_-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 40);
    return s || 'chat';
  }

  function setText(id, text) {
    const node = byId(id);
    if (node) node.textContent = text == null ? '' : String(text);
  }

  function setStatus(id, text, isError) {
    const node = byId(id);
    if (!node) return;
    node.textContent = text == null ? '' : String(text);
    node.style.color = isError ? '#f87171' : '';
  }

  function isEditableTarget(target) {
    if (!target || typeof target !== 'object') return false;
    try {
      if (target.isContentEditable) return true;
      const tag = target.tagName ? String(target.tagName).toLowerCase() : '';
      if (tag === 'input' || tag === 'textarea' || tag === 'select') return true;
      if (typeof target.closest === 'function' && target.closest('[contenteditable="true"]')) return true;
    } catch {}
    return false;
  }

  function activeEnabledTools() {
    const t = core() && core().getActiveThread ? core().getActiveThread() : null;
    return Array.isArray(t && t.enabledExternalTools) ? t.enabledExternalTools : [];
  }

  function toggleExternalToolInThread(name, checked) {
    const c = core();
    if (!c || typeof c.getActiveThread !== 'function') return;
    let t = c.getActiveThread();
    if (!t && typeof c.createThread === 'function') t = c.createThread({});
    if (!t || typeof c.updateThread !== 'function') return;
    const next = activeEnabledTools().filter((x) => x !== name);
    if (checked && !next.includes(name)) next.push(name);
    try {
      c.updateThread(t.id, (th) => { th.enabledExternalTools = next.slice(); });
    } catch (e) {
      toast('Could not update chat tools: ' + String(e.message || e), 'error');
    }
  }

  function mcpToolToFunction(t) {
    if (!t || typeof t.name !== 'string' || !t.name) return null;
    const params = t.inputSchema && typeof t.inputSchema === 'object' && !Array.isArray(t.inputSchema)
      ? t.inputSchema : { type: 'object', properties: {} };
    return {
      type: 'function',
      function: {
        name: t.name,
        description: String(t.description || t.originalName || t.name).slice(0, 1024),
        parameters: params,
      },
    };
  }

  function openApiToolToFunction(t) {
    if (!t || typeof t.name !== 'string' || !t.name) return null;
    const params = t.parameters && typeof t.parameters === 'object' && !Array.isArray(t.parameters)
      ? t.parameters : { type: 'object', properties: {} };
    return {
      type: 'function',
      function: {
        name: t.name,
        description: String(t.description || t.name).slice(0, 1024),
        parameters: params,
      },
    };
  }

  function refreshCatalog(force = false) {
    if (catalogPromise) return catalogPromise;
    if (!force && externalCatalog.fetchedAt && Date.now() - externalCatalog.fetchedAt < 60000) {
      return Promise.resolve(externalCatalog);
    }
    catalogPromise = (async () => {
      const [mcpRes, oaRes] = await Promise.allSettled([
        apiFetch('/ui-api/mcp/tools/list', 'POST', {}),
        apiFetch('/ui-api/tools/openapi', 'GET'),
      ]);
      if (mcpRes.status === 'fulfilled' && Array.isArray(mcpRes.value.tools)) externalCatalog.mcpTools = mcpRes.value.tools;
      if (oaRes.status === 'fulfilled' && Array.isArray(oaRes.value.tools)) externalCatalog.openApiTools = oaRes.value.tools;
      externalCatalog.fetchedAt = Date.now();
      return externalCatalog;
    })().finally(() => { catalogPromise = null; });
    return catalogPromise;
  }

  function getExtraTools(thread) {
    const t = thread && typeof thread === 'object' ? thread : (core() && core().getActiveThread ? core().getActiveThread() : null);
    try {
      if (typeof fetch === 'function' && (!externalCatalog.fetchedAt || Date.now() - externalCatalog.fetchedAt > 60000)) {
        refreshCatalog(false).catch(() => {});
      }
    } catch {}
    const prefs = getPrefsSafe();
    const codeFlag = t && t.codeInterpreterEnabled !== undefined ? t.codeInterpreterEnabled : prefs.codeInterpreterDefault;
    const enabled = Array.isArray(t && t.enabledExternalTools) ? t.enabledExternalTools : [];
    const out = [];
    const names = new Set();
    const add = (spec) => {
      if (!spec || !spec.function || !spec.function.name || names.has(spec.function.name)) return;
      if (out.length >= 12) return;
      names.add(spec.function.name);
      out.push(spec);
    };
    if (codeFlag === true || enabled.includes('run_code')) add(makeRunCodeSpec());
    for (const mt of externalCatalog.mcpTools) {
      if (out.length >= 12) break;
      if (mt && enabled.includes(mt.name)) add(mcpToolToFunction(mt));
    }
    for (const ot of externalCatalog.openApiTools) {
      if (out.length >= 12) break;
      if (ot && enabled.includes(ot.name)) add(openApiToolToFunction(ot));
    }
    return out;
  }

  function openToolApprovalDialog() {
    let dlg = byId('tool-approval-dialog');
    if (dlg) return dlg;
    dlg = el('dialog', 'modal-card');
    dlg.id = 'tool-approval-dialog';
    dlg.setAttribute('aria-labelledby', 'tool-approval-title');
    const body = el('div', 'modal-body');
    const title = el('h2', '', 'Approve tool call');
    title.id = 'tool-approval-title';
    const nameEl = el('p', '', '');
    nameEl.id = 'tool-approval-name';
    nameEl.style.fontWeight = '600';
    const argsPre = el('pre', 'tool-approval-box');
    argsPre.id = 'tool-approval-args';
    const row = el('div', 'modal-actions');
    row.style.flexWrap = 'wrap';
    const approveOnce = el('button', '', 'Approve');
    approveOnce.type = 'button';
    approveOnce.id = 'tool-approve-once';
    const approveAlways = el('button', 'secondary-btn', 'Always allow in this chat');
    approveAlways.type = 'button';
    approveAlways.id = 'tool-approve-always';
    const deny = el('button', 'secondary-btn', 'Deny');
    deny.type = 'button';
    deny.id = 'tool-approve-deny';
    row.appendChild(deny);
    row.appendChild(approveAlways);
    row.appendChild(approveOnce);
    body.appendChild(title);
    body.appendChild(nameEl);
    body.appendChild(argsPre);
    body.appendChild(row);
    dlg.appendChild(body);
    document.body.appendChild(dlg);
    return dlg;
  }

  async function approveToolCall(name, argsJson, ctx) {
    try {
      const c = core();
      const threadId = String((ctx && ctx.threadId) || (c && c.getActiveThreadId && c.getActiveThreadId()) || 'global');
      const set = alwaysAllowedByThread.get(threadId);
      if (set && set.has(name)) return true;

      const dlg = openToolApprovalDialog();
      if (pendingApprovalCleanup) pendingApprovalCleanup(false);

      let pretty = '';
      try {
        const parsed = typeof argsJson === 'string' ? JSON.parse(argsJson || '{}') : argsJson;
        pretty = JSON.stringify(parsed, null, 2);
      } catch { pretty = String(argsJson == null ? '' : argsJson); }
      if (!pretty) pretty = '{}';
      setText('tool-approval-name', String(name || 'unknown tool'));
      setText('tool-approval-args', pretty.slice(0, 8000));

      return await new Promise((resolve) => {
        let settled = false;
        const onceBtn = byId('tool-approve-once');
        const alwaysBtn = byId('tool-approve-always');
        const denyBtn = byId('tool-approve-deny');
        const cleanupListeners = () => {
          onceBtn?.removeEventListener('click', onOnce);
          alwaysBtn?.removeEventListener('click', onAlways);
          denyBtn?.removeEventListener('click', onDeny);
          dlg.removeEventListener('cancel', onCancel);
          dlg.removeEventListener('close', onClose);
          if (pendingApprovalCleanup === cleanupAll) pendingApprovalCleanup = null;
        };
        const finish = (result, closeDialogToo) => {
          if (settled) return;
          settled = true;
          cleanupListeners();
          if (closeDialogToo) closeDlg(dlg);
          resolve(result);
        };
        function cleanupAll(result) { finish(!!result, true); }
        const onOnce = () => finish(true, true);
        const onAlways = () => {
          let s = alwaysAllowedByThread.get(threadId);
          if (!s) { s = new Set(); alwaysAllowedByThread.set(threadId, s); }
          s.add(String(name));
          finish(true, true);
        };
        const onDeny = () => finish(false, true);
        const onCancel = (ev) => { ev.preventDefault(); finish(false, true); };
        const onClose = () => finish(false, false);
        onceBtn?.addEventListener('click', onOnce);
        alwaysBtn?.addEventListener('click', onAlways);
        denyBtn?.addEventListener('click', onDeny);
        dlg.addEventListener('cancel', onCancel);
        dlg.addEventListener('close', onClose);
        pendingApprovalCleanup = cleanupAll;
        openDlg(dlg);
      });
    } catch {
      return false;
    }
  }

  function normalizeArtifact(a) {
    if (!a || typeof a !== 'object') return null;
    const name = String(a.name || a.filename || a.fileName || 'artifact');
    const mimeType = String(a.mimeType || a.mime_type || a.contentType || a.mime || '').toLowerCase();
    const dataBase64 = a.dataBase64 != null ? a.dataBase64 : (a.data != null ? a.data : a.base64);
    return { name, mimeType, dataBase64: typeof dataBase64 === 'string' ? dataBase64 : '' };
  }

  function cleanBase64(raw) {
    const s = String(raw || '').replace(/\s+/g, '');
    return /^[A-Za-z0-9+/=]+$/.test(s) && s.length ? s : '';
  }

  function base64ToUint8(b64) {
    const bin = atob(b64);
    const bytes = new Uint8Array(bin.length);
    for (let i = 0; i < bin.length; i += 1) bytes[i] = bin.charCodeAt(i);
    return bytes;
  }

  function decorateToolCardsInDom() {
    if (typeof document === 'undefined') return;
    let cards;
    try { cards = document.querySelectorAll('[data-tool-call-id]'); } catch { return; }
    for (const card of cards) {
      try {
        if (!card || typeof card.querySelector !== 'function') continue;
        if (card.querySelector('.code-artifacts-block')) continue;
        const tcid = card.getAttribute('data-tool-call-id') || (card.dataset && card.dataset.toolCallId) || '';
        if (!tcid) continue;
        const rec = artifactsByToolCallId.get(tcid);
        if (!rec) continue;
        const block = el('div', 'code-artifacts-block');
        if (rec.code) {
          const det = el('details', 'artifact-code-details');
          const sum = el('summary', '', 'Python code');
          const pre = el('pre', 'code-block', rec.code);
          det.appendChild(sum);
          det.appendChild(pre);
          block.appendChild(det);
        }
        if (rec.stdout) block.appendChild(el('pre', 'stdout-pre', String(rec.stdout).slice(0, 20000)));
        if (rec.stderr) block.appendChild(el('pre', 'stderr-pre', String(rec.stderr).slice(0, 10000)));
        for (const a of (rec.artifacts || []).slice(0, 16)) {
          const safeName = String(a.name || 'artifact').replace(/[\\/\u0000-\u001f]/g, '_').slice(0, 120) || 'artifact';
          const mime = String(a.mimeType || '').toLowerCase();
          const b64 = cleanBase64(a.dataBase64);
          if (!b64) continue;
          const isImg = mime === 'image/png' || mime === 'image/jpeg' || mime === 'image/webp';
          const dataUrl = 'data:' + (isImg ? mime : 'application/octet-stream') + ';base64,' + b64;
          const wrap = el('div', 'artifact-item');
          if (isImg) {
            const img = el('img', 'artifact-img');
            img.alt = safeName;
            img.src = dataUrl;
            wrap.appendChild(img);
          }
          let href = dataUrl;
          if (!isImg) {
            try {
              const bytes = base64ToUint8(b64);
              const safeMime = /^[a-z0-9.+-]+\/[a-z0-9.+-]+$/i.test(mime) ? mime : 'application/octet-stream';
              href = URL.createObjectURL(new Blob([bytes], { type: safeMime }));
            } catch {}
          }
          const link = el('a', 'artifact-download', 'Download ' + safeName);
          link.href = href;
          link.download = safeName;
          if (href.startsWith('blob:')) link.target = '_blank';
          wrap.appendChild(link);
          block.appendChild(wrap);
        }
        card.appendChild(block);
      } catch {}
    }
  }

  function scheduleArtifactDecorations() {
    setTimeout(decorateToolCardsInDom, 100);
    setTimeout(decorateToolCardsInDom, 1000);
  }

  async function executeTool(name, argsJson, ctx) {
    try {
      let args = {};
      if (typeof argsJson === 'string' && argsJson.trim()) {
        try { args = JSON.parse(argsJson); } catch (e) { return 'Tool arguments JSON parse error: ' + e.message; }
      } else if (argsJson && typeof argsJson === 'object') args = argsJson;
      if (!args || typeof args !== 'object' || Array.isArray(args)) args = {};
      const tcid = String((ctx && ctx.toolCallId) || ('call-' + Date.now().toString(36) + '-' + randomHex(6)));

      if (name === 'run_code') {
        const code = String(args.code || '');
        if (!code.trim()) return 'run_code error: code parameter is required';
        const timeoutRaw = Math.round(Number(args.timeout_secs != null ? args.timeout_secs : args.timeoutSecs));
        const timeoutSecs = Math.max(1, Math.min(30, Number.isFinite(timeoutRaw) ? timeoutRaw : 15));
        let r;
        try {
          r = await apiFetch('/ui-api/tools/run_code', 'POST', { code: code.slice(0, 50000), timeoutSecs, language: 'python' });
        } catch (e) {
          return 'Code sandbox error: ' + String(e.message || e);
        }
        const artifacts = Array.isArray(r.artifacts) ? r.artifacts.map(normalizeArtifact).filter(Boolean) : [];
        artifactsByToolCallId.set(tcid, {
          code,
          stdout: String(r.stdout || ''),
          stderr: String(r.stderr || ''),
          exitCode: r.exitCode != null ? r.exitCode : 0,
          artifacts,
          ts: Date.now(),
        });
        try {
          const prev = JSON.parse(localStorage.getItem('cowabunga:tool-artifacts:v1') || '{}');
          const entries = Object.entries(prev || {}).filter(([, v]) => v && typeof v === 'object');
          const next = {};
          for (const [k, v] of entries.slice(-39)) next[k] = v;
          next[tcid] = { code: code.slice(0, 4000), stdout: String(r.stdout || '').slice(0, 4000), stderr: String(r.stderr || '').slice(0, 2000) };
          localStorage.setItem('cowabunga:tool-artifacts:v1', JSON.stringify(next));
        } catch {}
        scheduleArtifactDecorations();
        let out = 'Exit code: ' + (r.exitCode != null ? r.exitCode : 0) + '\nSTDOUT:\n' + String(r.stdout || '').slice(0, 12000) + '\nSTDERR:\n' + String(r.stderr || '').slice(0, 4000);
        if (artifacts.length) {
          const names = artifacts.map((a) => a.name).slice(0, 10).join(', ');
          out += '\nGenerated ' + artifacts.length + ' file artifact(s) (' + names + '); shown to user inline.';
        }
        return out;
      }

      if (String(name).startsWith('mcp__')) {
        let mt = externalCatalog.mcpTools.find((t) => t && t.name === name);
        if (!mt) {
          try { await refreshCatalog(true); } catch {}
          mt = externalCatalog.mcpTools.find((t) => t && t.name === name);
        }
        if (!mt || !mt.serverId) return 'MCP tool not found in catalog: ' + name;
        const serverId = mt.serverId;
        const origName = mt.originalName || name;
        try {
          const r = await apiFetch('/ui-api/mcp/call', 'POST', { serverId, name: origName, arguments: args });
          const content = r.content != null ? String(r.content) : (r.error ? String(r.error) : JSON.stringify(r));
          return content.slice(0, 28000);
        } catch (e) {
          return 'MCP call failed: ' + String(e.message || e);
        }
      }

      try {
        const r = await apiFetch('/ui-api/tools/openapi/call', 'POST', { name: String(name || ''), arguments: args });
        const bodyText = r.body != null ? String(r.body) : '';
        if (r.ok === false) return ('API call HTTP ' + (r.status || 0) + ': ' + bodyText).slice(0, 20000);
        if (bodyText) {
          try { return JSON.stringify(JSON.parse(bodyText), null, 2).slice(0, 20000); } catch { return bodyText.slice(0, 20000); }
        }
        return JSON.stringify(r).slice(0, 20000);
      } catch (e) {
        return 'API tool error: ' + String(e.message || e);
      }
    } catch (e) {
      return 'Tool error: ' + String(e && e.message || e);
    }
  }

  function renderMcpChatToolsList() {
    const list = byId('mcp-chat-tools-list');
    if (!list) return;
    list.replaceChildren();
    const enabled = new Set(activeEnabledTools());
    if (!externalCatalog.mcpTools.length) {
      list.appendChild(el('p', 'hint', 'No MCP tools loaded yet. Add and enable an MCP server above, then click Refresh tools.'));
      return;
    }
    const byServer = new Map();
    for (const t of externalCatalog.mcpTools) {
      const sid = t.serverId || t.serverName || 'mcp';
      if (!byServer.has(sid)) byServer.set(sid, { name: t.serverName || sid, tools: [] });
      byServer.get(sid).tools.push(t);
    }
    for (const [sid, group] of byServer.entries()) {
      const groupBox = el('div', 'mcp-server-tools-group');
      groupBox.style.marginBottom = '10px';
      const headRow = el('div', 'key-list-head');
      headRow.appendChild(el('strong', '', group.name));
      const enableAllBtn = makeBtn('Enable all from ' + group.name, 'secondary-btn', () => {
        const next = new Set(activeEnabledTools());
        for (const t of group.tools) next.add(t.name);
        const thread = core() && core().getActiveThread ? core().getActiveThread() : null;
        if (thread && core().updateThread) core().updateThread(thread.id, (th) => { th.enabledExternalTools = Array.from(next); });
        renderMcpChatToolsList();
      });
      headRow.appendChild(enableAllBtn);
      groupBox.appendChild(headRow);
      for (const t of group.tools.slice(0, 64)) {
        const label = el('label', 'check-row');
        label.style.margin = '4px 0';
        const cb = el('input');
        cb.type = 'checkbox';
        cb.className = 'mcp-chat-tool';
        cb.value = t.name;
        cb.dataset.kind = 'mcp';
        cb.checked = enabled.has(t.name);
        const span = el('span', '', (t.originalName || t.name) + (t.description ? ' - ' + String(t.description).slice(0, 90) : ''));
        span.title = t.name;
        label.appendChild(cb);
        label.appendChild(span);
        groupBox.appendChild(label);
      }
      groupBox.dataset.serverId = sid;
      list.appendChild(groupBox);
    }
  }

  function renderOpenApiToolsList() {
    const list = byId('openapi-tools-list');
    if (!list) return;
    list.replaceChildren();
    const enabled = new Set(activeEnabledTools());
    if (!externalCatalog.openApiTools.length) {
      list.appendChild(el('p', 'hint', 'No OpenAPI tools imported yet. Import a spec above.'));
      return;
    }
    for (const t of externalCatalog.openApiTools) {
      if (!t || !t.name) continue;
      const row = el('div', 'openapi-tool-row');
      row.style.display = 'flex';
      row.style.alignItems = 'center';
      row.style.gap = '8px';
      row.style.margin = '6px 0';
      row.style.flexWrap = 'wrap';
      const label = el('label', 'check-row');
      const cb = el('input');
      cb.type = 'checkbox';
      cb.className = 'openapi-chat-tool';
      cb.value = t.name;
      cb.dataset.kind = 'openapi';
      cb.checked = enabled.has(t.name);
      label.appendChild(cb);
      label.appendChild(el('span', '', t.name + (t.description ? ' - ' + String(t.description).slice(0, 80) : '')));
      const del = el('button', 'secondary-btn openapi-delete-btn', 'Delete');
      del.type = 'button';
      del.dataset.name = t.name;
      attachTwoStep(del, async () => {
        await apiFetch('/ui-api/tools/openapi/' + encodeURIComponent(t.name), 'DELETE');
        toast('Deleted API tool ' + t.name, 'success');
        const active = activeEnabledTools().filter((x) => x !== t.name);
        const thread = core() && core().getActiveThread ? core().getActiveThread() : null;
        if (thread && core().updateThread) core().updateThread(thread.id, (th) => { th.enabledExternalTools = active.slice(); });
        await refreshCatalog(true);
        renderOpenApiToolsList();
      });
      row.appendChild(label);
      row.appendChild(del);
      list.appendChild(row);
    }
  }

  function resetMcpForm() {
    mcpEditingId = null;
    const form = byId('mcp-server-form');
    if (form && typeof form.reset === 'function') form.reset();
    const req = byId('mcp-require-approval');
    if (req) req.checked = true;
    const en = byId('mcp-enabled');
    if (en) en.checked = true;
    const btn = byId('mcp-save-btn');
    if (btn) btn.textContent = 'Add server';
    syncMcpTransportFields();
  }

  function syncMcpTransportFields() {
    const isHttp = (byId('mcp-transport')?.value || 'http') === 'http';
    for (const id of ['mcp-url', 'mcp-headers', 'mcp-allow-private']) {
      const input = byId(id);
      if (!input) continue;
      const wrap = input.closest('label') || input;
      wrap.style.display = isHttp ? '' : 'none';
    }
    for (const id of ['mcp-command', 'mcp-args', 'mcp-env']) {
      const input = byId(id);
      if (!input) continue;
      const wrap = input.closest('label') || input;
      wrap.style.display = isHttp ? 'none' : '';
    }
  }

  async function loadMcpServersList() {
    const list = byId('mcp-servers-list');
    if (!list) return;
    try {
      const data = await apiFetch('/ui-api/mcp/servers', 'GET');
      mcpServersCache = Array.isArray(data.servers) ? data.servers : [];
    } catch (e) {
      mcpServersCache = [];
      list.replaceChildren(el('p', 'hint', 'Could not load MCP servers: ' + String(e.message || e)));
      return;
    }
    list.replaceChildren();
    if (!mcpServersCache.length) {
      list.appendChild(el('p', 'hint', 'No MCP servers configured.'));
      return;
    }
    for (const s of mcpServersCache) {
      if (!s || !s.id) continue;
      const row = el('div', 'mcp-server-item');
      row.style.marginBottom = '8px';
      const head = el('div', 'key-list-head');
      head.appendChild(el('strong', '', (s.name || s.id) + (s.enabled === false ? ' (disabled)' : '')));
      head.appendChild(el('span', 'hint', s.transport === 'stdio' ? ('stdio: ' + (s.command || '')) : ('http: ' + (s.url || ''))));
      const btns = el('div');
      btns.style.display = 'flex';
      btns.style.gap = '6px';
      btns.style.flexWrap = 'wrap';
      const testResult = el('span', 'mcp-test-result hint', '');
      testResult.style.marginLeft = '6px';

      const testBtn = makeBtn('Test', 'secondary-btn mcp-test-btn', async () => {
        testResult.textContent = 'Testing...';
        try {
          const r = await apiFetch('/ui-api/mcp/servers/' + encodeURIComponent(s.id) + '/test', 'POST', {});
          if (r.ok) {
            const n = typeof r.toolCount === 'number' ? r.toolCount : (Array.isArray(r.tools) ? r.tools.length : 0);
            testResult.textContent = 'OK: ' + n + ' tools';
            await refreshCatalog(true);
          } else {
            testResult.textContent = String(r.error || 'Test failed');
          }
        } catch (err) {
          testResult.textContent = String(err.message || err);
        }
      });
      const editBtn = makeBtn('Edit', 'secondary-btn mcp-edit-btn', () => {
        mcpEditingId = s.id;
        byId('mcp-name').value = s.name || '';
        byId('mcp-transport').value = s.transport === 'stdio' ? 'stdio' : 'http';
        byId('mcp-url').value = s.url || '';
        byId('mcp-command').value = s.command || '';
        byId('mcp-args').value = Array.isArray(s.args) ? JSON.stringify(s.args) : String(s.args || '');
        byId('mcp-headers').value = s.headers && Object.keys(s.headers).length ? JSON.stringify(s.headers, null, 2) : '';
        byId('mcp-env').value = s.env && typeof s.env === 'object' ? Object.entries(s.env).map(([k, v]) => k + '=' + v).join('\n') : '';
        byId('mcp-allow-private').checked = s.allowPrivate === true;
        byId('mcp-require-approval').checked = s.requireApproval !== false;
        byId('mcp-enabled').checked = s.enabled !== false;
        byId('mcp-save-btn').textContent = 'Save server';
        setText('mcp-form-status', 'Editing ' + (s.name || s.id));
        syncMcpTransportFields();
      });
      const delBtn = el('button', 'secondary-btn mcp-delete-btn', 'Delete');
      delBtn.type = 'button';
      attachTwoStep(delBtn, async () => {
        await apiFetch('/ui-api/mcp/servers/' + encodeURIComponent(s.id), 'DELETE');
        if (mcpEditingId === s.id) resetMcpForm();
        await loadMcpServersList();
        await refreshCatalog(true);
        renderMcpChatToolsList();
        toast('Deleted MCP server', 'success');
      });
      btns.appendChild(testBtn);
      btns.appendChild(editBtn);
      btns.appendChild(delBtn);
      btns.appendChild(testResult);
      row.appendChild(head);
      row.appendChild(btns);
      list.appendChild(row);
    }
  }

  function buildMcpDialog() {
    const { dlg, body } = ensureDialog('mcp-dialog', 'MCP servers', true, 'mcp-close-btn');
    if (dlg.dataset.p3Built === '1') return dlg;
    dlg.dataset.p3Built = '1';
    body.innerHTML =
      '<section class="admin-section">' +
      '<h3>Configured servers</h3><div id="mcp-servers-list" class="files-list"></div></section>' +
      '<section class="admin-section">' +
      '<h3>Add or edit MCP server</h3>' +
      '<form id="mcp-server-form" class="prompt-form" novalidate>' +
      '<div class="prefs-grid">' +
      '<label><span>Name</span><input id="mcp-name" type="text" maxlength="64" placeholder="my-tools" required></label>' +
      '<label><span>Transport</span><select id="mcp-transport"><option value="http">http</option><option value="stdio">stdio</option></select></label>' +
      '<label><span>URL (http transport)</span><input id="mcp-url" type="text" placeholder="https://example.com/mcp"></label>' +
      '<label><span>Command (stdio transport)</span><input id="mcp-command" type="text" placeholder="uvx or python"></label>' +
      '<label><span>Args (JSON array or quoted words)</span><input id="mcp-args" type="text" placeholder=\'["-m","my_mcp_server"]\'></label>' +
      '<label class="field-wide"><span>Headers JSON object (optional)</span><textarea id="mcp-headers" rows="2" placeholder=\'{"Authorization":"Bearer token"}\'></textarea></label>' +
      '<label class="field-wide"><span>Environment KEY=VALUE per line (stdio)</span><textarea id="mcp-env" rows="2" placeholder="API_KEY=secret"></textarea></label>' +
      '</div>' +
      '<div class="prefs-checks">' +
      '<label class="check-row"><input id="mcp-allow-private" type="checkbox"><span>Allow private/LAN URLs (allowPrivate)</span></label>' +
      '<label class="check-row"><input id="mcp-require-approval" type="checkbox" checked><span>Require approval before running tools</span></label>' +
      '<label class="check-row"><input id="mcp-enabled" type="checkbox" checked><span>Server enabled</span></label>' +
      '</div>' +
      '<div class="modal-actions" style="justify-content:flex-start">' +
      '<button id="mcp-save-btn" type="submit">Add server</button>' +
      '<button id="mcp-cancel-edit" type="button" class="secondary-btn">Clear form</button>' +
      '</div>' +
      '<div id="mcp-form-status" class="modal-status" role="status"></div>' +
      '</form></section>' +
      '<section id="mcp-tools-section" class="admin-section">' +
      '<div class="key-list-head"><h3>Tools enabled for this chat</h3><button id="mcp-load-tools-btn" type="button" class="secondary-btn">Refresh tools</button></div>' +
      '<div id="mcp-chat-tools-list"></div>' +
      '</section>';

    byId('mcp-transport').addEventListener('change', syncMcpTransportFields);
    byId('mcp-cancel-edit').addEventListener('click', () => { resetMcpForm(); setText('mcp-form-status', ''); });
    byId('mcp-server-form').addEventListener('submit', async (e) => {
      e.preventDefault();
      setText('mcp-form-status', '');
      const name = byId('mcp-name').value.trim();
      const transport = byId('mcp-transport').value === 'stdio' ? 'stdio' : 'http';
      if (!name) { setStatus('mcp-form-status', 'Enter a server name', true); return; }
      const bodyObj = {
        name: name.slice(0, 64),
        transport,
        enabled: byId('mcp-enabled').checked,
        requireApproval: byId('mcp-require-approval').checked,
        allowPrivate: byId('mcp-allow-private').checked,
      };
      if (transport === 'http') {
        const url = byId('mcp-url').value.trim();
        if (!url || !/^https?:\/\//i.test(url)) { setStatus('mcp-form-status', 'Enter a valid http:// or https:// URL', true); return; }
        const headersRes = parseHeadersObject(byId('mcp-headers').value);
        if (!headersRes.ok) { setStatus('mcp-form-status', headersRes.error, true); return; }
        bodyObj.url = url;
        bodyObj.headers = headersRes.value;
      } else {
        const command = byId('mcp-command').value.trim();
        if (!command || /[;\n`]|[$]\(/.test(command)) { setStatus('mcp-form-status', 'Enter a valid stdio command without shell operators', true); return; }
        bodyObj.command = command.slice(0, 200);
        try { bodyObj.args = parseArgsString(byId('mcp-args').value).slice(0, 32); } catch (err) { setStatus('mcp-form-status', 'Invalid args: ' + err.message, true); return; }
        bodyObj.env = parseEnvLines(byId('mcp-env').value);
      }
      const saveBtn = byId('mcp-save-btn');
      saveBtn.disabled = true;
      try {
        if (mcpEditingId) await apiFetch('/ui-api/mcp/servers/' + encodeURIComponent(mcpEditingId), 'PUT', bodyObj);
        else await apiFetch('/ui-api/mcp/servers', 'POST', bodyObj);
        setStatus('mcp-form-status', 'Server saved');
        toast('MCP server saved', 'success');
        resetMcpForm();
        await loadMcpServersList();
        await refreshCatalog(true);
        renderMcpChatToolsList();
      } catch (err) {
        setStatus('mcp-form-status', String(err.message || err), true);
      } finally {
        saveBtn.disabled = false;
      }
    });

    byId('mcp-load-tools-btn').addEventListener('click', async () => {
      const btn = byId('mcp-load-tools-btn');
      btn.disabled = true;
      btn.textContent = 'Loading...';
      try {
        const r = await apiFetch('/ui-api/mcp/tools/list', 'POST', {});
        externalCatalog.mcpTools = Array.isArray(r.tools) ? r.tools : [];
        externalCatalog.fetchedAt = Date.now();
        renderMcpChatToolsList();
        const errs = Array.isArray(r.errors) ? r.errors : [];
        if (errs.length) toast('Loaded ' + externalCatalog.mcpTools.length + ' tools (' + errs.length + ' server errors)', 'info');
        else toast('Loaded ' + externalCatalog.mcpTools.length + ' MCP tools', 'success');
      } catch (err) {
        toast('MCP tools list failed: ' + String(err.message || err), 'error');
      } finally {
        btn.disabled = false;
        btn.textContent = 'Refresh tools';
      }
    });

    byId('mcp-chat-tools-list').addEventListener('change', (e) => {
      const cb = e.target;
      if (cb && cb.classList && cb.classList.contains('mcp-chat-tool')) toggleExternalToolInThread(cb.value, cb.checked);
    });
    syncMcpTransportFields();
    return dlg;
  }

  function openMcpDialog() {
    const dlg = buildMcpDialog();
    openDlg(dlg);
    syncToolButtonsForActiveThread();
    loadMcpServersList().catch(() => {});
    refreshCatalog(false).then(() => renderMcpChatToolsList()).catch(() => renderMcpChatToolsList());
    renderMcpChatToolsList();
  }

  function buildOpenApiDialog() {
    const { dlg, body } = ensureDialog('openapi-dialog', 'API tools (OpenAPI)', true, 'openapi-close-btn');
    if (dlg.dataset.p3Built === '1') return dlg;
    dlg.dataset.p3Built = '1';
    body.innerHTML =
      '<section class="admin-section">' +
      '<h3>Import OpenAPI spec</h3>' +
      '<div class="prefs-grid">' +
      '<label><span>Spec URL (optional)</span><input id="openapi-url" type="text" placeholder="https://api.example.com/openapi.json"></label>' +
      '<label><span>Base URL override (optional)</span><input id="openapi-base-url" type="text" placeholder="https://api.example.com/v1"></label>' +
      '</div>' +
      '<label class="check-row" style="margin:8px 0"><input id="openapi-allow-private" type="checkbox"><span>Allow private/LAN API URLs</span></label>' +
      '<label style="display:block;margin:8px 0"><span>OpenAPI JSON spec (or leave blank to use URL)</span><textarea id="openapi-spec-text" rows="6" style="width:100%" placeholder=\'{"openapi":"3.0.0","info":{"title":"Demo"},"paths":{}}\'></textarea></label>' +
      '<div class="modal-actions" style="justify-content:flex-start"><button id="openapi-import-btn" type="button">Import spec</button></div>' +
      '<div id="openapi-status" class="modal-status" role="status"></div>' +
      '</section>' +
      '<section class="admin-section">' +
      '<h3>Enabled API tools for this chat</h3>' +
      '<div id="openapi-tools-list"></div>' +
      '</section>';

    byId('openapi-import-btn').addEventListener('click', async () => {
      const specText = byId('openapi-spec-text').value.trim();
      const url = byId('openapi-url').value.trim();
      const baseUrl = byId('openapi-base-url').value.trim();
      const allowPrivate = byId('openapi-allow-private').checked;
      const reqBody = { allowPrivate };
      if (baseUrl) reqBody.baseUrl = baseUrl;
      if (specText) {
        let parsed;
        try { parsed = JSON.parse(specText); } catch (e) { setStatus('openapi-status', 'Invalid JSON in spec: ' + e.message, true); return; }
        if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) { setStatus('openapi-status', 'Spec JSON must be an object', true); return; }
        reqBody.spec = parsed;
      } else if (url) {
        reqBody.url = url;
      } else {
        setStatus('openapi-status', 'Paste an OpenAPI JSON spec or enter a spec URL', true);
        return;
      }
      const btn = byId('openapi-import-btn');
      btn.disabled = true;
      setStatus('openapi-status', 'Importing...');
      try {
        const r = await apiFetch('/ui-api/tools/openapi/import', 'POST', reqBody);
        const n = typeof r.count === 'number' ? r.count : (Array.isArray(r.tools) ? r.tools.length : 0);
        setStatus('openapi-status', 'Imported ' + n + ' API tools from ' + String(r.specTitle || 'spec'));
        if (Array.isArray(r.tools) && r.tools.length) {
          const next = new Set(activeEnabledTools());
          for (const t of r.tools) if (t && t.name) next.add(t.name);
          const thread = core() && core().getActiveThread ? core().getActiveThread() : null;
          if (thread && core().updateThread) core().updateThread(thread.id, (th) => { th.enabledExternalTools = Array.from(next); });
        }
        await refreshCatalog(true);
        renderOpenApiToolsList();
        toast('Imported ' + n + ' OpenAPI tools', 'success');
      } catch (err) {
        setStatus('openapi-status', 'Import failed: ' + String(err.message || err), true);
      } finally {
        btn.disabled = false;
      }
    });

    byId('openapi-tools-list').addEventListener('change', (e) => {
      const cb = e.target;
      if (cb && cb.classList && cb.classList.contains('openapi-chat-tool')) toggleExternalToolInThread(cb.value, cb.checked);
    });
    return dlg;
  }

  function openOpenApiDialog() {
    const dlg = buildOpenApiDialog();
    openDlg(dlg);
    refreshCatalog(false).then(() => renderOpenApiToolsList()).catch(() => renderOpenApiToolsList());
    renderOpenApiToolsList();
  }

  function populateModelSelect(selectEl, selectedModel) {
    if (!selectEl) return;
    const models = (core() && core().getModels ? core().getModels() : []) || [];
    const prior = selectedModel || selectEl.value || '';
    selectEl.replaceChildren();
    const list = models.map((m) => typeof m === 'string' ? m : (m && m.id ? String(m.id) : '')).filter(Boolean);
    if (prior && !list.includes(prior)) list.unshift(prior);
    for (const m of list) {
      const opt = el('option', '', m);
      opt.value = m;
      selectEl.appendChild(opt);
    }
    if (prior && list.includes(prior)) selectEl.value = prior;
  }

  function syncScheduleFields() {
    const type = byId('sched-type')?.value || 'interval';
    const cronInput = byId('sched-cron');
    const intervalInput = byId('sched-interval');
    if (cronInput) {
      const wrap = cronInput.closest('label') || cronInput;
      wrap.style.display = type === 'cron' ? '' : 'none';
    }
    if (intervalInput) {
      const wrap = intervalInput.closest('label') || intervalInput;
      wrap.style.display = type === 'interval' ? '' : 'none';
    }
  }

  function resetScheduleForm() {
    schedEditingId = null;
    byId('sched-save-btn').textContent = 'Add schedule';
    setText('sched-form-status', '');
  }

  function renderSchedulesList() {
    const list = byId('schedules-list');
    if (!list) return;
    list.replaceChildren();
    if (!schedulesCache.length) {
      list.appendChild(el('p', 'hint', 'No scheduled prompts yet.'));
      return;
    }
    for (const s of schedulesCache) {
      if (!s || !s.id) continue;
      const row = el('div', 'schedule-item');
      row.style.padding = '8px 0';
      row.style.borderBottom = '1px solid rgba(128,128,128,0.2)';
      const top = el('div', 'key-list-head');
      top.appendChild(el('strong', '', s.name || s.id));
      top.appendChild(el('span', 'hint', (s.model || '') + ' | ' + (s.scheduleType === 'cron' ? ('cron ' + (s.cron || '') + ' (UTC)') : ('every ' + (s.intervalMinutes || '?') + ' min'))));
      row.appendChild(top);
      const metaBits = [];
      if (s.nextRunAt) {
        try { metaBits.push('Next: ' + new Date(s.nextRunAt).toLocaleString()); } catch {}
      }
      if (s.lastStatus) metaBits.push('Last: ' + s.lastStatus + (s.lastError ? ' (' + String(s.lastError).slice(0, 80) + ')' : ''));
      if (metaBits.length) row.appendChild(el('div', 'hint', metaBits.join(' | ')));

      const controls = el('div');
      controls.style.display = 'flex';
      controls.style.gap = '6px';
      controls.style.flexWrap = 'wrap';
      controls.style.alignItems = 'center';
      controls.style.marginTop = '6px';

      const enLabel = el('label', 'check-row');
      const enCb = el('input');
      enCb.type = 'checkbox';
      enCb.className = 'sched-enabled-check';
      enCb.checked = s.enabled !== false;
      enLabel.appendChild(enCb);
      enLabel.appendChild(el('span', '', 'Enabled'));
      enCb.addEventListener('change', async () => {
        try {
          await apiFetch('/ui-api/schedules/' + encodeURIComponent(s.id), 'PUT', { enabled: enCb.checked });
          toast(enCb.checked ? 'Schedule enabled' : 'Schedule paused', 'success');
          await loadSchedulesList();
        } catch (e) { toast('Update failed: ' + String(e.message || e), 'error'); }
      });

      const runBtn = makeBtn('Run now', 'secondary-btn sched-run-btn', async () => {
        try {
          await apiFetch('/ui-api/schedules/' + encodeURIComponent(s.id) + '/run', 'POST', {});
          toast('Scheduled run started; result will appear as a new chat', 'success');
        } catch (e) { toast('Run failed: ' + String(e.message || e), 'error'); }
      });
      const editBtn = makeBtn('Edit', 'secondary-btn sched-edit-btn', () => {
        schedEditingId = s.id;
        byId('sched-name').value = s.name || '';
        populateModelSelect(byId('sched-model'), s.model || '');
        byId('sched-prompt').value = s.prompt || '';
        byId('sched-type').value = s.scheduleType === 'cron' ? 'cron' : 'interval';
        byId('sched-interval').value = s.intervalMinutes || 60;
        byId('sched-cron').value = s.cron || '0 8 * * 1-5';
        byId('sched-webhook').value = s.webhookUrl || '';
        byId('sched-enabled').checked = s.enabled !== false;
        byId('sched-save-btn').textContent = 'Save schedule';
        setText('sched-form-status', 'Editing ' + (s.name || s.id));
        syncScheduleFields();
      });
      const delBtn = el('button', 'secondary-btn sched-delete-btn', 'Delete');
      delBtn.type = 'button';
      attachTwoStep(delBtn, async () => {
        await apiFetch('/ui-api/schedules/' + encodeURIComponent(s.id), 'DELETE');
        if (schedEditingId === s.id) resetScheduleForm();
        await loadSchedulesList();
        toast('Schedule deleted', 'success');
      });
      controls.appendChild(enLabel);
      controls.appendChild(runBtn);
      controls.appendChild(editBtn);
      controls.appendChild(delBtn);
      row.appendChild(controls);
      list.appendChild(row);
    }
  }

  async function loadSchedulesList() {
    try {
      const data = await apiFetch('/ui-api/schedules', 'GET');
      schedulesCache = Array.isArray(data.schedules) ? data.schedules : [];
    } catch (e) {
      schedulesCache = [];
      setText('sched-form-status', 'Could not load schedules: ' + String(e.message || e));
    }
    renderSchedulesList();
  }

  function buildSchedulesDialog() {
    const { dlg, body } = ensureDialog('schedules-dialog', 'Scheduled prompts', true, 'schedules-close-btn');
    if (dlg.dataset.p3Built === '1') return dlg;
    dlg.dataset.p3Built = '1';
    body.innerHTML =
      '<section class="admin-section"><h3>Your schedules</h3><div id="schedules-list"></div></section>' +
      '<section class="admin-section"><h3>New / edit schedule</h3>' +
      '<form id="schedule-form" novalidate>' +
      '<div class="prefs-grid">' +
      '<label><span>Name</span><input id="sched-name" type="text" maxlength="100" placeholder="Morning digest" required></label>' +
      '<label><span>Model</span><select id="sched-model"></select></label>' +
      '</div>' +
      '<label style="display:block;margin:8px 0"><span>Prompt</span><textarea id="sched-prompt" rows="3" style="width:100%" placeholder="Summarize latest news on AI agents" required></textarea></label>' +
      '<div class="prefs-grid">' +
      '<label><span>Schedule type</span><select id="sched-type"><option value="interval">interval</option><option value="cron">cron</option></select></label>' +
      '<label><span>Interval (minutes)</span><input id="sched-interval" type="number" min="1" max="10080" step="1" value="60"></label>' +
      '<label><span>Cron (5 fields, UTC)</span><input id="sched-cron" type="text" placeholder="0 8 * * 1-5"></label>' +
      '<label><span>Webhook URL (optional)</span><input id="sched-webhook" type="text" placeholder="https://example.com/webhook"></label>' +
      '</div>' +
      '<div class="params-actions" style="margin:8px 0">' +
      '<button type="button" class="secondary-btn sched-cron-preset" data-cron="0 * * * *">Every hour</button> ' +
      '<button type="button" class="secondary-btn sched-cron-preset" data-cron="0 8 * * *">Daily 08:00 UTC</button> ' +
      '<button type="button" class="secondary-btn sched-cron-preset" data-cron="0 9 * * 1-5">Weekdays 09:00 UTC</button> ' +
      '<button type="button" class="secondary-btn sched-cron-preset" data-cron="*/15 * * * *">Every 15 min</button>' +
      '</div>' +
      '<label class="check-row"><input id="sched-enabled" type="checkbox" checked><span>Enabled</span></label>' +
      '<div class="modal-actions" style="justify-content:flex-start">' +
      '<button id="sched-save-btn" type="submit">Add schedule</button>' +
      '<button id="sched-cancel-edit" type="button" class="secondary-btn">Cancel edit</button>' +
      '</div>' +
      '<div id="sched-form-status" class="modal-status" role="status"></div>' +
      '</form></section>';

    byId('sched-type').addEventListener('change', syncScheduleFields);
    dlg.querySelectorAll('.sched-cron-preset').forEach((btn) => {
      btn.addEventListener('click', () => {
        byId('sched-type').value = 'cron';
        byId('sched-cron').value = btn.dataset.cron || '';
        syncScheduleFields();
      });
    });
    byId('sched-cancel-edit').addEventListener('click', () => {
      resetScheduleForm();
      byId('sched-name').value = '';
      byId('sched-prompt').value = '';
    });
    byId('schedule-form').addEventListener('submit', async (e) => {
      e.preventDefault();
      setText('sched-form-status', '');
      const name = byId('sched-name').value.trim();
      const prompt = byId('sched-prompt').value.trim();
      const model = byId('sched-model').value || (core() && core().getActiveThread && core().getActiveThread()?.model) || '';
      const type = byId('sched-type').value === 'cron' ? 'cron' : 'interval';
      if (!name || name.length > 100) { setStatus('sched-form-status', 'Name must be 1 to 100 characters', true); return; }
      if (!prompt) { setStatus('sched-form-status', 'Prompt is required', true); return; }
      if (!model) { setStatus('sched-form-status', 'Select a model', true); return; }
      const bodyObj = { name, prompt, model, scheduleType: type, enabled: byId('sched-enabled').checked };
      if (type === 'cron') {
        const cron = byId('sched-cron').value.trim().replace(/\s+/g, ' ');
        const P3L = globalThis.Pack3Logic;
        if (!P3L || typeof P3L.parseCron !== 'function' || !P3L.parseCron(cron)) {
          setStatus('sched-form-status', 'Invalid cron expression: use 5 fields (minute hour day month weekday), e.g. 0 8 * * 1-5', true);
          return;
        }
        bodyObj.cron = cron;
      } else {
        const raw = byId('sched-interval').value.trim();
        const mins = Number(raw);
        if (!/^\d+$/.test(raw) || !Number.isInteger(mins) || mins < 1 || mins > 10080) {
          setStatus('sched-form-status', 'Interval must be an integer between 1 and 10080 minutes', true);
          return;
        }
        bodyObj.intervalMinutes = mins;
      }
      const webhook = byId('sched-webhook').value.trim();
      if (webhook) {
        if (!/^https?:\/\//i.test(webhook)) { setStatus('sched-form-status', 'Webhook URL must start with http:// or https://', true); return; }
        bodyObj.webhookUrl = webhook;
      }
      const saveBtn = byId('sched-save-btn');
      saveBtn.disabled = true;
      try {
        if (schedEditingId) await apiFetch('/ui-api/schedules/' + encodeURIComponent(schedEditingId), 'PUT', bodyObj);
        else await apiFetch('/ui-api/schedules', 'POST', bodyObj);
        setStatus('sched-form-status', 'Schedule saved (cron times are UTC)');
        toast('Schedule saved', 'success');
        byId('sched-name').value = '';
        byId('sched-prompt').value = '';
        resetScheduleForm();
        await loadSchedulesList();
      } catch (err) {
        setStatus('sched-form-status', String(err.message || err), true);
      } finally {
        saveBtn.disabled = false;
      }
    });
    syncScheduleFields();
    return dlg;
  }

  function openSchedulesDialog() {
    const dlg = buildSchedulesDialog();
    const activeModel = core() && core().getActiveThread && core().getActiveThread() ? core().getActiveThread().model : '';
    populateModelSelect(byId('sched-model'), activeModel || undefined);
    openDlg(dlg);
    syncScheduleFields();
    loadSchedulesList().catch(() => {});
  }

  function statusPill(ok) {
    return el('span', 'status-pill ' + (ok ? 'ok' : 'bad'), ok ? 'OK' : 'Offline');
  }

  function addKvLine(container, label, value) {
    const row = el('div', 'hint');
    row.textContent = label + ': ' + (value == null ? '' : String(value));
    row.style.color = '';
    container.appendChild(row);
  }

  function renderAdminOverview(data) {
    const d = data && typeof data === 'object' ? data : {};
    let checkedText = 'Checked at ' + new Date(Number(d.checkedAt) || Date.now()).toLocaleTimeString();
    if (d.ok === false) checkedText += ' (overview unavailable)';
    setText('admin-checked-at', checkedText);

    const mg = byId('admin-models-grid');
    if (mg) {
      mg.replaceChildren();
      const models = Array.isArray(d.models) ? d.models : [];
      if (!models.length) mg.appendChild(el('p', 'hint', 'No HTTP model targets configured.'));
      for (const m of models) {
        const card = el('div', 'admin-card');
        const head = el('div', 'key-list-head');
        head.appendChild(el('strong', '', String(m.id || m.upstreamModel || 'model')));
        head.appendChild(statusPill(m.ok === true));
        card.appendChild(head);
        addKvLine(card, 'Latency', (m.latencyMs != null ? m.latencyMs + ' ms' : '-') + (m.status ? ' (HTTP ' + m.status + ')' : ''));
        addKvLine(card, 'Upstream model', m.upstreamModel || '-');
        addKvLine(card, 'Base URL', m.baseUrl || '-');
        mg.appendChild(card);
      }
    }

    const sg = byId('admin-sidecars-grid');
    if (sg) {
      sg.replaceChildren();
      const sidecars = d.sidecars && typeof d.sidecars === 'object' ? d.sidecars : {};
      for (const key of Object.keys(sidecars)) {
        const sc = sidecars[key] || {};
        const card = el('div', 'admin-card');
        const head = el('div', 'key-list-head');
        head.appendChild(el('strong', '', key));
        head.appendChild(statusPill(sc.ok === true));
        card.appendChild(head);
        addKvLine(card, 'Latency', (sc.latencyMs != null ? sc.latencyMs + ' ms' : '-'));
        addKvLine(card, 'Base URL', sc.baseUrl || '-');
        sg.appendChild(card);
      }
      if (d.lb && typeof d.lb === 'object') {
        const card = el('div', 'admin-card');
        const head = el('div', 'key-list-head');
        head.appendChild(el('strong', '', 'Load balancer'));
        head.appendChild(statusPill(d.lb.ok === true));
        card.appendChild(head);
        addKvLine(card, 'URL', d.lb.url || '-');
        sg.appendChild(card);
      }
    }

    const slotsG = byId('admin-slots-grid');
    if (slotsG) {
      slotsG.replaceChildren();
      const slots = Array.isArray(d.slots) ? d.slots : [];
      if (!slots.length) slotsG.appendChild(el('p', 'hint', 'No backend slots configured.'));
      for (const s of slots) {
        const card = el('div', 'admin-card');
        const head = el('div', 'key-list-head');
        head.appendChild(el('strong', '', String(s.name || 'slot')));
        head.appendChild(statusPill(s.ok === true));
        card.appendChild(head);
        addKvLine(card, 'URL', s.url || '-');
        addKvLine(card, 'Latency', (s.latencyMs != null ? s.latencyMs + ' ms' : '-'));
        slotsG.appendChild(card);
      }
    }

    const table = byId('admin-keys-table');
    if (table && table.tagName === 'TABLE') {
      table.replaceChildren();
      const quotas = {};
      for (const q of (Array.isArray(d.quotas) ? d.quotas : [])) if (q && q.keyId) quotas[q.keyId] = q;
      const usage = d.usageToday && typeof d.usageToday === 'object' ? d.usageToday : {};
      const thead = el('thead');
      const hr = el('tr');
      for (const label of ['Key name', 'ID prefix', 'Requests today', 'Tokens today', 'Daily req limit', 'Daily token limit', 'Quota']) {
        hr.appendChild(el('th', '', label));
      }
      thead.appendChild(hr);
      table.appendChild(thead);
      const tbody = el('tbody');
      const keys = Array.isArray(d.keys) ? d.keys : [];
      if (!keys.length) {
        const tr = el('tr');
        const td = el('td', '', 'No API keys found');
        td.colSpan = 7;
        tr.appendChild(td);
        tbody.appendChild(tr);
      }
      for (const k of keys) {
        if (!k || !k.id) continue;
        const tr = el('tr');
        tr.appendChild(el('td', '', String(k.name || 'key') + (k.is_active === false ? ' (revoked)' : '')));
        tr.appendChild(el('td', '', String(k.id).slice(0, 12)));
        const u = usage[k.id] || {};
        const usedReq = Number(u.requests) || 0;
        const usedTok = (Number(u.promptTokens) || 0) + (Number(u.completionTokens) || 0);
        tr.appendChild(el('td', '', String(usedReq)));
        tr.appendChild(el('td', '', String(usedTok)));
        const q = quotas[k.id] || {};
        const tdReq = el('td');
        const reqInput = el('input', 'quota-req-input');
        reqInput.type = 'number';
        reqInput.min = '0';
        reqInput.dataset.keyId = k.id;
        reqInput.value = String(Number(q.dailyRequests) || 0);
        reqInput.title = '0 means unlimited';
        tdReq.appendChild(reqInput);
        const tdTok = el('td');
        const tokInput = el('input', 'quota-tok-input');
        tokInput.type = 'number';
        tokInput.min = '0';
        tokInput.dataset.keyId = k.id;
        tokInput.value = String(Number(q.dailyTokens) || 0);
        tokInput.title = '0 means unlimited';
        tdTok.appendChild(tokInput);
        const tdBtn = el('td');
        const saveQ = el('button', 'secondary-btn quota-save-btn', 'Save');
        saveQ.type = 'button';
        saveQ.dataset.keyId = k.id;
        saveQ.addEventListener('click', async () => {
          saveQ.disabled = true;
          try {
            await apiFetch('/ui-api/admin/quotas', 'POST', {
              keyId: k.id,
              dailyRequests: Math.max(0, Math.floor(Number(reqInput.value) || 0)),
              dailyTokens: Math.max(0, Math.floor(Number(tokInput.value) || 0)),
            });
            toast('Quota saved for ' + (k.name || k.id), 'success');
            await loadAdminOverview();
          } catch (e) { toast('Quota save failed: ' + String(e.message || e), 'error'); }
          finally { saveQ.disabled = false; }
        });
        tdBtn.appendChild(saveQ);
        tr.appendChild(tdReq);
        tr.appendChild(tdTok);
        tr.appendChild(tdBtn);
        tbody.appendChild(tr);
      }
      table.appendChild(tbody);
    }

    const cfg = d.config && typeof d.config === 'object' ? d.config : {};
    setText('admin-guard-info',
      'Stream concurrency limit: ' + (cfg.streamConcurrencyLimit != null ? cfg.streamConcurrencyLimit : '-') +
      ' | Chat concurrency limit: ' + (cfg.chatConcurrencyLimit != null ? cfg.chatConcurrencyLimit : '-') +
      ' | Chat rate limit: ' + (cfg.chatRateLimit != null ? cfg.chatRateLimit : '-') + '/min' +
      ' | Default context window: ' + (cfg.contextWindowDefault != null ? cfg.contextWindowDefault : '-'));

    const errsList = byId('admin-errors-list');
    if (errsList) {
      errsList.replaceChildren();
      const errs = Array.isArray(d.recentErrors) ? d.recentErrors : [];
      if (!errs.length) errsList.appendChild(el('div', 'hint', 'No recent upstream errors recorded'));
      for (const err of errs.slice(0, 100)) {
        const item = el('div', 'admin-error-item');
        let when = '';
        try { when = err.at ? new Date(err.at).toLocaleTimeString() : ''; } catch {}
        item.textContent = [when, err.model || '', err.status ? 'HTTP ' + err.status : '', String(err.message || err.error || '')].filter(Boolean).join(' | ');
        errsList.appendChild(item);
      }
    }
  }

  async function loadAdminOverview() {
    if (adminLoading) return;
    adminLoading = true;
    setText('admin-checked-at', 'Checking...');
    try {
      const data = await apiFetch('/ui-api/admin/overview', 'GET');
      renderAdminOverview(data);
    } catch (e) {
      setText('admin-checked-at', 'Failed to load admin overview: ' + String(e.message || e));
    } finally {
      adminLoading = false;
    }
  }

  async function loadAdminObservability() {
    const box = byId('admin-obs-body');
    if (!box) return;
    const hoursRaw = Number(byId('admin-obs-hours')?.value || 24);
    const hours = Number.isFinite(hoursRaw) ? Math.min(720, Math.max(1, Math.floor(hoursRaw))) : 24;
    try {
      const data = await apiFetch('/ui-api/admin/observability?hours=' + encodeURIComponent(String(hours)), 'GET');
      renderAdminObservability(data);
    } catch (e) {
      if (e && e.status === 403) {
        box.innerHTML = '<p class="hint">Admin role required to view observability and cost metrics.</p>';
      } else {
        box.innerHTML = '<p class="hint">Failed to load observability metrics: ' + esc(e && e.message ? e.message : e) + '</p>';
      }
    }
  }

  function renderAdminObservability(data) {
    const box = byId('admin-obs-body');
    if (!box) return;
    const d = data && typeof data === 'object' ? data : {};
    const n = summarizeObservability(d);
    const s = n.summary;
    const numText = (v) => esc(String(typeof v === 'number' && Number.isFinite(v) ? v : 0));
    const kpis = [
      ['Requests', String(s.requests)],
      ['Error rate', (s.errorRate * 100).toFixed(1) + '%'],
      ['Avg TTFT (ms)', formatMs(s.avgTtftMs)],
      ['P95 TTFT (ms)', formatMs(s.p95TtftMs)],
      ['Avg tokens/s', s.avgTokensPerSec == null ? '-' : s.avgTokensPerSec.toFixed(1)],
      ['Total tokens', String(s.totalTokens)],
      ['Estimated cost USD', formatCostUsd(s.totalCostUsd)],
      ['Active background runs', String(Number(d.activeRuns) || 0)],
    ];
    let html = '<div class="obs-kpi-grid">' + kpis.map(([label, val]) =>
      '<div class="obs-kpi"><div class="obs-kpi-label">' + esc(label) + '</div><div class="obs-kpi-value">' + esc(val) + '</div></div>'
    ).join('') + '</div>';

    html += '<div class="obs-tables-row"><div><h4>Cost by model</h4><div class="obs-table-wrap"><table class="admin-table obs-table"><thead><tr>' +
      '<th>Model</th><th>Req</th><th>Err</th><th>Tokens</th><th>Cost USD</th><th>Avg TTFT ms</th><th>Tok/s</th>' +
      '</tr></thead><tbody>';
    if (!n.byModel.length) html += '<tr><td colspan="7" class="hint">No model metrics in window</td></tr>';
    for (const m of n.byModel) {
      html += '<tr><td>' + esc(m.model || '-') + '</td><td>' + numText(m.requests) + '</td><td>' + numText(m.errors) +
        '</td><td>' + numText((Number(m.promptTokens) || 0) + (Number(m.completionTokens) || 0)) +
        '</td><td>' + esc(formatCostUsd(m.costUsd)) + '</td><td>' + esc(formatMs(m.avgTtftMs)) +
        '</td><td>' + esc(m.avgTokensPerSec != null && Number.isFinite(Number(m.avgTokensPerSec)) ? Number(m.avgTokensPerSec).toFixed(1) : '-') + '</td></tr>';
    }
    html += '</tbody></table></div></div><div><h4>Cost by API key</h4><div class="obs-table-wrap"><table class="admin-table obs-table"><thead><tr>' +
      '<th>Key ID</th><th>Req</th><th>Err</th><th>Tokens</th><th>Cost USD</th></tr></thead><tbody>';
    if (!n.byKey.length) html += '<tr><td colspan="5" class="hint">No key metrics in window</td></tr>';
    for (const k of n.byKey) {
      html += '<tr><td>' + esc(k.keyId || '-') + '</td><td>' + numText(k.requests) + '</td><td>' + numText(k.errors) +
        '</td><td>' + numText(k.totalTokens) + '</td><td>' + esc(formatCostUsd(k.costUsd)) + '</td></tr>';
    }
    html += '</tbody></table></div></div></div>';

    html += '<h4>Routing &amp; circuit breakers</h4>';
    const modelNames = Object.keys(n.routingModels);
    if (!modelNames.length) {
      html += '<p class="hint">No routing samples yet.</p>';
    } else {
      html += '<div class="obs-table-wrap"><table class="admin-table obs-table"><thead><tr>' +
        '<th>Model</th><th>Circuit</th><th>Queue active/waiting</th><th>Limit</th><th>Failures</th></tr></thead><tbody>';
      for (const name of modelNames) {
        const rm = n.routingModels[name] && typeof n.routingModels[name] === 'object' ? n.routingModels[name] : {};
        const stateStr = String(rm.circuit || rm.circuitState || rm.state || 'closed');
        const active = Number(rm.queueActive) || 0;
        const waiting = Number(rm.queueWaiting) || 0;
        const limit = Number(rm.limit != null ? rm.limit : rm.maxConcurrent) || 0;
        const failures = Number(rm.consecutiveFailures) || 0;
        html += '<tr><td>' + esc(name) + '</td><td><span class="' + esc(circuitBadgeClass(stateStr)) + '">' + esc(stateStr) + '</span></td>' +
          '<td>' + active + ' / ' + waiting + '</td><td>' + limit + '</td><td>' + failures + '</td></tr>';
      }
      html += '</tbody></table></div>';
    }

    html += '<h4>Recent requests</h4>';
    if (!n.recentRequests.length) {
      html += '<p class="hint">No requests recorded in this window.</p>';
    } else {
      html += '<div class="obs-table-wrap"><table class="admin-table obs-table"><thead><tr>' +
        '<th>Trace</th><th>Model</th><th>Status</th><th>Total ms</th><th>TTFT ms</th><th>Cost USD</th></tr></thead><tbody>';
      for (const r of n.recentRequests.slice(0, 25)) {
        const tid = String(r.traceId || '');
        html += '<tr><td><button type="button" class="link-btn obs-trace-btn" data-trace-id="' + esc(tid) + '">' +
          esc(tid.slice(0, 12) || '-') + '</button></td><td>' + esc(r.model || '-') + '</td><td>' + numText(r.statusCode) +
          '</td><td>' + esc(formatMs(r.totalMs)) + '</td><td>' + esc(formatMs(r.ttftMs)) + '</td><td>' +
          esc(formatCostUsd(r.costUsd)) + '</td></tr>';
      }
      html += '</tbody></table></div>';
    }
    html += '<div id="admin-trace-detail" class="obs-trace-detail"><p class="hint">Click a trace ID to inspect its spans.</p></div>';

    box.innerHTML = html;
    box.querySelectorAll('.obs-trace-btn').forEach((btn) => {
      btn.addEventListener('click', () => {
        loadAdminTraceSpans(btn.dataset.traceId || '').catch(() => {});
      });
    });
  }

  async function loadAdminTraceSpans(traceId) {
    const detail = byId('admin-trace-detail');
    if (!detail) return;
    const cleanId = String(traceId || '').trim();
    if (!cleanId) return;
    detail.innerHTML = '<p class="hint">Loading trace spans...</p>';
    try {
      const data = await apiFetch('/ui-api/admin/traces/' + encodeURIComponent(cleanId), 'GET');
      const spans = Array.isArray(data && data.spans) ? data.spans : [];
      let html = '<h4>Trace ' + esc(cleanId.slice(0, 16)) + ' spans (' + spans.length + ')</h4>';
      if (!spans.length) {
        html += '<p class="hint">No spans recorded for this trace.</p>';
      } else {
        html += '<div class="obs-table-wrap"><table class="admin-table obs-table"><thead><tr>' +
          '<th>Name</th><th>Span ID</th><th>Parent</th><th>Duration ms</th><th>Status</th><th>Cost USD</th></tr></thead><tbody>';
        for (const sp of spans) {
          const s = sp && typeof sp === 'object' ? sp : {};
          const attrs = s.attributes && typeof s.attributes === 'object' ? s.attributes : {};
          const sid = String(s.spanId || '');
          const pid = s.parentSpanId ? String(s.parentSpanId) : '-';
          html += '<tr><td>' + esc(s.name || '-') + '</td><td>' + esc(sid.slice(0, 16) || '-') + '</td><td>' +
            esc(pid === '-' ? '-' : pid.slice(0, 16)) + '</td><td>' +
            esc(s.durationMs != null && Number.isFinite(Number(s.durationMs)) ? Number(s.durationMs).toFixed(1) : '-') +
            '</td><td>' + esc(String(attrs.statusCode != null ? attrs.statusCode : '-')) + '</td><td>' +
            esc(formatCostUsd(attrs.costUsd)) + '</td></tr>';
        }
        html += '</tbody></table></div>';
      }
      detail.innerHTML = html;
    } catch (e) {
      detail.innerHTML = '<p class="hint">Failed to load trace spans: ' + esc(e && e.message ? e.message : e) + '</p>';
    }
  }

  function buildAdminDialog() {
    const { dlg, body } = ensureDialog('admin-dialog', 'Admin dashboard', true);
    if (dlg.dataset.p3Built === '1') {
      const hdrBtn = dlg.querySelector('.modal-head button');
      if (hdrBtn) hdrBtn.id = 'admin-close-btn';
      return dlg;
    }
    dlg.dataset.p3Built = '1';
    const hdrClose = dlg.querySelector('.modal-head button');
    if (hdrClose) hdrClose.id = 'admin-close-btn';
    body.innerHTML =
      '<div class="modal-actions" style="margin-top:0;justify-content:flex-start;align-items:center">' +
      '<button id="admin-refresh-btn" type="button" class="secondary-btn">Refresh</button>' +
      '<span id="admin-checked-at" class="hint"></span>' +
      '</div>' +
      '<section class="admin-section"><h3>Models</h3><div id="admin-models-grid" class="admin-grid"></div></section>' +
      '<section class="admin-section"><h3>Sidecars &amp; gateway</h3><div id="admin-sidecars-grid" class="admin-grid"></div></section>' +
      '<section class="admin-section"><h3>Backend slots</h3><div id="admin-slots-grid" class="admin-grid"></div></section>' +
      '<section class="admin-section"><h3>API key usage &amp; daily quotas (0 = unlimited)</h3><div class="table-wrap"><table id="admin-keys-table" class="admin-table"></table></div></section>' +
      '<section class="admin-section"><h3>Guard configuration</h3><div id="admin-guard-info" class="hint"></div></section>' +
      '<section class="admin-section"><h3>Recent upstream errors</h3><div id="admin-errors-list"></div></section>' +
      '<section class="admin-section admin-obs-section">' +
      '<h3>Observability &amp; cost</h3>' +
      '<div class="modal-actions" style="margin-top:0;justify-content:flex-start;align-items:center;flex-wrap:wrap">' +
      '<label for="admin-obs-hours"><span>Window</span></label>' +
      '<select id="admin-obs-hours"><option value="1">Last hour</option><option value="24" selected>Last 24h</option><option value="168">7 days</option></select>' +
      '<button id="admin-obs-refresh" type="button" class="secondary-btn">Refresh observability</button>' +
      '</div>' +
      '<div id="admin-obs-body"><p class="hint">Loading observability metrics...</p></div>' +
      '</section>';
    byId('admin-refresh-btn').addEventListener('click', () => { loadAdminOverview().catch(() => {}); });
    byId('admin-obs-refresh').addEventListener('click', () => { loadAdminObservability().catch(() => {}); });
    byId('admin-obs-hours').addEventListener('change', () => { loadAdminObservability().catch(() => {}); });
    return dlg;
  }

  function openAdminDialog() {
    const dlg = buildAdminDialog();
    openDlg(dlg);
    loadAdminOverview().catch(() => {});
    loadAdminObservability().catch(() => {});
  }

  function renderEvalSuitesList() {
    const list = byId('eval-suites-list');
    if (!list) return;
    list.replaceChildren();
    if (!evalSuites.length) {
      list.appendChild(el('p', 'hint', 'No saved eval suites yet. Write or edit a JSON suite below and Save.'));
      return;
    }
    for (const s of evalSuites) {
      if (!s || !s.id) continue;
      const row = el('div', 'eval-item');
      row.style.margin = '6px 0';
      const name = String(s.name || s.id);
      const n = Array.isArray(s.items) ? s.items.length : 0;
      row.appendChild(el('strong', '', name));
      row.appendChild(el('span', 'hint', ' (' + n + ' items)' + (evalEditingSuiteId === s.id ? ' [editing]' : '')));
      row.appendChild(document.createTextNode(' '));
      const loadBtn = makeBtn('Load', 'secondary-btn eval-load-btn', () => {
        evalEditingSuiteId = s.id;
        evalEditingCreatedAt = s.createdAt || Date.now();
        byId('eval-suite-name').value = s.name || '';
        byId('eval-suite-items').value = formatEvalSuiteText(s.items || []);
        setText('eval-form-status', 'Editing suite ' + name);
        renderEvalSuitesList();
      });
      const runShortcut = makeBtn('Run', 'secondary-btn eval-run-shortcut-btn', () => {
        byId('eval-run-suite-select').value = s.id;
        startEvalRun(s.id).catch(() => {});
      });
      const delBtn = el('button', 'secondary-btn eval-delete-btn', 'Delete');
      delBtn.type = 'button';
      attachTwoStep(delBtn, async () => {
        await apiFetch('/ui-api/kv/eval_suite/' + encodeURIComponent(s.id), 'DELETE');
        if (evalEditingSuiteId === s.id) clearEvalSuiteForm();
        await loadEvalSuites();
        toast('Deleted eval suite', 'success');
      });
      row.appendChild(loadBtn);
      row.appendChild(runShortcut);
      row.appendChild(delBtn);
      list.appendChild(row);
    }
  }

  function clearEvalSuiteForm() {
    evalEditingSuiteId = null;
    evalEditingCreatedAt = null;
    byId('eval-suite-name').value = '';
    byId('eval-suite-items').value = formatEvalSuiteText(SAMPLE_EVAL_ITEMS);
    setText('eval-form-status', '');
    renderEvalSuitesList();
  }

  function renderEvalSuiteSelects() {
    const sel = byId('eval-run-suite-select');
    if (sel) {
      const prior = sel.value || (evalEditingSuiteId || '');
      sel.replaceChildren();
      const blank = el('option', '', 'Select suite...');
      blank.value = '';
      sel.appendChild(blank);
      for (const s of evalSuites) {
        if (!s || !s.id) continue;
        const o = el('option', '', (s.name || s.id) + ' (' + (Array.isArray(s.items) ? s.items.length : 0) + ')');
        o.value = s.id;
        sel.appendChild(o);
      }
      if (prior && evalSuites.some((s) => s && s.id === prior)) sel.value = prior;
    }
    renderEvalSuitesList();
  }

  async function loadEvalSuites() {
    try {
      const data = await apiFetch('/ui-api/kv/eval_suite', 'GET');
      evalSuites = (Array.isArray(data.items) ? data.items : []).filter((s) => s && s.id && typeof s.name === 'string');
    } catch (e) {
      evalSuites = [];
      setText('eval-form-status', 'Could not load suites: ' + String(e.message || e));
    }
    renderEvalSuiteSelects();
  }

  function renderEvalRunsSelects() {
    for (const id of ['eval-run-a', 'eval-run-b']) {
      const sel = byId(id);
      if (!sel) continue;
      const prior = sel.value;
      sel.replaceChildren();
      for (const r of evalRuns) {
        if (!r || !r.id) continue;
        let when = '';
        try { when = r.finishedAt ? new Date(r.finishedAt).toLocaleDateString() : ''; } catch {}
        const o = el('option', '', (r.suiteName || 'Suite') + ' - ' + (r.model || '') + ' - ' + when + ' (' + Math.round((r.passRate || 0)) + '%)');
        o.value = r.id;
        sel.appendChild(o);
      }
      if (prior && evalRuns.some((r) => r && r.id === prior)) sel.value = prior;
    }
    const aSel = byId('eval-run-a');
    const bSel = byId('eval-run-b');
    if (aSel && !aSel.value && evalRuns[1]) aSel.value = evalRuns[1].id;
    if (bSel && !bSel.value && evalRuns[0]) bSel.value = evalRuns[0].id;
  }

  async function loadEvalRuns() {
    try {
      const data = await apiFetch('/ui-api/kv/eval_run', 'GET');
      evalRuns = (Array.isArray(data.items) ? data.items : []).filter((r) => r && r.id);
      evalRuns.sort((x, y) => (Number(y.finishedAt || y.updatedAt) || 0) - (Number(x.finishedAt || x.updatedAt) || 0));
    } catch {
      evalRuns = [];
    }
    renderEvalRunsSelects();
  }

  function deltaClass(n) {
    if (n == null || Number(n) === 0) return '';
    return Number(n) > 0 ? 'delta-pos' : 'delta-neg';
  }

  function applyDeltaColor(node, n) {
    if (n == null || Number(n) === 0) return;
    node.classList.add(deltaClass(n));
    node.style.color = Number(n) > 0 ? '#4ade80' : '#f87171';
  }

  function signedNum(n) {
    const v = Number(n) || 0;
    return (v > 0 ? '+' : '') + v;
  }

  function renderEvalResults(run) {
    const box = byId('eval-results');
    if (!box) return;
    box.replaceChildren();
    if (!run || typeof run !== 'object') {
      box.appendChild(el('p', 'hint', 'No eval runs yet. Select a suite and model, then click Run suite.'));
      return;
    }
    lastViewedRunId = run.id || lastViewedRunId;
    box.appendChild(el('h4', '', 'Model ' + (run.model || '') + ' | avg score ' + (run.avgScore != null ? run.avgScore : 0) + ' | pass rate ' + (run.passRate != null ? run.passRate : 0) + '% | avg ' + (run.avgTokPerSec || 0) + ' tok/s'));

    if (evalRuns.length > 1) {
      const det = el('details', 'eval-history');
      det.style.margin = '6px 0';
      det.appendChild(el('summary', '', 'Recent runs (' + evalRuns.length + ') - click to view'));
      for (const r of evalRuns.slice(0, 30)) {
        const btn = makeBtn((r.suiteName || 'Suite') + ' / ' + (r.model || '') + ' / pass ' + (r.passRate || 0) + '%', 'secondary-btn', () => renderEvalResults(r));
        btn.style.display = 'block';
        btn.style.margin = '4px 0';
        det.appendChild(btn);
      }
      box.appendChild(det);
    }

    const wrap = el('div', 'table-wrap');
    const table = el('table', 'admin-table');
    const thead = el('thead');
    const hr = el('tr');
    for (const label of ['#', 'Prompt', 'Score', 'Result', 'tok/s', 'Answer']) hr.appendChild(el('th', '', label));
    thead.appendChild(hr);
    table.appendChild(thead);
    const tbody = el('tbody');
    (Array.isArray(run.results) ? run.results : []).forEach((res, idx) => {
      const tr = el('tr');
      tr.appendChild(el('td', '', String(idx + 1)));
      const p = String(res.prompt || '');
      tr.appendChild(el('td', '', p.length > 80 ? p.slice(0, 80) + '...' : p));
      tr.appendChild(el('td', '', String(res.score != null ? res.score : 0) + (res.judgeScore ? ' (judge ' + res.judgeScore + ')' : '')));
      const tdPass = el('td');
      tdPass.appendChild(el('span', 'status-pill ' + (res.passed ? 'ok' : 'bad'), res.passed ? 'Pass' : 'Fail'));
      tr.appendChild(tdPass);
      tr.appendChild(el('td', '', String(res.tokPerSec || 0)));
      const tdAns = el('td');
      const det = el('details');
      det.appendChild(el('summary', '', 'View'));
      const pre = el('pre', '', String(res.answer || ''));
      pre.style.whiteSpace = 'pre-wrap';
      pre.style.maxWidth = '480px';
      pre.style.maxHeight = '260px';
      pre.style.overflow = 'auto';
      det.appendChild(pre);
      tdAns.appendChild(det);
      tr.appendChild(tdAns);
      tbody.appendChild(tr);
    });
    table.appendChild(tbody);
    wrap.appendChild(table);
    box.appendChild(wrap);

    const gateBar = el('div', 'modal-actions eval-gate-bar');
    gateBar.style.cssText = 'margin-top:10px;justify-content:flex-start;align-items:center;flex-wrap:wrap';
    const gateLabel = el('label', '', 'Min pass %');
    const gateInput = el('input', '');
    gateInput.id = 'eval-gate-min-pass';
    gateInput.type = 'number';
    gateInput.min = '0';
    gateInput.max = '100';
    gateInput.step = '1';
    gateInput.value = '80';
    gateLabel.appendChild(gateInput);
    gateBar.appendChild(gateLabel);
    const gateBtn = el('button', 'secondary-btn', 'Check eval gate');
    gateBtn.type = 'button';
    gateBtn.id = 'eval-gate-check-btn';
    gateBar.appendChild(gateBtn);
    const gateVerdict = el('p', 'hint', 'Gate not checked yet');
    gateVerdict.id = 'eval-gate-verdict';
    gateBar.appendChild(gateVerdict);
    box.appendChild(gateBar);

    gateBtn.addEventListener('click', () => {
      const pctRaw = Number(gateInput.value);
      const minPassRate = Number.isFinite(pctRaw) ? Math.min(100, Math.max(0, pctRaw)) / 100 : 0.8;
      const aId = byId('eval-run-a')?.value || '';
      const candidate = aId ? (evalRuns.find((r) => r && r.id === aId) || null) : null;
      const baseline = candidate && candidate.id !== run.id ? candidate : null;
      const verdict = evalGateVerdict(run, { minPassRate, maxRegressions: 0, baseline });
      gateVerdict.className = verdict.pass ? 'eval-gate-pass' : 'eval-gate-fail';
      gateVerdict.textContent = verdict.pass ? 'Gate PASS' : 'Gate FAIL: ' + verdict.reasons.join('; ');
    });
  }

  function renderEvalComparison() {
    const box = byId('eval-compare-result');
    if (!box) return;
    box.replaceChildren();
    const aId = byId('eval-run-a')?.value || '';
    const bId = byId('eval-run-b')?.value || '';
    const runA = evalRuns.find((r) => r && r.id === aId);
    const runB = evalRuns.find((r) => r && r.id === bId);
    if (!runA || !runB) { box.appendChild(el('p', 'hint', 'Select two completed runs to compare.')); return; }
    const cmp = compareEvalRuns(runA, runB);
    const summary = el('div', 'admin-card');
    summary.style.marginBottom = '10px';
    const line1 = el('span', '', 'Avg score delta: ' + signedNum(cmp.avgScoreDelta));
    applyDeltaColor(line1, cmp.avgScoreDelta);
    const line2 = el('span', '', '  |  Pass rate delta: ' + signedNum(cmp.passRateDelta) + ' pp');
    applyDeltaColor(line2, cmp.passRateDelta);
    const line3 = el('span', '', '  |  Avg tok/s delta: ' + signedNum(cmp.avgTokPerSecDelta));
    applyDeltaColor(line3, cmp.avgTokPerSecDelta);
    summary.appendChild(line1);
    summary.appendChild(line2);
    summary.appendChild(line3);
    box.appendChild(summary);

    const wrap = el('div', 'table-wrap');
    const table = el('table', 'admin-table');
    const thead = el('thead');
    const hr = el('tr');
    for (const label of ['Prompt', 'Run A score', 'Run B score', 'Delta (B - A)']) hr.appendChild(el('th', '', label));
    thead.appendChild(hr);
    table.appendChild(thead);
    const tbody = el('tbody');
    for (const row of cmp.rows) {
      const tr = el('tr');
      tr.appendChild(el('td', '', row.prompt.length > 90 ? row.prompt.slice(0, 90) + '...' : row.prompt));
      tr.appendChild(el('td', '', row.scoreA == null ? '-' : String(row.scoreA)));
      tr.appendChild(el('td', '', row.scoreB == null ? '-' : String(row.scoreB)));
      const tdD = el('td', '', row.delta == null ? '-' : signedNum(row.delta));
      applyDeltaColor(tdD, row.delta);
      tr.appendChild(tdD);
      tbody.appendChild(tr);
    }
    table.appendChild(tbody);
    wrap.appendChild(table);
    box.appendChild(wrap);
  }

  async function startEvalRun(suiteIdOpt) {
    if (evalRunning) { toast('An eval run is already running', 'info'); return; }
    const sid = suiteIdOpt || byId('eval-run-suite-select')?.value || '';
    const suite = evalSuites.find((s) => s && s.id === sid);
    if (!suite) { toast('Select an eval suite to run first', 'error'); return; }
    const parsed = parseEvalItems(suite.items);
    if (!parsed.ok) { setStatus('eval-form-status', parsed.error, true); return; }
    const model = byId('eval-run-model')?.value || (core() && core().getActiveThread && core().getActiveThread()?.model) || '';
    if (!model) { toast('Select a model to run the eval with', 'error'); return; }
    if (!core() || typeof core().runCompletion !== 'function') { toast('Model runner not available yet', 'error'); return; }

    const P3L = globalThis.Pack3Logic;
    const runPool = P3L && P3L.runPool ? P3L.runPool.bind(P3L) : null;
    if (!runPool) { toast('Pack3Logic.runPool not available', 'error'); return; }

    evalRunning = true;
    evalAbortController = new AbortController();
    const startBtn = byId('eval-start-run-btn');
    if (startBtn) { startBtn.disabled = true; startBtn.textContent = 'Running...'; }
    const stopBtn = byId('eval-stop-btn');
    if (stopBtn) stopBtn.disabled = false;
    setText('eval-progress', 'Completed 0 / ' + parsed.items.length);
    const startedAt = Date.now();
    const modelUsed = model;
    const items = parsed.items;
    const useJudge = byId('eval-judge-check')?.checked === true;
    let doneCount = 0;
    let avgSum = 0;

    try {
      const results = await runPool(items, 2, async (item) => {
        let r = { ok: false, text: '', tokPerSec: 0, error: 'completion failed' };
        try {
          r = await core().runCompletion({
            model: modelUsed,
            messages: [{ role: 'user', content: item.prompt }],
            params: { temperature: 0.2, max_tokens: 2048 },
            signal: evalAbortController ? evalAbortController.signal : undefined,
          });
        } catch (e) { r = { ok: false, text: '', tokPerSec: 0, error: String(e && e.message || e) }; }
        const text = String(r && r.text ? r.text : '');
        let sc = P3L.scoreEvalAnswer(text, item);
        let score = sc.score;
        let passed = sc.passed;
        let judgeScore;
        if (useJudge && r && r.ok && text.trim()) {
          try {
            const jRes = await core().runCompletion({
              model: modelUsed,
              messages: [
                { role: 'system', content: 'You are an impartial grader. Score the answer quality from 1 to 10 for correctness, completeness, and relevance. Reply with ONLY an integer 1-10.' },
                { role: 'user', content: 'Question:\n' + item.prompt.slice(0, 4000) + '\n\nAnswer:\n' + text.slice(0, 8000) },
              ],
              params: { temperature: 0, max_tokens: 16 },
              signal: evalAbortController ? evalAbortController.signal : undefined,
            });
            if (jRes && jRes.ok && jRes.text) {
              const m = String(jRes.text).match(/\b(\d{1,2})\b/);
              const j = m ? Number(m[1]) : NaN;
              if (j >= 1 && j <= 10) {
                judgeScore = j;
                score = round3(0.5 * sc.score + 0.5 * (j / 10));
                passed = score >= 0.6;
              }
            }
          } catch {}
        }
        doneCount += 1;
        avgSum += score;
        setText('eval-progress', 'Completed ' + doneCount + ' / ' + items.length + ' (avg score ' + (avgSum / doneCount).toFixed(3) + ')');
        const row = {
          prompt: item.prompt,
          answer: (text || (r && r.error ? 'Error: ' + r.error : '')).slice(0, 6000),
          score,
          passed,
          tokPerSec: Number(r && r.tokPerSec) || 0,
        };
        if (judgeScore !== undefined) row.judgeScore = judgeScore;
        return row;
      });

      const n = results.length || 1;
      const passCount = results.filter((r) => r && r.passed).length;
      const tpsSum = results.reduce((acc, r) => acc + (Number(r && r.tokPerSec) || 0), 0);
      const run = {
        id: 'evalrun-' + randomHex(16),
        suiteId: suite.id,
        suiteName: String(suite.name || suite.id).slice(0, 100),
        model: modelUsed,
        startedAt,
        finishedAt: Date.now(),
        avgScore: round3(results.reduce((acc, r) => acc + (Number(r && r.score) || 0), 0) / n),
        passRate: round1((passCount / n) * 100),
        avgTokPerSec: round1(tpsSum / n),
        results,
      };
      if (JSON.stringify(run).length > 1200000) {
        run.results = run.results.map((r) => Object.assign({}, r, { answer: r.answer.slice(0, 2000) }));
      }
      if (JSON.stringify(run).length > 1300000) {
        run.results = run.results.map((r) => Object.assign({}, r, { answer: r.answer.slice(0, 800) }));
      }
      try {
        await apiFetch('/ui-api/kv/eval_run/' + encodeURIComponent(run.id), 'PUT', run);
        setText('eval-progress', 'Completed ' + doneCount + ' / ' + items.length + ' - saved');
      } catch (e) {
        setText('eval-progress', 'Completed ' + doneCount + ' / ' + items.length + ' (save failed: ' + String(e.message || e) + ')');
      }
      await loadEvalRuns();
      const aSel = byId('eval-run-a');
      const bSel = byId('eval-run-b');
      if (bSel) bSel.value = run.id;
      if (aSel && aSel.value === run.id && evalRuns[1]) aSel.value = evalRuns[1].id;
      renderEvalResults(run);
      toast('Eval run complete: pass rate ' + run.passRate + '%', 'success');
    } finally {
      evalRunning = false;
      evalAbortController = null;
      if (startBtn) { startBtn.disabled = false; startBtn.textContent = 'Run suite'; }
      if (stopBtn) stopBtn.disabled = true;
    }
  }

  function buildEvalDialog() {
    const { dlg, body } = ensureDialog('eval-dialog', 'Evaluation harness', true, 'eval-close-btn');
    if (dlg.dataset.p3Built === '1') return dlg;
    dlg.dataset.p3Built = '1';
    body.innerHTML =
      '<div class="eval-layout">' +
      '<section class="admin-section"><div class="key-list-head"><h3>Saved suites</h3><button id="eval-new-suite-btn" type="button" class="secondary-btn">New suite</button></div><div id="eval-suites-list"></div></section>' +
      '<section class="admin-section"><h3>Edit suite</h3>' +
      '<p class="hint">JSON array of up to 50 items: {"prompt": "...", "mustInclude"?: [...], "mustExclude"?: [...], "keywords"?: [...], "reference"?: "..."}</p>' +
      '<label style="display:block;margin:6px 0"><span>Suite name</span><input id="eval-suite-name" type="text" maxlength="100" placeholder="Math basics" style="width:100%"></label>' +
      '<textarea id="eval-suite-items" rows="9" style="width:100%;font-family:monospace" spellcheck="false"></textarea>' +
      '<div class="modal-actions" style="justify-content:flex-start">' +
      '<button id="eval-add-sample-btn" type="button" class="secondary-btn">Add sample items</button>' +
      '<button id="eval-save-suite-btn" type="button">Save suite</button>' +
      '</div>' +
      '<div id="eval-form-status" class="modal-status" role="status"></div>' +
      '</section>' +
      '<section class="admin-section"><h3>Run suite</h3>' +
      '<div class="prefs-grid">' +
      '<label><span>Suite</span><select id="eval-run-suite-select"></select></label>' +
      '<label><span>Model</span><select id="eval-run-model"></select></label>' +
      '</div>' +
      '<label class="check-row" style="margin:8px 0"><input id="eval-judge-check" type="checkbox"><span>Use LLM judge (slower)</span></label>' +
      '<div class="modal-actions" style="justify-content:flex-start">' +
      '<button id="eval-start-run-btn" type="button">Run suite</button>' +
      '<button id="eval-stop-btn" type="button" class="secondary-btn" disabled>Stop run</button>' +
      '</div>' +
      '<div id="eval-progress" class="modal-status" role="status">Idle</div>' +
      '</section>' +
      '<section class="admin-section"><h3>Results</h3><div id="eval-results"></div></section>' +
      '<section class="admin-section"><h3>Compare runs</h3>' +
      '<div class="prefs-grid">' +
      '<label><span>Run A (baseline)</span><select id="eval-run-a"></select></label>' +
      '<label><span>Run B (candidate)</span><select id="eval-run-b"></select></label>' +
      '</div>' +
      '<button id="eval-compare-btn" type="button" class="secondary-btn" style="margin:8px 0">Compare runs</button>' +
      '<div id="eval-compare-result"></div>' +
      '</section>' +
      '</div>';

    byId('eval-suite-items').value = formatEvalSuiteText(SAMPLE_EVAL_ITEMS);
    byId('eval-add-sample-btn').addEventListener('click', () => {
      const parsed = parseEvalItems(byId('eval-suite-items').value);
      const existing = parsed.ok ? parsed.items : [];
      const merged = existing.concat(SAMPLE_EVAL_ITEMS).slice(0, 50);
      byId('eval-suite-items').value = formatEvalSuiteText(merged);
    });
    byId('eval-new-suite-btn').addEventListener('click', clearEvalSuiteForm);
    byId('eval-save-suite-btn').addEventListener('click', async () => {
      const name = byId('eval-suite-name').value.trim();
      if (!name) { setStatus('eval-form-status', 'Enter a suite name', true); return; }
      const parsed = parseEvalItems(byId('eval-suite-items').value);
      if (!parsed.ok) { setStatus('eval-form-status', parsed.error, true); return; }
      const id = evalEditingSuiteId ? safeResourceId(evalEditingSuiteId, 'evalsuite') : ('evalsuite-' + randomHex(16));
      const now = Date.now();
      const bodyObj = { id, name: name.slice(0, 100), items: parsed.items, createdAt: evalEditingCreatedAt || now, updatedAt: now };
      const btn = byId('eval-save-suite-btn');
      btn.disabled = true;
      try {
        await apiFetch('/ui-api/kv/eval_suite/' + encodeURIComponent(id), 'PUT', bodyObj);
        evalEditingSuiteId = id;
        evalEditingCreatedAt = bodyObj.createdAt;
        setStatus('eval-form-status', 'Saved suite ' + name);
        toast('Eval suite saved', 'success');
        await loadEvalSuites();
        byId('eval-run-suite-select').value = id;
      } catch (e) {
        setStatus('eval-form-status', 'Save failed: ' + String(e.message || e), true);
      } finally { btn.disabled = false; }
    });
    byId('eval-start-run-btn').addEventListener('click', () => { startEvalRun().catch((e) => toast(String(e.message || e), 'error')); });
    byId('eval-stop-btn').addEventListener('click', () => {
      if (evalAbortController) { try { evalAbortController.abort(); } catch {} }
      toast('Stopping eval run...', 'info');
    });
    byId('eval-compare-btn').addEventListener('click', renderEvalComparison);
    return dlg;
  }

  async function openEvalDialog() {
    const dlg = buildEvalDialog();
    populateModelSelect(byId('eval-run-model'), (core() && core().getActiveThread && core().getActiveThread()?.model) || undefined);
    openDlg(dlg);
    await Promise.allSettled([loadEvalSuites(), loadEvalRuns()]);
    renderEvalSuitesList();
    if (lastViewedRunId) {
      const found = evalRuns.find((r) => r && r.id === lastViewedRunId);
      if (found) renderEvalResults(found);
      else renderEvalResults(evalRuns[0] || null);
    } else renderEvalResults(evalRuns[0] || null);
  }

  function getPersonasFromLocal() {
    try {
      const raw = localStorage.getItem('cowabunga:personas:v1');
      const arr = raw ? JSON.parse(raw) : [];
      return Array.isArray(arr) ? arr : [];
    } catch { return []; }
  }

  async function downloadFullBackup() {
    const statusId = 'backup-status';
    setText(statusId, 'Preparing backup...');
    let serverBundle = {};
    try { serverBundle = await apiFetch('/ui-api/backup', 'GET'); } catch (e) { serverBundle = {}; }
    const c = core();
    let localBrowser = {};
    try { localBrowser = (c && c.getLocalLibraryData ? c.getLocalLibraryData() : null) || {}; } catch {}
    let localThreads = [];
    try { localThreads = (c && c.getThreads ? c.getThreads() : []) || []; } catch {}
    const prefs = serverBundle.preferences != null ? serverBundle.preferences : getPrefsSafe();
    const chats = Array.isArray(serverBundle.chats) && serverBundle.chats.length ? serverBundle.chats : localThreads;
    const kv = serverBundle.kv && typeof serverBundle.kv === 'object' ? serverBundle.kv : {};
    const bundle = {
      app: 'cowabungaai',
      version: 3,
      exportedAt: new Date().toISOString(),
      preferences: prefs,
      kv,
      chats,
      browser: Object.assign({}, localBrowser, { personas: getPersonasFromLocal() }),
    };
    const fname = 'cowabunga-backup-' + stampForFilename() + '.json';
    downloadBlob(fname, JSON.stringify(bundle, null, 2), 'application/json');
    setStatus(statusId, 'Backup downloaded (' + chats.length + ' chats)');
    toast('Backup downloaded', 'success');
  }

  function activeThreadForExport() {
    const c = core();
    const t = c && c.getActiveThread ? c.getActiveThread() : null;
    const hasMsgs = t && ((Array.isArray(t.messages) && t.messages.length) || (Array.isArray(t.branches) && t.branches.some((b) => Array.isArray(b.messages) && b.messages.length)));
    if (!t || !hasMsgs) { toast('Open a chat with messages to export', 'info'); return null; }
    return t;
  }

  function exportBranchesMarkdown() {
    const t = activeThreadForExport();
    if (!t || !globalThis.Pack3Logic) return;
    const md = globalThis.Pack3Logic.buildBranchTreeMarkdown(t);
    downloadBlob(fileSlug(t.title) + '-' + stampForFilename() + '.md', md, 'text/markdown;charset=utf-8');
    toast('Exported all branches as Markdown', 'success');
  }

  function exportHtml() {
    const t = activeThreadForExport();
    if (!t || !globalThis.Pack3Logic) return;
    const html = globalThis.Pack3Logic.buildChatHtmlExport(t);
    downloadBlob(fileSlug(t.title) + '-' + stampForFilename() + '.html', html, 'text/html;charset=utf-8');
    toast('Exported HTML', 'success');
  }

  function printHtmlExport() {
    const t = activeThreadForExport();
    if (!t || !globalThis.Pack3Logic) return;
    const html = globalThis.Pack3Logic.buildChatHtmlExport(t);
    const iframe = el('iframe');
    iframe.style.position = 'fixed';
    iframe.style.right = '0';
    iframe.style.bottom = '0';
    iframe.style.width = '0';
    iframe.style.height = '0';
    iframe.style.border = '0';
    iframe.setAttribute('aria-hidden', 'true');
    let printed = false;
    const doPrint = () => {
      if (printed) return;
      printed = true;
      try {
        if (iframe.contentWindow) { iframe.contentWindow.focus(); iframe.contentWindow.print(); }
      } catch (e) { toast('Print dialog blocked: ' + String(e.message || e), 'error'); }
      setTimeout(() => { try { iframe.remove(); } catch {} }, 60000);
    };
    iframe.addEventListener('load', () => setTimeout(doPrint, 50));
    document.body.appendChild(iframe);
    iframe.srcdoc = html;
    setTimeout(() => { if (!printed) doPrint(); }, 1500);
    toast('Preparing print dialog...', 'info');
  }

  function exportBranchesJson() {
    const t = activeThreadForExport();
    if (!t) return;
    const payload = { format: 'cowabunga-thread-branches/v1', exportedAt: new Date().toISOString(), thread: t };
    downloadBlob(fileSlug(t.title) + '-' + stampForFilename() + '.json', JSON.stringify(payload, null, 2), 'application/json');
    toast('Exported chat JSON with branches', 'success');
  }

  function buildBackupDialog() {
    const { dlg, body } = ensureDialog('backup-dialog', 'Backup, restore & export', false, 'backup-close-btn');
    if (dlg.dataset.p3Built === '1') return dlg;
    dlg.dataset.p3Built = '1';
    body.innerHTML =
      '<section class="admin-section"><h3>Full server backup</h3>' +
      '<p class="hint">Includes server preferences, saved KV data (personas, schedules, MCP servers, OpenAPI tools, eval suites/runs, feedback) and chats, plus browser prompt library, parameter presets, preferences and personas.</p>' +
      '<button id="backup-download-btn" type="button">Download backup (.json)</button>' +
      '</section>' +
      '<section class="admin-section"><h3>Restore from backup file</h3>' +
      '<input id="backup-file-input" type="file" accept=".json,application/json">' +
      '<div style="margin-top:8px"><button id="backup-restore-btn" type="button" disabled>Restore selected file</button></div>' +
      '<div id="backup-summary" class="modal-sub" style="margin-top:8px"></div>' +
      '<div id="backup-status" class="modal-status" role="status"></div>' +
      '</section>' +
      '<section class="admin-section"><h3>Export current chat</h3>' +
      '<div class="modal-actions" style="justify-content:flex-start;flex-wrap:wrap">' +
      '<button id="export-branches-md-btn" type="button" class="secondary-btn">Export all branches Markdown</button>' +
      '<button id="export-html-btn" type="button" class="secondary-btn">Download HTML</button>' +
      '<button id="export-print-btn" type="button" class="secondary-btn">Print / Save PDF</button>' +
      '<button id="export-branches-json-btn" type="button" class="secondary-btn">Export JSON with branches</button>' +
      '</div></section>';

    byId('backup-download-btn').addEventListener('click', () => { downloadFullBackup().catch((e) => setStatus('backup-status', String(e.message || e), true)); });
    byId('backup-file-input').addEventListener('change', async (e) => {
      const input = e.target;
      const file = input && input.files && input.files[0];
      pendingRestoreNorm = null;
      pendingRestoreRaw = null;
      byId('backup-restore-btn').disabled = true;
      setText('backup-summary', '');
      if (!file) return;
      if (file.size > 30000000) { setStatus('backup-status', 'File exceeds 30 MB limit', true); setText('backup-status', 'File exceeds 30 MB limit'); return; }
      try {
        const text = await file.text();
        const parsed = JSON.parse(text);
        const res = globalThis.Pack3Logic.validateBackupBundle(parsed);
        if (!res.ok) {
          setText('backup-summary', res.errors.join('; '));
          setStatus('backup-status', 'Invalid backup file', true);
          return;
        }
        pendingRestoreNorm = res.normalized;
        pendingRestoreRaw = parsed;
        const kvCounts = [];
        for (const [k, arr] of Object.entries(res.normalized.kv || {})) kvCounts.push(k + ': ' + arr.length);
        const chatCount = Array.isArray(res.normalized.chats) ? res.normalized.chats.length : 0;
        const prefsText = res.normalized.preferences ? 'yes' : 'no';
        setText('backup-summary', 'Ready to restore - KV items [' + (kvCounts.join(', ') || 'none') + '], ' + chatCount + ' chats, preferences included: ' + prefsText + '. Browser prompts/presets/personas ' + (res.normalized.browser ? 'included' : 'not in file') + '.');
        setStatus('backup-status', 'Backup validated');
        byId('backup-restore-btn').disabled = false;
      } catch (err) {
        setStatus('backup-status', 'Could not read file: ' + String(err.message || err), true);
        setText('backup-summary', '');
      }
    });

    byId('backup-restore-btn').addEventListener('click', async () => {
      if (!pendingRestoreNorm) return;
      const btn = byId('backup-restore-btn');
      btn.disabled = true;
      setText('backup-status', 'Restoring...');
      try {
        await apiFetch('/ui-api/restore', 'POST', {
          preferences: pendingRestoreNorm.preferences || {},
          kv: pendingRestoreNorm.kv || {},
          chats: pendingRestoreNorm.chats || [],
        });
        const c = core();
        const b = pendingRestoreNorm.browser;
        if (b && c && typeof c.applyLocalLibraryData === 'function') {
          try { c.applyLocalLibraryData(b); } catch {}
        }
        if (b && Array.isArray(b.personas)) {
          try { localStorage.setItem('cowabunga:personas:v1', JSON.stringify(b.personas.slice(0, 200))); } catch {}
        }
        if (pendingRestoreNorm.preferences && c && typeof c.updatePrefs === 'function') {
          try { c.updatePrefs(pendingRestoreNorm.preferences); } catch {}
        }
        setStatus('backup-status', 'Restore complete');
        toast('Restore complete. Reloading chats...', 'success');
        setTimeout(() => {
          if (globalThis.__CB_PACK3_NO_RELOAD) return;
          if (window.__CB_PACK3_NO_RELOAD || window.__CB_NO_RELOAD) return;
          try { window.location.reload(); } catch {}
        }, 1200);
      } catch (e) {
        setStatus('backup-status', 'Restore failed: ' + String(e.message || e), true);
        toast('Restore failed: ' + String(e.message || e), 'error');
        btn.disabled = false;
      }
    });

    byId('export-branches-md-btn').addEventListener('click', exportBranchesMarkdown);
    byId('export-html-btn').addEventListener('click', exportHtml);
    byId('export-print-btn').addEventListener('click', printHtmlExport);
    byId('export-branches-json-btn').addEventListener('click', exportBranchesJson);
    return dlg;
  }

  function openBackupDialog() {
    const dlg = buildBackupDialog();
    openDlg(dlg);
  }

  function collectPaletteItems() {
    const c = core();
    const safeCall = (fn, fallback) => { try { return fn ? fn() : fallback; } catch { return fallback; } };
    const lib = safeCall(() => c && c.getLocalLibraryData && c.getLocalLibraryData(), null) || {};
    return buildPaletteItems({
      threads: safeCall(() => c && c.getThreads && c.getThreads(), []),
      models: safeCall(() => c && c.getModels && c.getModels(), []),
      paramPresets: lib.paramPresets,
      prompts: lib.prompts,
    });
  }

  function applyPresetFromPalette(data) {
    const c = core();
    const sel = byId('param-preset-select');
    if (sel) {
      const opt = Array.from(sel.options || []).find((o) => (data.id && o.value === data.id) || o.textContent.trim().toLowerCase() === data.name.toLowerCase());
      if (opt) {
        sel.value = opt.value;
        try { sel.dispatchEvent(new Event('change', { bubbles: true })); } catch {}
        toast('Applied preset ' + data.name, 'success');
        return;
      }
    }
    if (c && typeof c.applyParamPreset === 'function') {
      if (c.applyParamPreset(data.name)) toast('Applied preset ' + data.name, 'success');
      else toast('Preset not found: ' + data.name, 'error');
    }
  }

  function clickExisting(id) {
    const btn = byId(id);
    if (btn) { btn.click(); return true; }
    return false;
  }

  function runStaticAction(actionId) {
    const c = core();
    switch (actionId) {
      case 'new-chat':
        if (!clickExisting('new-chat') && c && c.createThread) c.createThread({});
        break;
      case 'zen':
        clickExisting('zen-toggle');
        break;
      case 'incognito':
        if (c && typeof c.toggleIncognito === 'function') c.toggleIncognito();
        else clickExisting('incognito-toggle');
        break;
      case 'prefs':
        if (!clickExisting('preferences-btn')) syncPrefInputs();
        break;
      case 'personas':
        if (!clickExisting('personas-btn')) {
          const pd = byId('personas-dialog');
          if (pd) openDlg(pd); else toast('Personas panel not loaded yet', 'info');
        }
        break;
      case 'compare':
        if (!clickExisting('compare-replies-btn')) toast('Open Compare from a chat with messages', 'info');
        break;
      case 'arena':
        if (!clickExisting('arena-btn')) toast('Arena panel not loaded yet', 'info');
        break;
      case 'council':
        if (!clickExisting('council-btn')) toast('Council panel not loaded yet', 'info');
        break;
      case 'routing': openRoutingDialog(); break;
      case 'prompt-editor': if (!clickExisting('prompt-editor-btn')) globalThis.Pack3ChatImpl?.openPromptEditor?.(); break;
      case 'mcp': openMcpDialog(); break;
      case 'openapi': openOpenApiDialog(); break;
      case 'schedules': openSchedulesDialog(); break;
      case 'admin': openAdminDialog(); break;
      case 'eval': openEvalDialog(); break;
      case 'backup': openBackupDialog(); break;
      case 'compact':
        if (!clickExisting('compact-chat-btn')) toast('Compact button not loaded yet', 'info');
        break;
      case 'export-md':
        if (!clickExisting('export-md-btn')) exportBranchesMarkdown();
        break;
      case 'shortcuts': openShortcutsDialog(); break;
      case 'theme': {
        const cur = getPrefsSafe().theme || 'dark';
        const next = cur === 'dark' ? 'light' : (cur === 'light' ? 'contrast' : 'dark');
        if (c && c.updatePrefs) { c.updatePrefs({ theme: next }); toast('Theme: ' + next, 'success'); }
        break;
      }
      case 'code-interp':
        clickExisting('code-interp-toggle-btn');
        break;
      case 'sync-chats':
        if (!clickExisting('sync-chats-btn')) toast('Sync chats runs from Preferences when enabled', 'info');
        break;
      default:
        break;
    }
  }

  function runPaletteItem(item) {
    if (!item) return;
    const c = core();
    closeDlg(byId('command-palette-dialog'));
    try {
      if (item.kind === 'Chat') { if (c && c.switchThread) c.switchThread(item.data.id); }
      else if (item.kind === 'Model') { if (c && c.switchModel) { c.switchModel(item.data.model); toast('Switched model to ' + item.data.model, 'success'); } }
      else if (item.kind === 'Preset') applyPresetFromPalette(item.data);
      else if (item.kind === 'Prompt') {
        const template = item.data.template || item.label;
        const cur = (c && c.getComposerText && c.getComposerText()) || '';
        const filled = template.replace(/\{\{\s*input\s*\}\}/g, cur || '');
        if (c && c.insertIntoComposer) c.insertIntoComposer(filled, { replace: true });
      } else if (item.kind === 'Action') runStaticAction(item.data.actionId);
    } catch (e) {
      toast('Command failed: ' + String(e.message || e), 'error');
    }
  }

  function renderPaletteList() {
    const ul = byId('command-palette-list');
    if (!ul) return;
    ul.replaceChildren();
    paletteFiltered.forEach((item, idx) => {
      const li = el('li', 'palette-item' + (idx === paletteSelected ? ' active' : ''));
      li.appendChild(el('span', 'palette-item-label', item.label));
      li.appendChild(el('span', 'palette-item-kind', item.kind));
      li.addEventListener('mouseenter', () => { paletteSelected = idx; highlightPaletteActiveOnly(); });
      li.addEventListener('click', (e) => { e.preventDefault(); runPaletteItem(item); });
      ul.appendChild(li);
    });
  }

  function highlightPaletteActiveOnly() {
    const ul = byId('command-palette-list');
    if (!ul) return;
    const lis = ul.querySelectorAll('li.palette-item');
    lis.forEach((li, i) => li.classList.toggle('active', i === paletteSelected));
    const active = lis[paletteSelected];
    if (active && typeof active.scrollIntoView === 'function') {
      try { active.scrollIntoView({ block: 'nearest' }); } catch {}
    }
  }

  function filterPalette(q) {
    const P3L = globalThis.Pack3Logic;
    const matches = P3L && P3L.fuzzyFilter ? P3L.fuzzyFilter(q, paletteAllItems, (it) => it.label + ' ' + it.kind) : paletteAllItems.slice(0, 40);
    paletteFiltered = matches.slice(0, 40);
    paletteSelected = 0;
    renderPaletteList();
  }

  function openCommandPalette() {
    const dlg = byId('command-palette-dialog');
    if (!dlg || dlg.dataset.p3Built !== '1') {
      const dObj = dlg || (function () {
        const d = el('dialog', 'modal-card');
        d.id = 'command-palette-dialog';
        document.body.appendChild(d);
        return d;
      })();
      dObj.id = 'command-palette-dialog';
      dObj.className = 'modal-card';
      dObj.innerHTML =
        '<div class="modal-head"><h2>Command palette</h2><button id="command-palette-close" type="button" class="icon-btn" aria-label="Close command palette">\u00d7</button></div>' +
        '<div class="modal-body"><input id="command-palette-input" type="text" autocomplete="off" placeholder="Search chats, models, presets, prompts, commands...">' +
        '<ul id="command-palette-list" class="palette-list"></ul></div>';
      dObj.dataset.p3Built = '1';
      byId('command-palette-close').addEventListener('click', () => closeDlg(dObj));
      const input = byId('command-palette-input');
      input.addEventListener('input', () => filterPalette(input.value));
      input.addEventListener('keydown', (ev) => {
        const max = paletteFiltered.length;
        if (ev.key === 'ArrowDown') {
          ev.preventDefault();
          if (max) paletteSelected = (paletteSelected + 1) % max;
          highlightPaletteActiveOnly();
        } else if (ev.key === 'ArrowUp') {
          ev.preventDefault();
          if (max) paletteSelected = (paletteSelected - 1 + max) % max;
          highlightPaletteActiveOnly();
        } else if (ev.key === 'Enter') {
          ev.preventDefault();
          if (paletteFiltered[paletteSelected]) runPaletteItem(paletteFiltered[paletteSelected]);
        } else if (ev.key === 'Escape') {
          ev.preventDefault();
          closeDlg(dObj);
        }
      });
    }
    const activeDlg = byId('command-palette-dialog');
    paletteAllItems = collectPaletteItems();
    const input = byId('command-palette-input');
    input.value = '';
    filterPalette('');
    openDlg(activeDlg);
    try { input.focus(); input.select(); } catch {}
  }

  function openShortcutsDialog() {
    const { dlg, body } = ensureDialog('shortcuts-dialog', 'Keyboard shortcuts & commands', true, 'shortcuts-close-btn');
    if (dlg.dataset.p3Built !== '1') {
      dlg.dataset.p3Built = '1';
      body.id = body.id || 'shortcuts-body';
      body.id = 'shortcuts-body';
      body.innerHTML =
        '<h3>Keyboard shortcuts</h3>' +
        '<table class="shortcuts-table"><tbody>' +
        '<tr><td><kbd>Enter</kbd></td><td>Send message (when Enter-to-send is enabled in Preferences)</td></tr>' +
        '<tr><td><kbd>Shift+Enter</kbd></td><td>Insert newline</td></tr>' +
        '<tr><td><kbd>Ctrl/Cmd+K</kbd></td><td>Open command palette (falls back to chat search when Pack 3 is unavailable)</td></tr>' +
        '<tr><td><kbd>Alt+Z</kbd></td><td>Toggle Zen mode</td></tr>' +
        '<tr><td><kbd>?</kbd></td><td>Open this keyboard shortcuts cheat sheet</td></tr>' +
        '<tr><td><kbd>Esc</kbd></td><td>Close dialog, or exit Vim insert mode / return to normal mode</td></tr>' +
        '</tbody></table>' +
        '<h3>Vim navigation (enable in Preferences)</h3>' +
        '<table class="shortcuts-table"><tbody>' +
        '<tr><td><kbd>j</kbd> / <kbd>k</kbd></td><td>Scroll messages down / up</td></tr>' +
        '<tr><td><kbd>d</kbd> / <kbd>u</kbd></td><td>Half page down / half page up</td></tr>' +
        '<tr><td><kbd>g</kbd> / <kbd>G</kbd></td><td>Jump to top / bottom of messages</td></tr>' +
        '<tr><td><kbd>i</kbd></td><td>Focus composer (insert mode)</td></tr>' +
        '<tr><td><kbd>Esc</kbd></td><td>Return from composer to normal mode</td></tr>' +
        '</tbody></table>' +
        '<h3>Slash commands</h3>' +
        '<table class="shortcuts-table"><tbody>' +
        '<tr><td><code>/branch</code>, <code>/zen</code>, <code>/clear</code>, <code>/search &lt;query&gt;</code></td><td>Branch, Zen mode, clear chat, web search</td></tr>' +
        '<tr><td><code>/compare</code>, <code>/arena</code>, <code>/council</code></td><td>Compare variants, blind model arena, multi-model council</td></tr>' +
        '<tr><td><code>/compact</code>, <code>/persona &lt;name&gt;</code>, <code>/json</code></td><td>Summarize context, apply persona, JSON schema mode</td></tr>' +
        '<tr><td><code>/outline</code>, <code>/bookmarks</code>, <code>/feedback &lt;up|down&gt;</code></td><td>Outline panel, bookmark filter, rate last reply</td></tr>' +
        '<tr><td><code>/mcp</code>, <code>/openapi</code>, <code>/schedules</code></td><td>MCP servers, OpenAPI API tools, scheduled prompts</td></tr>' +
        '<tr><td><code>/admin</code>, <code>/eval</code>, <code>/backup</code></td><td>Admin dashboard, eval harness, backup &amp; export</td></tr>' +
        '<tr><td><code>/export</code>, <code>/incognito</code></td><td>Open export menu, toggle incognito chat</td></tr>' +
        '<tr><td><code>/palette</code> or <code>/commands</code></td><td>Open command palette</td></tr>' +
        '<tr><td><code>/help</code></td><td>Open keyboard shortcuts and command help</td></tr>' +
        '</tbody></table>';
    }
    openDlg(dlg);
  }

  function updateVimBadge() {
    const badge = byId('vim-mode-badge');
    if (!badge) return;
    const enabled = getPrefsSafe().vimNav === true;
    badge.classList.toggle('hidden', !enabled);
    const text = vimMode === 'insert' ? 'INSERT MODE' : 'NORMAL MODE';
    if (badge.textContent !== text) badge.textContent = text;
  }

  function ensureVimBadge() {
    let badge = byId('vim-mode-badge');
    if (!badge) {
      badge = el('div', 'vim-mode-badge hidden', 'NORMAL MODE');
      badge.id = 'vim-mode-badge';
      badge.style.position = 'fixed';
      badge.style.left = '12px';
      badge.style.bottom = '12px';
      badge.style.zIndex = '900';
      document.body.appendChild(badge);
    }
    updateVimBadge();
    return badge;
  }

  function performVimAction(action, dlgHandled) {
    const msgBox = byId('messages');
    const promptEl = byId('prompt');
    const half = msgBox && msgBox.clientHeight ? Math.max(100, Math.round(msgBox.clientHeight * 0.5)) : 300;
    const scrollByPx = (dy) => {
      if (!msgBox) return;
      try { msgBox.scrollBy({ top: dy, behavior: 'smooth' }); } catch { msgBox.scrollTop += dy; }
    };
    switch (action) {
      case 'scrollDown': scrollByPx(120); break;
      case 'scrollUp': scrollByPx(-120); break;
      case 'halfPageDown': scrollByPx(half); break;
      case 'halfPageUp': scrollByPx(-half); break;
      case 'top': if (msgBox) msgBox.scrollTop = 0; break;
      case 'bottom': if (msgBox) msgBox.scrollTop = msgBox.scrollHeight; break;
      case 'focusComposer':
        vimMode = 'insert';
        if (promptEl) promptEl.focus();
        break;
      case 'exitInsert':
        vimMode = 'normal';
        if (promptEl) promptEl.blur();
        break;
      case 'help':
        if (dlgHandled) openShortcutsDialog();
        break;
      default:
        break;
    }
  }

  function injectPreferenceControls() {
    const dlg = byId('preferences-dialog');
    if (!dlg) return;
    const checks = dlg.querySelector('.prefs-checks');
    const grid = dlg.querySelector('.prefs-grid');
    const makeCheck = (id, labelText) => {
      if (byId(id)) return byId(id);
      const label = el('label', 'check-row');
      const cb = el('input');
      cb.type = 'checkbox';
      cb.id = id;
      label.appendChild(cb);
      label.appendChild(el('span', '', labelText));
      checks?.appendChild(label);
      return cb;
    };
    const makeSelect = (id, labelText, options) => {
      if (byId(id)) return byId(id);
      const label = el('label');
      label.appendChild(el('span', '', labelText));
      const sel = el('select');
      sel.id = id;
      for (const [val, text] of options) {
        const opt = el('option', '', text);
        opt.value = val;
        sel.appendChild(opt);
      }
      label.appendChild(sel);
      grid?.appendChild(label);
      return sel;
    };

    const autoplay = makeCheck('pref-autoplay-tts', 'Auto-play assistant replies aloud');
    const vimCb = makeCheck('pref-vim-nav', 'Vim-style navigation keys (j/k/g/G/i)');
    const queueSel = makeSelect('pref-queue-behavior', 'Follow-up during generation', [['queue', 'Queue follow-up messages'], ['steer', 'Stop and steer immediately']]);
    const voiceSel = makeSelect('pref-tts-voice', 'Neural TTS voice (Kokoro)', KOKORO_VOICES.map((v) => [v, v]));

    autoplay.addEventListener('change', () => {
      try { core()?.updatePrefs?.({ autoplayTts: autoplay.checked }); } catch {}
    });
    vimCb.addEventListener('change', () => {
      try { core()?.updatePrefs?.({ vimNav: vimCb.checked }); } catch {}
      if (!vimCb.checked) vimMode = 'normal';
      updateVimBadge();
    });
    queueSel.addEventListener('change', () => {
      try { core()?.updatePrefs?.({ queueBehavior: queueSel.value === 'steer' ? 'steer' : 'queue' }); } catch {}
    });
    voiceSel.addEventListener('change', () => {
      try { core()?.updatePrefs?.({ ttsVoice: voiceSel.value }); } catch {}
    });

    const prefBtn = byId('preferences-btn');
    if (prefBtn && !prefBtn.dataset.p3SyncBound) {
      prefBtn.dataset.p3SyncBound = '1';
      prefBtn.addEventListener('click', () => setTimeout(syncPrefInputs, 0));
    }
    const saveBtn = byId('preferences-save');
    if (saveBtn && !saveBtn.dataset.p3SaveBound) {
      saveBtn.dataset.p3SaveBound = '1';
      saveBtn.addEventListener('click', () => setTimeout(() => {
        try {
          const p = getPrefsSafe();
          if (p.vimNav !== undefined) vimCb.checked = p.vimNav === true;
          updateVimBadge();
        } catch {}
      }, 30));
    }
    syncPrefInputs();
  }

  function syncPrefInputs() {
    const p = getPrefsSafe();
    const setCb = (id, val) => { const cb = byId(id); if (cb) cb.checked = !!val; };
    setCb('pref-autoplay-tts', p.autoplayTts);
    setCb('pref-vim-nav', p.vimNav);
    const q = byId('pref-queue-behavior');
    if (q) q.value = p.queueBehavior === 'steer' ? 'steer' : 'queue';
    const vs = byId('pref-tts-voice');
    if (vs) {
      const voice = typeof p.ttsVoice === 'string' && p.ttsVoice ? p.ttsVoice : 'af_heart';
      if (!Array.from(vs.options || []).some((o) => o.value === voice)) {
        const opt = el('option', '', voice);
        opt.value = voice;
        vs.appendChild(opt);
      }
      vs.value = voice;
    }
    updateVimBadge();
  }

  function bindGlobalShortcutsAndVim() {
    document.addEventListener('keydown', (ev) => {
      const P3L = globalThis.Pack3Logic;
      if (ev.key === '?' && !isEditableTarget(ev.target) && !ev.ctrlKey && !ev.metaKey && !ev.altKey) {
        ev.preventDefault();
        openShortcutsDialog();
        return;
      }
      let vimOn = false;
      try { vimOn = getPrefsSafe().vimNav === true; } catch { vimOn = false; }
      if (!vimOn || !P3L || typeof P3L.computeVimTransition !== 'function') return;
      if (ev.ctrlKey || ev.metaKey || ev.altKey) return;
      if (isEditableTarget(ev.target)) return;
      if (document.querySelector && document.querySelector('dialog[open]') && byId('command-palette-dialog')?.open) return;
      const tr = P3L.computeVimTransition(vimMode, ev.key);
      if (tr && tr.action) {
        ev.preventDefault();
        vimMode = tr.nextMode;
        performVimAction(tr.action, true);
        updateVimBadge();
      } else if (tr && tr.nextMode !== vimMode) {
        vimMode = tr.nextMode;
        updateVimBadge();
      }
    });

    const promptEl = byId('prompt');
    if (promptEl && !promptEl.dataset.p3VimBound) {
      promptEl.dataset.p3VimBound = '1';
      promptEl.addEventListener('keydown', (ev) => {
        if (ev.key === 'Escape' && getPrefsSafe().vimNav === true) {
          ev.preventDefault();
          vimMode = 'normal';
          promptEl.blur();
          updateVimBadge();
        }
      });
      promptEl.addEventListener('blur', () => {
        if (getPrefsSafe().vimNav === true && vimMode !== 'normal') {
          vimMode = 'normal';
          updateVimBadge();
        }
      });
    }

    setInterval(() => {
      try {
        const prefs = getPrefsSafe();
        if (prefs.vimNav !== true && vimMode !== 'normal') vimMode = 'normal';
        updateVimBadge();
      } catch {}
    }, 1000);
  }

  function codeInterpEnabledForActiveThread() {
    const t = core() && core().getActiveThread ? core().getActiveThread() : null;
    const p = getPrefsSafe();
    if (t && t.codeInterpreterEnabled !== undefined) return t.codeInterpreterEnabled === true;
    return p.codeInterpreterDefault === true;
  }

  function syncToolButtonsForActiveThread() {
    const btn = byId('code-interp-toggle-btn');
    if (btn) {
      const on = codeInterpEnabledForActiveThread();
      btn.classList.toggle('active', on);
      btn.setAttribute('aria-pressed', on ? 'true' : 'false');
      btn.textContent = on ? 'Code interpreter: on' : 'Code interpreter: off';
      btn.title = 'Toggle sandboxed Python code interpreter (run_code) for this chat';
    }
  }

  function injectSidebarAndComposerButtons() {
    const tools = document.querySelector('.sidebar-tools');
    if (tools) {
      ensureButtonIn(tools, 'mcp-btn', 'MCP servers');
      ensureButtonIn(tools, 'schedules-btn', 'Schedules');
      ensureButtonIn(tools, 'admin-btn', 'Admin');
      ensureButtonIn(tools, 'eval-btn', 'Evals');
    }
    const foot = document.querySelector('.sidebar-foot');
    if (foot) {
      let extra = document.querySelector('.sidebar-tools.pack3-extra-tools');
      if (!extra) {
        extra = el('div', 'sidebar-tools pack3-extra-tools');
        const logout = byId('logout-btn');
        foot.insertBefore(extra, logout || null);
      }
      const oa = ensureButtonIn(extra, 'openapi-btn', 'API tools');
      const bk = ensureButtonIn(extra, 'backup-btn', 'Backup');
      const sc = ensureButtonIn(extra, 'shortcuts-btn', 'Shortcuts (?)');
      const ex = ensureButtonIn(extra, 'export-full-btn', 'Export chat');
      const rt = ensureButtonIn(extra, 'routing-btn', 'Routing');
      const inst = ensureButtonIn(extra, 'install-pwa-btn', 'Install app', 'secondary-btn hidden');
      if (inst) inst.classList.add('hidden');

      if (!oa.dataset.p3Bound) { oa.dataset.p3Bound = '1'; oa.addEventListener('click', openOpenApiDialog); }
      if (!bk.dataset.p3Bound) { bk.dataset.p3Bound = '1'; bk.addEventListener('click', openBackupDialog); }
      if (!sc.dataset.p3Bound) { sc.dataset.p3Bound = '1'; sc.addEventListener('click', openShortcutsDialog); }
      if (!ex.dataset.p3Bound) { ex.dataset.p3Bound = '1'; ex.addEventListener('click', exportBranchesMarkdown); }
      if (rt && !rt.dataset.p3Bound) { rt.dataset.p3Bound = '1'; rt.addEventListener('click', openRoutingDialog); }

      bindInstallPrompt(inst);
    }

    const mcpBtn = byId('mcp-btn');
    if (mcpBtn && !mcpBtn.dataset.p3Bound) { mcpBtn.dataset.p3Bound = '1'; mcpBtn.addEventListener('click', openMcpDialog); }
    const schedBtn = byId('schedules-btn');
    if (schedBtn && !schedBtn.dataset.p3Bound) { schedBtn.dataset.p3Bound = '1'; schedBtn.addEventListener('click', openSchedulesDialog); }
    const adminBtn = byId('admin-btn');
    if (adminBtn && !adminBtn.dataset.p3Bound) { adminBtn.dataset.p3Bound = '1'; adminBtn.addEventListener('click', openAdminDialog); }
    const evalBtn = byId('eval-btn');
    if (evalBtn && !evalBtn.dataset.p3Bound) { evalBtn.dataset.p3Bound = '1'; evalBtn.addEventListener('click', openEvalDialog); }

    const attachBar = document.querySelector('.composer-attach-bar');
    if (attachBar) {
      const ci = ensureButtonIn(attachBar, 'code-interp-toggle-btn', 'Code interpreter: off');
      if (ci && !ci.dataset.p3Bound) {
        ci.dataset.p3Bound = '1';
        ci.addEventListener('click', () => {
          const c = core();
          if (!c || !c.getActiveThread) return;
          let t = c.getActiveThread();
          if (!t && c.createThread) t = c.createThread({});
          if (!t || !c.updateThread) return;
          const nextVal = !codeInterpEnabledForActiveThread();
          c.updateThread(t.id, (th) => { th.codeInterpreterEnabled = nextVal; });
          syncToolButtonsForActiveThread();
          toast(nextVal ? 'Code interpreter enabled for this chat' : 'Code interpreter disabled for this chat', 'info');
        });
      }
      syncToolButtonsForActiveThread();
    }

    for (const id of ['thread-list', 'new-chat']) {
      const node = byId(id);
      if (node && !node.dataset.p3ToolSyncBound) {
        node.dataset.p3ToolSyncBound = '1';
        node.addEventListener('click', () => {
          setTimeout(syncToolButtonsForActiveThread, 50);
          setTimeout(syncToolButtonsForActiveThread, 250);
        });
      }
    }
    const cmdBtn = byId('command-palette-btn');
    if (cmdBtn && !cmdBtn.dataset.p3PaletteBound) {
      cmdBtn.dataset.p3PaletteBound = '1';
      cmdBtn.addEventListener('click', (e) => {
        e.preventDefault();
        const existing = byId('command-palette-dialog');
        if (existing && (existing.open || existing.hasAttribute('open'))) return;
        openCommandPalette();
      });
    }
  }

  function bindInstallPrompt(btn) {
    if (!btn || btn.dataset.p3PwaBound) return;
    btn.dataset.p3PwaBound = '1';
    window.addEventListener('beforeinstallprompt', (e) => {
      e.preventDefault();
      deferredInstall = e;
      const b = byId('install-pwa-btn');
      if (b) b.classList.remove('hidden');
    });
    btn.addEventListener('click', async () => {
      if (!deferredInstall) { btn.classList.add('hidden'); return; }
      try {
        await deferredInstall.prompt();
        if (deferredInstall.userChoice) await deferredInstall.userChoice;
      } catch {}
      deferredInstall = null;
      btn.classList.add('hidden');
    });
    window.addEventListener('appinstalled', () => {
      deferredInstall = null;
      const b = byId('install-pwa-btn');
      if (b) b.classList.add('hidden');
      toast('CowabungaAI installed', 'success');
    });
  }

  function setupPwaRegistration() {
    try {
      if (typeof navigator !== 'undefined' && 'serviceWorker' in navigator) {
        const reg = navigator.serviceWorker.register('/sw.js');
        if (reg && typeof reg.catch === 'function') reg.catch(() => {});
      }
    } catch {}
  }

  function pullServerChatsIfEnabled(forceSchedule) {
    const c = core();
    if (!c || typeof c.getPrefs !== 'function' || typeof c.applyServerThreads !== 'function') return;
    const allowed = !!forceSchedule || !!getPrefsSafe().syncChats;
    if (!allowed || syncPullInFlight) return;
    syncPullInFlight = true;
    lastPullAt = Date.now();
    apiFetch('/ui-api/chats', 'GET')
      .then((data) => {
        if (data && Array.isArray(data.threads)) c.applyServerThreads(data.threads);
      })
      .catch(() => {})
      .finally(() => { syncPullInFlight = false; });
  }

  function scheduleChatsPull(delayMs, fromSchedule) {
    if (syncPullTimer) clearTimeout(syncPullTimer);
    syncPullTimer = setTimeout(() => {
      syncPullTimer = null;
      pullServerChatsIfEnabled(!!fromSchedule);
    }, delayMs);
  }

  function setupSseSync() {
    try {
      if (typeof EventSource === 'undefined') return;
      const es = new EventSource('/ui-api/events');
      es.onmessage = (ev) => {
        let msg;
        try { msg = JSON.parse(ev.data); } catch { return; }
        if (!msg || typeof msg !== 'object') return;
        const payload = msg.data && typeof msg.data === 'object' ? msg.data : msg;
        if (msg.type === 'schedule_completed') {
          const name = payload.name || payload.scheduleName || '';
          toast('Scheduled run "' + name + '" finished', payload.ok === false ? 'error' : 'success');
          scheduleChatsPull(800, true);
          if (isOpenDlg(byId('schedules-dialog'))) loadSchedulesList().catch(() => {});
        } else if (msg.type === 'chats_changed') {
          const origin = payload.origin || '';
          if (getPrefsSafe().syncChats || origin === 'schedule') scheduleChatsPull(1500, origin === 'schedule');
        }
      };
      es.onerror = () => {};
    } catch {}
    document.addEventListener('visibilitychange', () => {
      try {
        if (document.visibilityState === 'visible' && getPrefsSafe().syncChats && Date.now() - lastPullAt > 15000) {
          scheduleChatsPull(600, false);
        }
      } catch {}
    });
  }

  function setupArtifactObserver() {
    if (artifactObserver || typeof MutationObserver === 'undefined') return;
    const target = byId('messages');
    if (!target) return;
    try {
      artifactObserver = new MutationObserver(() => {
        if (artifactObserveTimer) clearTimeout(artifactObserveTimer);
        artifactObserveTimer = setTimeout(() => {
          artifactObserveTimer = null;
          decorateToolCardsInDom();
        }, 150);
      });
      artifactObserver.observe(target, { childList: true, subtree: true });
    } catch { artifactObserver = null; }
  }

  function findOriginalActionButton(li, regex) {
    const buttons = li.querySelectorAll('button');
    for (const b of buttons) {
      if (b.closest('.swipe-actions')) continue;
      const hay = ((b.textContent || '') + ' ' + (b.title || '') + ' ' + (b.getAttribute('aria-label') || '')).trim();
      if (regex.test(hay)) return b;
    }
    return null;
  }

  function closeAllSwipeActions(listEl) {
    if (!listEl) return;
    listEl.querySelectorAll('li.swipe-open').forEach((li) => {
      li.classList.remove('swipe-open');
      li.querySelectorAll('.swipe-actions').forEach((bar) => { bar.style.display = 'none'; });
    });
  }

  function ensureSwipeActions(li) {
    let bar = li.querySelector('.swipe-actions');
    if (bar) return bar;
    bar = el('div', 'swipe-actions thread-swipe-actions');
    bar.style.display = 'none';
    bar.style.flexWrap = 'wrap';
    bar.style.gap = '6px';
    bar.style.width = '100%';
    bar.style.padding = '4px 2px';
    const defs = [
      ['Pin', /pin/i],
      ['Rename', /rename/i],
      ['Delete', /delete/i],
    ];
    for (const [label, re] of defs) {
      const btn = el('button', 'secondary-btn thread-swipe-btn', label);
      btn.type = 'button';
      btn.addEventListener('click', (e) => {
        e.preventDefault();
        e.stopPropagation();
        const target = findOriginalActionButton(li, re);
        closeAllSwipeActions(byId('thread-list'));
        if (target) target.click();
        else toast('Action not available on this row', 'info');
      });
      bar.appendChild(btn);
    }
    li.appendChild(bar);
    return bar;
  }

  function setupSidebarSwipe() {
    const list = byId('thread-list');
    if (!list || list.dataset.p3SwipeBound) return;
    list.dataset.p3SwipeBound = '1';
    let touch = null;
    list.addEventListener('touchstart', (e) => {
      try {
        if (e.touches && e.touches.length === 1) {
          const t = e.touches[0];
          const li = e.target && e.target.closest ? e.target.closest('li') : null;
          touch = { x: t.clientX, y: t.clientY, dx: 0, li, moved: false };
        } else touch = null;
      } catch { touch = null; }
    }, { passive: true });
    list.addEventListener('touchmove', (e) => {
      if (!touch || !e.touches || !e.touches.length) return;
      const t = e.touches[0];
      touch.dx = t.clientX - touch.x;
      const dy = t.clientY - touch.y;
      if (Math.abs(touch.dx) <= 48 || Math.abs(touch.dx) <= Math.abs(dy) * 1.5) return;
      touch.moved = true;
      if (touch.dx < -48 && touch.li && touch.li.parentNode === list) {
        list.querySelectorAll('li.swipe-open').forEach((other) => { if (other !== touch.li) other.classList.remove('swipe-open'); });
        touch.li.classList.add('swipe-open');
        const bar = ensureSwipeActions(touch.li);
        bar.style.display = 'flex';
        for (const [label, re] of [['Pin', /pin/i], ['Rename', /rename/i], ['Delete', /delete/i]]) {
          const proxy = Array.from(bar.querySelectorAll('button')).find((b) => b.textContent === label);
          if (proxy) proxy.style.display = findOriginalActionButton(touch.li, re) ? '' : 'none';
        }
      } else if (touch.dx > 48) {
        closeAllSwipeActions(list);
      }
    }, { passive: true });
    const endTouch = () => { touch = null; };
    list.addEventListener('touchend', endTouch, { passive: true });
    list.addEventListener('touchcancel', endTouch, { passive: true });

    document.addEventListener('click', (e) => {
      const target = e.target;
      if (target && typeof target.closest === 'function' && target.closest('.swipe-actions')) return;
      closeAllSwipeActions(list);
    });
  }

  function handleSlash(name, args) {
    const raw = String(name || '').replace(/^\/+/, '').trim().toLowerCase();
    switch (raw) {
      case 'routing': openRoutingDialog(); return true;
      case 'mcp': openMcpDialog(); return true;
      case 'openapi': openOpenApiDialog(); return true;
      case 'schedules': openSchedulesDialog(); return true;
      case 'admin': openAdminDialog(); return true;
      case 'eval': openEvalDialog(); return true;
      case 'backup': openBackupDialog(); return true;
      case 'export': openBackupDialog(); return true;
      case 'palette':
      case 'commands': openCommandPalette(); return true;
      case 'help': openShortcutsDialog(); return true;
      case 'incognito': {
        const c = core();
        if (c && typeof c.toggleIncognito === 'function') c.toggleIncognito();
        else clickExisting('incognito-toggle');
        return true;
      }
      default:
        return false;
    }
  }

  function init(coreArg) {
    if (typeof window === 'undefined' || typeof document === 'undefined') return;
    if (inited) return;
    inited = true;
    coreRef = coreArg || coreRef || globalThis.CowabungaCore || null;

    const step = (fn) => { try { fn(); } catch (e) { try { console.warn('[Pack3Admin] init step failed', e); } catch {} } };
    step(injectSidebarAndComposerButtons);
    step(injectPreferenceControls);
    step(ensureVimBadge);
    step(bindGlobalShortcutsAndVim);
    step(setupSseSync);
    step(setupArtifactObserver);
    step(setupSidebarSwipe);
    step(setupPwaRegistration);
    step(() => {
      if (typeof window !== 'undefined' && !window.__cbPrefsChangedVimBound) {
        window.__cbPrefsChangedVimBound = true;
        window.addEventListener('cowabunga:prefs-changed', () => {
          try { updateVimBadge(); } catch { /* ignore */ }
        });
      }
      updateVimBadge();
    });
    step(() => { Pack3Routing.refreshFromServer().catch(() => {}); });
    step(() => {
      try {
        refreshCatalog(false).catch(() => {});
      } catch {}
    });
    step(() => {
      const prefDlg = byId('preferences-dialog');
      if (prefDlg && !prefDlg.dataset.p3ToggleSync) {
        prefDlg.dataset.p3ToggleSync = '1';
        prefDlg.addEventListener('toggle', () => { if (prefDlg.open) syncPrefInputs(); });
      }
    });
    step(() => {
      if (!adminTimer) {
        adminTimer = setInterval(() => {
          const d = byId('admin-dialog');
          if (isOpenDlg(d)) loadAdminOverview().catch(() => {});
        }, 15000);
      }
    });
  }

  const Pack3AdminImpl = {
    init,
    getExtraTools,
    approveToolCall,
    executeTool,
    openCommandPalette,
    handleSlash,
    buildExtraBody() { return {}; },
    onTurnComplete() { scheduleArtifactDecorations(); },
    openMcpDialog,
    openOpenApiDialog,
    openSchedulesDialog,
    openAdminDialog,
    openEvalDialog,
    openBackupDialog,
    openShortcutsDialog,
    openRoutingDialog,
    refreshCatalog,
    decorateToolCardsInDom,
  };

  globalThis.Pack3AdminImpl = Pack3AdminImpl;
  if (typeof window !== 'undefined') window.Pack3AdminImpl = Pack3AdminImpl;

  const bootTry = () => {
    try { globalThis.Pack3AdminImpl.init(globalThis.CowabungaCore); } catch (e) { try { console.warn('[Pack3Admin] boot failed', e); } catch {} }
  };
  if (document.readyState === 'complete') setTimeout(bootTry, 1600);
  else window.addEventListener('load', bootTry, { once: true });
  setTimeout(bootTry, 1600);
})();
