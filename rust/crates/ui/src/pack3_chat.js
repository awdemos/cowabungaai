'use strict';

const PERSONAS_KEY = 'cowabunga:personas:v1';
const ARENA_KEY = 'cowabunga:arena:v1';
const LIVE_SHARES_KEY = 'cowabunga:live-shares:v1';

const DEFAULT_WEB_OPTS = Object.freeze({
  maxResults: 5,
  allowedDomains: [],
  blockedDomains: [],
  timeRange: '',
  fetchFull: true,
  strictSources: false,
  redactPii: true,
});

const JSON_PRESETS = {
  summary: {
    type: 'object',
    properties: {
      title: { type: 'string' },
      summary: { type: 'string' },
      key_points: { type: 'array', items: { type: 'string' } },
      sentiment: { type: 'string', enum: ['positive', 'neutral', 'negative'] },
    },
    required: ['title', 'summary', 'key_points'],
  },
  review: {
    type: 'object',
    properties: {
      summary: { type: 'string' },
      issues: {
        type: 'array',
        items: {
          type: 'object',
          properties: {
            file: { type: 'string' },
            line: { type: 'integer' },
            severity: { type: 'string' },
            description: { type: 'string' },
            suggestion: { type: 'string' },
          },
          required: ['severity', 'description'],
        },
      },
      overall_rating: { type: 'number', minimum: 1, maximum: 5 },
    },
    required: ['summary', 'issues', 'overall_rating'],
  },
  objectExample: { type: 'object', properties: {} },
};

const KOKORO_VOICES = [
  'af_heart', 'af_bella', 'af_nicole', 'af_sarah', 'af_sky', 'af_aoede', 'af_kore', 'af_nova',
  'am_adam', 'am_echo', 'am_eric', 'am_fenrir', 'am_michael', 'am_puck', 'bf_alice', 'bm_george',
];

const FEEDBACK_TAGS = [
  'accurate', 'helpful', 'too_verbose', 'wrong_code', 'hallucination', 'off_topic', 'clear',
];

const SYNTH_SYSTEM_PROMPT = 'You are synthesizing multiple model answers into one best answer. Combine accurate points, resolve contradictions explicitly when needed, and do not mention being an ensemble unless useful.';

const COMPACT_SYSTEM_PROMPT = 'Summarize this conversation into compact, information-dense notes that preserve user goals, constraints, decisions, file/code paths, exact facts, and unresolved tasks. Output concise structured bullet points. Do not invent details.';

let chatInited = false;
let coreRef = null;
let bookmarkFilterActive = false;
let feedbackMap = Object.create(null);
let personas = [];
let editingPersonaId = null;
let personaBadgeCache = '';

const queues = Object.create(null);
const drainingThreads = new Set();
let compactionBusy = false;

const liveShareTimers = Object.create(null);
let lastLiveShareThreadId = null;
let lastWebOptsThreadId = null;

const compareState = { controller: null, running: false, results: [] };
const arenaState = {
  controller: null,
  battle: null,
  runningCount: 0,
};
const councilState = { controller: null, running: false, lastResult: null, prevChecked: null };

const mentionState = { active: false, start: 0, query: '', items: [], selectedIndex: 0 };
const mentionCache = { files: [], collections: [], fetchedAt: 0, loading: null };

let currentAudio = null;
let currentAudioUrl = null;
let currentAudioResolve = null;
let ttsChain = Promise.resolve();
let ttsToken = 0;
let audioBlockedToastShown = false;

const serverMic = { recording: false, transcribing: false, stream: null, audioCtx: null, processor: null, sourceNode: null, gainNode: null, chunks: [] };

const voiceState = {
  active: false,
  phase: 'idle',
  awaitingTurn: false,
  vad: freshVadState(),
  captureChunks: [],
  utteranceChunks: [],
  bargeTicks: 0,
  stream: null,
  audioCtx: null,
  processor: null,
  sourceNode: null,
  gainNode: null,
  timer: null,
};

function freshVadState() {
  return { speaking: false, startedAt: null, lastVoiceAt: null, utteranceStart: null };
}

function getCore() {
  return coreRef || globalThis.CowabungaCore || null;
}

function logicRef() {
  return globalThis.Pack3Logic || null;
}

function adminRef() {
  return globalThis.Pack3AdminImpl || null;
}

function chatRef() {
  return globalThis.Pack3ChatImpl || Pack3ChatImpl;
}

function notify(msg, kind = 'info') {
  try {
    const core = getCore();
    if (core && typeof core.showToast === 'function') {
      core.showToast(String(msg), kind);
    }
  } catch (_) {
    // Toasts are best effort.
  }
}

function isPlainObject(v) {
  return !!v && typeof v === 'object' && !Array.isArray(v);
}

function clamp(n, min, max, fallback) {
  const num = Number(n);
  if (!Number.isFinite(num)) return fallback;
  return Math.min(max, Math.max(min, num));
}

function hashHex32(str) {
  let h = 0x811c9dc5;
  const s = String(str == null ? '' : str);
  for (let i = 0; i < s.length; i++) {
    h ^= s.charCodeAt(i);
    h = Math.imul(h, 0x01000193);
  }
  return (h >>> 0).toString(16).padStart(8, '0');
}

