// CowabungaAI WebUI client logic.
// Pure state, SSE, markdown, and run-control functions are exported for Node tests.
// DOM initialization only runs in a browser environment.

export const STORAGE_KEY = 'cowabunga_ui_threads_v1';
export const STORAGE_VERSION = 1;
export const REASONING_EFFORTS = ['low', 'high', 'xhigh', 'off', 'none'];

export function escapeHtml(value) {
  return String(value ?? '')
    .replaceAll('&', '&amp;')
    .replaceAll('<', '&lt;')
    .replaceAll('>', '&gt;')
    .replaceAll('"', '&quot;')
    .replaceAll("'", '&#39;');
}

export function sanitizeHref(rawHref) {
  const candidate = String(rawHref ?? '').trim();
  if (!candidate || /[\u0000-\u0020]/.test(candidate)) return null;
  try {
    const u = new URL(candidate);
    if (u.protocol !== 'http:' && u.protocol !== 'https:') return null;
    if (!u.hostname) return null;
    return u.toString();
  } catch {
    return null;
  }
}

function findUnescapedBacktick(text, fromIndex) {
  let i = fromIndex;
  while (i < text.length) {
    const idx = text.indexOf('`', i);
    if (idx === -1) return -1;
    let slashes = 0;
    for (let j = idx - 1; j >= 0 && text[j] === '\\'; j -= 1) slashes += 1;
    if (slashes % 2 === 0) return idx;
    i = idx + 1;
  }
  return -1;
}

export function parseInline(text) {
  const s = String(text ?? '');
  const tokens = [];
  let i = 0;
  let plainStart = 0;

  const pushText = (chunk) => {
    if (!chunk) return;
    if (tokens.length && tokens[tokens.length - 1].type === 'text') {
      tokens[tokens.length - 1].text += chunk;
    } else {
      tokens.push({ type: 'text', text: chunk });
    }
  };

  while (i < s.length) {
    if (s[i] === '\\' && i + 1 < s.length && '`\\*[]_()'.includes(s[i + 1])) {
      pushText(s.slice(plainStart, i) + s[i + 1]);
      i += 2;
      plainStart = i;
      continue;
    }
    if (s[i] === '`') {
      const end = findUnescapedBacktick(s, i + 1);
      if (end !== -1) {
        pushText(s.slice(plainStart, i));
        tokens.push({ type: 'code', text: s.slice(i + 1, end) });
        i = end + 1;
        plainStart = i;
        continue;
      }
    }
    if (s[i] === '*' && s[i + 1] === '*') {
      const end = s.indexOf('**', i + 2);
      if (end !== -1 && end > i + 2) {
        pushText(s.slice(plainStart, i));
        tokens.push({ type: 'strong', text: s.slice(i + 2, end) });
        i = end + 2;
        plainStart = i;
        continue;
      }
    }
    if (s[i] === '*' || s[i] === '_') {
      const ch = s[i];
      const end = s.indexOf(ch, i + 1);
      if (end !== -1 && end > i + 1 && !/\s/.test(s[i + 1])) {
        pushText(s.slice(plainStart, i));
        tokens.push({ type: 'em', text: s.slice(i + 1, end) });
        i = end + 1;
        plainStart = i;
        continue;
      }
    }
    if (s[i] === '[') {
      const closeBracket = s.indexOf('](', i + 1);
      if (closeBracket !== -1 && closeBracket > i + 1) {
        const closeParen = s.indexOf(')', closeBracket + 2);
        if (closeParen !== -1) {
          const label = s.slice(i + 1, closeBracket);
          const rawUrl = s.slice(closeBracket + 2, closeParen);
          const safeUrl = sanitizeHref(rawUrl);
          pushText(s.slice(plainStart, i));
          if (safeUrl) {
            tokens.push({ type: 'link', href: safeUrl, text: label });
          } else {
            pushText(label);
          }
          i = closeParen + 1;
          plainStart = i;
          continue;
        }
      }
    }
    i += 1;
  }
  pushText(s.slice(plainStart));
  return tokens;
}

function isTableSeparator(line) {
  if (!line.includes('|')) return false;
  const cells = line.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());
  return cells.length > 0 && cells.every((c) => /^:?-{3,}:?$/.test(c));
}

function splitTableRow(line) {
  return line.trim().replace(/^\||\|$/g, '').split('|').map((c) => c.trim());
}

export function parseMarkdown(text) {
  const lines = String(text ?? '').replace(/\r\n/g, '\n').split('\n');
  const blocks = [];
  let i = 0;

  while (i < lines.length) {
    const line = lines[i];
    if (!line.trim()) {
      i += 1;
      continue;
    }

    const fenceMatch = line.match(/^\s*(`{3,}|~{3,})\s*([^\s`]*)?.*$/);
    if (fenceMatch) {
      const fenceChar = fenceMatch[1][0];
      const fenceLen = fenceMatch[1].length;
      const lang = (fenceMatch[2] || '').trim();
      i += 1;
      const codeLines = [];
      while (i < lines.length) {
        const closeMatch = lines[i].match(/^\s*(`{3,}|~{3,})\s*$/);
        if (closeMatch && closeMatch[1][0] === fenceChar && closeMatch[1].length >= fenceLen) {
          i += 1;
          break;
        }
        codeLines.push(lines[i]);
        i += 1;
      }
      blocks.push({ type: 'code', lang, code: codeLines.join('\n') });
      continue;
    }

    const heading = line.match(/^(#{1,6})\s+(.+?)\s*#*$/);
    if (heading) {
      blocks.push({ type: 'heading', level: heading[1].length, text: heading[2] });
      i += 1;
      continue;
    }

    if (i + 1 < lines.length && line.includes('|') && isTableSeparator(lines[i + 1])) {
      const headers = splitTableRow(line);
      i += 2;
      const rows = [];
      while (i < lines.length && lines[i].trim() && lines[i].includes('|')) {
        rows.push(splitTableRow(lines[i]));
        i += 1;
      }
      blocks.push({ type: 'table', headers, rows });
      continue;
    }

    if (/^\s*[-*+]\s+/.test(line)) {
      const items = [];
      while (i < lines.length && /^\s*[-*+]\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*[-*+]\s+/, ''));
        i += 1;
      }
      blocks.push({ type: 'ul', items });
      continue;
    }

    if (/^\s*\d+\.\s+/.test(line)) {
      const items = [];
      while (i < lines.length && /^\s*\d+\.\s+/.test(lines[i])) {
        items.push(lines[i].replace(/^\s*\d+\.\s+/, ''));
        i += 1;
      }
      blocks.push({ type: 'ol', items });
      continue;
    }

    const paraLines = [];
    while (i < lines.length && lines[i].trim()) {
      const next = lines[i];
      if (paraLines.length > 0 && (
        /^\s*(`{3,}|~{3,})/.test(next)
        || /^(#{1,6})\s+/.test(next)
        || /^\s*[-*+]\s+/.test(next)
        || /^\s*\d+\.\s+/.test(next)
      )) {
        break;
      }
      paraLines.push(next);
      i += 1;
    }
    blocks.push({ type: 'p', text: paraLines.join('\n') });
  }

  return blocks;
}

export function copyTextFallback(doc, text) {
  try {
    if (!doc || !doc.createElement || !doc.body) return false;
    const ta = doc.createElement('textarea');
    ta.value = text;
    if (ta.style) ta.style.position = 'fixed';
    if (ta.style) ta.style.left = '-9999px';
    doc.body.appendChild(ta);
    ta.select?.();
    const ok = typeof doc.execCommand === 'function' ? doc.execCommand('copy') : false;
    ta.remove?.();
    return ok;
  } catch {
    return false;
  }
}

export function copyTextToClipboard(text, button, doc = globalThis.document, nav = globalThis.navigator) {
  const showCopied = () => {
    if (!button) return;
    const original = button.getAttribute?.('data-label') || button.textContent || 'Copy';
    button.setAttribute?.('data-label', original);
    button.textContent = 'Copied';
    setTimeout(() => { button.textContent = original; }, 1500);
  };
  if (nav?.clipboard?.writeText) {
    return nav.clipboard.writeText(text).then(() => {
      showCopied();
      return true;
    }).catch(() => {
      const ok = copyTextFallback(doc, text);
      if (ok) showCopied();
      return ok;
    });
  }
  const ok = copyTextFallback(doc, text);
  if (ok) showCopied();
  return Promise.resolve(ok);
}