function safeHttpUrl(raw) {
  if (typeof raw !== 'string') return null;
  const trimmed = raw.trim();
  if (!/^https?:\/\//i.test(trimmed)) return null;
  try {
    const u = new URL(trimmed);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    return u.href;
  } catch (_) {
    return null;
  }
}

function hostnameOf(url) {
  try {
    return new URL(url).hostname.replace(/^www\./, '');
  } catch (_) {
    return String(url || '');
  }
}

function estimateTokensLocal(text) {
  return Math.ceil(String(text || '').length / 4);
}

function messageText(m) {
  if (!m || typeof m !== 'object') return '';
  if (typeof m.content === 'string') return m.content;
  if (Array.isArray(m.content)) {
    return m.content
      .map((p) => (typeof p === 'string' ? p : (p && typeof p.text === 'string' ? p.text : '')))
      .filter(Boolean)
      .join(' ')
      .replace(/\s+/g, ' ')
      .trim();
  }
  return '';
}

function feedbackKeyFor(threadId, branchId, idx, content) {
  const digest = hashHex32(`${String(threadId || '')}|${String(branchId || '')}|${String(idx)}|${String(content || '')}`);
  const tid = String(threadId || 'thread').replace(/[^A-Za-z0-9_-]/g, '_').slice(0, 80) || 'thread';
  const bid = String(branchId || 'main').replace(/[^A-Za-z0-9_-]/g, '_').slice(0, 40) || 'main';
  const cleanIdx = Number.isFinite(Number(idx)) ? Math.max(0, Math.trunc(Number(idx))) : 0;
  return `${digest}:${tid}:${bid}:${cleanIdx}`.slice(0, 300);
}

function precedingUserContent(messages, index) {
  if (!Array.isArray(messages) || !messages.length) return '';
  let end = Number(index);
  if (!Number.isFinite(end)) end = messages.length;
  end = Math.min(Math.max(0, Math.trunc(end)), messages.length);
  for (let i = end - 1; i >= 0; i--) {
    const m = messages[i];
    if (!m || m.role !== 'user') continue;
    const text = messageText(m).trim();
    if (text) return text;
  }
  return '';
}

function normalizeDomainList(raw) {
  let arr = [];
  if (Array.isArray(raw)) arr = raw;
  else if (typeof raw === 'string') arr = raw.split(',');
  return arr
    .map((d) => String(d == null ? '' : d).trim().toLowerCase())
    .filter((d) => /^[a-z0-9.-]{1,100}$/.test(d))
    .slice(0, 20);
}

function normalizeWebOpts(raw) {
  const r = isPlainObject(raw) ? raw : {};
  return {
    maxResults: Math.round(clamp(r.maxResults, 1, 8, DEFAULT_WEB_OPTS.maxResults)),
    allowedDomains: normalizeDomainList(r.allowedDomains),
    blockedDomains: normalizeDomainList(r.blockedDomains),
    timeRange: ['day', 'week', 'month', 'year'].includes(r.timeRange) ? r.timeRange : '',
    fetchFull: r.fetchFull === undefined ? true : Boolean(r.fetchFull),
    strictSources: r.strictSources === undefined ? (r.strict === undefined ? false : Boolean(r.strict)) : Boolean(r.strictSources),
    redactPii: r.redactPii === undefined ? true : Boolean(r.redactPii),
  };
}

function webOptsPayloadFromThread(thread) {
  const raw = isPlainObject(thread?.webSearchOpts)
    ? thread.webSearchOpts
    : (isPlainObject(thread) ? thread : {});
  const opts = normalizeWebOpts(raw);
  const payload = {
    max_results: Math.min(8, Math.max(1, Math.round(opts.maxResults))),
    fetch_full: Boolean(opts.fetchFull),
    redact_pii: Boolean(opts.redactPii),
  };
  if (opts.allowedDomains.length) payload.allowed_domains = opts.allowedDomains.slice();
  if (opts.blockedDomains.length) payload.blocked_domains = opts.blockedDomains.slice();
  if (opts.timeRange) payload.time_range = opts.timeRange;
  return payload;
}

function buildSearchContextBlock(sources, strictSources, query) {
  const list = Array.isArray(sources) ? sources : [];
  const lines = [];
  if (strictSources) {
    lines.push('IMPORTANT: Answer ONLY using information in the sources below. If the sources do not contain enough information to answer, say so plainly and state what is missing.');
  }
  lines.push('You are answering with fresh web search results. Cite sources inline using bracket numbers like [1] or [2] matching the source numbers below. Prefer specific facts from the sources and include a short Sources list at the end if helpful.');
  const heading = `Web search results for query '${String(query || '').slice(0, 500)}':`;
  lines.push('');
  lines.push(heading);
  const blocks = list.map((s, i) => {
    const item = s && typeof s === 'object' ? s : {};
    const title = String(item.title || item.url || 'Untitled').slice(0, 300);
    const url = String(item.url || '').slice(0, 1000);
    const content = String(item.content || item.fullText || item.snippet || '').slice(0, 2000);
    return `[${i + 1}] Title: ${title}\nURL: ${url}\nContent:\n${content}`;
  });
  if (blocks.length) {
    lines.push('');
    lines.push(blocks.join('\n\n---\n\n'));
  }
  return lines.join('\n');
}

function buildCouncilSynthesisPrompt(prompt, members) {
  const list = Array.isArray(members) ? members : [];
  const parts = [
    'Original question:',
    String(prompt || ''),
    '',
    'Candidate drafts from other models:',
  ];
  if (!list.length) {
    parts.push('(No member drafts were produced.)');
  }
  for (const m of list) {
    const item = m && typeof m === 'object' ? m : {};
    const model = String(item.model || 'unknown model');
    const answer = typeof item.text === 'string' && item.text.trim()
      ? item.text
      : (typeof item.answer === 'string' && item.answer.trim() ? item.answer : '');
    parts.push('');
    if (answer) {
      parts.push(`Draft from ${model}:\n${answer}`);
    } else {
      const err = item.error ? String(item.error) : 'no answer produced';
      parts.push(`Draft from ${model} (error): Member failed or returned no answer (${err}).`);
    }
  }
  parts.push('');
  parts.push('Instructions: Write a single unified, accurate answer to the original question. Combine the strongest supported points, resolve contradictions explicitly when needed, and do not fabricate facts or details that are unsupported by the question and drafts. Do not refer to drafts as drafts in the final answer unless helpful.');
  return parts.join('\n');
}

function buildShareSnapshot(thread, activeMessages) {
  const t = thread && typeof thread === 'object' ? thread : {};
  const list = Array.isArray(activeMessages) ? activeMessages : (Array.isArray(t.messages) ? t.messages : []);
  const messages = [];
  for (const m of list) {
    if (!m || (m.role !== 'user' && m.role !== 'assistant')) continue;
    if (typeof m.content !== 'string' || !m.content.trim()) continue;
    const clean = { role: m.role, content: m.content };
    if (typeof m.reasoning === 'string' && m.reasoning) clean.reasoning = m.reasoning;
    if (m.model) clean.model = String(m.model).slice(0, 120);
    if (Array.isArray(m.sources)) {
      clean.sources = m.sources
        .filter((s) => s && typeof s === 'object')
        .slice(0, 12)
        .map((s) => ({
          title: String(s.title || '').slice(0, 200),
          url: String(s.url || '').slice(0, 1000),
        }));
    }
    messages.push(clean);
  }
  const title = String(t.title || 'Shared chat').slice(0, 200) || 'Shared chat';
  return {
    title,
    model: String(t.model || '').slice(0, 120),
    systemPrompt: String(t.systemPrompt || '').slice(0, 40000),
    messages,
  };
}

function computeRms(samples) {
  if (!samples || !samples.length) return 0;
  let sum = 0;
  let count = 0;
  for (let i = 0; i < samples.length; i++) {
    const v = Number(samples[i]);
    if (Number.isFinite(v)) {
      sum += v * v;
      count++;
    }
  }
  if (!count) return 0;
  return Math.sqrt(sum / count);
}

function computeNextVadState(prev, rms, nowMs, opts) {
  const o = opts && typeof opts === 'object' ? opts : {};
  const speechThreshold = Number.isFinite(Number(o.speechThreshold)) ? Number(o.speechThreshold) : 0.018;
  const silenceMs = Number.isFinite(Number(o.silenceMs)) ? Number(o.silenceMs) : 900;
  const minSpeechMs = Number.isFinite(Number(o.minSpeechMs)) ? Number(o.minSpeechMs) : 400;
  const p = prev && typeof prev === 'object' ? prev : {};
  const now = Number(nowMs);
  const loud = Number(rms) >= speechThreshold;

  if (!p.speaking) {
    if (loud && Number.isFinite(now)) {
      return {
        state: { speaking: true, startedAt: now, lastVoiceAt: now, utteranceStart: now },
        event: 'speech_start',
      };
    }
    return { state: freshVadState(), event: 'none' };
  }

  const startedAt = Number.isFinite(Number(p.startedAt)) && p.startedAt !== null ? Number(p.startedAt) : now;
  const lastVoice = Number.isFinite(Number(p.lastVoiceAt)) && p.lastVoiceAt !== null ? Number(p.lastVoiceAt) : startedAt;
  const utteranceStart = Number.isFinite(Number(p.utteranceStart)) && p.utteranceStart !== null ? Number(p.utteranceStart) : startedAt;

  if (loud && Number.isFinite(now)) {
    return {
      state: { speaking: true, startedAt, lastVoiceAt: now, utteranceStart },
      event: 'none',
    };
  }

  if (Number.isFinite(now) && now - lastVoice >= silenceMs) {
    const duration = lastVoice - startedAt;
    if (duration >= minSpeechMs) {
      return { state: freshVadState(), event: 'utterance_complete' };
    }
    return { state: freshVadState(), event: 'none' };
  }

  return {
    state: { speaking: true, startedAt, lastVoiceAt: lastVoice, utteranceStart },
    event: 'none',
  };
}

function downsampleBuffer(inputFloat32, inputSampleRate, targetSampleRate) {
  const input = inputFloat32 instanceof Float32Array
    ? inputFloat32
    : new Float32Array(inputFloat32 || []);
  if (!input.length || !(inputSampleRate > 0) || !(targetSampleRate > 0)) return new Float32Array(0);
  if (inputSampleRate === targetSampleRate) return new Float32Array(input);
  const ratio = inputSampleRate / targetSampleRate;
  const outLength = Math.max(1, Math.floor(input.length / ratio));
  const out = new Float32Array(outLength);
  for (let i = 0; i < outLength; i++) {
    const pos = i * ratio;
    const i0 = Math.min(input.length - 1, Math.floor(pos));
    const i1 = Math.min(input.length - 1, i0 + 1);
    const frac = pos - i0;
    out[i] = input[i0] * (1 - frac) + input[i1] * frac;
  }
  return out;
}

function pcmToWavBytesLocal(samplesFloat32, sampleRate) {
  const samples = samplesFloat32 || [];
  const n = samples.length || 0;
  const buffer = new ArrayBuffer(44 + n * 2);
  const view = new DataView(buffer);
  const writeAscii = (offset, str) => {
    for (let i = 0; i < str.length; i++) view.setUint8(offset + i, str.charCodeAt(i));
  };
  const rate = Math.max(1, Math.round(Number(sampleRate) || 16000));
  writeAscii(0, 'RIFF');
  view.setUint32(4, 36 + n * 2, true);
  writeAscii(8, 'WAVE');
  writeAscii(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, rate, true);
  view.setUint32(28, rate * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeAscii(36, 'data');
  view.setUint32(40, n * 2, true);
  for (let i = 0; i < n; i++) {
    const s = Math.max(-1, Math.min(1, Number(samples[i]) || 0));
    const v = s < 0 ? Math.round(s * 32768) : Math.round(s * 32767);
    view.setInt16(44 + i * 2, v, true);
  }
  return new Uint8Array(buffer);
}

function toBase64(bytes) {
  const arr = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes || []);
  if (!arr.length) return '';
  let binary = '';
  const chunk = 0x8000;
  for (let i = 0; i < arr.length; i += chunk) {
    const slice = arr.subarray(i, Math.min(arr.length, i + chunk));
    let part = '';
    for (let j = 0; j < slice.length; j++) part += String.fromCharCode(slice[j]);
    binary += part;
  }
  if (typeof btoa === 'function') return btoa(binary);
  if (typeof Buffer !== 'undefined') return Buffer.from(arr).toString('base64');
  throw new Error('No base64 encoder available');
}

function encodeWavBase64(samplesFloat32, sampleRate) {
  return toBase64(pcmToWavBytesLocal(samplesFloat32, sampleRate));
}

function concatFloat32Chunks(chunks) {
  const list = Array.isArray(chunks) ? chunks.filter((c) => c && c.length) : [];
  let total = 0;
  for (const c of list) total += c.length;
  const out = new Float32Array(total);
  let offset = 0;
  for (const c of list) {
    out.set(c, offset);
    offset += c.length;
  }
  return out;
}

function stripCodeForSpeech(text) {
  return String(text || '')
    .replace(/```[\s\S]*?```/g, ' code block omitted. ')
    .replace(/`+/g, '')
    .replace(/\[([^\]]+)\]\([^)]*\)/g, '$1')
    .replace(/https?:\/\/\S+/g, 'link')
    .replace(/[#*_~>]+/g, ' ')
    .replace(/\s+/g, ' ')
    .trim()
    .slice(0, 4000);
}

function conversationTranscript(messages) {
  const list = Array.isArray(messages) ? messages : [];
  const parts = [];
  let budget = 60000;
  for (const m of list) {
    if (!m || typeof m !== 'object') continue;
    const text = messageText(m).trim();
    if (!text) continue;
    const role = String(m.role || 'message').charAt(0).toUpperCase() + String(m.role || 'message').slice(1);
    const capped = text.length > 4000 ? `${text.slice(0, 4000)}\n[turn truncated]` : text;
    const line = `${role}: ${capped}`;
    if (budget <= 0) break;
    const piece = line.slice(0, budget);
    parts.push(piece);
    budget -= piece.length + 2;
  }
  return parts.join('\n\n');
}

function extractVarsLocal(text) {
  const found = [];
  const seen = new Set();
  const re = /\{\{\s*([A-Za-z0-9_ -]{1,40}?)\s*\}\}/g;
  let m;
  while ((m = re.exec(String(text || ''))) !== null) {
    const name = String(m[1] || '').trim();
    if (!name || name === 'input' || seen.has(name)) continue;
    seen.add(name);
    found.push(name);
  }
  return found;
}

function fillVarsLocal(template, values) {
  const vals = values && typeof values === 'object' ? values : {};
  return String(template || '').replace(/\{\{\s*([A-Za-z0-9_ -]{1,40}?)\s*\}\}/g, (whole, rawName) => {
    const name = String(rawName || '').trim();
    return Object.prototype.hasOwnProperty.call(vals, name) ? String(vals[name] ?? '') : whole;
  });
}

function buildTemplateVarFormFields(template) {
  const tpl = String(template || '');
  const fields = extractVarsLocal(tpl).map((name) => ({ name, label: name }));
  if (/\{\{\s*input\s*\}\}/.test(tpl)) {
    fields.push({ name: 'input', label: 'Text for {{input}}' });
  }
  return fields;
}

function extractMentionQueryLocal(value, cursorPos) {
  const text = String(value || '');
  let cursor = Number(cursorPos);
  if (!Number.isFinite(cursor)) cursor = text.length;
  cursor = Math.max(0, Math.min(text.length, Math.trunc(cursor)));
  const before = text.slice(0, cursor);
  const at = before.lastIndexOf('@');
  if (at < 0) return null;
  if (at > 0 && !/\s/.test(before[at - 1])) return null;
  const query = before.slice(at + 1);
  if (query.length > 60 || /\s/.test(query)) return null;
  return { start: at, query };
}

function contextBreakdownLocal({ systemPrompt, messages, ragText, tools, contextWindow, maxTokens } = {}) {
  const limit = Number.isFinite(Number(contextWindow)) && Number(contextWindow) > 0 ? Math.floor(Number(contextWindow)) : 262144;
  const system = estimateTokensLocal(systemPrompt || '');
  let historyText = '';
  for (const m of Array.isArray(messages) ? messages : []) {
    if (!m) continue;
    historyText += messageText(m) + '\n';
    if (m.tool_calls) historyText += JSON.stringify(m.tool_calls) + '\n';
  }
  const history = estimateTokensLocal(historyText);
  const rag = estimateTokensLocal(ragText || '');
  let toolsStr = '';
  try { toolsStr = JSON.stringify(tools || []); } catch (_) { toolsStr = ''; }
  const toolsTokens = estimateTokensLocal(toolsStr);
  const outputReserve = Math.min(maxTokens || 4096, Math.floor(limit * 0.5));
  const total = system + history + rag + toolsTokens;
  const percent = Math.min(100, Math.round(((total + outputReserve) / limit) * 1000) / 10);
  return {
    system,
    history,
    rag,
    tools: toolsTokens,
    attachments: 0,
    outputReserve,
    total,
    limit,
    percent,
    warning: percent >= 80,
    overBudget: total + outputReserve > limit,
  };
}

function computeContextBreakdown(args) {
  const L = logicRef();
  if (L && typeof L.contextBreakdown === 'function') {
    try { return L.contextBreakdown(args); } catch (_) {}
  }
  return contextBreakdownLocal(args);
}

function parseJsonWithSchemaLocal(text, schema) {
  try {
    const cleaned = String(text || '')
      .trim()
      .replace(/^```(?:json)?\s*/i, '')
      .replace(/\s*```$/i, '')
      .trim();
    const value = JSON.parse(cleaned);
    const L = logicRef();
    if (schema && L && typeof L.validateJsonSchema === 'function') {
      const res = L.validateJsonSchema(value, schema);
      if (!res.valid) return { ok: false, value, errors: res.errors || [] };
    }
    return { ok: true, value, errors: [] };
  } catch (err) {
    return { ok: false, errors: [], parseError: String(err?.message || err) };
  }
}

function parseJsonWithSchema(text, schema) {
  const L = logicRef();
  if (L && typeof L.parseJsonWithSchema === 'function') {
    try { return L.parseJsonWithSchema(text, schema); } catch (_) {}
  }
  return parseJsonWithSchemaLocal(text, schema);
}

function aggregateArenaStatsLocal(records) {
  const byModel = new Map();
  const ensure = (model) => {
    if (!byModel.has(model)) {
      byModel.set(model, { model, wins: 0, losses: 0, ties: 0, games: 0, winRate: 0, tokSum: 0, tokN: 0, ttftSum: 0, ttftN: 0 });
    }
    return byModel.get(model);
  };
  for (const r of Array.isArray(records) ? records : []) {
    if (!r || !r.modelA || !r.modelB) continue;
    const a = ensure(String(r.modelA));
    const b = ensure(String(r.modelB));
    a.games++;
    b.games++;
    if (r.winner === 'A') { a.wins++; b.losses++; }
    else if (r.winner === 'B') { b.wins++; a.losses++; }
    else if (r.winner === 'tie') { a.ties++; b.ties++; }
    for (const [entry, tps, ttft] of [[a, r.tokPerSecA, r.ttftMsA], [b, r.tokPerSecB, r.ttftMsB]]) {
      if (Number.isFinite(Number(tps)) && Number(tps) > 0) { entry.tokSum += Number(tps); entry.tokN++; }
      if (Number.isFinite(Number(ttft)) && Number(ttft) > 0) { entry.ttftSum += Number(ttft); entry.ttftN++; }
    }
  }
  return Array.from(byModel.values())
    .map((e) => ({
      model: e.model,
      wins: e.wins,
      losses: e.losses,
      ties: e.ties,
      games: e.games,
      winRate: e.games ? Math.round((e.wins / e.games) * 1000) / 10 : 0,
      avgTokPerSec: e.tokN ? Math.round((e.tokSum / e.tokN) * 10) / 10 : 0,
      avgTtftMs: e.ttftN ? Math.round(e.ttftSum / e.ttftN) : 0,
    }))
    .sort((x, y) => y.winRate - x.winRate || y.games - x.games || x.model.localeCompare(y.model));
}

function aggregateArenaStats(records) {
  const L = logicRef();
  if (L && typeof L.aggregateArenaStats === 'function') {
    try { return L.aggregateArenaStats(records); } catch (_) {}
  }
  return aggregateArenaStatsLocal(records);
}

async function apiJson(path, method = 'GET', body) {
  const headers = {};
  if (method !== 'GET') headers['Content-Type'] = 'application/json';
  const opts = { method, headers };
  if (method !== 'GET' && method !== 'DELETE') opts.body = JSON.stringify(body === undefined ? {} : body);
  else if (body !== undefined && method === 'DELETE') opts.body = JSON.stringify(body);
  const resp = await fetch(path, opts);
  let data = null;
  try { data = await resp.json(); } catch (_) { data = null; }
  if (!resp.ok) {
    const msg = data?.error?.message || data?.message || data?.error || `HTTP ${resp.status}`;
    throw new Error(String(msg).slice(0, 300));
  }
  return data;
}

function loadJsonStorage(key, fallback) {
  try {
    if (typeof localStorage === 'undefined') return fallback;
    const raw = localStorage.getItem(key);
    if (!raw) return fallback;
    const parsed = JSON.parse(raw);
    return parsed == null ? fallback : parsed;
  } catch (_) {
    return fallback;
  }
}

function saveJsonStorage(key, value) {
  try {
    if (typeof localStorage === 'undefined') return false;
    localStorage.setItem(key, JSON.stringify(value));
    return true;
  } catch (_) {
    return false;
  }
}

// DOM helpers (only invoked from browser-side code).
function h(tag, attrs = {}, ...kids) {
  const doc = globalThis.document;
  const node = doc.createElement(tag);
  if (tag === 'button' && !Object.prototype.hasOwnProperty.call(attrs, 'type')) {
    node.setAttribute('type', 'button');
  }
  for (const [k, v] of Object.entries(attrs || {})) {
    if (v === undefined || v === null || v === false) continue;
    if (k === 'class') node.className = v;
    else if (k === 'text') node.textContent = v;
    else if (k === 'style' && typeof v === 'string') node.style.cssText = v;
    else if (k === 'checked') node.checked = Boolean(v);
    else if (k === 'disabled') node.disabled = Boolean(v);
    else if (k === 'value') node.value = v;
    else if (v === true) node.setAttribute(k, '');
    else node.setAttribute(k, String(v));
  }
  appendKids(node, kids);
  return node;
}

function appendKids(node, kids) {
  for (const kid of kids) {
    if (kid === undefined || kid === null || kid === false) continue;
    if (Array.isArray(kid)) {
      appendKids(node, kid);
    } else if (typeof kid === 'string' || typeof kid === 'number') {
      node.appendChild(globalThis.document.createTextNode(String(kid)));
    } else if (kid && typeof kid.nodeType === 'number') {
      node.appendChild(kid);
    }
  }
}

function docDialogClose(el, fn) {
  const dlg = el && typeof el.closest === 'function' ? el.closest('dialog') : null;
  if (dlg) dlg.addEventListener('close', fn);
}

function showDialog(dlg) {
  if (!dlg) return;
  try {
    if (typeof dlg.showModal === 'function') {
      if (!dlg.open) dlg.showModal();
    } else {
      dlg.open = true;
      dlg.setAttribute('open', '');
    }
  } catch (_) {
    try { dlg.setAttribute('open', ''); } catch (__) {}
  }
}

function closeDialog(dlg) {
  if (!dlg) return;
  try {
    if (typeof dlg.close === 'function') dlg.close();
    else {
      dlg.open = false;
      dlg.removeAttribute('open');
    }
  } catch (_) {
    dlg.removeAttribute('open');
  }
}

function ensureDialog(id, title, wide = true, bodyBuilder) {
  const doc = globalThis.document;
  let dlg = doc.getElementById(id);
  if (dlg) return dlg;
  dlg = h('dialog', { id, class: wide ? 'modal-card wide-dialog' : 'modal-card' });
  const closeBtn = h('button', { class: 'icon-btn', 'aria-label': 'Close dialog', text: 'Close' });
  closeBtn.addEventListener('click', () => closeDialog(dlg));
  const head = h('div', { class: 'modal-head' }, h('h2', { text: title }), closeBtn);
  const body = h('div', { class: 'modal-body' });
  dlg.appendChild(head);
  dlg.appendChild(body);
  if (typeof bodyBuilder === 'function') bodyBuilder(body);
  doc.body.appendChild(dlg);
  return dlg;
}

function makeButton(label, className, onClick, extraAttrs = {}) {
  const btn = h('button', { class: className || 'secondary-btn', text: label, ...extraAttrs });
  if (typeof onClick === 'function') btn.addEventListener('click', onClick);
  return btn;
}

function fillModelSelect(sel, models, selected) {
  if (!sel) return;
  const list = Array.isArray(models) ? models.slice() : [];
  if (selected && !list.includes(selected)) list.unshift(selected);
  sel.replaceChildren();
  for (const m of list) {
    sel.appendChild(h('option', { value: m, text: m }));
  }
  if (selected && list.includes(selected)) sel.value = selected;
}

function getModelList() {
  const core = getCore();
  try {
    const m = core?.getModels?.();
    if (Array.isArray(m)) return m.filter((x) => typeof x === 'string' && x);
  } catch (_) {}
  const opts = [];
  if (globalThis.document) {
    const sel = globalThis.document.getElementById('model');
    if (sel) for (const o of Array.from(sel.options || [])) if (o.value) opts.push(o.value);
  }
  return opts;
}

function getActiveModel() {
  const thread = getCore()?.getActiveThread?.();
  if (thread?.model) return thread.model;
  const models = getModelList();
  if (models.length) return models[0];
  return globalThis.document?.getElementById('model')?.value || '';
}

function getComposerTextSafe() {
  const core = getCore();
  try {
    if (typeof core?.getComposerText === 'function') return String(core.getComposerText() || '');
  } catch (_) {}
  return globalThis.document?.getElementById('prompt')?.value || '';
}

function lastUserPrompt(thread) {
  const list = thread?.messages || [];
  for (let i = list.length - 1; i >= 0; i--) {
    if (list[i]?.role === 'user' && messageText(list[i]).trim()) return messageText(list[i]);
  }
  return '';
}

function defaultPromptText(optsPrompt) {
  if (typeof optsPrompt === 'string' && optsPrompt.trim()) return optsPrompt.trim();
  const composer = getComposerTextSafe().trim();
  if (composer) return composer;
  return lastUserPrompt(getCore()?.getActiveThread?.()).trim();
}

async function copyToClipboard(text) {
  const str = String(text || '');
  if (!str) return false;
  try {
    if (globalThis.navigator?.clipboard?.writeText) {
      await globalThis.navigator.clipboard.writeText(str);
      return true;
    }
  } catch (_) {}
  try {
    const doc = globalThis.document;
    const ta = h('textarea', { style: 'position:fixed;left:-9999px;top:0;' });
    ta.value = str;
    doc.body.appendChild(ta);
    ta.select?.();
    const ok = doc.execCommand ? doc.execCommand('copy') : false;
    ta.remove();
    return Boolean(ok);
  } catch (_) {
    return false;
  }
}

function renderSafeMarkdown(container, text) {
  const core = getCore();
  if (core && typeof core.renderMarkdownInto === 'function') {
    try {
      core.renderMarkdownInto(container, String(text || ''));
      return;
    } catch (_) {}
  }
  container.textContent = String(text || '');
}

function twoStepConfirm(btn, action, defaultLabel, confirmLabel = 'Click again to confirm') {
  if (!btn) return;
  const now = Date.now();
  const armedUntil = Number(btn.dataset.confirmUntil || 0);
  if (now < armedUntil && btn.dataset.confirmArmed === '1') {
    delete btn.dataset.confirmArmed;
    delete btn.dataset.confirmUntil;
    btn.disabled = true;
    Promise.resolve()
      .then(action)
      .catch((err) => notify(String(err?.message || err), 'error'))
      .finally(() => {
        btn.disabled = false;
        btn.textContent = defaultLabel;
      });
    return;
  }
  btn.dataset.confirmArmed = '1';
  btn.dataset.confirmUntil = String(now + 3000);
  const prevText = btn.textContent || defaultLabel;
  btn.textContent = confirmLabel;
  setTimeout(() => {
    if (btn.dataset.confirmArmed === '1') {
      delete btn.dataset.confirmArmed;
      delete btn.dataset.confirmUntil;
      btn.textContent = defaultLabel || prevText;
    }
  }, 3000);
}

function baseContextThreadMessages(thread, promptText) {
  const msgs = Array.isArray(thread?.messages) ? thread.messages : [];
  let lastUserIdx = -1;
  for (let i = msgs.length - 1; i >= 0; i--) {
    if (msgs[i]?.role === 'user') { lastUserIdx = i; break; }
  }
  if (lastUserIdx < 0) {
    return promptText ? [{ role: 'user', content: promptText }] : [];
  }
  const slice = msgs.slice(0, lastUserIdx + 1).map((m) => ({ ...m }));
  if (promptText && promptText.trim()) slice[slice.length - 1].content = promptText.trim();
  return slice;
}

function toApiMessagesForVariants(threadMsgs, thread, promptText) {
  let base = threadMsgs.map((m) => ({ ...m }));
  if (promptText && promptText.trim()) {
    let idx = -1;
    for (let i = base.length - 1; i >= 0; i--) {
      if (base[i].role === 'user') { idx = i; break; }
    }
    if (idx >= 0) base[idx] = { ...base[idx], content: promptText.trim() };
    else base.push({ role: 'user', content: promptText.trim() });
  }
  if (!base.length && promptText) base = [{ role: 'user', content: promptText }];
  const core = getCore();
  if (core && typeof core.buildApiMessages === 'function') {
    try { return core.buildApiMessages(base, { systemPrompt: thread?.systemPrompt || '' }); } catch (_) {}
  }
  const sys = thread?.systemPrompt ? [{ role: 'system', content: thread.systemPrompt }] : [];
  return sys.concat(base.map((m) => ({ role: m.role, content: typeof m.content === 'string' ? m.content : String(m.content ?? '') })));
}

function variantCompletionMessages(thread, promptText) {
  const base = baseContextThreadMessages(thread, '');
  if (!base.length) {
    if (!promptText || !promptText.trim()) return [];
    return [{ role: 'user', content: promptText.trim() }];
  }
  return toApiMessagesForVariants(base, thread, promptText);
}

// Compare variants
function buildCompareDialog() {
  ensureDialog('compare-dialog', 'Compare variants', true, (body) => {
    const controls = h('div', { class: 'compare-controls', style: 'display:flex;flex-wrap:wrap;gap:10px;align-items:end;margin-bottom:10px;' });
    controls.appendChild(h('label', {}, h('span', { text: 'Candidates' }), h('select', { id: 'compare-count' },
      h('option', { value: '2', text: '2' }), h('option', { value: '4', text: '4' }))));
    controls.appendChild(h('label', { style: 'flex:1;min-width:200px;' }, h('span', { text: 'Model' }), h('select', { id: 'compare-model', style: 'width:100%;' })));
    const runBtn = makeButton('Run comparison', '', null, { id: 'compare-run-btn', class: 'secondary-btn' });
    const closeBtn = makeButton('Close', 'secondary-btn', null, { id: 'compare-close-btn' });
    runBtn.addEventListener('click', () => { runCompare().catch((e) => notify(e.message, 'error')); });
    closeBtn.addEventListener('click', () => {
      compareState.controller?.abort();
      closeDialog(globalThis.document.getElementById('compare-dialog'));
    });
    controls.appendChild(runBtn);
    controls.appendChild(closeBtn);
    body.appendChild(controls);
    body.appendChild(h('label', { style: 'display:block;margin-bottom:10px;' },
      h('span', { text: 'Prompt (defaults to composer or last user message)' }),
      h('textarea', { id: 'compare-prompt', rows: 3, style: 'width:100%;' })));
    body.appendChild(h('div', { id: 'compare-grid', class: 'compare-grid' }));
    docDialogClose(body, () => {
      compareState.controller?.abort();
      compareState.running = false;
    });
  });
}

function openCompare(opts = {}) {
  buildCompareDialog();
  const doc = globalThis.document;
  const thread = getCore()?.getActiveThread?.();
  const models = getModelList();
  const activeModel = thread?.model || getActiveModel();
  fillModelSelect(doc.getElementById('compare-model'), models, activeModel);
  const countSel = doc.getElementById('compare-count');
  if (countSel) countSel.value = Number(opts.count) === 4 ? '4' : '2';
  const promptEl = doc.getElementById('compare-prompt');
  if (promptEl) promptEl.value = defaultPromptText(opts.prompt);
  const grid = doc.getElementById('compare-grid');
  if (grid && opts.clear !== false) grid.replaceChildren();
  compareState.results = [];
  showDialog(doc.getElementById('compare-dialog'));
  if (opts.autoRun && promptEl?.value.trim()) {
    runCompare().catch((e) => notify(e.message, 'error'));
  }
}

async function runCompare() {
  if (compareState.running) {
    compareState.controller?.abort();
  }
  const doc = globalThis.document;
  if (!doc) return false;
  buildCompareDialog();
  const thread = getCore()?.getActiveThread?.();
  const promptText = String(doc.getElementById('compare-prompt')?.value || '').trim();
  if (!promptText && !(thread?.messages || []).some((m) => m.role === 'user')) {
    notify('Enter a prompt to compare variants', 'error');
    return false;
  }
  const messages = variantCompletionMessages(thread, promptText);
  if (!messages.length) {
    notify('Enter a prompt to compare variants', 'error');
    return false;
  }
  const count = Number(doc.getElementById('compare-count')?.value) === 4 ? 4 : 2;
  const modelOverride = String(doc.getElementById('compare-model')?.value || thread?.model || getActiveModel() || '');
  const chosenModel = modelOverride || 'default';
  const baseTempRaw = thread?.params?.temperature;
  const baseTemp = Number.isFinite(Number(baseTempRaw)) && baseTempRaw !== '' ? Number(baseTempRaw) : 0.7;

  compareState.controller?.abort();
  const controller = new AbortController();
  compareState.controller = controller;
  compareState.running = true;
  compareState.results = new Array(count).fill(null);

  const runBtn = doc.getElementById('compare-run-btn');
  const grid = doc.getElementById('compare-grid');
  grid.replaceChildren();
  if (runBtn) runBtn.textContent = 'Running...';

  const tasks = [];
  for (let i = 0; i < count; i++) {
    const temp = Math.min(2, Math.round((baseTemp + i * 0.3) * 100) / 100);
    const card = h('div', { class: 'compare-card' });
    const title = h('div', { class: 'compare-card-title', text: `Variant ${i + 1}: ${chosenModel} (temp ${temp})` });
    const cardBody = h('div', { class: 'compare-card-body compare-plain', style: 'white-space:pre-wrap;min-height:80px;margin-top:6px;', text: 'Starting...' });
    const stats = h('div', { class: 'compare-card-stats', text: 'Waiting for tokens...' });
    const keepBtn = makeButton('Keep as new branch', 'compare-keep-btn', null);
    keepBtn.disabled = true;
    const copyBtn = makeButton('Copy answer', 'compare-copy-btn', null);
    copyBtn.disabled = true;
    const actions = h('div', { style: 'display:flex;gap:6px;flex-wrap:wrap;margin-top:8px;' }, keepBtn, copyBtn);
    card.append(title, cardBody, stats, actions);
    grid.appendChild(card);

    const task = (async () => {
      let acc = '';
      try {
        const core = getCore();
        if (!core || typeof core.runCompletion !== 'function') throw new Error('Core completion runner unavailable');
        const res = await core.runCompletion({
          model: modelOverride || undefined,
          messages,
          params: { temperature: temp, max_tokens: 2048 },
          signal: controller.signal,
          onDelta: (delta) => {
            let chunk = '';
            if (typeof delta === 'string') chunk = delta;
            else if (delta && typeof delta === 'object') chunk = String(delta.text ?? delta.delta ?? delta.content ?? '');
            if (!chunk) return;
            if (chunk.length >= acc.length && chunk.startsWith(acc)) acc = chunk;
            else acc += chunk;
            cardBody.textContent = acc;
          },
        });
        const finalText = typeof res?.text === 'string' && res.text ? res.text : acc;
        compareState.results[i] = { ...res, text: finalText, model: modelOverride || res?.model || chosenModel };
        if (res?.ok !== false && finalText) {
          renderSafeMarkdown(cardBody, finalText);
          const ct = res?.usage?.completionTokens ?? estimateTokensLocal(finalText);
          const tps = Number(res?.tokPerSec || 0);
          const ttft = Number(res?.ttftMs || 0) / 1000;
          stats.textContent = `${tps.toFixed(1)} tok/s | TTFT ${ttft.toFixed(1)}s | ${ct} tokens`;
        } else {
          cardBody.textContent = finalText || String(res?.error || 'Generation failed');
          stats.textContent = `Error: ${String(res?.error || 'Generation failed')}`;
        }
        const textForBranch = compareState.results[i]?.text || '';
        keepBtn.disabled = !textForBranch.trim();
        copyBtn.disabled = !textForBranch.trim();
        keepBtn.addEventListener('click', () => {
          const threadNow = getCore()?.getActiveThread?.();
          if (!threadNow) { notify('No active thread to branch', 'error'); return; }
          const branchBase = baseContextThreadMessages(threadNow, '');
          const chosen = compareState.results[i];
          const msgText = chosen?.text || textForBranch;
          if (!msgText) return;
          const assistantMsg = {
            role: 'assistant',
            content: msgText,
            model: modelOverride || chosen?.model || chosenModel,
            stats: chosen?.stats || {
              tokPerSec: chosen?.tokPerSec || 0,
              ttftMs: chosen?.ttftMs || 0,
              durationMs: chosen?.durationMs || 0,
              completionTokens: chosen?.usage?.completionTokens ?? estimateTokensLocal(msgText),
            },
          };
          const core = getCore();
          core?.createBranchWithMessages?.(`Variant ${i + 1}`, branchBase.concat([assistantMsg]), {});
          closeDialog(doc.getElementById('compare-dialog'));
          notify(`Kept Variant ${i + 1} as new branch`, 'success');
        });
        copyBtn.addEventListener('click', async () => {
          const ok = await copyToClipboard(compareState.results[i]?.text || textForBranch);
          notify(ok ? 'Answer copied' : 'Could not copy answer', ok ? 'success' : 'error');
        });
      } catch (err) {
        cardBody.textContent = String(err?.message || err);
        stats.textContent = 'Generation error';
      }
    })();
    tasks.push(task);
  }

  try {
    await Promise.all(tasks);
  } finally {
    compareState.running = false;
    if (runBtn) runBtn.textContent = 'Run comparison';
  }
  return true;
}

// Model Arena
function arenaStorageRead() {
  const raw = loadJsonStorage(ARENA_KEY, []);
  return Array.isArray(raw) ? raw : [];
}

function arenaStorageWrite(list) {
  saveJsonStorage(ARENA_KEY, Array.isArray(list) ? list.slice(-500) : []);
}

function setVoteButtonsDisabled(disabled) {
  const doc = globalThis.document;
  if (!doc) return;
  for (const id of ['arena-vote-1', 'arena-vote-tie', 'arena-vote-2']) {
    const b = doc.getElementById(id);
    if (b) b.disabled = Boolean(disabled);
  }
}

function renderArenaLeaderboard() {
  const doc = globalThis.document;
  if (!doc) return;
  const box = doc.getElementById('arena-leaderboard');
  if (!box) return;
  const history = arenaStorageRead();
  const stats = aggregateArenaStats(history);
  const table = h('table', { class: 'leaderboard-table' });
  const headRow = h('tr', {});
  for (const label of ['Model', 'Wins', 'Losses', 'Ties', 'Win %', 'Avg tok/s', 'Avg TTFT (ms)']) {
    headRow.appendChild(h('th', { text: label }));
  }
  table.appendChild(h('thead', {}, headRow));
  const tbody = h('tbody', {});
  if (!stats.length) {
    const td = h('td', { colspan: 7, text: 'No battles recorded yet. Run a blind battle and vote!' });
    tbody.appendChild(h('tr', {}, td));
  } else {
    for (const s of stats) {
      tbody.appendChild(h('tr', {},
        h('td', { text: String(s.model || '') }),
        h('td', { text: String(s.wins ?? 0) }),
        h('td', { text: String(s.losses ?? 0) }),
        h('td', { text: String(s.ties ?? 0) }),
        h('td', { text: String(s.winRate ?? 0) }),
        h('td', { text: String(s.avgTokPerSec ?? 0) }),
        h('td', { text: String(s.avgTtftMs ?? 0) })));
    }
  }
  table.appendChild(tbody);
  box.replaceChildren(table);
}

function buildArenaDialog() {
  ensureDialog('arena-dialog', 'Model Arena (blind battle)', true, (body) => {
    const doc = globalThis.document;
    const modelRow = h('div', { style: 'display:flex;flex-wrap:wrap;gap:12px;margin-bottom:8px;' },
      h('label', {}, h('span', { text: 'Model A' }), h('select', { id: 'arena-model-a' })),
      h('label', {}, h('span', { text: 'Model B' }), h('select', { id: 'arena-model-b' })));
    body.appendChild(modelRow);
    body.appendChild(h('textarea', { id: 'arena-prompt', rows: 3, placeholder: 'Prompt for both models', style: 'width:100%;margin-bottom:8px;' }));
    const btnRow = h('div', { style: 'display:flex;flex-wrap:wrap;gap:8px;margin-bottom:10px;' },
      makeButton('Run battle', 'secondary-btn', () => { runArena().catch((e) => notify(e.message, 'error')); }, { id: 'arena-run-btn' }),
      makeButton('New battle', 'secondary-btn', () => resetArenaBattle()),
      makeButton('Close', 'secondary-btn', () => closeArenaDialog(), { id: 'arena-close-btn' }));
    body.appendChild(btnRow);
    body.appendChild(h('div', { id: 'arena-reveal', class: 'params-note', style: 'margin-bottom:8px;', text: 'Choose models and run a blind battle.' }));
    const grid = h('div', { id: 'arena-grid', class: 'arena-grid' });
    for (const slot of [1, 2]) {
      const pane = h('div', { class: 'arena-pane', 'data-slot': String(slot) },
        h('div', { class: 'arena-pane-label arena-model-label', text: `Model ${slot}` }),
        h('div', { class: 'arena-pane-body', id: `arena-col-${slot}`, style: 'white-space:pre-wrap;min-height:140px;margin-top:8px;' }));
      grid.appendChild(pane);
    }
    body.appendChild(grid);
    body.appendChild(h('div', { class: 'vote-bar', style: 'display:flex;flex-wrap:wrap;gap:8px;margin:10px 0;' },
      makeButton('Model 1 is better', 'secondary-btn', () => voteArena('slot1'), { id: 'arena-vote-1' }),
      makeButton('Tie', 'secondary-btn', () => voteArena('tie'), { id: 'arena-vote-tie' }),
      makeButton('Model 2 is better', 'secondary-btn', () => voteArena('slot2'), { id: 'arena-vote-2' })));
    body.appendChild(h('div', { style: 'display:flex;justify-content:space-between;align-items:center;margin:12px 0 6px;' },
      h('h3', { text: 'Leaderboard', style: 'margin:0;' }),
      makeButton('Clear history', 'secondary-btn', (e) => {
        twoStepConfirm(e.currentTarget, () => {
          arenaStorageWrite([]);
          renderArenaLeaderboard();
          notify('Arena history cleared', 'success');
        }, 'Clear history');
      }, { id: 'arena-clear-history-btn' })));
    body.appendChild(h('div', { id: 'arena-leaderboard' }));
    docDialogClose(body, () => {
      arenaState.controller?.abort();
      arenaState.runningCount = 0;
      setVoteButtonsDisabled(true);
    });
    void doc;
  });
  setVoteButtonsDisabled(true);
}

function defaultArenaB(models, activeA) {
  const nvfp = models.find((m) => /NVFP4/i.test(m) && m !== activeA);
  if (nvfp) return nvfp;
  const other = models.find((m) => m !== activeA);
  return other || activeA || models[0] || '';
}

function openArena(opts = {}) {
  buildArenaDialog();
  const doc = globalThis.document;
  const models = getModelList();
  const activeA = getCore()?.getActiveThread?.()?.model || getActiveModel();
  const bDefault = defaultArenaB(models, activeA);
  fillModelSelect(doc.getElementById('arena-model-a'), models, activeA);
  fillModelSelect(doc.getElementById('arena-model-b'), models, bDefault);
  const promptEl = doc.getElementById('arena-prompt');
  if (promptEl) promptEl.value = defaultPromptText(opts.prompt);
  resetArenaBattle(true);
  renderArenaLeaderboard();
  showDialog(doc.getElementById('arena-dialog'));
  if (opts.autoRun && promptEl?.value.trim()) {
    runArena().catch((e) => notify(e.message, 'error'));
  }
}

function resetArenaBattle(abort = true) {
  if (abort) arenaState.controller?.abort();
  arenaState.battle = null;
  arenaState.runningCount = 0;
  const doc = globalThis.document;
  if (!doc) return;
  for (const slot of [1, 2]) {
    const pane = doc.querySelector(`.arena-pane[data-slot="${slot}"]`);
    const label = pane?.querySelector('.arena-pane-label');
    if (label) label.textContent = `Model ${slot}`;
    const body = doc.getElementById(`arena-col-${slot}`);
    if (body) body.textContent = '';
  }
  const reveal = doc.getElementById('arena-reveal');
  if (reveal) reveal.textContent = 'Blind battle ready: labels stay hidden until you vote.';
  setVoteButtonsDisabled(true);
}

function closeArenaDialog() {
  arenaState.controller?.abort();
  arenaState.runningCount = 0;
  setVoteButtonsDisabled(true);
  closeDialog(globalThis.document.getElementById('arena-dialog'));
}

async function runArena() {
  const doc = globalThis.document;
  buildArenaDialog();
  const prompt = String(doc.getElementById('arena-prompt')?.value || '').trim();
  if (!prompt) { notify('Enter a prompt for the arena battle', 'error'); return false; }
  const modelA = String(doc.getElementById('arena-model-a')?.value || getActiveModel() || '');
  const modelB = String(doc.getElementById('arena-model-b')?.value || modelA);
  if (!modelA || !modelB) { notify('Select models for both slots', 'error'); return false; }

  arenaState.controller?.abort();
  const controller = new AbortController();
  arenaState.controller = controller;
  const slot1IsA = Math.random() < 0.5;
  const slot1Model = slot1IsA ? modelA : modelB;
  const slot2Model = slot1IsA ? modelB : modelA;
  arenaState.battle = { prompt, modelA, modelB, slot1IsA, slot1Model, slot2Model, results: { A: null, B: null }, voted: false };
  arenaState.runningCount = 2;
  setVoteButtonsDisabled(true);
  doc.getElementById('arena-reveal').textContent = 'Battle running... Vote buttons unlock when both candidates settle.';
  doc.querySelector('.arena-pane[data-slot="1"] .arena-pane-label').textContent = 'Model 1';
  doc.querySelector('.arena-pane[data-slot="2"] .arena-pane-label').textContent = 'Model 2';
  const body1 = doc.getElementById('arena-col-1');
  const body2 = doc.getElementById('arena-col-2');
  body1.textContent = '';
  body2.textContent = '';
  const runBtn = doc.getElementById('arena-run-btn');
  runBtn.disabled = true;
  runBtn.textContent = 'Running battle...';

  const battleRef = arenaState.battle;
  const runOne = async (model, bodyEl, side) => {
    let acc = '';
    try {
      const core = getCore();
      const res = await core.runCompletion({
        model,
        messages: [{ role: 'user', content: prompt }],
        params: { max_tokens: 2048 },
        signal: controller.signal,
        onDelta: (delta) => {
          let chunk = '';
          if (typeof delta === 'string') chunk = delta;
          else if (delta && typeof delta === 'object') chunk = String(delta.text ?? delta.delta ?? delta.content ?? '');
          if (!chunk) return;
          if (chunk.length >= acc.length && chunk.startsWith(acc)) acc = chunk;
          else acc += chunk;
          bodyEl.textContent = acc;
        },
      });
      const text = typeof res?.text === 'string' && res.text ? res.text : acc;
      if (arenaState.battle !== battleRef) return;
      battleRef.results[side] = {
        text,
        ok: res?.ok !== false && Boolean(text),
        error: res?.error || '',
        tokPerSec: Number(res?.tokPerSec || 0),
        ttftMs: Number(res?.ttftMs || 0),
        durationMs: Number(res?.durationMs || 0),
      };
      if (text) {
        renderSafeMarkdown(bodyEl, text);
      } else {
        bodyEl.textContent = `Error: ${res?.error || 'No response'}`;
      }
    } catch (err) {
      const message = String(err?.message || err);
      if (arenaState.battle !== battleRef) return;
      battleRef.results[side] = { text: '', ok: false, error: message, tokPerSec: 0, ttftMs: 0 };
      bodyEl.textContent = `Error: ${message}`;
    } finally {
      if (arenaState.controller === controller) {
        arenaState.runningCount = Math.max(0, arenaState.runningCount - 1);
        if (arenaState.runningCount === 0) {
          runBtn.disabled = false;
          runBtn.textContent = 'Run battle';
          if (!arenaState.battle?.voted) setVoteButtonsDisabled(false);
          const reveal = doc.getElementById('arena-reveal');
          if (reveal && !arenaState.battle?.voted) reveal.textContent = 'Both candidates finished. Vote for the better answer (or Tie) to reveal models.';
        }
      }
    }
  };

  await Promise.all([
    runOne(slot1Model, body1, slot1IsA ? 'A' : 'B'),
    runOne(slot2Model, body2, slot1IsA ? 'B' : 'A'),
  ]);
  return true;
}

function voteArena(choice) {
  const battle = arenaState.battle;
  if (!battle || battle.voted || arenaState.runningCount > 0) return false;
  let winner = 'tie';
  if (choice === 'slot1') winner = battle.slot1IsA ? 'A' : 'B';
  else if (choice === 'slot2') winner = battle.slot1IsA ? 'B' : 'A';
  const ra = battle.results.A || {};
  const rb = battle.results.B || {};
  const record = {
    id: `arena-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    ts: Date.now(),
    modelA: battle.modelA,
    modelB: battle.modelB,
    slot1IsA: battle.slot1IsA,
    winner,
    tokPerSecA: Number(ra.tokPerSec || 0),
    tokPerSecB: Number(rb.tokPerSec || 0),
    ttftMsA: Number(ra.ttftMs || 0),
    ttftMsB: Number(rb.ttftMs || 0),
    prompt: String(battle.prompt || '').slice(0, 2000),
  };
  const history = arenaStorageRead();
  history.push(record);
  arenaStorageWrite(history);
  battle.voted = true;
  setVoteButtonsDisabled(true);

  const doc = globalThis.document;
  const l1 = doc.querySelector('.arena-pane[data-slot="1"] .arena-pane-label');
  const l2 = doc.querySelector('.arena-pane[data-slot="2"] .arena-pane-label');
  if (l1) l1.textContent = `Model 1: ${battle.slot1Model}`;
  if (l2) l2.textContent = `Model 2: ${battle.slot2Model}`;
  const winnerText = winner === 'tie' ? 'Tie' : (winner === 'A' ? battle.modelA : battle.modelB);
  const reveal = doc.getElementById('arena-reveal');
  if (reveal) reveal.textContent = `Model 1 was ${battle.slot1Model}, Model 2 was ${battle.slot2Model}. Vote winner: ${winnerText}`;
  renderArenaLeaderboard();
  return true;
}

// Council
function buildCouncilDialog() {
  ensureDialog('council-dialog', 'Council mode', true, (body) => {
    body.appendChild(h('div', { class: 'council-controls', style: 'margin-bottom:10px;' },
      h('h3', { text: 'Member models (up to 4 selected)', style: 'font-size:14px;margin:0 0 6px;' }),
      h('div', { id: 'council-models' }),
      h('label', { style: 'display:block;margin-top:8px;' }, h('span', { text: 'Synthesizer model ' }),
        h('select', { id: 'council-synth-model' }))));
    body.appendChild(h('textarea', { id: 'council-prompt', rows: 3, placeholder: 'Question for the council', style: 'width:100%;margin-bottom:8px;' }));
    body.appendChild(h('div', { style: 'display:flex;flex-wrap:wrap;gap:8px;margin-bottom:10px;' },
      makeButton('Run council', 'secondary-btn', () => { runCouncil().catch((e) => notify(e.message, 'error')); }, { id: 'council-run-btn' }),
      makeButton('Insert into chat', 'secondary-btn', () => insertCouncilIntoChat(false), { id: 'council-insert-btn', disabled: true }),
      makeButton('Start new chat with result', 'secondary-btn', () => insertCouncilIntoChat(true), { id: 'council-new-chat-btn', disabled: true }),
      makeButton('Close', 'secondary-btn', () => {
        councilState.controller?.abort();
        closeDialog(globalThis.document.getElementById('council-dialog'));
      }, { id: 'council-close-btn' })));
    body.appendChild(h('div', { id: 'council-members' }));
    body.appendChild(h('div', { id: 'council-final', style: 'margin-top:12px;' }));
    docDialogClose(body, () => { councilState.controller?.abort(); });
  });
}

function openCouncil(opts = {}) {
  buildCouncilDialog();
  const doc = globalThis.document;
  const models = getModelList();
  const activeModel = getCore()?.getActiveThread?.()?.model || getActiveModel();
  const box = doc.getElementById('council-models');
  let defaultSet = councilState.prevChecked;
  if (!defaultSet || !defaultSet.size) {
    defaultSet = new Set([activeModel, ...models.filter((m) => m !== activeModel)].filter(Boolean).slice(0, 3));
  }
  box.replaceChildren();
  for (const m of models) {
    const cb = h('input', { type: 'checkbox', class: 'council-model-check', value: m, checked: defaultSet.has(m) });
    box.appendChild(h('label', { style: 'display:inline-flex;align-items:center;gap:4px;margin:2px 12px 2px 0;' }, cb, h('span', { text: m })));
  }
  fillModelSelect(doc.getElementById('council-synth-model'), models, activeModel);
  doc.getElementById('council-prompt').value = defaultPromptText(opts.prompt);
  showDialog(doc.getElementById('council-dialog'));
  if (opts.autoRun && doc.getElementById('council-prompt').value.trim()) {
    runCouncil().catch((e) => notify(e.message, 'error'));
  }
}

async function runCouncil() {
  const doc = globalThis.document;
  buildCouncilDialog();
  const prompt = String(doc.getElementById('council-prompt')?.value || '').trim();
  if (!prompt) { notify('Enter a question for the council', 'error'); return false; }
  const checkedBoxes = Array.from(doc.querySelectorAll('#council-models input.council-model-check:checked'));
  councilState.prevChecked = new Set(checkedBoxes.map((b) => b.value));
  const selected = checkedBoxes.map((b) => b.value).slice(0, 4);
  if (!selected.length) {
    notify('Select at least one member model for the council', 'error');
    doc.getElementById('council-members').replaceChildren(h('p', { text: 'Select at least one member model.' }));
    return false;
  }
  const synthModel = String(doc.getElementById('council-synth-model')?.value || selected[0]);

  councilState.controller?.abort();
  const controller = new AbortController();
  councilState.controller = controller;
  councilState.running = true;
  councilState.lastResult = null;

  const runBtn = doc.getElementById('council-run-btn');
  const insertBtn = doc.getElementById('council-insert-btn');
  const newChatBtn = doc.getElementById('council-new-chat-btn');
  runBtn.disabled = true;
  runBtn.textContent = 'Council running...';
  insertBtn.disabled = true;
  newChatBtn.disabled = true;

  const membersBox = doc.getElementById('council-members');
  const finalBox = doc.getElementById('council-final');
  membersBox.replaceChildren();
  finalBox.replaceChildren();

  const memberTasks = selected.map((model) => {
    const bodyEl = h('div', { class: 'council-member-body compare-plain', style: 'white-space:pre-wrap;margin-top:6px;' });
    const summary = h('summary', { text: `Model ${model} - running...` });
    const details = h('details', { class: 'council-member', open: true }, summary, bodyEl);
    membersBox.appendChild(details);
    return (async () => {
      let acc = '';
      const started = Date.now();
      try {
        const core = getCore();
        const res = await core.runCompletion({
          model,
          messages: [{ role: 'user', content: prompt }],
          params: { max_tokens: 1500 },
          signal: controller.signal,
          onDelta: (delta) => {
            let chunk = '';
            if (typeof delta === 'string') chunk = delta;
            else if (delta && typeof delta === 'object') chunk = String(delta.text ?? delta.delta ?? delta.content ?? '');
            if (!chunk) return;
            if (chunk.length >= acc.length && chunk.startsWith(acc)) acc = chunk;
            else acc += chunk;
            bodyEl.textContent = acc;
          },
        });
        const durationMs = Number(res?.durationMs || (Date.now() - started));
        const secs = (durationMs / 1000).toFixed(1);
        const text = typeof res?.text === 'string' && res.text ? res.text : acc;
        if (res?.ok !== false && text.trim()) {
          summary.textContent = `Model ${model} - ${secs}s`;
          renderSafeMarkdown(bodyEl, text);
          return { model, text, durationMs };
        }
        const errText = String(res?.error || 'No answer returned');
        summary.textContent = `Model ${model} - failed (${secs}s)`;
        bodyEl.textContent = `Error: ${errText}`;
        return { model, text: '', error: errText, durationMs };
      } catch (err) {
        const errText = String(err?.message || err);
        summary.textContent = `Model ${model} - error`;
        bodyEl.textContent = `Error: ${errText}`;
        return { model, text: '', error: errText, durationMs: Date.now() - started };
      }
    })();
  });

  let synthText = '';
  try {
    const memberResults = await Promise.all(memberTasks);
    if (!councilState.controller || controller.signal.aborted) return false;
    const synthBody = h('div', { class: 'council-final-body compare-plain', style: 'white-space:pre-wrap;margin-top:6px;' });
    finalBox.appendChild(h('details', { class: 'council-member', open: true },
      h('summary', { text: `Synthesized answer (${synthModel})` }), synthBody));

    const synthPrompt = buildCouncilSynthesisPrompt(prompt, memberResults);
    const core = getCore();
    const res = await core.runCompletion({
      model: synthModel,
      messages: [
        { role: 'system', content: SYNTH_SYSTEM_PROMPT },
        { role: 'user', content: synthPrompt },
      ],
      params: { temperature: 0.3, max_tokens: 2500 },
      signal: controller.signal,
      onDelta: (delta) => {
        let chunk = '';
        if (typeof delta === 'string') chunk = delta;
        else if (delta && typeof delta === 'object') chunk = String(delta.text ?? delta.delta ?? delta.content ?? '');
        if (!chunk) return;
        if (chunk.length >= synthText.length && chunk.startsWith(synthText)) synthText = chunk;
        else synthText += chunk;
        synthBody.textContent = synthText;
      },
    });
    const finalText = typeof res?.text === 'string' && res.text ? res.text : synthText;
    if (finalText) renderSafeMarkdown(synthBody, finalText);
    else synthBody.textContent = `Error: ${res?.error || 'Synthesis failed'}`;
    synthText = res?.ok === false ? '' : finalText;
    councilState.lastResult = {
      prompt,
      members: memberResults.map((m) => ({ model: m.model, text: m.text })),
      synthesis: synthText,
      synthModel,
    };
    insertBtn.disabled = !synthText.trim();
    newChatBtn.disabled = !synthText.trim();
    return Boolean(synthText.trim());
  } catch (err) {
    notify(`Council failed: ${String(err?.message || err)}`, 'error');
    return false;
  } finally {
    councilState.running = false;
    runBtn.disabled = false;
    runBtn.textContent = 'Run council';
  }
}

function insertCouncilIntoChat(asNewChat) {
  const result = councilState.lastResult;
  if (!result || !result.synthesis.trim()) {
    notify('Run the council to produce an answer first', 'error');
    return false;
  }
  const core = getCore();
  if (!core) return false;
  const pushExchange = (t) => {
    if (!Array.isArray(t.messages)) t.messages = [];
    t.messages.push(
      { role: 'user', content: result.prompt },
      { role: 'assistant', content: result.synthesis, model: result.synthModel, council: true },
    );
  };
  try {
    if (asNewChat) {
      core.createThread?.({ title: `Council: ${result.prompt.slice(0, 40)}`, model: result.synthModel });
      core.updateActiveThread?.(pushExchange);
    } else {
      core.updateActiveThread?.(pushExchange);
    }
    closeDialog(globalThis.document.getElementById('council-dialog'));
    notify(asNewChat ? 'Started new chat with council answer' : 'Council exchange added to chat', 'success');
    return true;
  } catch (err) {
    notify(`Could not insert council answer: ${String(err?.message || err)}`, 'error');
    return false;
  }
}

// Feedback & message decoration
function feedbackKeyForMessage(thread, index, msg) {
  return feedbackKeyFor(
    thread?.id || 'thread',
    thread?.activeBranchId || 'main',
    index,
    msg?.content || '',
  );
}

function cachedFeedbackFor(key) {
  const entry = feedbackMap[key];
  if (isPlainObject(entry)) return entry;
  for (const v of Object.values(feedbackMap)) {
    if (isPlainObject(v) && v.key === key) return v;
  }
  return null;
}

async function loadFeedbackCache() {
  try {
    const data = await apiJson('/ui-api/feedback', 'GET');
    const items = data?.items;
    if (isPlainObject(items)) {
      const next = Object.create(null);
      for (const [k, v] of Object.entries(items)) {
        if (!isPlainObject(v)) continue;
        next[k] = v;
        if (typeof v.key === 'string' && v.key) next[v.key] = v;
      }
      feedbackMap = next;
    }
  } catch (_) {
    // Offline or unauthenticated: local feedback buttons still work for session saves.
  }
}

function refreshRatingButtons(bar, key) {
  if (!bar) return;
  const cached = cachedFeedbackFor(key);
  const rating = cached?.rating || null;
  const up = bar.querySelector('[data-action="up"]');
  const down = bar.querySelector('[data-action="down"]');
  if (up) up.classList.toggle('active', rating === 'up');
  if (down) down.classList.toggle('active', rating === 'down');
}

async function saveFeedbackRecord({ thread, index, msg, rating, tags = [], note = '', popover = null }) {
  const key = feedbackKeyForMessage(thread, index, msg);
  const payload = {
    id: key,
    rating: rating === 'up' || rating === 'down' ? rating : null,
    tags: (Array.isArray(tags) ? tags : []).slice(0, 10).map((t) => String(t).slice(0, 32)),
    note: String(note || '').slice(0, 1000),
    model: String(msg?.model || thread?.model || '').slice(0, 120),
    prompt: precedingUserContent(thread?.messages, index).slice(0, 4000),
    response: String(msg?.content || '').slice(0, 12000),
    threadId: String(thread?.id || '').slice(0, 80),
  };
  const data = await apiJson('/ui-api/feedback', 'PUT', payload);
  const item = isPlainObject(data?.item) ? data.item : { ...payload, key };
  feedbackMap[key] = item;
  if (popover) popover.remove();
  notify('Feedback saved', 'success');
  return item;
}

function openFeedbackPopover(el, bar, msg, ctx, initialRating, thread) {
  const existing = el.querySelector('.feedback-popover.p3-generated');
  if (existing) {
    existing.remove();
    if (existing.dataset.rating === initialRating) return;
  }
  const key = feedbackKeyForMessage(thread, ctx.index, msg);
  const cached = cachedFeedbackFor(key);
  const rating = initialRating === 'up' || initialRating === 'down' ? initialRating : (cached?.rating || 'up');
  const pop = h('div', { class: 'feedback-popover p3-generated', 'data-rating': rating, style: 'margin-top:8px;padding:8px;border:1px solid #2c3d63;border-radius:8px;background:#101a30;' });
  pop.appendChild(h('div', { class: 'feedback-tags', style: 'display:flex;flex-wrap:wrap;gap:8px;margin-bottom:6px;' },
    FEEDBACK_TAGS.map((tag) => {
      const checked = Array.isArray(cached?.tags) && cached.tags.includes(tag);
      return h('label', { style: 'display:inline-flex;align-items:center;gap:4px;font-size:12px;' },
        h('input', { type: 'checkbox', class: 'feedback-tag', value: tag, checked }), h('span', { text: tag }));
    })));
  const noteInput = h('input', {
    type: 'text', class: 'feedback-note', placeholder: 'Optional note (what worked or went wrong)',
    style: 'width:100%;margin-bottom:6px;', maxlength: 1000,
  });
  if (cached?.note) noteInput.value = cached.note;
  pop.appendChild(noteInput);
  const saveBtn = makeButton('Save feedback', 'secondary-btn feedback-save-btn', async () => {
    saveBtn.disabled = true;
    try {
      const tags = Array.from(pop.querySelectorAll('.feedback-tag:checked')).map((cb) => cb.value);
      await saveFeedbackRecord({ thread, index: ctx.index, msg, rating, tags, note: noteInput.value, popover: pop });
      refreshRatingButtons(bar, key);
    } catch (err) {
      notify(`Could not save feedback: ${String(err?.message || err)}`, 'error');
    } finally {
      saveBtn.disabled = false;
    }
  });
  const cancelBtn = makeButton('Cancel', 'secondary-btn feedback-cancel-btn', () => pop.remove());
  pop.appendChild(h('div', { style: 'display:flex;gap:8px;' }, saveBtn, cancelBtn));
  el.appendChild(pop);
}

function buildSourcesDrawer(sources) {
  const drawer = h('div', { class: 'sources-drawer p3-generated', style: 'margin-top:8px;' });
  for (const s of Array.isArray(sources) ? sources : []) {
    if (!s || typeof s !== 'object') continue;
    const href = safeHttpUrl(s.url);
    const item = h('div', { class: 'source-item', style: 'margin-bottom:8px;' });
    item.appendChild(h('div', { class: 'source-title', text: String(s.title || (href ? hostnameOf(href) : 'Source')).slice(0, 200) }));
    if (href) {
      item.appendChild(h('a', {
        class: 'source-url', href, target: '_blank', rel: 'noopener noreferrer',
        text: String(s.url).slice(0, 200), style: 'display:block;font-size:12px;word-break:break-all;',
      }));
    }
    const snippet = String(s.fullText || s.content || s.snippet || '').slice(0, 600);
    item.appendChild(h('div', { class: 'source-snippet', text: snippet }));
    drawer.appendChild(item);
  }
  return drawer;
}

function toggleSourcesDrawer(el) {
  if (!el) return;
  const existing = el.querySelector('.sources-drawer.p3-generated');
  if (existing) existing.remove();
  else {
    const msg = el.__p3Msg;
    if (msg && Array.isArray(msg.sources) && msg.sources.length) el.appendChild(buildSourcesDrawer(msg.sources));
  }
}

async function repairJsonMessage(thread, msg, ctx, parsed, btn) {
  if (!thread) thread = getCore()?.getActiveThread?.();
  if (!thread || !btn || btn.disabled) return;
  btn.disabled = true;
  const originalLabel = btn.textContent;
  btn.textContent = 'Repairing...';
  try {
    const schema = thread?.responseFormat?.json_schema?.schema || null;
    const core = getCore();
    const before = Array.isArray(thread.messages) ? thread.messages.slice(0, ctx.index) : [];
    let base;
    if (core && typeof core.buildApiMessages === 'function') {
      base = core.buildApiMessages(before, { systemPrompt: thread.systemPrompt || '' });
    } else {
      base = before.map((m) => ({ role: m.role, content: messageText(m) }));
    }
    const errorsText = Array.isArray(parsed?.errors) && parsed.errors.length
      ? parsed.errors.join('; ')
      : String(parsed?.parseError || 'Invalid JSON syntax');
    const repairMsgs = [
      ...base,
      { role: 'assistant', content: String(msg.content || '') },
      {
        role: 'user',
        content: `Your previous response was not valid JSON matching the required schema. Errors: ${errorsText}. Return ONLY corrected JSON matching this JSON Schema: ${JSON.stringify(schema || {})}`,
      },
    ];
    const result = await core.runCompletion({
      model: thread.model,
      messages: repairMsgs,
      params: { temperature: 0.1, max_tokens: 4096, response_format: thread.responseFormat },
    });
    if (result?.ok && result.text) {
      const checked = parseJsonWithSchema(result.text, schema);
      if (checked.ok) {
        const applyFix = (t) => {
          if (Array.isArray(t.messages) && t.messages[ctx.index]) {
            t.messages[ctx.index].content = result.text;
            t.messages[ctx.index].stats = {
              ttftMs: result.ttftMs || 0,
              durationMs: result.durationMs || 0,
              tokPerSec: result.tokPerSec || 0,
              completionTokens: result.usage?.completionTokens || estimateTokensLocal(result.text),
            };
          }
        };
        if (typeof core.updateThread === 'function') core.updateThread(thread.id, applyFix);
        else core.updateActiveThread?.(applyFix);
        notify('Repaired JSON', 'success');
        return;
      }
    }
    notify('Repair still invalid. You can try again.', 'error');
  } catch (err) {
    notify(`Repair JSON failed: ${String(err?.message || err)}`, 'error');
  } finally {
    btn.disabled = false;
    btn.textContent = originalLabel;
  }
}

function decorateBubble(el, msg, ctx) {
  if (!el || !msg || typeof el.appendChild !== 'function') return;
  const role = ctx?.role || msg.role;
  if (role !== 'user' && role !== 'assistant') return;
  try { el.__p3Msg = msg; } catch (_) {}

  el.querySelectorAll(
    '.msg-meta-bar.p3-generated, .citation-chips.p3-generated, .rag-citation-chips.p3-generated, .sources-drawer.p3-generated, .feedback-popover.p3-generated',
  ).forEach((n) => n.remove());

  const bookmarked = Boolean(msg.bookmarked);
  el.classList.toggle('p3-bookmarked', bookmarked);
  el.dataset.bookmarked = bookmarked ? '1' : '0';
  if (bookmarkFilterActive && !bookmarked) {
    el.style.display = 'none';
    el.dataset.p3Hidden = '1';
  } else if (el.dataset.p3Hidden === '1') {
    el.style.display = '';
    delete el.dataset.p3Hidden;
  }

  const thread = ctx?.thread || getCore()?.getActiveThread?.() || null;
  const index = Number.isFinite(Number(ctx?.index)) ? Number(ctx.index) : 0;
  const fullCtx = { thread, index, role };
  const bar = h('div', { class: 'msg-meta-bar p3-generated', 'data-p3-index': String(index) });
  const key = feedbackKeyForMessage(thread, index, msg);

  const modelName = msg.model || (role === 'assistant' ? thread?.model : '');
  if (modelName) {
    bar.appendChild(h('span', { class: 'msg-meta-chip', text: String(modelName), title: `Model: ${modelName}` }));
  }
  if (msg.stats && typeof msg.stats === 'object') {
    const st = msg.stats;
    const tps = Number(st.tokPerSec);
    if (Number.isFinite(tps) && tps > 0) bar.appendChild(h('span', { class: 'msg-meta-chip', text: `${tps.toFixed(1)} tok/s` }));
    if (Number.isFinite(Number(st.ttftMs)) && Number(st.ttftMs) > 0) {
      bar.appendChild(h('span', { class: 'msg-meta-chip', text: `TTFT ${(Number(st.ttftMs) / 1000).toFixed(1)}s` }));
    }
    const tokCount = Number(st.completionTokens) > 0 ? Number(st.completionTokens) : estimateTokensLocal(msg.content);
    bar.appendChild(h('span', { class: 'msg-meta-chip', text: `${tokCount} tok` }));
  }

  if (role === 'assistant' && thread?.responseFormat) {
    const schema = thread.responseFormat.json_schema?.schema || null;
    const parsed = parseJsonWithSchema(msg.content || '', schema);
    if (parsed.ok) {
      bar.appendChild(h('span', { class: 'json-badge valid', text: 'Valid JSON' }));
    } else {
      bar.appendChild(h('span', {
        class: 'json-badge invalid',
        text: 'Invalid JSON',
        title: (parsed.errors || []).join('; ') || parsed.parseError || 'Invalid JSON',
      }));
      const repairBtn = makeButton('Repair JSON', 'json-repair-btn secondary-btn', null);
      repairBtn.addEventListener('click', () => { repairJsonMessage(thread, msg, fullCtx, parsed, repairBtn); });
      bar.appendChild(repairBtn);
    }
  }

  const quoteBtn = makeButton('Quote', 'msg-action-btn', null, { 'data-action': 'quote', title: 'Quote into composer' });
  quoteBtn.addEventListener('click', () => {
    let text = messageText(msg);
    try {
      const sel = globalThis.window?.getSelection?.();
      if (sel && sel.rangeCount > 0 && !sel.isCollapsed) {
        const range = sel.getRangeAt(0);
        const selected = String(sel.toString() || '').trim();
        if (selected && el.contains(range.commonAncestorContainer)) text = selected;
      }
    } catch (_) {}
    const quoted = String(text || '').split('\n').map((line) => `> ${line}`).join('\n');
    if (getCore()?.insertIntoComposer) getCore().insertIntoComposer(`${quoted}\n\n`);
    else {
      const promptEl = globalThis.document?.getElementById('prompt');
      if (promptEl) { promptEl.value += `${quoted}\n\n`; promptEl.focus?.(); }
    }
  });
  bar.appendChild(quoteBtn);

  const bookmarkBtn = makeButton(bookmarked ? 'Unbookmark' : 'Bookmark', 'msg-action-btn' + (bookmarked ? ' active' : ''), null, {
    'data-action': 'bookmark', title: 'Bookmark this message',
  });
  bookmarkBtn.addEventListener('click', () => {
    const nextVal = !(bookmarkBtn.dataset.p3Val === '1');
    bookmarkBtn.dataset.p3Val = nextVal ? '1' : '0';
    bookmarkBtn.classList.toggle('active', nextVal);
    bookmarkBtn.textContent = nextVal ? 'Unbookmark' : 'Bookmark';
    el.classList.toggle('p3-bookmarked', nextVal);
    el.dataset.bookmarked = nextVal ? '1' : '0';
    try {
      msg.bookmarked = nextVal;
      const applyBm = (t) => {
        if (Array.isArray(t.messages) && t.messages[index]) t.messages[index].bookmarked = nextVal;
      };
      if (typeof getCore()?.updateThread === 'function' && thread?.id) getCore().updateThread(thread.id, applyBm);
      else getCore()?.updateActiveThread?.(applyBm);
      notify(nextVal ? 'Bookmarked message' : 'Removed bookmark');
      if (bookmarkFilterActive && !nextVal) applyBookmarkFilterToDom();
    } catch (err) {
      notify(`Bookmark failed: ${String(err?.message || err)}`, 'error');
    }
  });
  bookmarkBtn.dataset.p3Val = bookmarked ? '1' : '0';
  bar.appendChild(bookmarkBtn);

  if (role === 'assistant') {
    const cached = cachedFeedbackFor(key);
    const upBtn = makeButton('+1', 'msg-action-btn' + (cached?.rating === 'up' ? ' active' : ''), null, {
      'data-action': 'up', title: 'Rate good',
    });
    const downBtn = makeButton('-1', 'msg-action-btn' + (cached?.rating === 'down' ? ' active' : ''), null, {
      'data-action': 'down', title: 'Rate bad',
    });
    upBtn.addEventListener('click', () => openFeedbackPopover(el, bar, msg, fullCtx, 'up', thread));
    downBtn.addEventListener('click', () => openFeedbackPopover(el, bar, msg, fullCtx, 'down', thread));
    bar.appendChild(upBtn);
    bar.appendChild(downBtn);

    const speakBtn = makeButton('Speak', 'msg-action-btn', () => {
      speakText(msg.content).catch((e) => notify(`Speech failed: ${e.message}`, 'error'));
    }, { 'data-action': 'speak' });
    bar.appendChild(speakBtn);

    if (Array.isArray(msg.sources) && msg.sources.length) {
      bar.appendChild(makeButton(`Sources (${msg.sources.length})`, 'msg-action-btn', () => {
        toggleSourcesDrawer(el);
      }, { 'data-action': 'sources' }));
    }
  }

  el.appendChild(bar);

  if (Array.isArray(msg.sources) && msg.sources.length) {
    const chips = h('div', { class: 'citation-chips p3-generated' });
    msg.sources.forEach((s, i) => {
      const href = safeHttpUrl(s?.url);
      if (!href) return;
      chips.appendChild(h('a', {
        class: 'citation-chip', href, target: '_blank', rel: 'noopener noreferrer',
        text: `[${i + 1}] ${hostnameOf(href)}`, title: String(s.title || href),
      }));
    });
    if (chips.childNodes.length) el.appendChild(chips);
  }

  if (Array.isArray(msg.ragCitations) && msg.ragCitations.length) {
    const ragChips = h('div', { class: 'rag-citation-chips citation-chips p3-generated' });
    for (const c of msg.ragCitations) {
      if (!c) continue;
      const docName = String(c.docName || c.doc_name || 'Document');
      const chunkIndex = Number.isFinite(Number(c.chunkIndex ?? c.chunk_index)) ? Number(c.chunkIndex ?? c.chunk_index) : 0;
      ragChips.appendChild(h('span', { class: 'citation-chip', text: `${docName} #${chunkIndex + 1}` }));
    }
    el.appendChild(ragChips);
  }

  try { refreshPersonaBadge(); } catch (_) {}
}

async function rateLastAssistant(direction) {
  const thread = getCore()?.getActiveThread?.();
  const msgs = Array.isArray(thread?.messages) ? thread.messages : [];
  for (let i = msgs.length - 1; i >= 0; i--) {
    if (msgs[i]?.role === 'assistant') {
      try {
        await saveFeedbackRecord({ thread, index: i, msg: msgs[i], rating: direction, tags: [], note: '' });
        refreshRatingButtonsForDom();
        return true;
      } catch (err) {
        notify(`Feedback failed: ${String(err?.message || err)}`, 'error');
        return false;
      }
    }
  }
  notify('No assistant message to rate yet', 'error');
  return false;
}

function refreshRatingButtonsForDom() {
  const doc = globalThis.document;
  const thread = getCore()?.getActiveThread?.();
  if (!doc || !thread) return;
  doc.querySelectorAll('.msg-meta-bar.p3-generated[data-p3-index]').forEach((bar) => {
    const idx = Number(bar.dataset.p3Index);
    const msg = thread.messages?.[idx];
    if (msg) refreshRatingButtons(bar, feedbackKeyForMessage(thread, idx, msg));
  });
}

// JSON mode dialog
function currentPresetForResponseFormat(rf) {
  if (!rf || typeof rf !== 'object') return 'none';
  if (rf.type === 'json_object') return 'object';
  const schema = rf.json_schema?.schema;
  if (schema) {
    if (JSON.stringify(schema) === JSON.stringify(JSON_PRESETS.summary)) return 'summary';
    if (JSON.stringify(schema) === JSON.stringify(JSON_PRESETS.review)) return 'review';
  }
  return 'custom';
}

function presetTextForSelect(preset, fallbackText = '') {
  if (preset === 'summary') return JSON.stringify(JSON_PRESETS.summary, null, 2);
  if (preset === 'review') return JSON.stringify(JSON_PRESETS.review, null, 2);
  if (preset === 'object') return JSON.stringify(JSON_PRESETS.objectExample, null, 2);
  if (fallbackText) return fallbackText;
  return JSON.stringify({ type: 'object', properties: {} }, null, 2);
}

function buildJsonDialog() {
  ensureDialog('json-schema-dialog', 'JSON output mode', false, (body) => {
    body.appendChild(h('label', { class: 'check-row', style: 'display:flex;align-items:center;gap:8px;margin-bottom:8px;' },
      h('input', { type: 'checkbox', id: 'json-schema-enabled' }), h('span', { text: 'Enable structured JSON output for this chat' })));
    body.appendChild(h('label', { style: 'display:block;margin-bottom:8px;' },
      h('span', { text: 'Preset ' }),
      h('select', { id: 'json-preset-select' },
        h('option', { value: 'none', text: 'None (off)' }),
        h('option', { value: 'object', text: 'JSON object (any keys)' }),
        h('option', { value: 'summary', text: 'Summary (title, summary, key_points, sentiment)' }),
        h('option', { value: 'review', text: 'Code review' }),
        h('option', { value: 'custom', text: 'Custom JSON schema' }))));
    body.appendChild(h('p', { class: 'params-note', text: 'JSON object mode requests any valid JSON object. Summary, review, and custom modes use the JSON Schema below.' }));
    body.appendChild(h('textarea', { id: 'json-schema-input', rows: 12, spellcheck: 'false', style: 'width:100%;font-family:monospace;' }));
    body.appendChild(h('div', { id: 'json-status', role: 'status', style: 'margin:8px 0;min-height:1.2em;' }));
    body.appendChild(h('div', { style: 'display:flex;gap:8px;' },
      makeButton('Apply JSON mode', 'secondary-btn', () => applyJsonModeFromDialog(), { id: 'json-apply-btn' }),
      makeButton('Close', 'secondary-btn', () => closeDialog(globalThis.document.getElementById('json-schema-dialog')), { id: 'json-close-btn' })));

    const sel = body.querySelector('#json-preset-select');
    const enabled = body.querySelector('#json-schema-enabled');
    const input = body.querySelector('#json-schema-input');
    sel.addEventListener('change', () => {
      const preset = sel.value;
      if (preset === 'none') {
        enabled.checked = false;
        return;
      }
      enabled.checked = true;
      if (preset !== 'custom') input.value = presetTextForSelect(preset);
    });
  });
}

function openJsonDialog(presetArg) {
  buildJsonDialog();
  const doc = globalThis.document;
  const thread = getCore()?.getActiveThread?.();
  const rf = thread?.responseFormat || null;
  let preset = presetArg || currentPresetForResponseFormat(rf);
  if (!['none', 'object', 'summary', 'review', 'custom'].includes(preset)) preset = 'custom';
  const enabled = doc.getElementById('json-schema-enabled');
  const sel = doc.getElementById('json-preset-select');
  const input = doc.getElementById('json-schema-input');
  enabled.checked = presetArg ? preset !== 'none' : Boolean(rf);
  sel.value = presetArg && preset !== 'custom' ? preset : currentPresetForResponseFormat(rf);
  const activePreset = sel.value;
  if (activePreset === 'custom') {
    input.value = rf?.json_schema?.schema ? JSON.stringify(rf.json_schema.schema, null, 2) : presetTextForSelect('custom');
  } else {
    input.value = presetTextForSelect(activePreset, rf?.json_schema?.schema ? JSON.stringify(rf.json_schema.schema, null, 2) : '');
  }
  doc.getElementById('json-status').textContent = rf ? `Active response format: ${rf.type}` : 'JSON mode is off.';
  showDialog(doc.getElementById('json-schema-dialog'));
}

function applyJsonFormat(rf) {
  getCore()?.updateActiveThread?.((t) => { t.responseFormat = rf; });
}

function applyJsonModeFromDialog() {
  const doc = globalThis.document;
  const enabled = doc.getElementById('json-schema-enabled')?.checked;
  const preset = doc.getElementById('json-preset-select')?.value || 'none';
  const status = doc.getElementById('json-status');
  if (!enabled || preset === 'none') {
    applyJsonFormat(null);
    status.textContent = 'JSON mode off';
    status.style.color = '';
    notify('JSON mode off');
    closeDialog(doc.getElementById('json-schema-dialog'));
    return true;
  }
  if (preset === 'object') {
    applyJsonFormat({ type: 'json_object' });
    status.textContent = 'JSON object mode enabled';
    status.style.color = '';
    notify('JSON object mode enabled', 'success');
    closeDialog(doc.getElementById('json-schema-dialog'));
    return true;
  }
  try {
    const parsed = JSON.parse(doc.getElementById('json-schema-input').value);
    if (!isPlainObject(parsed)) throw new Error('Schema must be a JSON object');
    const name = preset === 'summary' ? 'summary' : preset === 'review' ? 'review' : 'custom_json';
    applyJsonFormat({
      type: 'json_schema',
      json_schema: { name, strict: true, schema: parsed },
    });
    status.textContent = 'JSON schema mode enabled';
    status.style.color = '';
    notify('JSON schema mode enabled', 'success');
    closeDialog(doc.getElementById('json-schema-dialog'));
    return true;
  } catch (err) {
    status.textContent = `Invalid schema JSON: ${String(err?.message || err)}`;
    status.style.color = '#f87171';
    return false;
  }
}

function setJsonPresetDirect(preset) {
  if (preset === 'off' || preset === 'none') {
    applyJsonFormat(null);
    notify('JSON mode off', 'success');
    return true;
  }
  if (preset === 'object') {
    applyJsonFormat({ type: 'json_object' });
    notify('JSON object mode enabled', 'success');
    return true;
  }
  if (preset === 'summary' || preset === 'review') {
    applyJsonFormat({
      type: 'json_schema',
      json_schema: {
        name: preset,
        strict: true,
        schema: JSON.parse(JSON.stringify(JSON_PRESETS[preset])),
      },
    });
    notify(`JSON preset '${preset}' enabled`, 'success');
    return true;
  }
  openJsonDialog(preset === 'custom' ? 'custom' : undefined);
  return true;
}

// Web search options & handler
function buildWebDepthBox() {
  const doc = globalThis.document;
  if (!doc || doc.getElementById('web-depth-details')) return;
  const details = h('details', { id: 'web-depth-details', class: 'web-depth-box', style: 'margin:4px 0;padding:4px 8px;font-size:12px;' });
  details.appendChild(h('summary', { text: 'Web search options', style: 'cursor:pointer;' }));
  const grid = h('div', { style: 'display:flex;flex-wrap:wrap;gap:10px;align-items:center;margin-top:6px;' });
  grid.appendChild(h('label', {}, h('span', { text: 'Max results ' }), h('select', { id: 'ws-max-results' },
    h('option', { value: '3', text: '3' }), h('option', { value: '5', text: '5' }), h('option', { value: '8', text: '8' }))));
  grid.appendChild(h('label', {}, h('span', { text: 'Allowed domains ' }), h('input', { type: 'text', id: 'ws-allowed', placeholder: 'docs.rs, github.com', size: 20 })));
  grid.appendChild(h('label', {}, h('span', { text: 'Blocked domains ' }), h('input', { type: 'text', id: 'ws-blocked', placeholder: 'example.com', size: 16 })));
  grid.appendChild(h('label', {}, h('span', { text: 'Time range ' }), h('select', { id: 'ws-time-range' },
    h('option', { value: '', text: 'Any time' }), h('option', { value: 'day', text: 'Past day' }),
    h('option', { value: 'week', text: 'Past week' }), h('option', { value: 'month', text: 'Past month' }),
    h('option', { value: 'year', text: 'Past year' }))));
  const mkCheck = (id, label, checked) => h('label', { style: 'display:inline-flex;gap:4px;align-items:center;' },
    h('input', { type: 'checkbox', id, checked }), h('span', { text: label }));
  grid.appendChild(mkCheck('ws-fetch-full', 'Fetch full pages', true));
  grid.appendChild(mkCheck('ws-strict', 'Strict sources only', false));
  grid.appendChild(mkCheck('ws-redact-pii', 'Redact PII', true));
  details.appendChild(grid);

  details.addEventListener('toggle', () => {
    if (details.open) syncWebDepthInputsFromThread();
  });
  details.addEventListener('change', (ev) => {
    if (ev.target && ev.target.closest && ev.target.closest('#web-depth-details')) saveWebDepthInputsToThread();
  });

  const attachBar = doc.querySelector('.composer-attach-bar');
  const form = doc.getElementById('composer') || doc.querySelector('footer.composer-wrap form');
  const prompt = doc.getElementById('prompt');
  if (attachBar && attachBar.parentNode) attachBar.after(details);
  else if (prompt && prompt.parentNode) prompt.parentNode.insertBefore(details, prompt);
  else if (form) form.appendChild(details);
  syncWebDepthInputsFromThread();
}

function syncWebDepthInputsFromThread() {
  const doc = globalThis.document;
  if (!doc || !doc.getElementById('web-depth-details')) return;
  const thread = getCore()?.getActiveThread?.();
  const opts = normalizeWebOpts(thread?.webSearchOpts);
  const maxSel = doc.getElementById('ws-max-results');
  const targetMax = [3, 5, 8].includes(opts.maxResults) ? String(opts.maxResults) : (opts.maxResults < 4 ? '3' : opts.maxResults < 7 ? '5' : '8');
  if (maxSel) maxSel.value = targetMax;
  const allowed = doc.getElementById('ws-allowed');
  if (allowed) allowed.value = opts.allowedDomains.join(', ');
  const blocked = doc.getElementById('ws-blocked');
  if (blocked) blocked.value = opts.blockedDomains.join(', ');
  const tr = doc.getElementById('ws-time-range');
  if (tr) tr.value = opts.timeRange;
  const ff = doc.getElementById('ws-fetch-full');
  if (ff) ff.checked = opts.fetchFull;
  const st = doc.getElementById('ws-strict');
  if (st) st.checked = opts.strictSources;
  const rp = doc.getElementById('ws-redact-pii');
  if (rp) rp.checked = opts.redactPii;
  lastWebOptsThreadId = thread?.id || null;
}

function saveWebDepthInputsToThread() {
  const doc = globalThis.document;
  if (!doc) return;
  const opts = normalizeWebOpts({
    maxResults: Number(doc.getElementById('ws-max-results')?.value || 5),
    allowedDomains: doc.getElementById('ws-allowed')?.value || '',
    blockedDomains: doc.getElementById('ws-blocked')?.value || '',
    timeRange: doc.getElementById('ws-time-range')?.value || '',
    fetchFull: Boolean(doc.getElementById('ws-fetch-full')?.checked),
    strictSources: Boolean(doc.getElementById('ws-strict')?.checked),
    redactPii: Boolean(doc.getElementById('ws-redact-pii')?.checked),
  });
  getCore()?.updateActiveThread?.((t) => { t.webSearchOpts = opts; });
}

async function handleWebSearchRequestImpl(rawQuery) {
  const core = getCore();
  const explicit = typeof rawQuery === 'string' ? rawQuery.trim() : '';
  const query = explicit || getComposerTextSafe().trim();
  if (!query) {
    notify('Type a question or /search query first', 'error');
    return true;
  }
  const thread = core?.getActiveThread?.();
  const opts = normalizeWebOpts(thread?.webSearchOpts);
  const apiBody = { query: query.slice(0, 400), ...webOptsPayloadFromThread({ webSearchOpts: opts }) };
  notify('Searching the web...');
  let data;
  try {
    data = await apiJson('/ui-api/tools/web_search', 'POST', apiBody);
  } catch (err) {
    notify(`Web search failed: ${String(err?.message || err)}`, 'error');
    return true;
  }
  const results = Array.isArray(data?.results) ? data.results : [];
  if (!results.length) {
    notify('No web search results found', 'error');
    return true;
  }
  const cap = opts.fetchFull ? 2500 : 700;
  const contextSources = results.map((r) => {
    const snippet = String(r?.content || '');
    const full = String(r?.fullText || '');
    return {
      title: String(r?.title || r?.url || 'Untitled'),
      url: String(r?.url || ''),
      content: String(full || snippet).slice(0, cap),
      snippet: snippet.slice(0, 500),
      fullText: full.slice(0, cap),
    };
  }).filter((s) => safeHttpUrl(s.url));

  if (!contextSources.length) {
    notify('Search returned no usable http(s) sources', 'error');
    return true;
  }

  const effectiveQuery = String(data?.query || query);
  const systemContext = buildSearchContextBlock(contextSources, opts.strictSources, effectiveQuery);
  const slimSources = contextSources.map((s) => ({
    title: s.title.slice(0, 200),
    url: s.url,
    content: (s.fullText || s.snippet || s.content).slice(0, 1200),
  }));
  try {
    await core?.sendPrompt?.(query, { systemContext, sources: slimSources });
  } catch (err) {
    notify(`Search prompt failed: ${String(err?.message || err)}`, 'error');
  }
  return true;
}

// Context breakdown & compaction
function contextWindowForThread(thread) {
  try {
    const objs = getCore()?.getModelObjects?.() || [];
    const found = objs.find((m) => m && m.id === thread?.model);
    if (Number(found?.context_window) > 0) return Number(found.context_window);
  } catch (_) {}
  return 262144;
}

function breakdownForThread(thread) {
  return computeContextBreakdown({
    systemPrompt: thread?.systemPrompt || '',
    messages: Array.isArray(thread?.messages) ? thread.messages : [],
    ragText: '',
    tools: thread?.toolsEnabled ? [{ name: 'web_search' }, { name: 'calculator' }] : [],
    contextWindow: contextWindowForThread(thread),
    maxTokens: thread?.params?.maxTokens || 4096,
  });
}

function buildContextBreakdownPanel() {
  const doc = globalThis.document;
  if (!doc) return null;
  let panel = doc.getElementById('context-breakdown-panel');
  if (!panel) {
    panel = h('div', {
      id: 'context-breakdown-panel',
      class: 'context-breakdown-panel context-detail-popover hidden',
      style: 'position:fixed;z-index:1200;max-width:340px;padding:12px 14px;border-radius:10px;border:1px solid #2c3d63;background:#111a30;color:#e7ecf5;font-size:12px;box-shadow:0 8px 24px rgba(0,0,0,.4);',
    });
    doc.body.appendChild(panel);
  }
  return panel;
}

function renderContextBreakdownPanel() {
  const panel = buildContextBreakdownPanel();
  if (!panel) return;
  const thread = getCore()?.getActiveThread?.();
  const b = breakdownForThread(thread || {});
  panel.replaceChildren(
    h('div', { style: 'font-weight:600;margin-bottom:6px;', text: 'Context token breakdown' }),
    h('div', { text: `System prompt: ${b.system} tok` }),
    h('div', { text: `History: ${b.history} tok` }),
    h('div', { text: `RAG context: ${b.rag} tok` }),
    h('div', { text: `Tools: ${b.tools} tok` }),
    h('div', { text: `Output reserve: ${b.outputReserve} tok` }),
    h('div', { text: `Total input: ${b.total} tok` }),
    h('div', { text: `Context limit: ${b.limit} tok` }),
    h('div', { text: `Percent (incl. reserve): ${b.percent}%` }),
    h('div', { class: 'params-note', style: 'margin-top:8px;color:#9fb0d0;', text: 'Click Summarize / compact to compress older turns' }),
  );
}

function toggleContextBreakdownPanel() {
  const doc = globalThis.document;
  const panel = buildContextBreakdownPanel();
  if (!panel) return;
  const wasHidden = panel.classList.contains('hidden');
  panel.classList.toggle('hidden', !wasHidden);
  if (wasHidden) {
    renderContextBreakdownPanel();
    const meter = doc.querySelector('.context-meter');
    if (meter) {
      const rect = meter.getBoundingClientRect();
      panel.style.left = `${Math.max(8, Math.min(globalThis.window.innerWidth - 350, rect.left))}px`;
      panel.style.bottom = `${Math.max(8, globalThis.window.innerHeight - rect.top + 6)}px`;
    } else {
      panel.style.left = '20px';
      panel.style.bottom = '120px';
    }
  }
}

function updateContextWarning() {
  const doc = globalThis.document;
  if (!doc) return;
  const banner = doc.getElementById('context-warning');
  if (!banner) return;
  if (doc.visibilityState && doc.visibilityState !== 'visible') return;
  const thread = getCore()?.getActiveThread?.();
  const b = thread ? breakdownForThread(thread) : null;
  const high = Boolean(b && (b.warning || b.overBudget || b.percent >= 80));
  banner.classList.toggle('hidden', !high);
  const textEl = banner.querySelector('.context-warning-text');
  if (textEl) textEl.textContent = high ? `Context usage high (${b.percent}%). Consider compacting this chat.` : '';
}

function buildContextWarningBanner() {
  const doc = globalThis.document;
  if (!doc || doc.getElementById('context-warning')) return;
  const banner = h('div', { id: 'context-warning', class: 'context-warning hidden', style: 'display:flex;align-items:center;gap:10px;flex-wrap:wrap;padding:8px 12px;margin:4px 0;' },
    h('span', { class: 'context-warning-text' }),
    makeButton('Summarize & compact', 'compact-now-btn secondary-btn', () => {
      runCompaction().catch((e) => notify(e.message, 'error'));
    }));
  const composer = doc.getElementById('composer');
  if (composer && composer.parentNode) composer.parentNode.insertBefore(banner, composer);
  else doc.querySelector('footer.composer-wrap')?.appendChild(banner);
}

async function runCompaction() {
  if (compactionBusy) {
    notify('Compaction is already running');
    return false;
  }
  const core = getCore();
  const thread = core?.getActiveThread?.();
  const msgs = Array.isArray(thread?.messages) ? thread.messages : [];
  if (msgs.length < 4) {
    notify('Not enough messages to compact yet', 'error');
    return false;
  }
  const older = msgs.slice(0, -4);
  const recent = msgs.slice(-4).map((m) => ({ ...m }));
  if (!older.length) {
    notify('Not enough messages to compact yet', 'error');
    return false;
  }
  compactionBusy = true;
  const btn = globalThis.document?.getElementById('compact-chat-btn');
  if (btn) { btn.disabled = true; btn.dataset.origText = btn.textContent; btn.textContent = 'Compacting...'; }
  try {
    const res = await core.runCompletion({
      model: thread.model,
      messages: [
        { role: 'system', content: COMPACT_SYSTEM_PROMPT },
        { role: 'user', content: conversationTranscript(older) },
      ],
      params: { temperature: 0.2, max_tokens: 1800 },
    });
    if (res?.ok && typeof res.text === 'string' && res.text.trim()) {
      const summaryMsg = {
        role: 'user',
        content: `Context summary from earlier in this chat (compacted):\n\n${res.text.trim()}`,
        syntheticSummary: true,
      };
      const name = `Compacted ${new Date().toLocaleTimeString([], { hour: '2-digit', minute: '2-digit' })}`;
      core.createBranchWithMessages?.(name, [summaryMsg, ...recent], {});
      notify('Compacted older messages into new branch', 'success');
      setTimeout(updateContextWarning, 300);
      return true;
    }
    notify(`Compaction failed: ${String(res?.error || 'Empty summary')}`, 'error');
    return false;
  } catch (err) {
    notify(`Compaction failed: ${String(err?.message || err)}`, 'error');
    return false;
  } finally {
    compactionBusy = false;
    if (btn) { btn.disabled = false; btn.textContent = btn.dataset.origText || 'Summarize / compact'; }
  }
}

// Queue & steer
function renderQueueBar() {
  const doc = globalThis.document;
  if (!doc) return;
  const bar = doc.getElementById('queue-bar');
  if (!bar) return;
  const threadId = getCore()?.getActiveThreadId?.() || getCore()?.getActiveThread?.()?.id || '';
  const list = queues[threadId] || [];
  bar.classList.toggle('hidden', list.length === 0);
  bar.replaceChildren();
  if (!list.length) return;
  bar.appendChild(h('div', { style: 'font-size:12px;font-weight:600;margin-bottom:4px;', text: `Queued follow-ups (${list.length})` }));
  for (const item of list) {
    const steerBtn = makeButton('Steer now', 'queue-steer-btn secondary-btn', () => {
      const arr = queues[threadId] || [];
      const idx = arr.findIndex((q) => q.id === item.id);
      if (idx >= 0) arr.splice(idx, 1);
      renderQueueBar();
      getCore()?.stopGeneration?.();
      setTimeout(() => {
        try { Promise.resolve(getCore()?.sendPrompt?.(item.text, { threadId })).catch(() => {}); } catch (_) {}
      }, 250);
    });
    steerBtn.dataset.qid = item.id;
    const removeBtn = makeButton('Remove', 'queue-remove-btn secondary-btn', () => {
      const arr = queues[threadId] || [];
      const idx = arr.findIndex((q) => q.id === item.id);
      if (idx >= 0) arr.splice(idx, 1);
      renderQueueBar();
    });
    removeBtn.dataset.qid = item.id;
    bar.appendChild(h('div', { class: 'queue-item', 'data-qid': item.id },
      h('span', { class: 'queue-text', text: item.text }), h('div', { style: 'display:flex;gap:6px;' }, steerBtn, removeBtn)));
  }
}

function onComposerSubmitDuringStreamImpl(text) {
  const clean = String(text || '').trim();
  if (!clean) return false;
  const core = getCore();
  const thread = core?.getActiveThread?.();
  const threadId = core?.getActiveThreadId?.() || thread?.id || 'default';
  const prefs = core?.getPrefs?.() || {};
  const behavior = prefs.queueBehavior || thread?.queueBehavior || 'queue';
  if (behavior === 'steer') {
    core?.stopGeneration?.();
    setTimeout(() => {
      try { Promise.resolve(core?.sendPrompt?.(clean, { threadId })).catch(() => {}); } catch (_) {}
    }, 250);
    return true;
  }
  if (!Array.isArray(queues[threadId])) queues[threadId] = [];
  queues[threadId].push({
    id: `q-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 7)}`,
    text: clean,
  });
  renderQueueBar();
  notify(`Queued follow-up (${queues[threadId].length} in queue)`);
  return true;
}

function drainQueueForThread(threadId) {
  if (!threadId || !queues[threadId]?.length || drainingThreads.has(threadId)) return;
  const tid = threadId;
  setTimeout(() => {
    if (drainingThreads.has(tid)) return;
    const arr = queues[tid];
    if (!arr || !arr.length) return;
    const core = getCore();
    const busy = typeof core?.isThreadStreaming === 'function' ? core.isThreadStreaming(tid) : Boolean(core?.isStreaming?.());
    if (busy) return;
    const item = arr.shift();
    drainingThreads.add(tid);
    renderQueueBar();
    try {
      Promise.resolve(core?.sendPrompt?.(item.text, { threadId: tid }))
        .catch((err) => notify(`Queued prompt failed: ${String(err?.message || err)}`, 'error'))
        .finally(() => { drainingThreads.delete(tid); });
    } catch (_) {
      drainingThreads.delete(tid);
    }
  }, 200);
}

// Personas
function loadPersonasLocal() {
  const list = loadJsonStorage(PERSONAS_KEY, []);
  if (!Array.isArray(list)) return [];
  return list.filter((p) => p && typeof p.id === 'string' && typeof p.name === 'string').slice(0, 100);
}

function savePersonasLocal() {
  saveJsonStorage(PERSONAS_KEY, personas.slice(0, 100));
}

function avatarForName(name) {
  const words = String(name || '').trim().split(/\s+/).filter(Boolean);
  if (!words.length) return 'P';
  return words.slice(0, 2).map((w) => w[0].toUpperCase()).join('');
}

function personaById(id) {
  return personas.find((p) => p.id === id) || null;
}

async function syncPersonaPut(p) {
  try {
    await apiJson(`/ui-api/kv/persona/${encodeURIComponent(p.id)}`, 'PUT', p);
  } catch (_) {
    notify('Persona saved locally (server sync unavailable)', 'info');
  }
}

async function syncPersonaDelete(id) {
  try {
    await fetch(`/ui-api/kv/persona/${encodeURIComponent(id)}`, { method: 'DELETE' });
  } catch (_) {}
}

async function pullServerPersonas() {
  try {
    const data = await apiJson('/ui-api/kv/persona', 'GET');
    const items = Array.isArray(data?.items) ? data.items : [];
    let changed = false;
    const ids = new Set(personas.map((p) => p.id));
    for (const item of items) {
      if (item && typeof item.id === 'string' && typeof item.name === 'string' && !ids.has(item.id)) {
        if (personas.length >= 100) break;
        personas.push(item);
        ids.add(item.id);
        changed = true;
      }
    }
    if (changed) {
      savePersonasLocal();
      renderPersonaList();
      refreshPersonaBadge();
    }
  } catch (_) {}
}

function buildPersonasDialog() {
  ensureDialog('personas-dialog', 'Personas', true, (body) => {
    body.appendChild(h('div', { style: 'display:flex;justify-content:space-between;align-items:center;gap:8px;flex-wrap:wrap;margin-bottom:10px;' },
      h('span', { class: 'params-note', text: 'Saved personalities set the chat system prompt. Syncs to server when signed in.' }),
      makeButton('Clear persona', 'secondary-btn', () => clearPersonaFromChat(), { id: 'persona-clear-btn' })));

    const form = h('form', { id: 'persona-form', style: 'display:grid;gap:8px;margin-bottom:14px;' });
    form.appendChild(h('div', { style: 'display:flex;flex-wrap:wrap;gap:10px;align-items:end;' },
      h('label', { style: 'flex:2;min-width:180px;' }, h('span', { text: 'Name' }),
        h('input', { type: 'text', id: 'persona-name', required: true, maxlength: 80, style: 'width:100%;' })),
      h('label', {}, h('span', { text: 'Color ' }), h('input', { type: 'color', id: 'persona-color', value: '#4fd1c5' })),
      h('label', {}, h('span', { text: 'Temperature (optional) ' }),
        h('input', { type: 'number', id: 'persona-temp', min: 0, max: 2, step: 0.1, placeholder: 'Default' }))));
    form.appendChild(h('label', {}, h('span', { text: 'System prompt' }),
      h('textarea', { id: 'persona-system', rows: 4, style: 'width:100%;' })));
    form.appendChild(h('div', { style: 'display:flex;gap:8px;flex-wrap:wrap;' },
      h('button', { type: 'submit', class: 'secondary-btn', id: 'persona-save-btn', text: 'Save persona' }),
      makeButton('Reset form', 'secondary-btn', () => resetPersonaForm()),
      makeButton('Close', 'secondary-btn', () => closeDialog(globalThis.document.getElementById('personas-dialog')), { id: 'persona-close-btn' })));
    form.addEventListener('submit', (ev) => {
      ev.preventDefault();
      savePersonaFromForm();
    });
    body.appendChild(form);
    body.appendChild(h('div', { id: 'persona-list' }));
  });
}

function resetPersonaForm() {
  editingPersonaId = null;
  const doc = globalThis.document;
  if (!doc) return;
  doc.getElementById('persona-name').value = '';
  doc.getElementById('persona-color').value = '#4fd1c5';
  doc.getElementById('persona-system').value = '';
  doc.getElementById('persona-temp').value = '';
  doc.getElementById('persona-save-btn').textContent = 'Save persona';
}

function renderPersonaList() {
  const doc = globalThis.document;
  if (!doc) return;
  const box = doc.getElementById('persona-list');
  if (!box) return;
  box.replaceChildren();
  if (!personas.length) {
    box.appendChild(h('p', { class: 'params-note', text: 'No personas yet. Create one above.' }));
    return;
  }
  for (const p of personas) {
    const dot = h('span', { class: 'persona-dot', style: `display:inline-block;width:12px;height:12px;border-radius:50%;background:${safeColor(p.color)};flex-shrink:0;` });
    const applyBtn = makeButton('Apply to chat', 'persona-apply-btn secondary-btn', () => applyPersona(p.id), { 'data-id': p.id });
    const editBtn = makeButton('Edit', 'persona-edit-btn secondary-btn', () => editPersonaForm(p.id), { 'data-id': p.id });
    const delBtn = makeButton('Delete', 'persona-delete-btn secondary-btn', (ev) => {
      twoStepConfirm(ev.currentTarget, async () => {
        personas = personas.filter((x) => x.id !== p.id);
        savePersonasLocal();
        renderPersonaList();
        const active = getCore()?.getActiveThread?.();
        if (active?.personaId === p.id) {
          getCore()?.updateActiveThread?.((t) => { t.personaId = null; });
          refreshPersonaBadge();
        }
        await syncPersonaDelete(p.id);
        notify('Persona deleted');
      }, 'Delete');
    }, { 'data-id': p.id });
    const row = h('div', { class: 'persona-item', 'data-id': p.id, style: 'display:flex;align-items:center;flex-wrap:wrap;gap:8px;padding:8px 0;border-bottom:1px solid rgba(128,140,170,.2);' },
      dot,
      h('div', { style: 'flex:1;min-width:160px;' },
        h('div', { style: 'font-weight:600;', text: p.name }),
        h('div', { class: 'params-note', style: 'font-size:12px;', text: String(p.systemPrompt || '').slice(0, 110) })),
      h('div', { style: 'display:flex;gap:6px;flex-wrap:wrap;' }, applyBtn, editBtn, delBtn));
    box.appendChild(row);
  }
}

function safeColor(color) {
  const c = String(color || '').trim();
  return /^#[0-9a-fA-F]{6}$/.test(c) ? c : '#4fd1c5';
}

function savePersonaFromForm() {
  const doc = globalThis.document;
  const name = String(doc.getElementById('persona-name')?.value || '').trim();
  const color = safeColor(doc.getElementById('persona-color')?.value);
  const systemPrompt = String(doc.getElementById('persona-system')?.value || '').trim();
  const tempRaw = doc.getElementById('persona-temp')?.value;
  const temp = tempRaw === '' || tempRaw == null ? undefined : Number(tempRaw);
  if (!name) { notify('Persona name is required', 'error'); return false; }
  if (!systemPrompt) { notify('Persona system prompt is required', 'error'); return false; }

  let p;
  if (editingPersonaId && personaById(editingPersonaId)) {
    p = personaById(editingPersonaId);
    p.name = name.slice(0, 80);
    p.color = color;
    p.avatar = avatarForName(p.name);
    p.systemPrompt = systemPrompt.slice(0, 20000);
    if (Number.isFinite(temp)) p.temperature = clamp(temp, 0, 2, undefined);
    else delete p.temperature;
    p.updatedAt = Date.now();
  } else {
    const id = `pers-${Date.now().toString(36)}${Math.random().toString(36).slice(2, 8)}`;
    p = {
      id,
      name: name.slice(0, 80),
      color,
      avatar: avatarForName(name),
      systemPrompt: systemPrompt.slice(0, 20000),
      createdAt: Date.now(),
      updatedAt: Date.now(),
    };
    if (Number.isFinite(temp)) p.temperature = clamp(temp, 0, 2, undefined);
    personas.unshift(p);
  }
  personas = personas.slice(0, 100);
  savePersonasLocal();
  resetPersonaForm();
  renderPersonaList();
  syncPersonaPut(p).catch(() => {});
  notify(`Persona '${p.name}' saved`, 'success');
  return true;
}

function editPersonaForm(id) {
  const p = personaById(id);
  if (!p) return;
  editingPersonaId = p.id;
  const doc = globalThis.document;
  doc.getElementById('persona-name').value = p.name || '';
  doc.getElementById('persona-color').value = safeColor(p.color);
  doc.getElementById('persona-system').value = p.systemPrompt || '';
  doc.getElementById('persona-temp').value = Number.isFinite(Number(p.temperature)) ? p.temperature : '';
  doc.getElementById('persona-save-btn').textContent = 'Update persona';
}

function applyPersona(idOrPersona) {
  const p = typeof idOrPersona === 'string' ? personaById(idOrPersona) : idOrPersona;
  if (!p) return false;
  const core = getCore();
  core?.updateActiveThread?.((t) => {
    t.personaId = p.id;
    t.systemPrompt = p.systemPrompt || '';
    if (typeof p.temperature === 'number' && Number.isFinite(p.temperature)) {
      t.params = { ...(t.params || {}), temperature: p.temperature };
    }
  });
  refreshPersonaBadge(true);
  notify(`Applied persona ${p.name}`, 'success');
  return true;
}

function clearPersonaFromChat() {
  getCore()?.updateActiveThread?.((t) => { t.personaId = null; });
  refreshPersonaBadge(true);
  notify('Persona removed from chat');
}

function refreshPersonaBadge(force = false) {
  const doc = globalThis.document;
  if (!doc) return;
  const badge = doc.getElementById('persona-active-badge');
  if (!badge) return;
  const thread = getCore()?.getActiveThread?.();
  const p = thread?.personaId ? personaById(thread.personaId) : null;
  const sig = p ? `${thread.id}:${p.id}:${p.name}:${p.color}` : '';
  if (!force && badge.dataset.p3Sig === sig) return;
  badge.dataset.p3Sig = sig;
  badge.classList.toggle('hidden', !p);
  badge.replaceChildren();
  if (p) {
    badge.appendChild(h('span', { class: 'persona-dot', style: `display:inline-block;width:10px;height:10px;border-radius:50%;background:${safeColor(p.color)};` }));
    badge.appendChild(h('span', { text: `Persona: ${p.name}` }));
  }
}

function openPersonas() {
  const localList = loadPersonasLocal();
  personas = localList.concat(personas.filter((p) => !localList.some((x) => x.id === p.id)));
  buildPersonasDialog();
  renderPersonaList();
  refreshPersonaBadge(true);
  showDialog(globalThis.document.getElementById('personas-dialog'));
  pullServerPersonas();
}

function handlePersonaSlash(argsText) {
  const arg = String(argsText || '').trim();
  if (!arg) {
    openPersonas();
    return true;
  }
  const lower = arg.toLowerCase();
  const exact = personas.find((p) => p.name.toLowerCase() === lower);
  const match = exact || personas.find((p) => p.name.toLowerCase().startsWith(lower));
  if (match) {
    applyPersona(match.id);
    return true;
  }
  notify(`Persona not found: ${arg}`, 'error');
  openPersonas();
  return true;
}

// Outline and bookmark filter
function applyBookmarkFilterToDom() {
  const doc = globalThis.document;
  if (!doc) return;
  const thread = getCore()?.getActiveThread?.();
  doc.querySelectorAll('#messages [data-msg-index]').forEach((node) => {
    const idx = Number(node.dataset.msgIndex);
    const msg = thread?.messages?.[idx];
    const bookmarked = Boolean(msg ? msg.bookmarked : node.dataset.bookmarked === '1');
    if (bookmarkFilterActive && !bookmarked) {
      node.style.display = 'none';
      node.dataset.p3Hidden = '1';
    } else if (node.dataset.p3Hidden === '1') {
      node.style.display = '';
      delete node.dataset.p3Hidden;
    }
  });
  doc.getElementById('bookmarks-filter-btn')?.classList.toggle('active', bookmarkFilterActive);
  doc.getElementById('bookmarks-filter-btn')?.setAttribute('aria-pressed', bookmarkFilterActive ? 'true' : 'false');
}

function toggleBookmarksFilter() {
  bookmarkFilterActive = !bookmarkFilterActive;
  applyBookmarkFilterToDom();
  notify(bookmarkFilterActive ? 'Showing bookmarked messages only' : 'Showing all messages');
  return bookmarkFilterActive;
}

function buildOutlinePanel() {
  const doc = globalThis.document;
  if (!doc) return null;
  let panel = doc.getElementById('outline-panel');
  if (!panel) {
    panel = h('aside', {
      id: 'outline-panel',
      class: 'outline-panel sources-drawer hidden',
      'aria-label': 'Message outline',
      style: 'position:fixed;right:14px;top:64px;width:300px;max-width:92vw;max-height:76vh;overflow-y:auto;z-index:1100;padding:12px;border-radius:10px;background:#111a30;border:1px solid #2c3d63;color:#e7ecf5;',
    });
    doc.body.appendChild(panel);
  }
  return panel;
}

function populateOutlinePanel() {
  const panel = buildOutlinePanel();
  if (!panel) return;
  const thread = getCore()?.getActiveThread?.();
  const msgs = Array.isArray(thread?.messages) ? thread.messages : [];
  panel.replaceChildren();
  panel.appendChild(h('div', { style: 'display:flex;justify-content:space-between;align-items:center;margin-bottom:8px;' },
    h('strong', { text: 'Chat outline' }),
    makeButton('Close', 'secondary-btn', () => panel.classList.add('hidden'))));
  if (!msgs.length) {
    panel.appendChild(h('p', { class: 'params-note', text: 'No messages yet.' }));
    return;
  }
  msgs.forEach((m, i) => {
    if (!m || (m.role !== 'user' && m.role !== 'assistant')) return;
    const snippet = messageText(m).replace(/\s+/g, ' ').trim().slice(0, 70) || '(empty)';
    const roleLabel = m.role === 'user' ? 'User' : 'Assistant';
    panel.appendChild(h('button', {
      type: 'button',
      class: 'outline-item secondary-btn',
      style: 'display:block;width:100%;text-align:left;margin-bottom:4px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;',
      text: `#${i + 1} ${roleLabel}: ${snippet}`,
      onclick: () => {
        const target = globalThis.document.querySelector(`[data-msg-index="${i}"]`);
        if (target) {
          target.scrollIntoView?.({ behavior: 'smooth', block: 'center' });
          target.classList.add('p3-flash');
          const prevOutline = target.style.outline;
          target.style.outline = '2px solid #4fd1c5';
          setTimeout(() => {
            target.style.outline = prevOutline;
            target.classList.remove('p3-flash');
          }, 1000);
        }
      },
    }));
  });
}

function toggleOutline() {
  const panel = buildOutlinePanel();
  if (!panel) return false;
  const nextOpen = panel.classList.contains('hidden');
  panel.classList.toggle('hidden', !nextOpen);
  if (nextOpen) populateOutlinePanel();
  return nextOpen;
}

// Live share
function liveSharesMap() {
  const raw = loadJsonStorage(LIVE_SHARES_KEY, {});
  return isPlainObject(raw) ? raw : {};
}

function saveLiveSharesMap(map) {
  saveJsonStorage(LIVE_SHARES_KEY, map);
}

function buildLiveShareBox() {
  const doc = globalThis.document;
  if (!doc) return null;
  let box = doc.getElementById('live-share-box');
  if (box) return box;
  box = h('div', { id: 'live-share-box', class: 'created-key-box hidden', style: 'margin-top:8px;' },
    h('p', { class: 'created-key-warning', text: 'Live share: public link updates automatically as this chat gets new replies.' }),
    h('div', { class: 'created-key-row', style: 'display:flex;flex-wrap:wrap;gap:8px;align-items:center;' },
      h('code', { id: 'live-share-url', class: 'created-key-value' }),
      makeButton('Copy link', 'secondary-btn', () => copyLiveShareUrl(), { id: 'copy-live-share-btn' }),
      h('a', { id: 'open-live-share-link', href: '#', target: '_blank', rel: 'noopener noreferrer', text: 'Open live view', class: 'secondary-btn' }),
      makeButton('Revoke live link', 'secondary-btn', (ev) => {
        twoStepConfirm(ev.currentTarget, () => revokeLiveShare(), 'Revoke live link');
      }, { id: 'revoke-live-share-btn' })));
  const shareBox = doc.getElementById('share-link-box');
  if (shareBox && shareBox.parentNode) shareBox.after(box);
  else {
    const paramsActions = doc.querySelector('.params-actions-btns') || doc.getElementById('share-chat-btn')?.parentNode;
    if (paramsActions) paramsActions.after(box);
    else doc.body.appendChild(box);
  }
  return box;
}

function showLiveShareBoxForEntry(entry, threadId) {
  const box = buildLiveShareBox();
  if (!box) return;
  if (!entry || !entry.path) {
    box.classList.add('hidden');
    return;
  }
  box.classList.remove('hidden');
  const origin = globalThis.location?.origin || '';
  const fullUrl = `${origin}${entry.path}`;
  box.dataset.threadId = threadId || '';
  box.dataset.shareId = entry.shareId || '';
  const code = box.querySelector('#live-share-url');
  if (code) code.textContent = fullUrl;
  const openLink = box.querySelector('#open-live-share-link');
  if (openLink) openLink.setAttribute('href', fullUrl);
}

function syncLiveShareBoxForActiveThread() {
  const core = getCore();
  const thread = core?.getActiveThread?.();
  const tid = thread?.id || core?.getActiveThreadId?.() || '';
  if (tid === lastLiveShareThreadId) return;
  lastLiveShareThreadId = tid;
  const entry = tid ? liveSharesMap()[tid] : null;
  showLiveShareBoxForEntry(entry || null, tid);
}

async function copyLiveShareUrl() {
  const url = globalThis.document?.getElementById('live-share-url')?.textContent || '';
  const ok = await copyToClipboard(url);
  notify(ok ? 'Live share link copied' : 'Could not copy link', ok ? 'success' : 'error');
}

async function createLiveShare() {
  const btn = globalThis.document?.getElementById('live-share-btn');
  const thread = getCore()?.getActiveThread?.();
  const snapshot = buildShareSnapshot(thread, thread?.messages);
  if (!thread || !snapshot.messages.length) {
    notify('Send a message before sharing', 'error');
    return false;
  }
  if (btn) { btn.disabled = true; btn.textContent = 'Creating live link...'; }
  try {
    const data = await apiJson('/ui-api/shares', 'POST', { thread: snapshot, live: true, threadId: thread.id });
    if (!data?.id || !data?.path) throw new Error('Server did not return a share link');
    const map = liveSharesMap();
    map[thread.id] = {
      shareId: String(data.id),
      path: String(data.path),
      threadId: thread.id,
      ...(data.token ? { token: String(data.token) } : {}),
    };
    saveLiveSharesMap(map);
    lastLiveShareThreadId = thread.id;
    showLiveShareBoxForEntry(map[thread.id], thread.id);
    notify('Live share created. It updates after each reply.', 'success');
    return true;
  } catch (err) {
    notify(`Live share failed: ${String(err?.message || err)}`, 'error');
    return false;
  } finally {
    if (btn) { btn.disabled = false; btn.textContent = 'Live share'; }
  }
}

async function revokeLiveShare() {
  const box = globalThis.document?.getElementById('live-share-box');
  const threadId = box?.dataset.threadId || getCore()?.getActiveThread?.()?.id || '';
  const map = liveSharesMap();
  const entry = map[threadId];
  if (!entry?.shareId) {
    if (box) box.classList.add('hidden');
    return false;
  }
  try {
    await apiJson(`/ui-api/shares/${encodeURIComponent(entry.shareId)}`, 'DELETE');
    const fresh = liveSharesMap();
    if (fresh[threadId]?.shareId === entry.shareId) delete fresh[threadId];
    saveLiveSharesMap(fresh);
    if (box) box.classList.add('hidden');
    notify('Live share revoked', 'success');
    return true;
  } catch (err) {
    notify(`Could not revoke live share: ${String(err?.message || err)}`, 'error');
    return false;
  }
}

function scheduleLiveSharePush(info) {
  if (!info?.threadId) return;
  const tid = info.threadId;
  const entry = liveSharesMap()[tid];
  if (!entry?.shareId) return;
  if (liveShareTimers[tid]) clearTimeout(liveShareTimers[tid]);
  liveShareTimers[tid] = setTimeout(async () => {
    delete liveShareTimers[tid];
    try {
      const threads = getCore()?.getThreads?.() || [];
      const threadObj = threads.find((t) => t.id === tid) || (tid === getCore()?.getActiveThread?.()?.id ? getCore()?.getActiveThread?.() : null);
      if (!threadObj) return;
      const snapshot = buildShareSnapshot(threadObj, threadObj.messages);
      if (!snapshot.messages.length) return;
      await apiJson(`/ui-api/shares/${encodeURIComponent(entry.shareId)}`, 'PUT', { thread: snapshot });
    } catch (_) {
      // Live push is best effort and retries on the next completed turn.
    }
  }, 1000);
}

// @ mentions & template variables
function ensureMentionPopup() {
  const doc = globalThis.document;
  if (!doc) return null;
  let popup = doc.getElementById('mention-popup');
  if (!popup) {
    popup = h('div', { id: 'mention-popup', class: 'mention-popup hidden', role: 'listbox' });
    const wrap = doc.querySelector('.composer-input');
    if (wrap) {
      if (wrap.style) wrap.style.position = 'relative';
      wrap.appendChild(popup);
    } else {
      doc.body.appendChild(popup);
    }
  }
  popup.style.position = 'fixed';
  popup.style.zIndex = '1500';
  popup.style.maxHeight = '280px';
  popup.style.overflowY = 'auto';
  return popup;
}

async function loadMentionSources(force = false) {
  const now = Date.now();
  if (!force && mentionCache.fetchedAt && now - mentionCache.fetchedAt < 30000) return;
  if (mentionCache.loading) return mentionCache.loading;
  mentionCache.loading = (async () => {
    try {
      const [filesRes, colsRes] = await Promise.all([
        apiJson('/ui-api/files', 'GET').catch(() => null),
        apiJson('/ui-api/collections', 'GET').catch(() => null),
      ]);
      if (filesRes) {
        const arr = Array.isArray(filesRes.data) ? filesRes.data : (Array.isArray(filesRes.files) ? filesRes.files : (Array.isArray(filesRes) ? filesRes : null));
        if (arr) mentionCache.files = arr;
      }
      if (colsRes) {
        const arr = Array.isArray(colsRes.collections) ? colsRes.collections : (Array.isArray(colsRes.data) ? colsRes.data : null);
        if (arr) mentionCache.collections = arr;
      }
      mentionCache.fetchedAt = Date.now();
    } finally {
      mentionCache.loading = null;
    }
  })();
  return mentionCache.loading;
}

function buildMentionItems(query) {
  const rawQ = String(query || '').toLowerCase();
  const q = rawQ.replace(/^(?:model|doc|document|collection|prompt):/, '');
  const matchText = (value, label) => {
    const v = String(value || '').toLowerCase();
    return v.includes(q) || (label && String(label).toLowerCase().includes(rawQ));
  };
  const items = [];
  const models = getModelList().filter((m) => matchText(m, `@model:${m}`));
  for (const id of models) items.push({ kind: 'model', group: 'Models', label: `@model:${id}`, desc: id, modelId: id });

  const docs = mentionCache.files.filter((f) => {
    const name = String(f?.name || f?.filename || f?.title || '');
    return name && matchText(name, name);
  });
  for (const f of docs) {
    const name = String(f.name || f.filename || f.title || f.id);
    items.push({ kind: 'doc', group: 'Documents', label: name, desc: 'Attach document (RAG)', docId: String(f.id || f.doc_id || ''), docName: name });
  }

  const cols = mentionCache.collections.filter((c) => matchText(String(c?.name || ''), `@${c?.name || ''}`));
  for (const c of cols) {
    items.push({
      kind: 'collection', group: 'Collections', label: String(c.name || c.id), desc: 'Attach collection',
      collectionId: String(c.id || ''), docIds: Array.isArray(c.docIds) ? c.docIds.map(String) : [],
    });
  }

  let prompts = [];
  try {
    const lib = getCore()?.getLocalLibraryData?.() || {};
    if (Array.isArray(lib.prompts)) prompts = lib.prompts;
  } catch (_) {}
  const filteredPrompts = prompts.filter((p) => matchText(String(p?.name || ''), `@prompt:${String(p?.name || '')}`));
  for (const p of filteredPrompts) {
    items.push({
      kind: 'prompt', group: 'Prompts', label: `@prompt:${String(p.name || '')}`,
      desc: String(p.template || p.text || '').slice(0, 60), name: String(p.name || ''),
      template: String(p.template || p.text || ''),
    });
  }
  return items.slice(0, 12);
}

function renderMentionPopup() {
  const doc = globalThis.document;
  if (!doc) return;
  const popup = ensureMentionPopup();
  if (!popup) return;
  popup.replaceChildren();
  if (!mentionState.items.length) {
    popup.appendChild(h('div', { class: 'mention-empty params-note', style: 'padding:6px 10px;', text: 'No matching models, documents, collections, or prompts' }));
  } else {
    let lastGroup = '';
    mentionState.items.forEach((item, idx) => {
      if (item.group !== lastGroup) {
        lastGroup = item.group;
        popup.appendChild(h('div', { class: 'mention-group-label params-note', style: 'padding:4px 10px 2px;font-size:11px;font-weight:600;', text: item.group }));
      }
      const row = h('div', {
        class: `mention-item${idx === mentionState.selectedIndex ? ' active' : ''}`,
        'data-index': String(idx),
        role: 'option',
        'aria-selected': idx === mentionState.selectedIndex ? 'true' : 'false',
        style: `padding:6px 10px;cursor:pointer;${idx === mentionState.selectedIndex ? 'background:#1e3a5f;' : ''}`,
      },
        h('div', { text: item.label }),
        item.desc ? h('div', { class: 'params-note', style: 'font-size:11px;white-space:nowrap;overflow:hidden;text-overflow:ellipsis;max-width:380px;', text: item.desc }) : null);
      row.addEventListener('mousedown', (ev) => {
        ev.preventDefault();
        ev.stopPropagation();
        chooseMentionItem(item);
      });
      popup.appendChild(row);
    });
  }
  const promptEl = doc.getElementById('prompt');
  if (promptEl) {
    const rect = promptEl.getBoundingClientRect();
    if (rect && typeof globalThis.window !== 'undefined') {
      popup.style.left = `${Math.max(8, rect.left)}px`;
      popup.style.bottom = `${Math.max(8, globalThis.window.innerHeight - rect.top + 4)}px`;
      popup.style.width = `${Math.min(420, Math.max(220, rect.width || 320))}px`;
    }
  }
  popup.classList.remove('hidden');
}

function closeMentionPopup() {
  mentionState.active = false;
  mentionState.items = [];
  const popup = globalThis.document?.getElementById('mention-popup');
  if (popup) popup.classList.add('hidden');
}

function setComposerValueAndCursor(value, cursorPos, dispatchInput = true) {
  const doc = globalThis.document;
  const promptEl = doc?.getElementById('prompt');
  if (!promptEl) return;
  promptEl.value = value;
  try { promptEl.setSelectionRange?.(cursorPos, cursorPos); } catch (_) {}
  if (dispatchInput && typeof Event !== 'undefined') {
    try { promptEl.dispatchEvent(new Event('input', { bubbles: true })); } catch (_) {}
  }
  promptEl.focus?.();
}

function cleanJoinBeforeAfter(before, after) {
  if (before && after && !/\s$/.test(before) && !/^\s/.test(after)) return `${before} ${after}`;
  return `${before}${after}`;
}

function chooseMentionItem(item) {
  const doc = globalThis.document;
  const promptEl = doc?.getElementById('prompt');
  if (!item || !promptEl) { closeMentionPopup(); return; }
  const value = promptEl.value || '';
  const cursor = Number.isFinite(Number(promptEl.selectionStart)) ? Number(promptEl.selectionStart) : value.length;
  const m = extractMentionQueryLocal(value, cursor) || { start: mentionState.start, query: mentionState.query };
  const start = Math.max(0, Math.min(cursor, m.start));
  const before = value.slice(0, start);
  const after = value.slice(cursor);
  closeMentionPopup();

  if (item.kind === 'model') {
    const newVal = cleanJoinBeforeAfter(before, after);
    setComposerValueAndCursor(newVal, before.length);
    getCore()?.switchModel?.(item.modelId);
    notify(`Switched model to ${item.modelId}`, 'success');
    return;
  }

  const thread = getCore()?.getActiveThread?.();
  const core = getCore();

  if (item.kind === 'doc') {
    const token = `@${item.docName} `;
    const newVal = `${before}${token}${after}`;
    const cursorPos = (before + token).length;
    if (thread?.id && typeof core?.updateThread === 'function') {
      core.updateThread(thread.id, (t) => {
        const ids = new Set(Array.isArray(t.attachedDocIds) ? t.attachedDocIds.map(String) : []);
        if (item.docId) ids.add(item.docId);
        t.attachedDocIds = Array.from(ids);
        t.ragEnabled = true;
      });
    } else {
      core?.updateActiveThread?.((t) => {
        const ids = new Set(Array.isArray(t.attachedDocIds) ? t.attachedDocIds.map(String) : []);
        if (item.docId) ids.add(item.docId);
        t.attachedDocIds = Array.from(ids);
        t.ragEnabled = true;
      });
    }
    const ragToggle = doc.getElementById('chat-rag-enabled');
    if (ragToggle) ragToggle.checked = true;
    setComposerValueAndCursor(newVal, cursorPos);
    notify(`${item.docName} attached to chat (RAG on)`, 'success');
    return;
  }

  if (item.kind === 'collection') {
    const sep = before && !/\s$/.test(before) ? ' ' : '';
    const newVal = `${before}${sep}${after}`;
    const cursorPos = (before + sep).length;
    if (thread?.id && typeof core?.updateThread === 'function') {
      core.updateThread(thread.id, (t) => {
        const cids = new Set(Array.isArray(t.collectionIds) ? t.collectionIds.map(String) : []);
        if (item.collectionId) cids.add(item.collectionId);
        t.collectionIds = Array.from(cids);
        const dids = new Set(Array.isArray(t.attachedDocIds) ? t.attachedDocIds.map(String) : []);
        for (const d of item.docIds || []) dids.add(String(d));
        t.attachedDocIds = Array.from(dids);
        t.ragEnabled = true;
      });
    } else {
      core?.updateActiveThread?.((t) => {
        const cids = new Set(Array.isArray(t.collectionIds) ? t.collectionIds.map(String) : []);
        if (item.collectionId) cids.add(item.collectionId);
        t.collectionIds = Array.from(cids);
        t.ragEnabled = true;
      });
    }
    const ragToggle = doc.getElementById('chat-rag-enabled');
    if (ragToggle) ragToggle.checked = true;
    setComposerValueAndCursor(newVal, cursorPos);
    notify(`Collection ${item.label} attached`, 'success');
    return;
  }

  if (item.kind === 'prompt') {
    const template = item.template || '';
    const hasInputVar = /\{\{\s*input\s*\}\}/.test(template);
    setComposerValueAndCursor(`${before}${after}`, before.length);
    let fields = buildTemplateVarFormFields(template);
    if (hasInputVar && after.trim()) fields = fields.filter((f) => f.name !== 'input');
    if (fields.length) {
      openTemplateVarsDialog({ template, before, after, hasInputVar, fields });
    } else {
      const vals = { input: after };
      const filled = fillVarsLocal(template, vals).replace(/\{\{\s*input\s*\}\}/g, () => after);
      const newVal = `${before}${filled}${hasInputVar ? '' : after}`;
      setComposerValueAndCursor(newVal, (before + filled).length);
    }
  }
}

let pendingTemplateFill = null;

function openTemplateVarsDialog(spec) {
  pendingTemplateFill = spec;
  const doc = globalThis.document;
  let dlg = doc.getElementById('template-vars-dialog');
  if (!dlg) {
    dlg = ensureDialog('template-vars-dialog', 'Fill prompt variables', false, (body) => {
      body.appendChild(h('div', { id: 'template-vars-fields' }));
      body.appendChild(h('div', { style: 'display:flex;gap:8px;margin-top:10px;' },
        makeButton('Insert prompt', 'secondary-btn', () => applyTemplateVarsFill(), { id: 'template-vars-apply' }),
        makeButton('Cancel', 'secondary-btn', () => closeDialog(doc.getElementById('template-vars-dialog')), { id: 'template-vars-close' })));
    });
  }
  const fieldsBox = dlg.querySelector('#template-vars-fields');
  fieldsBox.replaceChildren();
  spec.fields.forEach((f) => {
    const input = h('input', { type: 'text', class: 'template-var-input', 'data-var-name': f.name, placeholder: f.name, style: 'width:100%;' });
    fieldsBox.appendChild(h('label', { style: 'display:block;margin-bottom:8px;' }, h('span', { text: f.label }), input));
  });
  const status = h('div', { class: 'params-note' });
  void status;
  showDialog(dlg);
  dlg.querySelector('.template-var-input')?.focus?.();
}

function applyTemplateVarsFill() {
  const spec = pendingTemplateFill;
  const doc = globalThis.document;
  if (!spec || !doc) return false;
  const values = {};
  doc.querySelectorAll('#template-vars-fields .template-var-input').forEach((input) => {
    values[input.dataset.varName] = input.value || '';
  });
  if (values.input === undefined) values.input = spec.after || '';
  let filled = fillVarsLocal(spec.template, values);
  filled = filled.replace(/\{\{\s*input\s*\}\}/g, () => String(values.input || ''));
  const newVal = `${spec.before}${filled}${spec.hasInputVar ? '' : spec.after}`;
  setComposerValueAndCursor(newVal, (spec.before + filled).length);
  closeDialog(doc.getElementById('template-vars-dialog'));
  pendingTemplateFill = null;
  return true;
}

function onComposerInputImpl(el) {
  if (!el || typeof el.value !== 'string') return;
  const L = logicRef();
  let m = null;
  if (L && typeof L.extractMentionQuery === 'function') {
    try { m = L.extractMentionQuery(el.value, el.selectionStart); } catch (_) {}
  } else {
    m = extractMentionQueryLocal(el.value, el.selectionStart);
  }
  if (!m) {
    if (mentionState.active) closeMentionPopup();
    return;
  }
  const queryChanged = mentionState.query !== m.query || mentionState.start !== m.start;
  mentionState.active = true;
  mentionState.start = m.start;
  mentionState.query = m.query;
  if (queryChanged) mentionState.selectedIndex = 0;
  mentionState.items = buildMentionItems(m.query);
  renderMentionPopup();
  loadMentionSources().then(() => {
    if (mentionState.active) {
      mentionState.items = buildMentionItems(mentionState.query);
      if (mentionState.selectedIndex >= mentionState.items.length) mentionState.selectedIndex = 0;
      renderMentionPopup();
    }
  }).catch(() => {});
}

function onComposerKeydownImpl(ev) {
  if (!mentionState.active) return false;
  const len = mentionState.items.length;
  if (ev.key === 'ArrowDown') {
    ev.preventDefault?.();
    if (len) mentionState.selectedIndex = (mentionState.selectedIndex + 1) % len;
    renderMentionPopup();
    return true;
  }
  if (ev.key === 'ArrowUp') {
    ev.preventDefault?.();
    if (len) mentionState.selectedIndex = (mentionState.selectedIndex - 1 + len) % len;
    renderMentionPopup();
    return true;
  }
  if (ev.key === 'Enter' || ev.key === 'Tab') {
    ev.preventDefault?.();
    const chosen = mentionState.items[mentionState.selectedIndex];
    if (chosen) chooseMentionItem(chosen);
    else closeMentionPopup();
    return true;
  }
  if (ev.key === 'Escape') {
    ev.preventDefault?.();
    closeMentionPopup();
    return true;
  }
  return false;
}

// TTS, server STT, and hands-free voice mode
function stopCurrentAudio() {
  const audio = currentAudio;
  const url = currentAudioUrl;
  const resolveFn = currentAudioResolve;
  currentAudio = null;
  currentAudioUrl = null;
  currentAudioResolve = null;
  if (audio) {
    try { audio.onended = null; audio.onerror = null; audio.pause(); } catch (_) {}
  }
  if (url && globalThis.URL?.revokeObjectURL) {
    try { globalThis.URL.revokeObjectURL(url); } catch (_) {}
  }
  if (typeof resolveFn === 'function') {
    try { resolveFn(); } catch (_) {}
  }
}

function speakText(text, voiceOverride, speedOverride) {
  const rawClean = (() => {
    const L = logicRef();
    if (L && typeof L.textForSpeech === 'function') {
      try { return L.textForSpeech(text); } catch (_) {}
    }
    return stripCodeForSpeech(text);
  })();
  const clean = String(rawClean || '').trim().slice(0, 4000);
  if (!clean) return Promise.resolve();

  ttsToken += 1;
  const myToken = ttsToken;
  stopCurrentAudio();

  const job = async () => {
    if (myToken !== ttsToken) return;
    try {
      const prefs = getCore()?.getPrefs?.() || {};
      const doc = globalThis.document;
      const selectedVoice = voiceOverride
        || (voiceState.active && doc?.getElementById('voice-tts-voice')?.value)
        || prefs.ttsVoice
        || 'af_heart';
      const selectedSpeedRaw = speedOverride
        ?? (voiceState.active && doc?.getElementById('voice-speed') ? Number(doc.getElementById('voice-speed').value) : NaN)
        ?? prefs.ttsSpeed;
      const selectedSpeed = Number.isFinite(Number(selectedSpeedRaw)) && Number(selectedSpeedRaw) > 0 ? Number(selectedSpeedRaw) : 1;

      const resp = await fetch('/ui-api/audio/speech', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ input: clean, voice: selectedVoice, speed: selectedSpeed }),
      });
      if (myToken !== ttsToken) return;
      if (!resp.ok) {
        let msg = `HTTP ${resp.status}`;
        try { const j = await resp.json(); msg = j?.error?.message || j?.message || msg; } catch (_) {}
        throw new Error(String(msg).slice(0, 200));
      }
      const blob = await resp.blob();
      if (myToken !== ttsToken) return;
      if (typeof Audio !== 'function' || !globalThis.URL?.createObjectURL) {
        throw new Error('Audio playback is not supported in this browser');
      }
      const url = URL.createObjectURL(blob);
      const audio = new Audio(url);
      currentAudio = audio;
      currentAudioUrl = url;
      await new Promise((resolve) => {
        let done = false;
        const finish = () => {
          if (done) return;
          done = true;
          if (currentAudio === audio) {
            currentAudio = null;
            currentAudioUrl = null;
            currentAudioResolve = null;
          }
          try { URL.revokeObjectURL(url); } catch (_) {}
          resolve();
        };
        currentAudioResolve = finish;
        audio.onended = finish;
        audio.onerror = finish;
        try {
          const p = audio.play();
          if (p && typeof p.catch === 'function') {
            p.catch((err) => {
              if (!audioBlockedToastShown) {
                audioBlockedToastShown = true;
                notify('Audio playback blocked by browser (click Speak to start)', 'info');
              }
              finish();
            });
          }
        } catch (_) {
          finish();
        }
      });
    } catch (err) {
      notify(`Text-to-speech unavailable: ${String(err?.message || err)}`, 'error');
    }
  };

  ttsChain = ttsChain.catch(() => {}).then(job);
  return ttsChain.catch(() => {});
}

async function transcribePcm(pcm, sampleRate) {
  const down = downsampleBuffer(pcm, sampleRate || 48000, 16000);
  const wav = pcmToWavBytesLocal(down, 16000);
  const audioBase64 = toBase64(wav);
  const data = await apiJson('/ui-api/audio/transcriptions', 'POST', {
    audioBase64, mimeType: 'audio/wav', language: 'en',
  });
  return String(data?.text || '').trim();
}

function setVoiceStatus(text) {
  const el = globalThis.document?.getElementById('voice-status');
  if (el) el.textContent = String(text || '');
}

function setupAudioCapture(stream) {
  const win = globalThis.window;
  const Ctx = win?.AudioContext || win?.webkitAudioContext || globalThis.AudioContext;
  if (!Ctx) throw new Error('WebAudio AudioContext is not supported');
  const audioCtx = new Ctx();
  const sourceNode = audioCtx.createMediaStreamSource(stream);
  const processor = audioCtx.createScriptProcessor(4096, 1, 1);
  const gainNode = audioCtx.createGain();
  gainNode.gain.value = 0;
  const sink = { onProcess: null };
  processor.onaudioprocess = (e) => {
    if (typeof sink.onProcess === 'function' && e?.inputBuffer) {
      try { sink.onProcess(new Float32Array(e.inputBuffer.getChannelData(0))); } catch (_) {}
    }
  };
  sourceNode.connect(processor);
  processor.connect(gainNode);
  gainNode.connect(audioCtx.destination);
  return {
    audioCtx, sourceNode, processor, gainNode,
    setOnProcess: (fn) => { sink.onProcess = fn; },
  };
}