export function renderMarkdownInto(container, text, doc = globalThis.document, hooks = {}) {
  if (!container || !doc) return container;
  container.replaceChildren();

  const appendInline = (parent, inlineText) => {
    for (const tok of parseInline(inlineText)) {
      if (tok.type === 'text') {
        parent.appendChild(doc.createTextNode(tok.text));
      } else if (tok.type === 'code') {
        const el = doc.createElement('code');
        el.textContent = tok.text;
        parent.appendChild(el);
      } else if (tok.type === 'strong') {
        const el = doc.createElement('strong');
        el.textContent = tok.text;
        parent.appendChild(el);
      } else if (tok.type === 'em') {
        const el = doc.createElement('em');
        el.textContent = tok.text;
        parent.appendChild(el);
      } else if (tok.type === 'link') {
        const safe = sanitizeHref(tok.href);
        if (safe) {
          const a = doc.createElement('a');
          a.setAttribute('href', safe);
          a.setAttribute('rel', 'noopener noreferrer');
          a.setAttribute('target', '_blank');
          a.textContent = tok.text;
          parent.appendChild(a);
        } else {
          parent.appendChild(doc.createTextNode(tok.text));
        }
      }
    }
  };

  for (const block of parseMarkdown(text)) {
    if (block.type === 'code') {
      const wrapper = doc.createElement('div');
      wrapper.className = 'code-block';
      const header = doc.createElement('div');
      header.className = 'code-header';
      const langSpan = doc.createElement('span');
      langSpan.className = 'code-lang';
      langSpan.textContent = block.lang || 'code';
      const copyBtn = doc.createElement('button');
      copyBtn.type = 'button';
      copyBtn.className = 'code-copy';
      copyBtn.textContent = 'Copy';
      const codeBody = block.code;
      copyBtn.addEventListener('click', () => {
        if (hooks.onCopyCode) {
          hooks.onCopyCode(codeBody, copyBtn);
        } else {
          copyTextToClipboard(codeBody, copyBtn, doc);
        }
      });
      header.appendChild(langSpan);
      header.appendChild(copyBtn);
      const pre = doc.createElement('pre');
      const codeEl = doc.createElement('code');
      codeEl.textContent = codeBody;
      pre.appendChild(codeEl);
      wrapper.appendChild(header);
      wrapper.appendChild(pre);
      container.appendChild(wrapper);
    } else if (block.type === 'heading') {
      const h = doc.createElement(`h${Math.min(6, Math.max(1, block.level))}`);
      appendInline(h, block.text);
      container.appendChild(h);
    } else if (block.type === 'ul' || block.type === 'ol') {
      const list = doc.createElement(block.type);
      for (const item of block.items) {
        const li = doc.createElement('li');
        appendInline(li, item);
        list.appendChild(li);
      }
      container.appendChild(list);
    } else if (block.type === 'table') {
      const table = doc.createElement('table');
      const thead = doc.createElement('thead');
      const hr = doc.createElement('tr');
      for (const cell of block.headers) {
        const th = doc.createElement('th');
        appendInline(th, cell);
        hr.appendChild(th);
      }
      thead.appendChild(hr);
      table.appendChild(thead);
      const tbody = doc.createElement('tbody');
      for (const row of block.rows) {
        const tr = doc.createElement('tr');
        for (let c = 0; c < block.headers.length; c += 1) {
          const td = doc.createElement('td');
          appendInline(td, row[c] ?? '');
          tr.appendChild(td);
        }
        tbody.appendChild(tr);
      }
      table.appendChild(tbody);
      container.appendChild(table);
    } else {
      const p = doc.createElement('p');
      appendInline(p, block.text);
      container.appendChild(p);
    }
  }
  return container;
}