function teardownAudioCapture(cap, stopStream = true) {
  if (!cap) return;
  try { cap.setOnProcess(null); } catch (_) {}
  try { cap.processor?.disconnect(); } catch (_) {}
  try { cap.sourceNode?.disconnect(); } catch (_) {}
  try { cap.gainNode?.disconnect(); } catch (_) {}
  if (stopStream && cap.stream) {
    try { cap.stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
  }
  if (cap.audioCtx && typeof cap.audioCtx.close === 'function') {
    try { const p = cap.audioCtx.close(); if (p?.catch) p.catch(() => {}); } catch (_) {}
  }
}

async function startServerMicRecording() {
  const btn = globalThis.document?.getElementById('server-mic-btn');
  if (serverMic.recording || serverMic.transcribing) return;
  if (!globalThis.navigator?.mediaDevices?.getUserMedia) {
    notify('Microphone capture unavailable here. Use HTTPS or localhost.', 'error');
    setVoiceStatus('Microphone unavailable');
    return;
  }
  try {
    const stream = await globalThis.navigator.mediaDevices.getUserMedia({ audio: true });
    const cap = setupAudioCapture(stream);
    cap.stream = stream;
    serverMic.recording = true;
    serverMic.stream = stream;
    serverMic.audioCtx = cap.audioCtx;
    serverMic.processor = cap.processor;
    serverMic.sourceNode = cap.sourceNode;
    serverMic.gainNode = cap.gainNode;
    serverMic.cap = cap;
    serverMic.chunks = [];
    cap.setOnProcess((frame) => { if (serverMic.recording) serverMic.chunks.push(frame); });
    if (btn) { btn.classList.add('active'); btn.textContent = 'Stop mic'; btn.setAttribute('aria-pressed', 'true'); }
    setVoiceStatus('Recording... click Studio mic to stop');
  } catch (err) {
    teardownAudioCapture(serverMic.cap);
    serverMic.recording = false;
    serverMic.cap = null;
    notify(`Microphone access failed: ${String(err?.message || err)}. Browser Mic button still available.`, 'error');
    setVoiceStatus('');
    if (btn) { btn.classList.remove('active'); btn.textContent = 'Studio mic'; btn.disabled = false; }
  }
}

async function stopServerMicRecording() {
  const btn = globalThis.document?.getElementById('server-mic-btn');
  if (!serverMic.recording) return;
  serverMic.recording = false;
  const chunks = serverMic.chunks.slice();
  const sampleRate = serverMic.audioCtx?.sampleRate || 48000;
  teardownAudioCapture(serverMic.cap);
  serverMic.cap = null;
  serverMic.chunks = [];
  if (btn) { btn.classList.remove('active'); btn.textContent = 'Studio mic'; btn.setAttribute('aria-pressed', 'false'); btn.disabled = true; }
  serverMic.transcribing = true;
  setVoiceStatus('Transcribing...');
  try {
    const pcm = concatFloat32Chunks(chunks);
    if (pcm.length < 1600) {
      notify('Recording too short to transcribe', 'error');
      setVoiceStatus('');
      return;
    }
    const text = await transcribePcm(pcm, sampleRate);
    if (text) {
      if (getCore()?.insertIntoComposer) getCore().insertIntoComposer(`${text} `);
      else setComposerValueAndCursor(`${getComposerTextSafe()}${getComposerTextSafe() ? ' ' : ''}${text} `, getComposerTextSafe().length + text.length + 2);
      notify('Transcribed (server Whisper)', 'success');
      setVoiceStatus('Transcribed');
    } else {
      notify('No speech detected in recording', 'info');
      setVoiceStatus('');
    }
  } catch (err) {
    notify(`Transcription failed: ${String(err?.message || err)}. Browser Mic button still available.`, 'error');
    setVoiceStatus('Transcription failed');
  } finally {
    serverMic.transcribing = false;
    if (btn) btn.disabled = false;
  }
}

function setVoicePhase(phase) {
  voiceState.phase = phase;
  const doc = globalThis.document;
  if (!doc) return;
  const labels = {
    idle: 'Stopped',
    listening: 'Listening...',
    transcribing: 'Transcribing...',
    thinking: 'Thinking...',
    speaking: 'Speaking...',
  };
  const label = doc.getElementById('voice-state-label');
  if (label) label.textContent = labels[phase] || phase;
  const dot = doc.getElementById('voice-state-dot');
  if (dot) {
    dot.className = `voice-state-dot ${phase === 'idle' ? '' : phase}`.trim();
    const colors = { idle: '#94a3b8', listening: '#4fd1c5', transcribing: '#fbbf24', thinking: '#a78bfa', speaking: '#38bdf8' };
    dot.style.background = colors[phase] || '#94a3b8';
  }
}

function appendVoiceTranscript(line) {
  const doc = globalThis.document;
  const box = doc?.getElementById('voice-transcript');
  if (!box) return;
  const prev = String(box.dataset.p3Lines || '').split('\n').filter(Boolean);
  prev.push(String(line));
  const trimmed = prev.slice(-8);
  box.dataset.p3Lines = trimmed.join('\n');
  box.style.whiteSpace = 'pre-wrap';
  box.textContent = trimmed.join('\n');
}

async function handleVoiceUtterance(pcm) {
  if (!voiceState.active) return;
  setVoicePhase('transcribing');
  try {
    const text = await transcribePcm(pcm, voiceState.audioCtx?.sampleRate || 48000);
    if (!voiceState.active) return;
    if (text.trim()) {
      appendVoiceTranscript(`You: ${text.trim()}`);
      const lt = globalThis.document?.getElementById('voice-listening-transcript');
      if (lt) lt.textContent = `Recognized: ${text.trim()}`;
      voiceState.awaitingTurn = true;
      setVoicePhase('thinking');
      try {
        const res = await getCore()?.sendPrompt?.(text.trim(), {});
        if (voiceState.active && voiceState.awaitingTurn) {
          voiceState.awaitingTurn = false;
          if (res && res.ok === false) {
            setVoicePhase('listening');
          } else {
            const auto = globalThis.document?.getElementById('voice-autoplay')?.checked !== false;
            if (auto && typeof res?.text === 'string' && res.text) {
              setVoicePhase('speaking');
              await speakText(res.text);
              if (voiceState.active && voiceState.phase === 'speaking') setVoicePhase('listening');
            } else {
              setVoicePhase('listening');
            }
          }
        }
      } catch (err) {
        voiceState.awaitingTurn = false;
        notify(`Voice prompt failed: ${String(err?.message || err)}`, 'error');
        if (voiceState.active) setVoicePhase('listening');
      }
    } else {
      if (voiceState.active) setVoicePhase('listening');
    }
  } catch (err) {
    notify(`Voice transcription failed: ${String(err?.message || err)}`, 'error');
    if (voiceState.active) setVoicePhase('listening');
  }
}

function runVoiceTick() {
  if (!voiceState.active) return;
  const chunks = voiceState.captureChunks.splice(0);
  if (!chunks.length) return;
  const tickSamples = concatFloat32Chunks(chunks);
  const rms = computeRms(tickSamples);
  const now = Date.now();

  if (voiceState.phase === 'listening') {
    const wasSpeaking = Boolean(voiceState.vad?.speaking);
    const next = computeNextVadState(voiceState.vad, rms, now, {
      speechThreshold: 0.018, silenceMs: 900, minSpeechMs: 400,
    });
    if (next.event === 'speech_start' || (!wasSpeaking && next.state.speaking)) {
      voiceState.utteranceChunks = [];
    }
    voiceState.vad = next.state;
    if (next.state.speaking) voiceState.utteranceChunks.push(tickSamples);
    const label = globalThis.document?.getElementById('voice-state-label');
    if (label) label.textContent = next.state.speaking ? 'Listening (hearing speech)' : 'Listening...';

    if (next.event === 'utterance_complete') {
      const utterancePcm = concatFloat32Chunks(voiceState.utteranceChunks);
      voiceState.utteranceChunks = [];
      voiceState.vad = freshVadState();
      if (utterancePcm.length >= 1600) handleVoiceUtterance(utterancePcm);
    }
  } else if (voiceState.phase === 'speaking') {
    const bargeEnabled = globalThis.document?.getElementById('voice-barge-in')?.checked !== false;
    if (bargeEnabled) {
      if (rms > 0.06) voiceState.bargeTicks += 1;
      else voiceState.bargeTicks = 0;
      if (voiceState.bargeTicks >= 4) {
        voiceState.bargeTicks = 0;
        ttsToken += 1;
        stopCurrentAudio();
        voiceState.vad = freshVadState();
        voiceState.utteranceChunks = [];
        appendVoiceTranscript('(Interrupted, listening...)');
        setVoicePhase('listening');
      }
    }
  }
}

async function startVoiceSession() {
  if (voiceState.active) return true;
  const transcriptBox = globalThis.document?.getElementById('voice-transcript');
  if (!globalThis.navigator?.mediaDevices?.getUserMedia) {
    const msg = 'Microphone capture is unavailable in this browser context. Open the UI over HTTPS or localhost and allow microphone access.';
    if (transcriptBox) transcriptBox.textContent = msg;
    notify('Microphone unavailable: use HTTPS or localhost and allow mic access', 'error');
    setVoicePhase('idle');
    return false;
  }
  try {
    const stream = await globalThis.navigator.mediaDevices.getUserMedia({ audio: true });
    const cap = setupAudioCapture(stream);
    cap.stream = stream;
    voiceState.stream = stream;
    voiceState.audioCtx = cap.audioCtx;
    voiceState.processor = cap.processor;
    voiceState.sourceNode = cap.sourceNode;
    voiceState.gainNode = cap.gainNode;
    voiceState.cap = cap;
    voiceState.captureChunks = [];
    voiceState.utteranceChunks = [];
    voiceState.vad = freshVadState();
    voiceState.bargeTicks = 0;
    cap.setOnProcess((frame) => {
      if (voiceState.active) voiceState.captureChunks.push(frame);
    });
    voiceState.active = true;
    voiceState.awaitingTurn = false;
    setVoicePhase('listening');
    appendVoiceTranscript('Voice session started. Speak naturally after a short pause.');
    const startBtn = globalThis.document?.getElementById('voice-mode-start');
    if (startBtn) { startBtn.textContent = 'Stop voice'; startBtn.classList.add('active'); }
    if (voiceState.timer) clearInterval(voiceState.timer);
    voiceState.timer = setInterval(runVoiceTick, 50);
    return true;
  } catch (err) {
    teardownAudioCapture(voiceState.cap);
    voiceState.cap = null;
    voiceState.active = false;
    setVoicePhase('idle');
    if (transcriptBox) transcriptBox.textContent = `Microphone unavailable: ${String(err?.message || err)}. You can still close this dialog and type normally.`;
    notify('Microphone permission denied or unavailable', 'error');
    return false;
  }
}

function stopVoiceSession() {
  if (voiceState.timer) {
    clearInterval(voiceState.timer);
    voiceState.timer = null;
  }
  voiceState.active = false;
  voiceState.awaitingTurn = false;
  voiceState.vad = freshVadState();
  voiceState.captureChunks = [];
  voiceState.utteranceChunks = [];
  voiceState.bargeTicks = 0;
  ttsToken += 1;
  stopCurrentAudio();
  teardownAudioCapture(voiceState.cap);
  if (voiceState.stream) {
    try { voiceState.stream.getTracks().forEach((t) => t.stop()); } catch (_) {}
  }
  voiceState.cap = null;
  voiceState.stream = null;
  voiceState.audioCtx = null;
  voiceState.processor = null;
  voiceState.sourceNode = null;
  voiceState.gainNode = null;
  setVoicePhase('idle');
  const startBtn = globalThis.document?.getElementById('voice-mode-start');
  if (startBtn) { startBtn.textContent = 'Start voice'; startBtn.classList.remove('active'); }
}

function buildVoiceModeDialog() {
  ensureDialog('voice-mode-dialog', 'Hands-free voice mode', false, (body) => {
    const doc = globalThis.document;
    body.appendChild(h('div', { style: 'display:flex;align-items:center;gap:12px;margin-bottom:10px;' },
      h('span', { id: 'voice-state-dot', class: 'voice-state-dot', style: 'display:inline-block;width:16px;height:16px;border-radius:50%;background:#94a3b8;' }),
      h('strong', { id: 'voice-state-label', text: 'Stopped' })));
    body.appendChild(h('div', { id: 'voice-transcript', class: 'voice-transcript', style: 'min-height:4em;padding:8px;border-radius:8px;background:rgba(128,140,170,.12);margin-bottom:6px;' }));
    body.appendChild(h('div', { id: 'voice-listening-transcript', class: 'params-note', style: 'min-height:1.4em;margin-bottom:10px;' }));
    body.appendChild(h('div', { style: 'display:grid;gap:8px;margin-bottom:12px;' },
      h('label', { style: 'display:flex;align-items:center;justify-content:space-between;gap:10px;' },
        h('span', { text: 'TTS voice' }), h('select', { id: 'voice-tts-voice' })),
      h('label', { style: 'display:flex;align-items:center;justify-content:space-between;gap:10px;' },
        h('span', { text: 'Speaking speed' }), h('input', { type: 'range', id: 'voice-speed', min: 0.8, max: 1.4, step: 0.05, value: 1 })),
      h('label', { class: 'check-row', style: 'display:flex;align-items:center;gap:8px;' },
        h('input', { type: 'checkbox', id: 'voice-barge-in', checked: true }), h('span', { text: 'Barge-in: interrupt speech when I speak' })),
      h('label', { class: 'check-row', style: 'display:flex;align-items:center;gap:8px;' },
        h('input', { type: 'checkbox', id: 'voice-autoplay', checked: true }), h('span', { text: 'Speak assistant replies aloud' }))));
    body.appendChild(h('div', { style: 'display:flex;flex-wrap:wrap;gap:8px;' },
      makeButton('Start voice', 'secondary-btn', () => {
        if (voiceState.active) stopVoiceSession();
        else startVoiceSession();
      }, { id: 'voice-mode-start' }),
      makeButton('Close', 'secondary-btn', () => {
        stopVoiceSession();
        closeDialog(doc.getElementById('voice-mode-dialog'));
      }, { id: 'voice-mode-close' })));

    const voiceSel = body.querySelector('#voice-tts-voice');
    for (const v of KOKORO_VOICES) voiceSel.appendChild(h('option', { value: v, text: v }));
    voiceSel.value = 'af_heart';

    const prefs = getCore()?.getPrefs?.() || {};
    if (prefs.ttsVoice && KOKORO_VOICES.includes(prefs.ttsVoice)) voiceSel.value = prefs.ttsVoice;
    const speedInput = body.querySelector('#voice-speed');
    if (Number(prefs.ttsSpeed) >= 0.8 && Number(prefs.ttsSpeed) <= 1.4) speedInput.value = String(prefs.ttsSpeed);
    body.querySelector('#voice-autoplay').checked = prefs.voiceAutoplay !== undefined ? Boolean(prefs.voiceAutoplay) : true;

    voiceSel.addEventListener('change', () => {
      try { getCore()?.updatePrefs?.({ ttsVoice: voiceSel.value }); } catch (_) {}
    });
    speedInput.addEventListener('change', () => {
      try { getCore()?.updatePrefs?.({ ttsSpeed: Number(speedInput.value) }); } catch (_) {}
    });
    body.querySelector('#voice-autoplay').addEventListener('change', (ev) => {
      try { getCore()?.updatePrefs?.({ voiceAutoplay: Boolean(ev.target.checked) }); } catch (_) {}
    });

    const dlg = (typeof body.closest === 'function' && body.closest('dialog')) || body.parentNode;
    if (dlg) {
      dlg.addEventListener('close', () => stopVoiceSession());
      dlg.addEventListener('cancel', () => stopVoiceSession());
    }
  });
}

function openVoiceMode() {
  buildVoiceModeDialog();
  const dlg = globalThis.document.getElementById('voice-mode-dialog');
  if (!voiceState.active) setVoicePhase('idle');
  showDialog(dlg);
}

// Stream progress & turn completion hooks
let liveStatsEl = null;

function onStreamProgressImpl(info) {
  try {
    const doc = globalThis.document;
    if (!doc || !info) return;
    if (!liveStatsEl || !liveStatsEl.isConnected) {
      liveStatsEl = doc.querySelector('.p3-live-stats');
    }
    if (!liveStatsEl) {
      liveStatsEl = h('div', { class: 'p3-live-stats run-status', 'aria-live': 'off' });
      const status = doc.getElementById('run-status');
      if (status && status.parentNode) status.after(liveStatsEl);
      else doc.querySelector('footer.composer-wrap')?.prepend(liveStatsEl);
    }
    const textLen = String(info.text || '').length;
    const tokens = Math.max(1, Math.ceil(textLen / 4));
    const elapsedSec = info.startedAt ? Math.max(0.05, (Date.now() - Number(info.startedAt)) / 1000) : 0;
    if (elapsedSec > 0) {
      const tps = tokens / elapsedSec;
      liveStatsEl.textContent = `Generating: ~${tps.toFixed(1)} tok/s (${tokens} tok)`;
    } else {
      liveStatsEl.textContent = `Generating: ${tokens} tok so far`;
    }
    liveStatsEl.classList.remove('hidden');
    if (liveStatsEl.style) liveStatsEl.style.display = '';
  } catch (_) {}
}

function onTurnCompleteChatImpl(info) {
  try {
    if (liveStatsEl) {
      liveStatsEl.classList.add('hidden');
      liveStatsEl.textContent = '';
    }
  } catch (_) {}
  try {
    if (info?.reason === 'done') {
      scheduleLiveSharePush(info);
      drainQueueForThread(info.threadId);
    }
  } catch (_) {}

  if (voiceState.active && voiceState.awaitingTurn) {
    voiceState.awaitingTurn = false;
    const auto = globalThis.document?.getElementById('voice-autoplay')?.checked !== false;
    if (info?.reason === 'done' && auto && info.message?.content) {
      setVoicePhase('speaking');
      speakText(info.message.content)
        .catch(() => {})
        .finally(() => {
          if (voiceState.active && voiceState.phase === 'speaking') setVoicePhase('listening');
        });
    } else if (voiceState.active) {
      setVoicePhase('listening');
    }
    return;
  }

  try {
    const prefs = getCore()?.getPrefs?.() || {};
    if (!voiceState.active && info?.reason === 'done' && info.message?.role === 'assistant' && prefs.autoplayTts && info.message.content) {
      speakText(info.message.content).catch(() => {});
    }
  } catch (_) {}
}

// Slash commands
async function handleSlashImpl(name, argsText) {
  let cmd = String(name || '').trim();
  let args = typeof argsText === 'string' ? argsText : '';
  if (cmd.includes(' ') || cmd.includes('\t')) {
    const parts = cmd.split(/\s+/);
    cmd = parts.shift();
    if (!argsText && parts.length) args = parts.join(' ');
  }
  cmd = cmd.replace(/^\//, '').toLowerCase();
  args = String(args || '').trim();

  if (cmd === 'compare') {
    let count;
    let promptText = args;
    const m = args.match(/^([24])(?:\s+([\s\S]*))?$/);
    if (m) {
      count = Number(m[1]);
      promptText = (m[2] || '').trim();
    }
    openCompare({ count, prompt: promptText || undefined, autoRun: Boolean(promptText) });
    return true;
  }
  if (cmd === 'arena') {
    openArena({ prompt: args || undefined, autoRun: Boolean(args) });
    return true;
  }
  if (cmd === 'council') {
    openCouncil({ prompt: args || undefined, autoRun: Boolean(args) });
    return true;
  }
  if (cmd === 'compact') {
    runCompaction().catch((e) => notify(e.message, 'error'));
    return true;
  }
  if (cmd === 'persona') {
    return handlePersonaSlash(args);
  }
  if (cmd === 'json') {
    if (!args) {
      openJsonDialog();
      return true;
    }
    return setJsonPresetDirect(args.toLowerCase());
  }
  if (cmd === 'prompteditor' || cmd === 'prompt-editor') {
    openPromptEditor({ tab: args ? 'templates' : 'system' });
    return true;
  }
  if (cmd === 'outline') {
    toggleOutline();
    return true;
  }
  if (cmd === 'bookmarks') {
    toggleBookmarksFilter();
    return true;
  }
  if (cmd === 'feedback') {
    const dir = args.toLowerCase();
    if (dir === 'up' || dir === 'down') {
      await rateLastAssistant(dir);
      return true;
    }
    notify('Usage: /feedback up or /feedback down', 'error');
    return true;
  }
  return false;
}

function buildExtraBodyChat(thread) {
  if (thread?.responseFormat && isPlainObject(thread.responseFormat)) {
    return { response_format: thread.responseFormat };
  }
  return {};
}

// Prompt Editor exposed in top bar (Alt+P, /prompteditor, command palette, and beside system prompt).
const PROMPT_EDITOR_META_KEY = 'cowabunga:prompt-editor-meta:v1';

function collectTemplateVarNames(template) {
  const out = [];
  const re = /\{\{\s*([A-Za-z0-9_ -]{1,40})\s*\}\}/g;
  let m;
  const text = String(template || '');
  while ((m = re.exec(text)) !== null) {
    const name = String(m[1] || '').trim();
    if (!name || name === '__proto__' || name === 'constructor' || name === 'prototype') continue;
    if (!out.includes(name)) out.push(name);
  }
  return out;
}

function renderPromptPreview(template, values = {}) {
  const vals = values && typeof values === 'object' ? values : {};
  return String(template ?? '').replace(/\{\{\s*([A-Za-z0-9_ -]{1,40})\s*\}\}/g, (_all, rawKey) => {
    const key = String(rawKey || '').trim();
    return Object.prototype.hasOwnProperty.call(vals, key) ? String(vals[key] ?? '') : '';
  });
}

function pushPromptRevision(history, name, template, savedAt = Date.now()) {
  const list = Array.isArray(history) ? history.filter((h) => h && typeof h.template === 'string') : [];
  const tpl = String(template || '');
  if (list[0] && list[0].template === tpl) return list.slice(0, 20);
  const entry = { name: String(name || ''), template: tpl, savedAt: Number(savedAt) || Date.now() };
  return [entry, ...list].slice(0, 20);
}

function restorePromptRevision(history, index) {
  const list = Array.isArray(history) ? history : [];
  const i = Number(index);
  if (!Number.isInteger(i) || i < 0 || i >= list.length) return null;
  const item = list[i];
  if (!item || typeof item.template !== 'string') return null;
  return { name: String(item.name || ''), template: item.template, savedAt: item.savedAt || 0 };
}

function normalizePromptNameInput(name) {
  const n = String(name || '').trim().toLowerCase();
  return /^[a-z0-9_-]{1,40}$/.test(n) ? n : null;
}

function estimateEditorTokens(text) {
  const len = String(text || '').trim().length;
  return len ? Math.ceil(len / 4) : 0;
}

function loadPeMeta() {
  try {
    const raw = globalThis.localStorage?.getItem?.(PROMPT_EDITOR_META_KEY);
    const parsed = raw ? JSON.parse(raw) : {};
    return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
  } catch (_) {
    return {};
  }
}

function savePeMeta(meta) {
  try {
    globalThis.localStorage?.setItem?.(PROMPT_EDITOR_META_KEY, JSON.stringify(meta || {}));
  } catch (_) { /* quota */ }
}

function peMetaFor(name, meta = loadPeMeta()) {
  const entry = meta && meta[name] && typeof meta[name] === 'object' ? meta[name] : null;
  return { history: Array.isArray(entry?.history) ? entry.history : [] };
}

function recordPeRevision(name, template) {
  const meta = loadPeMeta();
  const cur = peMetaFor(name, meta);
  meta[name] = { ...cur, history: pushPromptRevision(cur.history, name, template, Date.now()) };
  savePeMeta(meta);
  return meta[name].history;
}

function peLibraryList() {
  try {
    const lib = getCore()?.getLocalLibraryData?.();
    return Array.isArray(lib?.prompts) ? lib.prompts.slice() : [];
  } catch (_) {
    return [];
  }
}

function peSaveTemplateToCore(id, name, template) {
  const core = getCore();
  if (!core || typeof core.applyLocalLibraryData !== 'function') throw new Error('Prompt library store unavailable');
  const lib = core.getLocalLibraryData() || {};
  const prompts = Array.isArray(lib.prompts) ? lib.prompts.slice() : [];
  const idx = prompts.findIndex((p) => p && p.name === name);
  if (idx >= 0) {
    const nextId = prompts[idx].id || id || `p-${Date.now().toString(36)}`;
    prompts[idx] = { id: nextId, name, template };
  } else {
    prompts.push({ id: id || `p-${Date.now().toString(36)}-${prompts.length + 1}`, name, template });
  }
  core.applyLocalLibraryData({ ...lib, prompts });
}

function peDeleteTemplateFromCore(nameOrId) {
  const core = getCore();
  if (!core || typeof core.applyLocalLibraryData !== 'function') return false;
  const lib = core.getLocalLibraryData() || {};
  const prompts = (Array.isArray(lib.prompts) ? lib.prompts : []).filter((p) => p && p.name !== nameOrId && p.id !== nameOrId);
  core.applyLocalLibraryData({ ...lib, prompts });
  return true;
}

let peActiveTemplateId = null;

function peCopyToClipboard(text) {
  const doc = globalThis.document;
  if (globalThis.navigator?.clipboard?.writeText) {
    return globalThis.navigator.clipboard.writeText(text).then(() => true).catch(() => peCopyFallback(doc, text));
  }
  return Promise.resolve(peCopyFallback(doc, text));
}

function peCopyFallback(doc, text) {
  try {
    const ta = doc.createElement('textarea');
    ta.value = text;
    ta.style.position = 'fixed';
    ta.style.opacity = '0';
    doc.body.appendChild(ta);
    ta.select();
    const ok = typeof doc.execCommand === 'function' ? doc.execCommand('copy') : false;
    ta.remove();
    return Boolean(ok);
  } catch (_) {
    return false;
  }
}

function peCollectValues() {
  const doc = globalThis.document;
  const values = {};
  doc.querySelectorAll('#pe-vars-box [data-pe-var]').forEach((input) => {
    values[input.getAttribute('data-pe-var')] = input.value;
  });
  return values;
}

function peRenderVarFields(preferredValues = null) {
  const doc = globalThis.document;
  const ta = doc.getElementById('pe-template-input');
  const box = doc.getElementById('pe-vars-box');
  if (!ta || !box) return;
  const prev = preferredValues || peCollectValues();
  const vars = collectTemplateVarNames(ta.value);
  // Always offer an input text field for convenient append testing when no input placeholder exists.
  if (!vars.includes('input')) vars.push('input');
  box.replaceChildren();
  const grid = h('div', { class: 'pe-vars-grid' });
  for (const name of vars) {
    const input = h('input', {
      type: 'text',
      'data-pe-var': name,
      class: 'pe-var-input',
      value: Object.prototype.hasOwnProperty.call(prev, name) ? prev[name] : '',
      placeholder: name === 'input' ? 'Text replacing {{input}} (optional if omitted from template)' : `Value for {{${name}}}`,
    });
    input.addEventListener('input', () => peUpdatePreview());
    grid.appendChild(h('label', { class: 'pe-var-field' }, h('span', { text: `{{${name}}}` }), input));
  }
  box.appendChild(grid);
  peUpdatePreview();
}

function peUpdatePreview() {
  const doc = globalThis.document;
  const ta = doc.getElementById('pe-template-input');
  const preview = doc.getElementById('pe-preview');
  const tokens = doc.getElementById('pe-preview-tokens');
  if (!ta || !preview) return;
  const rendered = renderPromptPreview(ta.value, peCollectValues());
  preview.textContent = rendered;
  if (tokens) {
    const len = String(rendered || '').length;
    tokens.textContent = `${len} chars, ~${estimateEditorTokens(rendered)} tokens`;
  }
}

function peRenderHistorySelect(name) {
  const doc = globalThis.document;
  const sel = doc.getElementById('pe-history-select');
  if (!sel) return;
  sel.replaceChildren();
  const meta = peMetaFor(name || '');
  const list = meta.history || [];
  if (!list.length) {
    sel.appendChild(h('option', { value: '', text: 'No saved revisions yet' }));
    return;
  }
  list.forEach((rev, idx) => {
    const dt = new Date(Number(rev.savedAt) || Date.now());
    const label = `Revision ${list.length - idx} (${dt.toLocaleString()})`;
    sel.appendChild(h('option', { value: String(idx), text: label }));
  });
}

function peRenderLibraryList() {
  const doc = globalThis.document;
  const listEl = doc.getElementById('pe-template-list');
  if (!listEl) return;
  listEl.replaceChildren();
  const filter = String(doc.getElementById('pe-filter')?.value || '').trim().toLowerCase();
  const items = peLibraryList().filter((p) => !filter || String(p.name || '').includes(filter) || String(p.template || '').toLowerCase().includes(filter));
  if (!items.length) {
    listEl.appendChild(h('p', { class: 'modal-sub', text: 'No saved prompt templates yet. Create one on the right and click Save template.' }));
    return;
  }
  for (const item of items) {
    const loadBtn = makeButton(`/${item.name}`, 'secondary-btn pe-load-btn', () => {
      peLoadTemplateIntoEditor(item);
    }, { 'data-name': item.name, title: 'Load template into editor' });
    const delBtn = makeButton('Delete', 'secondary-btn pe-delete-btn');
    let armed = false;
    let timer = null;
    delBtn.addEventListener('click', () => {
      if (!armed) {
        armed = true;
        delBtn.textContent = 'Confirm delete';
        timer = setTimeout(() => { armed = false; delBtn.textContent = 'Delete'; }, 3000);
        return;
      }
      clearTimeout(timer);
      peDeleteTemplateFromCore(item.name);
      if (peActiveTemplateId === item.id) peActiveTemplateId = null;
      renderPeListSafe();
      notify(`Deleted template /${item.name}`, 'info');
    });
    const row = h('div', { class: 'pe-library-row' },
      loadBtn,
      h('span', { class: 'pe-library-snippet', text: String(item.template || '').replace(/\s+/g, ' ').slice(0, 60) }),
      delBtn,
    );
    listEl.appendChild(row);
  }
}

function renderPeListSafe() {
  try { peRenderLibraryList(); } catch (_) { /* ignore */ }
}

function peLoadTemplateIntoEditor(item) {
  const doc = globalThis.document;
  if (!item) return;
  peActiveTemplateId = item.id || null;
  const nameEl = doc.getElementById('pe-name-input');
  const ta = doc.getElementById('pe-template-input');
  if (nameEl) nameEl.value = item.name || '';
  if (ta) ta.value = item.template || '';
  peRenderVarFields();
  peRenderHistorySelect(item.name || '');
  const st = doc.getElementById('pe-status');
  if (st) st.textContent = `Loaded /${item.name}`;
}

function peNewTemplateForm(prefill = '') {
  const doc = globalThis.document;
  peActiveTemplateId = null;
  const nameEl = doc.getElementById('pe-name-input');
  const ta = doc.getElementById('pe-template-input');
  if (nameEl) nameEl.value = '';
  if (ta) ta.value = prefill || '';
  peRenderVarFields();
  peRenderHistorySelect('');
  const st = doc.getElementById('pe-status');
  if (st) st.textContent = 'New template. Name must be 1-40 chars of a-z, 0-9, _ or -.';
}

function peSwitchTab(tab) {
  const doc = globalThis.document;
  const isSystem = tab !== 'templates';
  const sysPane = doc.getElementById('pe-system-pane');
  const tplPane = doc.getElementById('pe-templates-pane');
  const tabSys = doc.getElementById('pe-tab-system');
  const tabTpl = doc.getElementById('pe-tab-templates');
  if (sysPane) sysPane.classList.toggle('hidden', !isSystem);
  if (tplPane) tplPane.classList.toggle('hidden', isSystem);
  tabSys?.classList.toggle('active', isSystem);
  tabTpl?.classList.toggle('active', !isSystem);
  tabSys?.setAttribute('aria-selected', isSystem ? 'true' : 'false');
  tabTpl?.setAttribute('aria-selected', !isSystem ? 'true' : 'false');
}

function peSaveTemplateAction() {
  const doc = globalThis.document;
  const name = normalizePromptNameInput(doc.getElementById('pe-name-input')?.value || '');
  const ta = doc.getElementById('pe-template-input');
  const tpl = ta ? ta.value : '';
  const st = doc.getElementById('pe-status');
  if (!name) {
    const msg = 'Template name must match [a-z0-9_-] and be 1-40 characters (no spaces).';
    if (st) st.textContent = msg;
    notify(msg, 'error');
    return false;
  }
  if (!String(tpl).trim()) {
    const msg = 'Template body cannot be empty.';
    if (st) st.textContent = msg;
    notify(msg, 'error');
    return false;
  }
  const nameInput = doc.getElementById('pe-name-input');
  if (nameInput) nameInput.value = name;
  try {
    peSaveTemplateToCore(peActiveTemplateId, name, tpl);
    peActiveTemplateId = null;
    recordPeRevision(name, tpl);
    peRenderLibraryList();
    peRenderHistorySelect(name);
    if (st) st.textContent = `Saved template /${name}. Available as slash command /${name}.`;
    notify(`Saved prompt template /${name}`, 'success');
    return true;
  } catch (err) {
    const msg = `Could not save template: ${err?.message || err}`;
    if (st) st.textContent = msg;
    notify(msg, 'error');
    return false;
  }
}

function buildPromptEditorDialog() {
  const doc = globalThis.document;
  const existing = doc.getElementById('prompt-editor-dialog');
  if (existing) return existing;

  const bodyBuilder = (body) => {
    body.appendChild(h('p', { class: 'modal-sub', text: 'Edit the chat system prompt or reusable prompt templates. Templates support {{variable}} placeholders and {{input}}, sync to slash commands, and keep revision history.' }));

    const tabs = h('div', { class: 'pe-tabs', role: 'tablist', 'aria-label': 'Prompt editor sections' },
      makeButton('Chat system prompt', 'secondary-btn pe-tab active', () => peSwitchTab('system'), { id: 'pe-tab-system', role: 'tab', 'aria-selected': 'true' }),
      makeButton('Templates & slash commands', 'secondary-btn pe-tab', () => peSwitchTab('templates'), { id: 'pe-tab-templates', role: 'tab', 'aria-selected': 'false' }),
    );
    body.appendChild(tabs);

    // System prompt pane
    const sysText = h('textarea', { id: 'pe-system-text', rows: 9, class: 'pe-editor-text', placeholder: 'System instructions for this chat...' });
    const sysTokens = h('span', { id: 'pe-system-tokens', class: 'pe-token-count' });
    sysText.addEventListener('input', () => {
      sysTokens.textContent = `${sysText.value.length} chars, ~${estimateEditorTokens(sysText.value)} tokens`;
    });
    const applyBtn = makeButton('Apply to this chat', '', () => {
      const core = getCore();
      const text = sysText.value;
      const t = core?.getActiveThread?.();
      if (t && core?.updateThread) {
        core.updateThread(t.id, (th) => { th.systemPrompt = text; });
      } else if (core?.updateActiveThread) {
        core.updateActiveThread((th) => { th.systemPrompt = text; });
      }
      sysTokens.textContent = `${text.length} chars, ~${estimateEditorTokens(text)} tokens`;
      notify('System prompt applied to current chat', 'success');
      const st = doc.getElementById('pe-status');
      if (st) st.textContent = 'System prompt applied to current chat.';
    }, { id: 'pe-system-apply' });
    const saveAsTplBtn = makeButton('Save as template', 'secondary-btn', () => {
      peNewTemplateForm(sysText.value);
      peSwitchTab('templates');
      doc.getElementById('pe-name-input')?.focus();
    }, { id: 'pe-system-save-template' });
    const clearSysBtn = makeButton('Clear system prompt', 'secondary-btn', () => {
      sysText.value = '';
      sysText.dispatchEvent(new Event('input'));
    }, { id: 'pe-system-clear' });

    const sysPane = h('div', { id: 'pe-system-pane', class: 'pe-pane' },
      h('label', { class: 'field-wide' }, h('span', { text: 'System prompt for active chat' }), sysText),
      h('div', { class: 'pe-meta-row' }, sysTokens),
      h('div', { class: 'modal-actions' }, applyBtn, saveAsTplBtn, clearSysBtn),
    );
    body.appendChild(sysPane);

    // Templates pane
    const filterInput = h('input', { id: 'pe-filter', type: 'search', placeholder: 'Filter templates...', 'aria-label': 'Filter templates' });
    filterInput.addEventListener('input', () => peRenderLibraryList());
    const listBox = h('div', { id: 'pe-template-list', class: 'pe-library-list' });
    const newBtn = makeButton('+ New template', 'secondary-btn', () => peNewTemplateForm(''), { id: 'pe-new-template-btn' });
    const leftCol = h('div', { class: 'pe-library-col' },
      h('div', { class: 'pe-library-head' }, newBtn),
      filterInput,
      listBox,
    );

    const nameInput = h('input', { id: 'pe-name-input', type: 'text', maxlength: 40, placeholder: 'e.g. review_code (used as /review_code)' });
    const ta = h('textarea', { id: 'pe-template-input', rows: 8, class: 'pe-editor-text', placeholder: 'Write your prompt. Use {{variable}} for named fields and {{input}} for user text...' });
    ta.addEventListener('input', () => { peRenderVarFieldsPreserve(); });
    const stBox = h('div', { id: 'pe-vars-box', class: 'pe-vars-box' });

    function peRenderVarFieldsPreserve() {
      peRenderVarFields();
    }

    const preview = h('pre', { id: 'pe-preview', class: 'pe-preview' });
    const prevTokens = h('span', { id: 'pe-preview-tokens', class: 'pe-token-count' });
    const histSel = h('select', { id: 'pe-history-select', 'aria-label': 'Saved revisions' }, h('option', { value: '', text: 'No saved revisions yet' }));
    const histBtn = makeButton('Restore version', 'secondary-btn', () => {
      const name = normalizePromptNameInput(doc.getElementById('pe-name-input')?.value || '') || '';
      const idx = Number(histSel.value);
      const rev = restorePromptRevision(peMetaFor(name).history, idx);
      const st = doc.getElementById('pe-status');
      if (!rev) {
        if (st) st.textContent = 'Select a saved revision to restore.';
        return;
      }
      if (nameInput && rev.name) nameInput.value = rev.name;
      ta.value = rev.template;
      peRenderVarFields();
      peUpdatePreview();
      if (st) st.textContent = 'Revision loaded into editor. Click Save template to save it as current.';
    }, { id: 'pe-history-restore-btn' });

    const saveBtn = makeButton('Save template', '', () => { peSaveTemplateAction(); }, { id: 'pe-save-template-btn' });
    const insertBtn = makeButton('Insert preview into composer', 'secondary-btn', () => {
      const text = String(preview.textContent || '').trim();
      if (!text) { notify('Nothing to insert: preview is empty', 'error'); return; }
      getCore()?.insertIntoComposer?.(text, { replace: true });
      closeDialog(doc.getElementById('prompt-editor-dialog'));
      notify('Prompt inserted into composer', 'success');
    }, { id: 'pe-insert-btn' });
    const runBtn = makeButton('Run now', 'secondary-btn', async () => {
      const text = String(preview.textContent || '').trim();
      if (!text) { notify('Nothing to run: preview is empty', 'error'); return; }
      const core = getCore();
      closeDialog(doc.getElementById('prompt-editor-dialog'));
      if (typeof core?.sendPrompt === 'function') {
        const res = await core.sendPrompt(text, {});
        if (!res?.ok && res?.error === 'Busy') {
          core.insertIntoComposer?.(text, { replace: true });
          notify('Chat is busy: prompt placed in composer instead', 'info');
        }
      } else {
        core?.insertIntoComposer?.(text, { replace: true });
      }
    }, { id: 'pe-run-btn' });
    const copyBtn = makeButton('Copy preview', 'secondary-btn', async () => {
      const ok = await peCopyToClipboard(String(preview.textContent || ''));
      notify(ok ? 'Preview copied to clipboard' : 'Could not copy automatically; select text manually', ok ? 'success' : 'error');
    }, { id: 'pe-copy-btn' });

    const rightCol = h('div', { class: 'pe-editor-col' },
      h('label', { class: 'field-wide' }, h('span', { text: 'Slash command name' }), nameInput),
      h('label', { class: 'field-wide' }, h('span', { text: 'Template text' }), ta),
      h('div', { class: 'pe-subhead', text: 'Template variables' }),
      stBox,
      h('div', { class: 'pe-subhead-row' }, h('span', { class: 'pe-subhead', text: 'Live preview' }), prevTokens),
      preview,
      h('div', { class: 'pe-history-row' }, histSel, histBtn),
      h('div', { class: 'modal-actions pe-action-wrap' }, saveBtn, insertBtn, runBtn, copyBtn),
    );

    const tplPane = h('div', { id: 'pe-templates-pane', class: 'pe-pane hidden' },
      h('div', { class: 'pe-grid' }, leftCol, rightCol),
    );
    body.appendChild(tplPane);

    body.appendChild(h('div', { id: 'pe-status', class: 'modal-status', role: 'status', 'aria-live': 'polite' }));

    // Keyboard shortcuts inside editor textareas: Ctrl/Cmd+Enter applies or inserts.
    sysText.addEventListener('keydown', (ev) => {
      if ((ev.ctrlKey || ev.metaKey) && ev.key === 'Enter') {
        ev.preventDefault();
        applyBtn.click();
      }
    });
    ta.addEventListener('keydown', (ev) => {
      if ((ev.ctrlKey || ev.metaKey) && ev.key === 'Enter') {
        ev.preventDefault();
        insertBtn.click();
      }
    });
  };

  const dlg = ensureDialog('prompt-editor-dialog', 'Prompt editor', true, bodyBuilder);
  return dlg;
}

function openPromptEditor(opts = {}) {
  const doc = globalThis.document;
  if (!doc) return false;
  const core = getCore();
  const dlg = buildPromptEditorDialog();
  if (!dlg) return false;
  // Close other modal dialogs so stacked modals never intercept clicks.
  doc.querySelectorAll('dialog[open]').forEach((other) => {
    if (other !== dlg && other.id !== 'tool-approval-dialog') closeDialog(other);
  });
  const sysText = doc.getElementById('pe-system-text');
  const active = core?.getActiveThread?.();
  const formSys = doc.getElementById('system-prompt')?.value;
  const currentSys = opts.systemText !== undefined ? String(opts.systemText) : String(active?.systemPrompt ?? formSys ?? '');
  if (sysText) {
    sysText.value = currentSys;
    sysText.dispatchEvent(new Event('input'));
  }
  peRenderLibraryList();
  if (opts.templateName) {
    const found = peLibraryList().find((p) => p.name === opts.templateName);
    if (found) peLoadTemplateIntoEditor(found);
  } else if (opts.prefillTemplate !== undefined) {
    peNewTemplateForm(String(opts.prefillTemplate || ''));
  }
  peSwitchTab(opts.tab || 'system');
  showDialog(dlg);
  const focusTarget = opts.tab === 'templates' ? doc.getElementById('pe-name-input') : doc.getElementById('pe-system-text');
  try { focusTarget?.focus(); } catch (_) { /* focus optional */ }
  return true;
}

function buildPromptEditorButtons() {
  const doc = globalThis.document;
  const controls = doc.querySelector('.topbar .controls');
  if (controls && !doc.getElementById('prompt-editor-btn')) {
    const btn = makeButton('Prompt editor', 'secondary-btn', () => openPromptEditor(), {
      id: 'prompt-editor-btn',
      title: 'Prompt editor (Alt+P or /prompteditor)',
    });
    controls.insertBefore(btn, controls.firstChild);
  }
  const sysPrompt = doc.getElementById('system-prompt');
  if (sysPrompt && sysPrompt.parentNode && !doc.getElementById('system-prompt-editor-btn')) {
    const wrap = sysPrompt.parentNode;
    const b = makeButton('Open in prompt editor', 'secondary-btn pe-inline-open-btn', () => openPromptEditor({ tab: 'system' }), { id: 'system-prompt-editor-btn' });
    wrap.appendChild(b);
  }
  const promptsBody = doc.querySelector('#prompts-dialog .modal-body');
  if (promptsBody && !doc.getElementById('open-pe-from-prompts-btn')) {
    const b = makeButton('Open in Prompt Editor', 'secondary-btn', () => openPromptEditor({ tab: 'templates' }), { id: 'open-pe-from-prompts-btn' });
    promptsBody.insertBefore(b, promptsBody.children[1] || null);
  }
  if (typeof window !== 'undefined' && !window.__cbPeShortcutBound) {
    window.__cbPeShortcutBound = true;
    window.addEventListener('keydown', (ev) => {
      if (ev.altKey && !ev.ctrlKey && !ev.metaKey && (ev.key === 'p' || ev.key === 'P' || ev.code === 'KeyP')) {
        ev.preventDefault();
        openPromptEditor();
      }
    });
  }
}

// Pack3ChatImpl public object
const Pack3ChatImpl = {
  _inited: false,
  core: null,

  init(core) {
    if (chatInited || this._inited) return true;
    this._inited = true;
    chatInited = true;
    this.core = core || globalThis.CowabungaCore || null;
    coreRef = this.core;
    if (typeof document === 'undefined') return true;
    bootChatDom();
    return true;
  },

  handleSlash: handleSlashImpl,
  handleWebSearchRequest: handleWebSearchRequestImpl,
  onComposerSubmitDuringStream: onComposerSubmitDuringStreamImpl,
  buildExtraBody: buildExtraBodyChat,
  decorateMessageBubble: decorateBubble,
  onStreamProgress: onStreamProgressImpl,
  onTurnComplete: onTurnCompleteChatImpl,
  onComposerInput: onComposerInputImpl,
  onComposerKeydown: onComposerKeydownImpl,
  applyPersona,
  runCompaction,
  speakText,
  openCompare,
  openArena,
  openCouncil,
  openPersonas,
  openJsonDialog,
  openPromptEditor,
};

function safeMethodCall(impl, method, args, fallback) {
  try {
    if (impl && typeof impl[method] === 'function') {
      return impl[method].apply(impl, args);
    }
  } catch (_) {}
  return fallback;
}

const CowabungaPack3 = {
  async handleSlash(name, args) {
    const r1 = await Promise.resolve(safeMethodCall(chatRef(), 'handleSlash', [name, args], false)).catch(() => false);
    if (r1) return r1;
    const r2 = await Promise.resolve(safeMethodCall(adminRef(), 'handleSlash', [name, args], false)).catch(() => false);
    return r2 || false;
  },

  async handleWebSearchRequest(query) {
    const r = await Promise.resolve(safeMethodCall(chatRef(), 'handleWebSearchRequest', [query], false)).catch(() => false);
    return Boolean(r);
  },

  async onComposerSubmitDuringStream(text) {
    const r = await Promise.resolve(safeMethodCall(chatRef(), 'onComposerSubmitDuringStream', [text], false)).catch(() => false);
    return Boolean(r);
  },

  getExtraTools(thread) {
    const lists = [];
    const adminTools = safeMethodCall(adminRef(), 'getExtraTools', [thread], []);
    if (Array.isArray(adminTools)) lists.push(adminTools);
    const chatTools = safeMethodCall(chatRef(), 'getExtraTools', [thread], []);
    if (Array.isArray(chatTools)) lists.push(chatTools);
    const seen = new Set();
    const out = [];
    for (const list of lists) {
      for (const t of list) {
        const fnName = t?.function?.name;
        if (typeof fnName !== 'string' || !fnName || seen.has(fnName)) continue;
        seen.add(fnName);
        out.push(t);
        if (out.length >= 12) return out;
      }
    }
    return out;
  },

  async approveToolCall(name, argsJson, ctx) {
    const admin = adminRef();
    if (!admin || typeof admin.approveToolCall !== 'function') return false;
    try {
      return Boolean(await admin.approveToolCall(name, argsJson, ctx));
    } catch (_) {
      return false;
    }
  },

  async executeTool(name, argsJson, ctx) {
    try {
      const admin = adminRef();
      if (!admin || typeof admin.executeTool !== 'function') return 'Tool execution is unavailable (admin module not loaded).';
      const res = await admin.executeTool(name, argsJson, ctx);
      return typeof res === 'string' ? res : JSON.stringify(res);
    } catch (err) {
      return `Tool error: ${String(err?.message || err)}`;
    }
  },

  buildExtraBody(thread) {
    const c = safeMethodCall(chatRef(), 'buildExtraBody', [thread], {});
    const a = safeMethodCall(adminRef(), 'buildExtraBody', [thread], {});
    return {
      ...(isPlainObject(c) ? c : {}),
      ...(isPlainObject(a) ? a : {}),
    };
  },

  decorateMessageBubble(el, msg, ctx) {
    for (const impl of [chatRef(), adminRef()]) {
      try {
        if (impl && typeof impl.decorateMessageBubble === 'function') {
          const r = impl.decorateMessageBubble(el, msg, ctx);
          if (r && typeof r.catch === 'function') r.catch(() => {});
        }
      } catch (_) {}
    }
  },

  onStreamProgress(info) {
    try { safeMethodCall(chatRef(), 'onStreamProgress', [info], undefined); } catch (_) {}
  },

  onTurnComplete(info) {
    try {
      const r = safeMethodCall(chatRef(), 'onTurnComplete', [info], undefined);
      if (r && typeof r.catch === 'function') r.catch(() => {});
    } catch (_) {}
    try {
      const admin = adminRef();
      if (admin && typeof admin.onTurnComplete === 'function') {
        const r = admin.onTurnComplete(info);
        if (r && typeof r.catch === 'function') r.catch(() => {});
      }
    } catch (_) {}
  },

  onComposerInput(el) {
    try { safeMethodCall(chatRef(), 'onComposerInput', [el], undefined); } catch (_) {}
  },

  onComposerKeydown(ev) {
    try { return Boolean(safeMethodCall(chatRef(), 'onComposerKeydown', [ev], false)); } catch (_) { return false; }
  },

  openCommandPalette() {
    const admin = adminRef();
    if (!admin || typeof admin.openCommandPalette !== 'function') return false;
    try {
      const r = admin.openCommandPalette();
      if (r && typeof r.catch === 'function') r.catch(() => {});
      return true;
    } catch (_) {
      return false;
    }
  },
};

function injectButtonOnce(id, label, container, onClick, className = 'secondary-btn') {
  const doc = globalThis.document;
  if (!doc || doc.getElementById(id)) return doc.getElementById(id);
  if (!container) return null;
  const btn = makeButton(label, className, onClick, { id });
  container.appendChild(btn);
  return btn;
}

function buildPersonaBadge() {
  const doc = globalThis.document;
  if (doc.getElementById('persona-active-badge')) return;
  const badge = h('span', { id: 'persona-active-badge', class: 'persona-badge hidden', style: 'display:inline-flex;align-items:center;gap:6px;cursor:pointer;padding:3px 10px;border-radius:999px;font-size:12px;background:rgba(79,209,197,.14);' });
  badge.title = 'Click to manage personas';
  badge.addEventListener('click', () => openPersonas());
  const brand = doc.querySelector('.topbar .brand');
  if (brand) brand.appendChild(badge);
  else doc.querySelector('#branch-bar')?.before(badge) || doc.body.appendChild(badge);
}

function buildLiveShareControls() {
  const doc = globalThis.document;
  const shareBtn = doc.getElementById('share-chat-btn');
  let liveBtn = doc.getElementById('live-share-btn');
  if (!liveBtn) {
    liveBtn = makeButton('Live share', 'secondary-btn', () => { createLiveShare(); }, { id: 'live-share-btn', title: 'Create a live-updating public share link' });
    if (shareBtn && shareBtn.parentNode) shareBtn.after(liveBtn);
    else {
      const parent = doc.querySelector('.params-actions-btns') || doc.querySelector('.turn-actions-bar');
      if (parent) parent.appendChild(liveBtn);
    }
  }
  buildLiveShareBox();
}

function buildJsonModeButton() {
  const doc = globalThis.document;
  if (doc.getElementById('json-mode-btn')) return;
  const parent = doc.querySelector('.turn-actions-bar') || doc.querySelector('.params-actions-btns');
  if (!parent) return;
  parent.appendChild(makeButton('JSON mode', 'secondary-btn', () => openJsonDialog(), {
    id: 'json-mode-btn', title: 'Structured JSON output mode and schema presets',
  }));
}

function buildQueueBarElement() {
  const doc = globalThis.document;
  if (doc.getElementById('queue-bar')) return;
  const bar = h('div', { id: 'queue-bar', class: 'queue-bar hidden' });
  const composer = doc.getElementById('composer');
  if (composer && composer.parentNode) composer.parentNode.insertBefore(bar, composer);
  else doc.querySelector('footer.composer-wrap')?.appendChild(bar);
}

function bootChatDom() {
  const doc = globalThis.document;
  const core = getCore();

  personas = loadPersonasLocal();
  loadFeedbackCache();

  const safeStep = (label, fn) => {
    try { fn(); } catch (err) {
      console.error(`Pack3 chat init step failed (${label}):`, err);
      try { core?.showToast?.(`Chat feature "${label}" failed to start`, 'error'); } catch (_) {}
    }
  };

  safeStep('sidebar buttons', () => {
    const side = doc.querySelector('.sidebar-tools');
    if (side) {
      injectButtonOnce('personas-btn', 'Personas', side, () => openPersonas());
      injectButtonOnce('arena-btn', 'Arena', side, () => openArena());
      injectButtonOnce('council-btn', 'Council', side, () => openCouncil());
    }
  });

  safeStep('toolbar buttons', () => {
    const bar = doc.querySelector('.turn-actions-bar');
    if (bar) {
      injectButtonOnce('compare-replies-btn', 'Compare variants', bar, () => openCompare());
      injectButtonOnce('compact-chat-btn', 'Summarize / compact', bar, () => { runCompaction(); });
      injectButtonOnce('outline-btn', 'Outline', bar, () => toggleOutline());
      injectButtonOnce('bookmarks-filter-btn', 'Bookmarks', bar, () => toggleBookmarksFilter());
      doc.getElementById('bookmarks-filter-btn')?.setAttribute('aria-pressed', bookmarkFilterActive ? 'true' : 'false');
    }
  });

  safeStep('prompt editor', () => { buildPromptEditorButtons(); });
  safeStep('live share & json buttons', () => {
    buildLiveShareControls();
    buildJsonModeButton();
  });

  safeStep('voice buttons', () => {
    const attach = doc.querySelector('.composer-attach-bar');
    if (attach) {
      injectButtonOnce('voice-mode-btn', 'Voice mode', attach, () => openVoiceMode());
      const micBtn = injectButtonOnce('server-mic-btn', 'Studio mic', attach, () => {
        if (serverMic.recording) stopServerMicRecording();
        else startServerMicRecording();
      });
      if (micBtn) micBtn.setAttribute('aria-pressed', 'false');
      if (!doc.getElementById('voice-status')) attach.appendChild(h('span', { id: 'voice-status', class: 'voice-status', role: 'status' }));
      const ctxBtn = injectButtonOnce('context-details-btn', 'Context stats', attach, () => toggleContextBreakdownPanel());
      void ctxBtn;
    }
  });

  safeStep('context meter', () => {
    const meter = doc.querySelector('.context-meter');
    if (meter) {
      meter.style.cursor = 'pointer';
      meter.title = 'Click for context token breakdown';
      meter.addEventListener('click', (ev) => {
        ev.stopPropagation();
        toggleContextBreakdownPanel();
      });
    }
    buildContextWarningBanner();
    buildContextBreakdownPanel();
    updateContextWarning();
  });

  safeStep('queue & mentions', () => {
    buildQueueBarElement();
    ensureMentionPopup();
    const promptEl = doc.getElementById('prompt');
    if (promptEl) {
      promptEl.addEventListener('blur', () => {
        setTimeout(() => {
          if (doc.activeElement !== promptEl && !doc.getElementById('mention-popup')?.matches(':hover')) closeMentionPopup();
        }, 150);
      });
    }
  });

  safeStep('persona badge', () => {
    buildPersonaBadge();
    refreshPersonaBadge(true);
  });

  safeStep('dialogs prebuild', () => {
    buildCompareDialog();
    buildArenaDialog();
    buildCouncilDialog();
    buildPersonasDialog();
    buildJsonDialog();
    buildVoiceModeDialog();
  });

  safeStep('background sync', () => {
    pullServerPersonas();
    syncLiveShareBoxForActiveThread();
  });

  doc.addEventListener('click', (ev) => {
    const target = ev.target;
    if (!target || typeof target.closest !== 'function') return;
    if (target.closest('#thread-list') || target.closest('#new-chat')) {
      setTimeout(() => {
        lastWebOptsThreadId = null;
        syncLiveShareBoxForActiveThread();
        refreshPersonaBadge();
        renderQueueBar();
        applyBookmarkFilterToDom();
      }, 60);
    }
  });

  setInterval(() => {
    try {
      if (doc.visibilityState && doc.visibilityState !== 'visible') return;
      updateContextWarning();
    } catch (_) {}
  }, 4000);

  setInterval(() => {
    try {
      const activeTid = core?.getActiveThreadId?.() || core?.getActiveThread?.()?.id || '';
      if (activeTid !== lastLiveShareThreadId) syncLiveShareBoxForActiveThread();
      refreshPersonaBadge();
      if (activeTid !== lastWebOptsThreadId && !doc.getElementById('web-depth-details')?.open) {
        syncWebDepthInputsFromThread();
      }
    } catch (_) {}
  }, 2000);

  buildWebDepthBox();
  syncWebDepthInputsFromThread();
}

globalThis.Pack3ChatImpl = Pack3ChatImpl;
globalThis.CowabungaPack3 = CowabungaPack3;
globalThis.Pack3ChatPure = {
  feedbackKeyFor,
  precedingUserContent,
  webOptsPayloadFromThread,
  normalizeWebOpts,
  buildSearchContextBlock,
  buildCouncilSynthesisPrompt,
  buildShareSnapshot,
  computeRms,
  computeNextVadState,
  downsampleBuffer,
  pcmToWav: pcmToWavBytesLocal,
  pcmToWavBytes: pcmToWavBytesLocal,
  pcmToWavBytesLocal,
  toBase64,
  encodeWavBase64,
  conversationTranscript,
  buildTranscriptForCompaction: conversationTranscript,
  stripCodeForSpeech,
  buildTemplateVarFormFields,
  jsonSchemaPresets: JSON_PRESETS,
  DEFAULT_WEB_OPTS,
  extractMentionQuery: extractMentionQueryLocal,
  collectTemplateVarNames,
  renderPromptPreview,
  pushPromptRevision,
  restorePromptRevision,
  normalizePromptNameInput,
  estimateEditorTokens,
};

if (typeof window !== 'undefined') {
  window.Pack3ChatImpl = Pack3ChatImpl;
  window.CowabungaPack3 = CowabungaPack3;
}

if (typeof window !== 'undefined' && typeof document !== 'undefined') {
  const runAdminInit = () => {
    const admin = globalThis.Pack3AdminImpl;
    if (!admin || typeof admin.init !== 'function') return false;
    try {
      if (!admin._inited) admin.init(globalThis.CowabungaCore);
    } catch (err) {
      console.error('Pack3 admin init failed:', err);
      try { globalThis.CowabungaCore?.showToast?.('Admin extensions failed to start', 'error'); } catch (_) {}
    }
    return true;
  };

  const bootAll = () => {
    if (globalThis.__cbPack3Booted) return;
    globalThis.__cbPack3Booted = true;
    const core = globalThis.CowabungaCore;
    try {
      Pack3ChatImpl.init(core);
    } catch (err) {
      console.error('Pack3 chat init failed:', err);
      try { core?.showToast?.('Chat extensions failed to start', 'error'); } catch (_) {}
    }
    if (!runAdminInit()) {
      setTimeout(() => { runAdminInit(); }, 500);
    }
  };

  window.addEventListener('load', bootAll, { once: true });
  setTimeout(bootAll, 1500);
  if (document.readyState === 'complete') {
    setTimeout(bootAll, 0);
  }
}