export function truncateAtWord(text, maxChars) {
  const s = String(text ?? '').replace(/\s+/g, ' ').trim();
  if (s.length <= maxChars) return s;
  const hard = s.slice(0, Math.max(1, maxChars - 1));
  const lastSpace = hard.lastIndexOf(' ');
  const cut = lastSpace >= Math.floor(maxChars * 0.5) ? hard.slice(0, lastSpace) : hard;
  return cut.replace(/[\s.,;:'"()\[\]-]+$/u, '') + '...';
}

export function formatHttpError(status, rawBody, maxDetail = 220) {
  const code = Number(status) || 0;
  let msg = '';
  const raw = typeof rawBody === 'string' ? rawBody : '';
  try {
    const body = JSON.parse(raw);
    if (body && typeof body === 'object') {
      if (body.error && typeof body.error === 'object' && typeof body.error.message === 'string') {
        msg = body.error.message;
      } else if (typeof body.error === 'string') {
        msg = body.error;
      } else if (typeof body.message === 'string') {
        msg = body.message;
      }
    }
  } catch {
    // Not JSON: handle as plain text below, never dump raw HTML documents.
  }
  const looksHtml = /<!doctype|<html[\s>]/i.test(raw.trim());
  if (!msg && raw.trim() && !looksHtml) {
    msg = raw.replace(/<[^>]*>/g, ' ');
  }
  const clean = truncateAtWord(msg, maxDetail);
  const summary = clean
    ? `Error ${code}: ${clean}`
    : `Request failed (HTTP ${code})`;
  return { status: code, message: clean || `HTTP ${code} error`, summary, detail: null };
}

export function createSseParser({ maxEventChars = 1_048_576 } = {}) {
  let lineBuf = '';
  let dataLines = [];
  let dataChars = 0;
  const parser = { overflowed: false };

  const processLine = (rawLine, events) => {
    const line = rawLine.endsWith('\r') ? rawLine.slice(0, -1) : rawLine;
    if (line === '') {
      if (dataLines.length > 0) {
        events.push(dataLines.join('\n'));
        dataLines = [];
        dataChars = 0;
      }
      return;
    }
    if (line.startsWith(':')) return;
    if (line.startsWith('data:')) {
      if (parser.overflowed) return;
      const value = line.slice(5).replace(/^ /, '');
      dataLines.push(value);
      dataChars += value.length;
      if (dataChars > maxEventChars) {
        parser.overflowed = true;
        dataLines = [];
        dataChars = 0;
      }
    }
  };

  parser.feed = (text) => {
    const events = [];
    lineBuf += String(text ?? '');
    let idx = lineBuf.indexOf('\n');
    while (idx !== -1) {
      const line = lineBuf.slice(0, idx);
      lineBuf = lineBuf.slice(idx + 1);
      processLine(line, events);
      idx = lineBuf.indexOf('\n');
    }
    return events;
  };

  parser.flush = () => {
    const events = [];
    if (lineBuf.length > 0) {
      processLine(lineBuf, events);
      lineBuf = '';
    }
    if (dataLines.length > 0) {
      events.push(dataLines.join('\n'));
      dataLines = [];
      dataChars = 0;
    }
    return events;
  };

  return parser;
}

export function createStreamState() {
  return {
    content: '',
    reasoning: '',
    sawDone: false,
    sawFinishReason: false,
    finishReason: null,
    error: null,
    usage: null,
    chunks: 0,
  };
}

function extractErrorMessage(errField) {
  if (typeof errField === 'string' && errField.trim()) return truncateAtWord(errField, 240);
  if (errField && typeof errField === 'object') {
    if (typeof errField.message === 'string' && errField.message.trim()) {
      return truncateAtWord(errField.message, 240);
    }
  }
  return 'Upstream reported a stream error';
}

export function applyStreamPayload(state, payload) {
  const data = String(payload ?? '').trim();
  if (!data) return state;
  if (data === '[DONE]') {
    state.sawDone = true;
    return state;
  }
  let obj;
  try {
    obj = JSON.parse(data);
  } catch {
    state.error = state.error || 'Malformed stream data received from server';
    return state;
  }
  if (!obj || typeof obj !== 'object') {
    state.error = state.error || 'Unexpected non-object stream event';
    return state;
  }
  if (obj.error !== undefined && obj.error !== null) {
    state.error = extractErrorMessage(obj.error);
  }

  const choices = Array.isArray(obj.choices) ? obj.choices : [];
  const first = choices.length > 0 && choices[0] && typeof choices[0] === 'object' ? choices[0] : null;
  if (first) {
    const delta = first.delta && typeof first.delta === 'object' ? first.delta : {};
    if (typeof delta.reasoning_content === 'string' && delta.reasoning_content) {
      state.reasoning += delta.reasoning_content;
    }
    if (typeof delta.content === 'string' && delta.content) {
      state.content += delta.content;
    }
    if (first.finish_reason !== null && first.finish_reason !== undefined) {
      state.sawFinishReason = true;
      state.finishReason = String(first.finish_reason);
    }
  }
  if (obj.usage && typeof obj.usage === 'object') {
    state.usage = obj.usage;
  }
  state.chunks += 1;
  return state;
}

export async function consumeSseReader(reader, state, onUpdate) {
  const decoder = new TextDecoder('utf-8');
  const parser = createSseParser();

  const applyEvents = (events) => {
    for (const ev of events) {
      applyStreamPayload(state, ev);
    }
    if (events.length > 0) onUpdate?.(state);
  };

  while (true) {
    const { value, done } = await reader.read();
    if (done) {
      const tail = decoder.decode();
      if (tail) applyEvents(parser.feed(tail));
      applyEvents(parser.flush());
      break;
    }
    if (value && value.byteLength !== 0) {
      const text = decoder.decode(value, { stream: true });
      applyEvents(parser.feed(text));
    }
    if (parser.overflowed) {
      state.error = state.error || 'Stream event exceeded size limit';
      try { await reader.cancel?.(); } catch { /* ignore cancel errors */ }
      break;
    }
    if (state.error) {
      try { await reader.cancel?.(); } catch { /* ignore cancel errors */ }
      break;
    }
    if (state.sawDone) {
      try { await reader.cancel?.(); } catch { /* ignore cancel errors */ }
      break;
    }
  }
  return state;
}

export function isNearBottom(metrics, threshold = 80) {
  const sh = Number(metrics?.scrollHeight) || 0;
  const st = Number(metrics?.scrollTop) || 0;
  const ch = Number(metrics?.clientHeight) || 0;
  return sh - st - ch < threshold;
}

export function computePhase(state) {
  if (state.content.length > 0) return 'generating';
  if (state.reasoning.length > 0) return 'thinking';
  return 'connecting';
}

export function computePhaseLabel(state, elapsedSeconds = 0) {
  const secs = Math.max(0, Math.floor(elapsedSeconds));
  const phase = computePhase(state);
  if (phase === 'generating') return `Generating... (${secs}s)`;
  if (phase === 'thinking') return `Thinking... (${secs}s)`;
  return `Connecting... (${secs}s)`;
}

export function classifyStreamEnd(state, { stoppedByUser = false, preResponseError = null } = {}) {
  if (preResponseError) {
    const msg = typeof preResponseError === 'string' ? preResponseError : preResponseError.summary;
    return {
      kind: 'failed',
      status: 'error',
      badge: 'Failed to send',
      commitAssistant: false,
      keepVisible: false,
      removeUserBubble: false,
      markUserError: true,
      restorePrompt: true,
      retryable: true,
      incomplete: false,
      message: msg || 'Request failed',
      notice: msg || 'Request failed',
    };
  }
  if (stoppedByUser) {
    if (state.content === '' && state.reasoning === '') {
      return {
        kind: 'stopped-empty',
        status: null,
        badge: null,
        commitAssistant: false,
        keepVisible: false,
        removeUserBubble: true,
        markUserError: false,
        restorePrompt: true,
        retryable: false,
        incomplete: false,
        message: 'Stopped by user',
        notice: null,
      };
    }
    return {
      kind: 'stopped',
      status: 'stopped',
      badge: 'Stopped by user',
      commitAssistant: true,
      keepVisible: true,
      removeUserBubble: false,
      markUserError: false,
      restorePrompt: false,
      retryable: false,
      incomplete: true,
      message: 'Stopped by user',
      notice: null,
    };
  }
  if (state.error || (!state.sawDone && !state.sawFinishReason)) {
    const reason = state.error || 'Stream ended before completion marker';
    if (state.content === '' && state.reasoning === '') {
      return {
        kind: 'interrupted-empty',
        status: 'error',
        badge: 'Incomplete / interrupted',
        commitAssistant: false,
        keepVisible: false,
        removeUserBubble: false,
        markUserError: true,
        restorePrompt: true,
        retryable: true,
        incomplete: true,
        message: reason,
        notice: reason,
      };
    }
    return {
      kind: 'interrupted',
      status: 'interrupted',
      badge: 'Incomplete / interrupted',
      commitAssistant: true,
      keepVisible: true,
      removeUserBubble: false,
      markUserError: false,
      restorePrompt: false,
      retryable: true,
      incomplete: true,
      message: reason,
      notice: reason,
    };
  }

  if (state.finishReason && !['stop', 'tool_calls'].includes(state.finishReason)) {
    return {
      kind: 'truncated',
      status: 'truncated',
      badge: state.finishReason === 'length' ? 'Truncated (length limit)' : `Stopped: ${state.finishReason}`,
      commitAssistant: true,
      keepVisible: true,
      removeUserBubble: false,
      markUserError: false,
      restorePrompt: false,
      retryable: state.content === '',
      incomplete: true,
      message: state.finishReason,
      notice: null,
    };
  }
  if (state.content === '' && state.reasoning === '') {
    return {
      kind: 'empty-response',
      status: 'interrupted',
      badge: 'Empty response',
      commitAssistant: true,
      keepVisible: true,
      removeUserBubble: false,
      markUserError: false,
      restorePrompt: false,
      retryable: true,
      incomplete: true,
      message: 'Model returned an empty response',
      notice: 'Model returned an empty response.',
    };
  }
  return {
    kind: 'complete',
    status: 'complete',
    badge: null,
    commitAssistant: true,
    keepVisible: true,
    removeUserBubble: false,
    markUserError: false,
    restorePrompt: false,
    retryable: false,
    incomplete: false,
    message: 'Response complete',
    notice: null,
  };
}

export function createThread(id, model, title = 'New chat', now = Date.now()) {
  return { id, title, model, updatedAt: now, systemPrompt: '', messages: [] };
}

export function titleFromPrompt(text) {
  const firstLine = String(text ?? '').trim().split(/\r?\n/)[0] || 'New chat';
  return truncateAtWord(firstLine, 48) || 'New chat';
}

export function removeEmptyPlaceholder(container) {
  const placeholder = container?.querySelector?.('.empty');
  if (placeholder) placeholder.remove();
  return placeholder || null;
}

export function buildApiMessages(threadMessages, { systemPrompt = '' } = {}) {
  const out = [];
  if (typeof systemPrompt === 'string' && systemPrompt.trim()) {
    out.push({ role: 'system', content: systemPrompt });
  }
  const clean = (Array.isArray(threadMessages) ? threadMessages : [])
    .filter((m) => m && (m.role === 'user' || m.role === 'assistant')
      && m.status !== 'error' && m.excludeFromApi !== true
      && typeof m.content === 'string');

  let i = 0;
  while (i < clean.length) {
    const m = clean[i];
    if (m.role !== 'user' || !m.content.trim()) {
      i += 1;
      continue;
    }
    let j = i + 1;
    while (j < clean.length && clean[j].role !== 'user') j += 1;
    let answer = null;
    for (let k = i + 1; k < j; k += 1) {
      if (clean[k].role === 'assistant' && clean[k].content.trim()) {
        answer = clean[k];
        break;
      }
    }
    if (answer) {
      out.push({ role: 'user', content: m.content });
      out.push({ role: 'assistant', content: answer.content });
    } else if (j === clean.length) {
      out.push({ role: 'user', content: m.content });
    }
    i = j;
  }
  return out;
}

export function estimateTokensDefault(text) {
  return Math.ceil(String(text ?? '').length / 4);
}

export function applyTokenBudget(apiMessages, { contextWindow = 32768, maxTokens = 4096, estimateTokens = estimateTokensDefault } = {}) {
  const win = Math.max(512, Number(contextWindow) || 32768);
  let maxOut = Math.min(Math.max(1, Math.floor(Number(maxTokens) || 4096)), Math.max(1, win - 128));
  const msgs = apiMessages.map((m) => ({ role: m.role, content: m.content }));

  const tokensOf = () => msgs.reduce((sum, m) => sum + estimateTokens(m.content) + 4, 0);

  let promptTokens = tokensOf();
  while (promptTokens + maxOut > win - 32) {
    const firstUser = msgs.findIndex((m) => m.role === 'user');
    const lastUser = (() => {
      for (let k = msgs.length - 1; k >= 0; k -= 1) if (msgs[k].role === 'user') return k;
      return -1;
    })();
    if (firstUser === -1 || firstUser === lastUser) break;
    let removeEnd = firstUser + 1;
    while (removeEnd < msgs.length && msgs[removeEnd].role !== 'user') removeEnd += 1;
    if (removeEnd > lastUser) break;
    msgs.splice(firstUser, removeEnd - firstUser);
    promptTokens = tokensOf();
  }
  maxOut = Math.max(1, Math.min(maxOut, win - promptTokens - 16));
  return { messages: msgs, maxTokens: maxOut, promptTokens };
}

export function buildChatRequestBody({
  model,
  threadMessages,
  systemPrompt = '',
  maxTokens = 4096,
  temperature = null,
  topP = null,
  reasoningEffort = '',
  contextWindow = 32768,
  estimateTokens = undefined,
}) {
  const apiMessages = buildApiMessages(threadMessages, { systemPrompt });
  const budgeted = applyTokenBudget(apiMessages, { contextWindow, maxTokens, estimateTokens });
  const body = {
    model: typeof model === 'string' && model.trim() ? model : '',
    messages: budgeted.messages,
    stream: true,
    max_tokens: budgeted.maxTokens,
  };
  if (temperature !== null && temperature !== undefined && temperature !== '' && Number.isFinite(Number(temperature))) {
    const t = Number(temperature);
    if (t >= 0 && t <= 2) body.temperature = t;
  }
  if (topP !== null && topP !== undefined && topP !== '' && Number.isFinite(Number(topP))) {
    const p = Number(topP);
    if (p >= 0 && p <= 1) body.top_p = p;
  }
  if (typeof reasoningEffort === 'string' && REASONING_EFFORTS.includes(reasoningEffort)) {
    body.reasoning_effort = reasoningEffort;
  }
  return body;
}

export function deleteLastTurnMessages(messages) {
  const list = Array.isArray(messages) ? messages : [];
  let lastUser = -1;
  for (let i = list.length - 1; i >= 0; i -= 1) {
    if (list[i]?.role === 'user') { lastUser = i; break; }
  }
  if (lastUser === -1) return list.slice();
  return list.slice(0, lastUser);
}

export function planRegenerate(messages) {
  const list = Array.isArray(messages) ? messages : [];
  let lastUser = -1;
  for (let i = list.length - 1; i >= 0; i -= 1) {
    if (list[i]?.role === 'user') { lastUser = i; break; }
  }
  if (lastUser === -1) return { prompt: null, messages: list.slice() };
  return { prompt: list[lastUser].content, messages: list.slice(0, lastUser) };
}

export function restorePromptText(currentDraft, failedText) {
  if (typeof currentDraft === 'string' && currentDraft.trim().length > 0) return currentDraft;
  return String(failedText ?? '');
}

export function shouldSubmitOnEnter(eventLike, composingState = false) {
  if (!eventLike || eventLike.key !== 'Enter') return false;
  if (eventLike.shiftKey) return false;
  if (eventLike.isComposing || eventLike.keyCode === 229 || composingState) return false;
  return true;
}

export function badgeForMessage(m) {
  if (!m) return null;
  if (m.badge) return m.badge;
  if (m.status === 'stopped') return 'Stopped by user';
  if (m.status === 'interrupted') return 'Incomplete / interrupted';
  if (m.status === 'truncated') return 'Truncated (length limit)';
  if (m.status === 'error') return 'Failed to send';
  return null;
}

const VALID_MESSAGE_STATUSES = new Set(['complete', 'stopped', 'interrupted', 'error', 'truncated', 'sent']);

function sanitizeStoredMessage(m) {
  if (!m || (m.role !== 'user' && m.role !== 'assistant') || typeof m.content !== 'string') return null;
  let status = m.status === 'streaming'
    ? 'interrupted'
    : (VALID_MESSAGE_STATUSES.has(m.status) ? m.status : (m.role === 'assistant' ? 'complete' : 'sent'));
  if (status === 'sent' && m.role === 'assistant') status = 'complete';
  const clean = { role: m.role, content: m.content, status };
  if (typeof m.reasoning === 'string' && m.reasoning) clean.reasoning = m.reasoning;
  if (m.badge) clean.badge = String(m.badge).slice(0, 80);
  if (m.errorMessage) clean.errorMessage = String(m.errorMessage).slice(0, 600);
  if (m.notice) clean.notice = String(m.notice).slice(0, 600);
  if (typeof m.model === 'string') clean.model = m.model.slice(0, 200);
  if (m.usage && typeof m.usage === 'object') clean.usage = m.usage;
  if (status === 'interrupted' && !clean.badge) clean.badge = 'Incomplete / interrupted';
  if (status === 'stopped' && !clean.badge) clean.badge = 'Stopped by user';
  if (status === 'truncated' && !clean.badge) clean.badge = 'Truncated (length limit)';
  return clean;
}

function sanitizeStoredThread(t, fallbackModel) {
  if (!t || typeof t.id !== 'string' || !t.id) return null;
  const messages = Array.isArray(t.messages) ? t.messages.map(sanitizeStoredMessage).filter(Boolean) : [];
  return {
    id: t.id,
    title: typeof t.title === 'string' && t.title.trim() ? t.title.slice(0, 100) : 'Saved chat',
    model: typeof t.model === 'string' && t.model ? t.model : fallbackModel,
    updatedAt: Number.isFinite(t.updatedAt) ? t.updatedAt : Date.now(),
    systemPrompt: typeof t.systemPrompt === 'string' ? t.systemPrompt.slice(0, 8000) : '',
    messages,
  };
}

export function serializeThreads(threads, activeThreadId, { maxThreads = 50, maxChars = 1_500_000 } = {}) {
  const cleaned = (Array.isArray(threads) ? threads : [])
    .map((t) => sanitizeStoredThread(t, ''))
    .filter(Boolean)
    .slice(-maxThreads);

  // Never persist transient 'sent' assistant-less user turns from an active run as complete.
  const buildPayload = (list) => JSON.stringify({ version: STORAGE_VERSION, activeThreadId, threads: list });
  let working = cleaned;
  let jsonStr = buildPayload(working);
  while (jsonStr.length > maxChars && working.length > 1) {
    let oldestIdx = 0;
    for (let i = 1; i < working.length; i += 1) {
      if (working[i].id !== activeThreadId && working[i].updatedAt < working[oldestIdx].updatedAt) oldestIdx = i;
    }
    if (working[oldestIdx].id === activeThreadId) {
      const nonActive = working.findIndex((t) => t.id !== activeThreadId);
      if (nonActive === -1) break;
      oldestIdx = nonActive;
    }
    working = working.filter((_, idx) => idx !== oldestIdx);
    jsonStr = buildPayload(working);
  }
  while (jsonStr.length > maxChars && working.length === 1 && working[0].messages.length > 1) {
    working = [{ ...working[0], messages: working[0].messages.slice(2) }];
    jsonStr = buildPayload(working);
  }
  return jsonStr;
}

export function deserializeThreads(rawJson, defaultModel = '') {
  const fallback = () => {
    const t = createThread('thread-1', defaultModel, 'New chat');
    return { threads: [t], activeThreadId: t.id };
  };
  if (typeof rawJson !== 'string' || !rawJson) return fallback();
  let parsed;
  try {
    parsed = JSON.parse(rawJson);
  } catch {
    return fallback();
  }
  if (!parsed || parsed.version !== STORAGE_VERSION || !Array.isArray(parsed.threads)) return fallback();
  const threads = parsed.threads.map((t) => sanitizeStoredThread(t, defaultModel)).filter(Boolean);
  if (threads.length === 0) return fallback();
  let activeThreadId = typeof parsed.activeThreadId === 'string' ? parsed.activeThreadId : null;
  if (!threads.some((t) => t.id === activeThreadId)) activeThreadId = threads[threads.length - 1].id;
  return { threads, activeThreadId };
}

export function loadThreadsFromStorage(storage, defaultModel = '') {
  try {
    return deserializeThreads(storage?.getItem?.(STORAGE_KEY), defaultModel);
  } catch {
    return deserializeThreads(null, defaultModel);
  }
}

export function saveThreadsToStorage(storage, threads, activeThreadId) {
  try {
    storage?.setItem?.(STORAGE_KEY, serializeThreads(threads, activeThreadId));
    return true;
  } catch {
    try {
      const nonActive = threads.filter((t) => t.id !== activeThreadId);
      const active = threads.filter((t) => t.id === activeThreadId);
      const pruned = [...nonActive.slice(-5), ...active].map((t) => ({ ...t, messages: t.messages.slice(-40) }));
      storage?.setItem?.(STORAGE_KEY, JSON.stringify({ version: STORAGE_VERSION, activeThreadId, threads: pruned }));
      return true;
    } catch {
      return false;
    }
  }
}

export class ChatRunController {
  constructor({ fetchImpl, onEvent } = {}) {
    if (typeof fetchImpl !== 'function') throw new TypeError('ChatRunController requires fetchImpl');
    this.fetchImpl = fetchImpl;
    this.onEvent = typeof onEvent === 'function' ? onEvent : () => {};
    this.activeRun = null;
    this.generation = 0;
    this.runSeq = 0;
  }

  isBusy() {
    return this.activeRun !== null;
  }

  emit(type, payload = {}) {
    this.onEvent(type, payload);
  }

  cancelActiveForSwitch() {
    this.generation += 1;
    const old = this.activeRun;
    this.activeRun = null;
    if (old) old.controller.abort();
    this.emit('busy-change', { busy: false, viewCurrent: true });
  }

  stopActive() {
    const run = this.activeRun;
    if (!run) return false;
    run.stopRequested = true;
    const outcome = classifyStreamEnd(run.state, { stoppedByUser: true });
    run.settledOutcome = outcome;
    const isCurrent = run.generation === this.generation;
    this.activeRun = null;
    this.emit('busy-change', { busy: false, viewCurrent: isCurrent });
    if (isCurrent) {
      this.commitOutcome(run, outcome);
      if (outcome.restorePrompt) outcome.promptToRestore = run.prompt;
      run.committedOutcome = true;
      this.emit('turn-end', {
        runId: run.runId,
        threadId: run.thread.id,
        outcome,
        state: run.state,
        model: run.model,
        assistantMessage: run.assistantMessage || null,
        userMessage: run.userMsg,
        promptToRestore: outcome.restorePrompt ? run.prompt : null,
        viewCurrent: true,
      });
      this.emit('persist', { thread: run.thread });
      this.emit('status-announce', { text: outcome.message, viewCurrent: true });
    }
    run.controller.abort();
    return true;
  }

  async start({ thread, text, model, params = {}, fetchUrl = '/ui-api/chat' }) {
    const prompt = typeof text === 'string' ? text.trim() : '';
    if (!prompt || !thread) return { started: false, reason: 'empty' };
    if (this.activeRun) return { started: false, reason: 'busy' };

    const runId = ++this.runSeq;
    const generation = this.generation;
    const controller = new AbortController();
    const userMsg = { role: 'user', content: prompt, status: 'sent' };
    const run = {
      runId,
      generation,
      thread,
      model,
      prompt,
      controller,
      state: createStreamState(),
      stopRequested: false,
      assistantCommitted: false,
      settledOutcome: null,
      headersReceived: false,
      userMsg,
    };

    this.activeRun = run;
    thread.messages.push(userMsg);
    thread.updatedAt = Date.now();

    const viewCurrent = () => run.generation === this.generation;
    this.emit('user-added', { runId, threadId: thread.id, message: userMsg, viewCurrent: viewCurrent() });
    this.emit('turn-start', { runId, threadId: thread.id, model, prompt, run, viewCurrent: viewCurrent() });
    this.emit('busy-change', { busy: true, viewCurrent: true });
    this.emit('status-announce', { text: 'Generating response', viewCurrent: true });
    this.emit('persist', { thread });

    const payload = buildChatRequestBody({
      model,
      threadMessages: thread.messages,
      systemPrompt: params.systemPrompt ?? thread.systemPrompt ?? '',
      maxTokens: params.maxTokens,
      temperature: params.temperature,
      topP: params.topP,
      reasoningEffort: params.reasoningEffort,
      contextWindow: params.contextWindow,
    });

    let outcome = null;

    try {
      const r = await this.fetchImpl(fetchUrl, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
        signal: controller.signal,
      });
      if (!viewCurrent()) {
        try { await r?.body?.cancel?.(); } catch { /* ignore */ }
      } else if (!r.ok) {
        let errText = '';
        try { errText = await r.text(); } catch { errText = ''; }
        if (viewCurrent()) {
          const formatted = formatHttpError(r.status, errText);
          outcome = classifyStreamEnd(run.state, { preResponseError: formatted.summary });
        }
      } else {
        run.headersReceived = true;
        const reader = r.body.getReader();
        try {
          await consumeSseReader(reader, run.state, (s) => {
            if (viewCurrent()) this.emit('update', { runId, threadId: thread.id, state: s, model, run, viewCurrent: true });
          });
        } catch (streamErr) {
          if (!viewCurrent()) {
            outcome = null;
          } else if (run.stopRequested || streamErr?.name === 'AbortError') {
            outcome = classifyStreamEnd(run.state, { stoppedByUser: true });
          } else {
            const reason = run.state.content || run.state.reasoning
              ? (run.state.error || 'Connection interrupted during streaming')
              : `Network error: ${streamErr?.name === 'TypeError' ? 'could not reach server' : 'stream read failed'}`;
            outcome = classifyStreamEnd({ ...run.state, error: run.state.error || reason }, { stoppedByUser: false });
          }
        }
        if (outcome === null && viewCurrent()) {
          outcome = classifyStreamEnd(run.state, { stoppedByUser: run.stopRequested });
        }
      }
    } catch (err) {
      if (!viewCurrent()) {
        outcome = null;
      } else if (run.stopRequested || err?.name === 'AbortError') {
        outcome = classifyStreamEnd(run.state, { stoppedByUser: true });
      } else if (!run.headersReceived) {
        outcome = classifyStreamEnd(run.state, {
          preResponseError: 'Network error: could not reach chat service',
        });
      } else {
        outcome = classifyStreamEnd({ ...run.state, error: run.state.error || 'Network error: connection interrupted' });
      }
    }

    // No await after this point: commit and busy cleanup run atomically in one microtask.
    const resolvedOutcome = run.settledOutcome || outcome;
    if (outcome && !run.committedOutcome && viewCurrent()) {
      if (outcome.restorePrompt) outcome.promptToRestore = prompt;
      this.commitOutcome(run, outcome);
      run.committedOutcome = true;
      this.emit('turn-end', {
        runId,
        threadId: thread.id,
        outcome,
        state: run.state,
        model,
        assistantMessage: run.assistantMessage || null,
        userMessage: run.userMsg,
        promptToRestore: outcome.restorePrompt ? prompt : null,
        viewCurrent: true,
      });
      this.emit('persist', { thread });
      this.emit('status-announce', { text: outcome.message, viewCurrent: true });
    }
    if (this.activeRun === run) {
      this.activeRun = null;
      this.emit('busy-change', { busy: false, viewCurrent: viewCurrent() });
    }
    return resolvedOutcome;
  }

  commitOutcome(run, outcome) {
    const { thread, userMsg, state } = run;
    if (outcome.kind === 'stopped-empty') {
      const idx = thread.messages.indexOf(userMsg);
      if (idx !== -1) thread.messages.splice(idx, 1);
      return;
    }
    if (outcome.markUserError) {
      userMsg.status = 'error';
      userMsg.errorMessage = outcome.message;
      return;
    }
    userMsg.status = userMsg.status === 'error' ? 'sent' : userMsg.status;
    if (outcome.commitAssistant && !run.assistantCommitted) {
      const assistantMsg = { role: 'assistant', content: state.content, status: outcome.status };
      if (state.reasoning) assistantMsg.reasoning = state.reasoning;
      if (outcome.badge) assistantMsg.badge = outcome.badge;
      if (outcome.notice) assistantMsg.notice = outcome.notice;
      assistantMsg.model = run.model;
      if (state.usage) assistantMsg.usage = state.usage;
      const userIdx = thread.messages.indexOf(userMsg);
      const insertAt = userIdx >= 0 ? userIdx + 1 : thread.messages.length;
      thread.messages.splice(insertAt, 0, assistantMsg);
      run.assistantCommitted = true;
      run.assistantMessage = assistantMsg;
    }
    thread.updatedAt = Date.now();
  }
}

function usageLabel(usage) {
  if (!usage || typeof usage !== 'object') return '';
  const p = usage.prompt_tokens;
  const c = usage.completion_tokens;
  if (Number.isFinite(p) || Number.isFinite(c)) return `${Number(p) || 0} in / ${Number(c) || 0} out tokens`;
  if (Number.isFinite(usage.total_tokens)) return `${usage.total_tokens} tokens`;
  return '';
}

function makeLocalId() {
  const cryptoObj = globalThis.crypto;
  if (cryptoObj?.randomUUID) return cryptoObj.randomUUID();
  return `t-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`;
}

function getSafeStorage(win) {
  try {
    return win?.localStorage || null;
  } catch {
    return null;
  }
}

export function initBrowserApp(doc = document, win = window) {
  const byId = (id) => doc.getElementById(id);
  const messagesEl = byId('messages');
  const modelSelect = byId('model');
  const form = byId('composer');
  const input = byId('prompt');
  const sendBtn = byId('send');
  const stopBtn = byId('stop');
  const newChatBtn = byId('new-chat');
  const sidebarEl = byId('sidebar');
  const threadListEl = byId('thread-list');
  const toggleSidebarBtn = byId('toggle-sidebar');
  const closeSidebarBtn = byId('close-sidebar');
  const logoutBtn = byId('logout-btn');
  const statusLiveEl = byId('status-live');
  const runStatusEl = byId('run-status');
  const modelStatusEl = byId('model-status');
  const jumpBottomBtn = byId('jump-bottom');
  const systemPromptInput = byId('system-prompt');
  const maxTokensInput = byId('max-tokens');
  const temperatureInput = byId('temperature');
  const topPInput = byId('top-p');
  const reasoningSelect = byId('reasoning-effort');
  const regenerateBtn = byId('regenerate');
  const deleteLastBtn = byId('delete-last');
  const layoutEl = doc.querySelector('.app-layout');

  const defaultModel = modelSelect.getAttribute('data-default-model') || modelSelect.value || '';
  const storage = getSafeStorage(win);
  const loaded = loadThreadsFromStorage(storage, defaultModel);
  let threads = loaded.threads;
  let activeThreadId = loaded.activeThreadId;
  let stickToBottom = true;
  let isComposing = false;

  const runDom = new Map();
  const scheduleFrame = (fn) => {
    if (typeof win.requestAnimationFrame === 'function') return win.requestAnimationFrame(fn);
    return setTimeout(fn, 33);
  };
  const cancelFrame = (id) => {
    if (id === null || id === undefined) return;
    if (typeof win.cancelAnimationFrame === 'function') win.cancelAnimationFrame(id);
    else clearTimeout(id);
  };

  const activeThread = () => {
    let t = threads.find((item) => item.id === activeThreadId);
    if (!t) {
      t = threads[0] || null;
      if (!t) {
        t = createThread(makeLocalId(), modelSelect.value || defaultModel, 'New chat');
        threads.push(t);
      }
      activeThreadId = t.id;
    }
    return t;
  };

  const persistNow = () => {
    saveThreadsToStorage(storage, threads, activeThreadId);
  };

  const setStatusLive = (text) => {
    if (!statusLiveEl) return;
    statusLiveEl.textContent = text;
  };

  const setBusyUI = (busy) => {
    sendBtn.disabled = busy;
    stopBtn.disabled = !busy;
    input.disabled = false;
    modelSelect.disabled = busy;
    if (regenerateBtn) regenerateBtn.disabled = busy;
    if (deleteLastBtn) deleteLastBtn.disabled = busy;
    form.setAttribute('aria-busy', String(busy));
    messagesEl.setAttribute('aria-live', busy ? 'off' : 'polite');
    if (!busy && runStatusEl) runStatusEl.textContent = '';
  };

  const createPlaceholder = () => {
    const div = doc.createElement('div');
    div.className = 'empty';
    div.id = 'empty-state';
    const h2 = doc.createElement('h2');
    h2.textContent = 'Chat with your local model';
    const p = doc.createElement('p');
    p.textContent = 'Ask a question to start this conversation.';
    div.appendChild(h2);
    div.appendChild(p);
    return div;
  };

  const ensureEmptyState = () => {
    const hasBubble = Boolean(messagesEl.querySelector('.msg'));
    if (!hasBubble && !messagesEl.querySelector('.empty')) {
      messagesEl.appendChild(createPlaceholder());
    }
  };

  const clearRunDomEntries = () => {
    for (const entry of runDom.values()) {
      if (entry.timerId) clearInterval(entry.timerId);
      if (entry.rafId !== null && entry.rafId !== undefined) cancelFrame(entry.rafId);
    }
    runDom.clear();
  };

  const scrollToBottomNow = () => {
    messagesEl.scrollTop = messagesEl.scrollHeight;
    stickToBottom = true;
    jumpBottomBtn?.classList.add('hidden');
  };

  const copyHandler = {
    onCopyCode: (code, btn) => copyTextToClipboard(code, btn, doc, win.navigator),
  };

  const renderAssistantBubbleInto = (root, m, thread) => {
    root.replaceChildren();
    root.className = 'msg assistant';
    const badge = badgeForMessage(m);
    if (badge) {
      const b = doc.createElement('span');
      b.className = 'badge ' + (
        m.status === 'stopped' ? 'badge-stopped'
          : m.status === 'interrupted' ? 'badge-interrupted'
            : m.status === 'truncated' ? 'badge-truncated' : 'badge-error'
      );
      b.textContent = badge;
      root.appendChild(b);
    }

    if (m.reasoning) {
      const details = doc.createElement('details');
      details.className = 'thinking';
      details.open = false;
      const summary = doc.createElement('summary');
      summary.textContent = 'Thinking';
      const bodyDiv = doc.createElement('div');
      bodyDiv.className = 'thinking-body';
      bodyDiv.textContent = m.reasoning;
      details.appendChild(summary);
      details.appendChild(bodyDiv);
      root.appendChild(details);
    }

    const bodyEl = doc.createElement('div');
    bodyEl.className = 'content-body';
    if (m.content) {
      renderMarkdownInto(bodyEl, m.content, doc, copyHandler);
    }
    root.appendChild(bodyEl);

    if (m.notice) {
      const note = doc.createElement('div');
      note.className = 'turn-error-note';
      note.textContent = m.notice;
      root.appendChild(note);
    }

    const meta = doc.createElement('div');
    meta.className = 'msg-meta';
    if (m.model) {
      const modelTag = doc.createElement('span');
      modelTag.className = 'model-tag';
      modelTag.textContent = m.model;
      meta.appendChild(modelTag);
    }
    const uLabel = usageLabel(m.usage);
    if (uLabel) {
      const usageSpan = doc.createElement('span');
      usageSpan.textContent = uLabel;
      meta.appendChild(usageSpan);
    }
    const copyBtn = doc.createElement('button');
    copyBtn.type = 'button';
    copyBtn.className = 'msg-copy';
    copyBtn.textContent = 'Copy';
    copyBtn.addEventListener('click', () => {
      copyTextToClipboard(m.content || m.reasoning || '', copyBtn, doc, win.navigator);
    });
    meta.appendChild(copyBtn);

    if (m.status === 'interrupted') {
      const retryBtn = doc.createElement('button');
      retryBtn.type = 'button';
      retryBtn.className = 'turn-retry';
      retryBtn.textContent = 'Retry';
      retryBtn.addEventListener('click', () => retryAssistantMessage(thread, m));
      meta.appendChild(retryBtn);
    }
    root.appendChild(meta);
  };

  const renderUserBubbleInto = (root, m, thread) => {
    root.replaceChildren();
    root.textContent = m.content;
    if (m.status === 'error') {
      root.classList.add('failed');
      const errDiv = doc.createElement('div');
      errDiv.className = 'turn-error-note';
      errDiv.textContent = m.errorMessage || 'Failed to send';
      root.appendChild(errDiv);
      const retryBtn = doc.createElement('button');
      retryBtn.type = 'button';
      retryBtn.className = 'turn-retry';
      retryBtn.textContent = 'Retry';
      retryBtn.addEventListener('click', () => retryFailedUserMessage(thread, m));
      root.appendChild(retryBtn);
    }
  };

  const retryFailedUserMessage = (thread, userMsg) => {
    if (runController.isBusy()) return;
    const target = threads.find((t) => t.messages.includes(userMsg)) || thread;
    const idx = target.messages.indexOf(userMsg);
    const text = userMsg.content;
    if (idx !== -1) target.messages.splice(idx, 1);
    persistNow();
    renderActiveThread();
    submitPrompt(text);
  };

  const retryAssistantMessage = (thread, assistantMsg) => {
    if (runController.isBusy()) return;
    const target = threads.find((t) => t.messages.includes(assistantMsg)) || thread;
    const idx = target.messages.indexOf(assistantMsg);
    let prompt = '';
    let start = idx;
    let count = 1;
    if (idx > 0 && target.messages[idx - 1].role === 'user') {
      prompt = target.messages[idx - 1].content;
      start = idx - 1;
      count = 2;
    }
    if (!prompt) return;
    target.messages.splice(start, count);
    persistNow();
    renderActiveThread();
    submitPrompt(prompt);
  };

  const renderActiveThread = () => {
    const thread = activeThread();
    messagesEl.replaceChildren();
    if (thread.systemPrompt && systemPromptInput) {
      systemPromptInput.value = thread.systemPrompt;
    } else if (systemPromptInput) {
      systemPromptInput.value = '';
    }
    if (thread.model) {
      const hasOpt = Array.from(modelSelect.options || []).some((o) => o.value === thread.model);
      if (hasOpt) modelSelect.value = thread.model;
    }
    if (!thread.messages.length) {
      messagesEl.appendChild(createPlaceholder());
      return;
    }
    for (const m of thread.messages) {
      const div = doc.createElement('div');
      if (m.role === 'user') {
        div.className = 'msg user';
        renderUserBubbleInto(div, m, thread);
      } else {
        div.className = 'msg assistant';
        renderAssistantBubbleInto(div, m, thread);
      }
      messagesEl.appendChild(div);
    }
    scrollToBottomNow();
  };

  const renderSidebar = () => {
    if (!threadListEl) return;
    threadListEl.replaceChildren();
    for (const t of threads) {
      const li = doc.createElement('li');
      li.className = 'thread-item' + (t.id === activeThreadId ? ' active' : '');
      const openBtn = doc.createElement('button');
      openBtn.type = 'button';
      openBtn.className = 'thread-open';
      openBtn.textContent = t.title;
      openBtn.title = t.title;
      openBtn.addEventListener('click', () => switchThread(t.id));

      const renameBtn = doc.createElement('button');
      renameBtn.type = 'button';
      renameBtn.className = 'thread-action';
      renameBtn.textContent = 'Rename';
      renameBtn.setAttribute('aria-label', `Rename chat ${t.title}`);
      renameBtn.addEventListener('click', () => {
        if (typeof win.prompt !== 'function') return;
        const next = win.prompt('Rename chat', t.title);
        if (typeof next === 'string' && next.trim()) {
          t.title = next.trim().slice(0, 100);
          persistNow();
          renderSidebar();
        }
      });

      const delBtn = doc.createElement('button');
      delBtn.type = 'button';
      delBtn.className = 'thread-action';
      delBtn.textContent = 'Delete';
      delBtn.setAttribute('aria-label', `Delete chat ${t.title}`);
      delBtn.addEventListener('click', () => {
        const idx = threads.indexOf(t);
        if (idx === -1) return;
        const wasActive = t.id === activeThreadId;
        if (wasActive) runController.cancelActiveForSwitch();
        threads.splice(idx, 1);
        if (wasActive) {
          clearRunDomEntries();
          if (!threads.length) {
            const fresh = createThread(makeLocalId(), modelSelect.value || defaultModel, 'New chat');
            threads.push(fresh);
          }
          activeThreadId = threads[threads.length - 1].id;
          renderActiveThread();
        }
        persistNow();
        renderSidebar();
      });

      li.appendChild(openBtn);
      li.appendChild(renameBtn);
      li.appendChild(delBtn);
      threadListEl.appendChild(li);
    }
  };

  const switchThread = (id) => {
    if (id !== activeThreadId) {
      runController.cancelActiveForSwitch();
      clearRunDomEntries();
      activeThreadId = id;
      persistNow();
      renderActiveThread();
    }
    renderSidebar();
    if (win.innerWidth <= 640) sidebarEl?.classList.remove('open');
  };

  const runController = new ChatRunController({
    fetchImpl: (...args) => win.fetch(...args),
    onEvent: (type, p) => {
      if (type === 'busy-change') {
        if (p.viewCurrent !== false) setBusyUI(p.busy);
        return;
      }
      if (type === 'persist') {
        persistNow();
        return;
      }
      if (type === 'status-announce') {
        if (p.viewCurrent !== false) setStatusLive(p.text);
        return;
      }
      if (type === 'user-added') {
        if (!p.viewCurrent) return;
        removeEmptyPlaceholder(messagesEl);
        const userBubble = doc.createElement('div');
        userBubble.className = 'msg user';
        userBubble.textContent = p.message.content;
        messagesEl.appendChild(userBubble);
        runDom.set(p.runId, {
          userBubble,
          outDiv: null,
          contentEl: null,
          textNode: null,
          renderedContentLen: 0,
          reasoningNode: null,
          renderedReasoningLen: 0,
          thinkingDetails: null,
          phaseEl: null,
          startedAt: Date.now(),
          timerId: null,
          rafId: null,
        });
        scrollToBottomNow();
        return;
      }
      if (type === 'turn-start') {
        if (!p.viewCurrent) return;
        const thread = activeThread();
        if (thread.title === 'New chat' && thread.messages.length === 1) {
          thread.title = titleFromPrompt(p.prompt);
          renderSidebar();
          persistNow();
        }
        const entry = runDom.get(p.runId) || { startedAt: Date.now(), timerId: null, rafId: null };
        const outDiv = doc.createElement('div');
        outDiv.className = 'msg assistant';
        outDiv.dataset.model = p.model || '';
        const phaseEl = doc.createElement('div');
        phaseEl.className = 'phase-line';
        phaseEl.textContent = computePhaseLabel(p.run.state, 0);

        const details = doc.createElement('details');
        details.className = 'thinking hidden';
        details.open = true;
        const summary = doc.createElement('summary');
        summary.textContent = 'Thinking';
        const thinkingBody = doc.createElement('div');
        thinkingBody.className = 'thinking-body';
        const reasoningNode = doc.createTextNode('');
        thinkingBody.appendChild(reasoningNode);
        details.appendChild(summary);
        details.appendChild(thinkingBody);

        const contentEl = doc.createElement('div');
        contentEl.className = 'content-body';
        const textNode = doc.createTextNode('');
        contentEl.appendChild(textNode);

        const meta = doc.createElement('div');
        meta.className = 'msg-meta';
        const modelTag = doc.createElement('span');
        modelTag.className = 'model-tag';
        modelTag.textContent = p.model || '';
        meta.appendChild(modelTag);
        const copyBtn = doc.createElement('button');
        copyBtn.type = 'button';
        copyBtn.className = 'msg-copy';
        copyBtn.textContent = 'Copy';
        copyBtn.addEventListener('click', () => {
          copyTextToClipboard(p.run.state.content || p.run.state.reasoning || '', copyBtn, doc, win.navigator);
        });
        meta.appendChild(copyBtn);

        outDiv.appendChild(phaseEl);
        outDiv.appendChild(details);
        outDiv.appendChild(contentEl);
        outDiv.appendChild(meta);
        messagesEl.appendChild(outDiv);

        entry.outDiv = outDiv;
        entry.contentEl = contentEl;
        entry.textNode = textNode;
        entry.phaseEl = phaseEl;
        entry.thinkingDetails = details;
        entry.reasoningNode = reasoningNode;
        entry.timerId = setInterval(() => {
          if (entry.phaseEl && runController.activeRun?.runId === p.runId) {
            const elapsed = (Date.now() - entry.startedAt) / 1000;
            const label = computePhaseLabel(p.run.state, elapsed);
            entry.phaseEl.textContent = label;
            if (runStatusEl) runStatusEl.textContent = label;
          }
        }, 1000);
        runDom.set(p.runId, entry);
        const initialLabel = computePhaseLabel(p.run.state, 0);
        if (runStatusEl) runStatusEl.textContent = initialLabel;
        scrollToBottomNow();
        return;
      }
      if (type === 'update') {
        const entry = runDom.get(p.runId);
        if (!entry || (entry.rafId !== null && entry.rafId !== undefined)) return;
        entry.rafId = scheduleFrame(() => {
          entry.rafId = null;
          if (!entry.outDiv || !entry.outDiv.isConnected) return;
          const nearBottom = isNearBottom(messagesEl);
          const state = p.run.state;
          if (state.reasoning && entry.reasoningNode) {
            entry.thinkingDetails?.classList.remove('hidden');
            const rDelta = state.reasoning.slice(entry.renderedReasoningLen);
            if (rDelta) {
              entry.reasoningNode.appendData(rDelta);
              entry.renderedReasoningLen = state.reasoning.length;
            }
          }
          if (entry.textNode) {
            const cDelta = state.content.slice(entry.renderedContentLen);
            if (cDelta) {
              entry.textNode.appendData(cDelta);
              entry.renderedContentLen = state.content.length;
            }
          }
          if (entry.phaseEl) {
            entry.phaseEl.textContent = computePhaseLabel(state, (Date.now() - entry.startedAt) / 1000);
          }
          if (nearBottom) {
            messagesEl.scrollTop = messagesEl.scrollHeight;
          } else {
            jumpBottomBtn?.classList.remove('hidden');
          }
        });
        return;
      }
      if (type === 'turn-end') {
        const entry = runDom.get(p.runId);
        if (entry) {
          if (entry.timerId) clearInterval(entry.timerId);
          if (entry.rafId !== null && entry.rafId !== undefined) cancelFrame(entry.rafId);
          runDom.delete(p.runId);
        }
        if (!p.viewCurrent) return;
        const thread = threads.find((t) => t.id === p.threadId) || activeThread();
        const wasNearBottom = isNearBottom(messagesEl);

        if (p.outcome.kind === 'stopped-empty') {
          entry?.userBubble?.remove();
          entry?.outDiv?.remove();
          input.value = restorePromptText(input.value, p.promptToRestore || '');
          ensureEmptyState();
          if (runStatusEl) runStatusEl.textContent = '';
          input.focus();
        } else if (p.outcome.markUserError) {
          entry?.outDiv?.remove();
          if (entry?.userBubble) {
            renderUserBubbleInto(entry.userBubble, p.userMessage, thread);
          }
          input.value = restorePromptText(input.value, p.promptToRestore || p.userMessage.content);
          if (runStatusEl) runStatusEl.textContent = '';
          input.focus();
        } else if (entry?.outDiv && p.assistantMessage) {
          renderAssistantBubbleInto(entry.outDiv, p.assistantMessage, thread);
          if (wasNearBottom || stickToBottom) scrollToBottomNow();
          if (runStatusEl) runStatusEl.textContent = '';
          if (p.outcome.kind === 'stopped') input.focus();
        }
      }
    },
  });

  const readParams = () => {
    const mtRaw = maxTokensInput?.value?.trim() || '';
    const parsedMt = mtRaw ? Number.parseInt(mtRaw, 10) : 4096;
    const tRaw = temperatureInput?.value?.trim() || '';
    const pRaw = topPInput?.value?.trim() || '';
    return {
      systemPrompt: systemPromptInput?.value || '',
      maxTokens: Number.isFinite(parsedMt) && parsedMt >= 1 ? Math.min(32768, parsedMt) : 4096,
      temperature: tRaw === '' ? null : Number(tRaw),
      topP: pRaw === '' ? null : Number(pRaw),
      reasoningEffort: reasoningSelect?.value || '',
    };
  };

  const submitPrompt = (text) => {
    const thread = activeThread();
    if (systemPromptInput) thread.systemPrompt = systemPromptInput.value;
    thread.model = modelSelect.value || thread.model || defaultModel;
    persistNow();
    return runController.start({
      thread,
      text,
      model: thread.model,
      params: readParams(),
    });
  };

  const handleNewChat = () => {
    runController.cancelActiveForSwitch();
    clearRunDomEntries();
    const t = createThread(makeLocalId(), modelSelect.value || defaultModel, 'New chat');
    threads.push(t);
    activeThreadId = t.id;
    persistNow();
    renderSidebar();
    renderActiveThread();
    setStatusLive('New chat started');
    input.focus();
  };

  newChatBtn.addEventListener('click', handleNewChat);
  stopBtn.addEventListener('click', () => {
    runController.stopActive();
  });

  form.addEventListener('submit', (e) => {
    e.preventDefault();
    if (runController.isBusy()) {
      setStatusLive('Still generating. Your draft is kept in the composer.');
      return;
    }
    const text = input.value.trim();
    if (!text) return;
    input.value = '';
    submitPrompt(text);
  });

  input.addEventListener('compositionstart', () => { isComposing = true; });
  input.addEventListener('compositionend', () => { isComposing = false; });
  input.addEventListener('keydown', (e) => {
    if (e.key !== 'Enter' || e.shiftKey) return;
    if (!shouldSubmitOnEnter(e, isComposing)) return;
    e.preventDefault();
    if (runController.isBusy()) {
      setStatusLive('Still generating. Your draft is kept in the composer.');
      return;
    }
    form.requestSubmit();
  });

  messagesEl.addEventListener('scroll', () => {
    const near = isNearBottom(messagesEl);
    stickToBottom = near;
    if (near) jumpBottomBtn?.classList.add('hidden');
  });

  jumpBottomBtn?.addEventListener('click', scrollToBottomNow);

  systemPromptInput?.addEventListener('change', () => {
    const t = activeThread();
    t.systemPrompt = systemPromptInput.value;
    persistNow();
  });

  regenerateBtn?.addEventListener('click', () => {
    if (runController.isBusy()) return;
    const thread = activeThread();
    const plan = planRegenerate(thread.messages);
    if (!plan.prompt) return;
    thread.messages.splice(0, thread.messages.length, ...plan.messages);
    persistNow();
    renderActiveThread();
    submitPrompt(plan.prompt);
  });

  deleteLastBtn?.addEventListener('click', () => {
    if (runController.isBusy()) return;
    const thread = activeThread();
    thread.messages.splice(0, thread.messages.length, ...deleteLastTurnMessages(thread.messages));
    persistNow();
    renderActiveThread();
  });

  toggleSidebarBtn?.addEventListener('click', () => {
    if (win.innerWidth <= 640) sidebarEl?.classList.toggle('open');
    else layoutEl?.classList.toggle('sidebar-collapsed');
  });
  closeSidebarBtn?.addEventListener('click', () => sidebarEl?.classList.remove('open'));

  logoutBtn?.addEventListener('click', async () => {
    try {
      await win.fetch('/logout', { method: 'POST' });
    } catch { /* still navigate to login */ }
    win.location.assign('/login');
  });

  const showModelBanner = (message) => {
    if (!modelStatusEl) return;
    modelStatusEl.textContent = message;
    modelStatusEl.classList.remove('hidden');
  };
  const hideModelBanner = () => {
    if (!modelStatusEl) return;
    modelStatusEl.textContent = '';
    modelStatusEl.classList.add('hidden');
  };

  const loadModels = async () => {
    try {
      const r = await win.fetch('/ui-api/models');
      if (r.status === 401) {
        win.location.assign('/login');
        return;
      }
      if (!r.ok) {
        showModelBanner(`Model list unavailable (HTTP ${r.status}). The model service may be offline; sending uses the server default model.`);
        return;
      }
      const data = await r.json();
      const models = Array.isArray(data?.data) ? data.data : [];
      const list = models.filter((m) => m && typeof m.id === 'string' && m.id && m.id !== 'stub-model');
      modelSelect.replaceChildren();
      if (!list.length) {
        const opt = doc.createElement('option');
        opt.value = '';
        opt.textContent = 'No models available';
        modelSelect.appendChild(opt);
        showModelBanner('No chat models are currently listed by the API. The model backend may be offline.');
        return;
      }
      hideModelBanner();
      for (const m of list) {
        const opt = doc.createElement('option');
        opt.value = m.id;
        opt.textContent = m.id;
        if (m.id === defaultModel) opt.selected = true;
        modelSelect.appendChild(opt);
      }
      if (!list.some((m) => m.id === defaultModel)) modelSelect.value = list[0].id;
      const t = activeThread();
      if (list.some((m) => m.id === t.model)) modelSelect.value = t.model;
      t.model = modelSelect.value;
      persistNow();
    } catch {
      showModelBanner('Model service is unreachable. Check the API connection before sending.');
    }
  };

  setBusyUI(false);
  renderSidebar();
  renderActiveThread();
  loadModels();
  return { runController, threads, activeThreadId };
}

if (typeof document !== 'undefined') {
  initBrowserApp(document, window);
}
