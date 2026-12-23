// CowabungaAI WebUI client logic.
// Pure state, SSE, markdown, and run-control functions are exported for Node tests.
// DOM initialization only runs in a browser environment.

export const STORAGE_KEY = 'cowabunga_ui_threads_v1';
export const DEFAULT_CONTEXT_WINDOW = 262144;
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

function isUnicodeWs(ch) {
  return /\s/u.test(ch);
}

function isUnicodePunct(ch) {
  return /[\p{P}\p{S}]/u.test(ch);
}

function isAlnum(ch) {
  return /[\p{L}\p{N}]/u.test(ch);
}

function mergeTextTokens(tokens) {
  const out = [];
  for (const t of tokens) {
    if (t.type === 'text' && !t.text) continue;
    if (t.type === 'text' && out.length && out[out.length - 1].type === 'text') {
      out[out.length - 1].text += t.text;
    } else {
      out.push(t.type === 'text' ? { type: 'text', text: t.text } : t);
    }
  }
  return out;
}

function scanBacktickSpan(s, start) {
  let runLen = 0;
  while (start + runLen < s.length && s[start + runLen] === '`') runLen += 1;
  let j = start + runLen;
  while (j < s.length) {
    if (s[j] !== '`') { j += 1; continue; }
    let closeLen = 0;
    while (j + closeLen < s.length && s[j + closeLen] === '`') closeLen += 1;
    if (closeLen === runLen) {
      let text = s.slice(start + runLen, j);
      if (text.length >= 2 && text.startsWith(' ') && text.endsWith(' ') && text.trim().length > 0) {
        text = text.slice(1, -1);
      }
      return { end: j + closeLen, text };
    }
    j += closeLen;
  }
  return null;
}

function findMatchingBracket(s, openIdx) {
  let depth = 0;
  let i = openIdx;
  while (i < s.length) {
    if (s[i] === '\\') { i += 2; continue; }
    if (s[i] === '`') {
      const span = scanBacktickSpan(s, i);
      if (span) { i = span.end; continue; }
    }
    if (s[i] === '[') depth += 1;
    else if (s[i] === ']') {
      depth -= 1;
      if (depth === 0) return i;
    }
    i += 1;
  }
  return -1;
}

function findLinkDestEnd(s, openParen) {
  let depth = 0;
  let i = openParen;
  while (i < s.length) {
    if (s[i] === '\\') { i += 2; continue; }
    if (s[i] === '(') depth += 1;
    else if (s[i] === ')') {
      depth -= 1;
      if (depth === 0) return i;
    }
    i += 1;
  }
  return -1;
}

function extractLinkUrl(innerRaw) {
  const trimmed = innerRaw.trim();
  if (!trimmed) return '';
  let urlPart;
  if (trimmed.startsWith('<')) {
    const closeAngle = trimmed.indexOf('>');
    if (closeAngle === -1) return '';
    urlPart = trimmed.slice(1, closeAngle);
  } else {
    // Take up to top-level whitespace (balanced parens already matched), allowing URLs with parentheses.
    let cut = trimmed.length;
    let d = 0;
    for (let i = 0; i < trimmed.length; i += 1) {
      if (trimmed[i] === '\\') { i += 1; continue; }
      if (trimmed[i] === '(') d += 1;
      else if (trimmed[i] === ')') d -= 1;
      else if (/\s/.test(trimmed[i]) && d <= 0) { cut = i; break; }
    }
    urlPart = trimmed.slice(0, cut);
  }
  return urlPart.replace(/\\([\\()`<>])/g, '$1');
}

export function inlineTokensPlainText(tokens) {
  let out = '';
  for (const t of tokens || []) {
    if (t.type === 'text' || t.type === 'code') out += t.text;
    else if (t.children) out += inlineTokensPlainText(t.children);
    else if (typeof t.text === 'string') out += t.text;
  }
  return out;
}

export function parseInline(text) {
  const s = String(text ?? '');
  const items = [];
  let textBuf = '';

  const flushText = () => {
    if (textBuf) {
      items.push({ kind: 'node', node: { type: 'text', text: textBuf } });
      textBuf = '';
    }
  };

  let i = 0;
  while (i < s.length) {
    const ch = s[i];
    if (ch === '\\' && i + 1 < s.length && /[\p{P}\p{S}]/u.test(s[i + 1])) {
      textBuf += s[i + 1];
      i += 2;
      continue;
    }
    if (ch === '`') {
      const span = scanBacktickSpan(s, i);
      if (span) {
        flushText();
        items.push({ kind: 'node', node: { type: 'code', text: span.text } });
        i = span.end;
        continue;
      }
    }
    if (ch === '[' && !(i > 0 && s[i - 1] === '!')) {
      const closeBracket = findMatchingBracket(s, i);
      if (closeBracket !== -1 && s[closeBracket + 1] === '(') {
        const closeParen = findLinkDestEnd(s, closeBracket + 1);
        if (closeParen !== -1) {
          const rawSource = s.slice(i, closeParen + 1);
          const labelInner = s.slice(i + 1, closeBracket);
          const dest = extractLinkUrl(s.slice(closeBracket + 2, closeParen));
          const safeUrl = sanitizeHref(dest);
          flushText();
          if (safeUrl) {
            items.push({ kind: 'node', node: { type: 'link', href: safeUrl, children: parseInline(labelInner) } });
          } else {
            textBuf += rawSource;
          }
          i = closeParen + 1;
          continue;
        }
      }
    }
    if (ch === '*' || ch === '_') {
      let runLen = 0;
      while (i + runLen < s.length && s[i + runLen] === ch) runLen += 1;
      const before = i > 0 ? s[i - 1] : ' ';
      const after = i + runLen < s.length ? s[i + runLen] : ' ';
      const leftFlanking = !isUnicodeWs(after) && (!isUnicodePunct(after) || isUnicodeWs(before) || isUnicodePunct(before));
      const rightFlanking = !isUnicodeWs(before) && (!isUnicodePunct(before) || isUnicodeWs(after) || isUnicodePunct(after));
      let canOpen;
      let canClose;
      if (ch === '_') {
        canOpen = leftFlanking && (!rightFlanking || isUnicodePunct(before));
        canClose = rightFlanking && (!leftFlanking || isUnicodePunct(after));
      } else {
        const bothAlnum = isAlnum(before) && isAlnum(after);
        canOpen = leftFlanking && !bothAlnum;
        canClose = rightFlanking && !bothAlnum;
      }
      flushText();
      items.push({ kind: 'delim', ch, len: runLen, canOpen, canClose });
      i += runLen;
      continue;
    }
    textBuf += ch;
    i += 1;
  }
  flushText();

  // CommonMark-style innermost-first emphasis resolution over delimiter runs.
  const maxOps = s.length + items.length + 64;
  let ops = 0;
  while (ops++ < maxOps) {
    let closerIdx = -1;
    for (let k = 0; k < items.length; k += 1) {
      if (items[k].kind === 'delim' && items[k].len > 0 && items[k].canClose) { closerIdx = k; break; }
    }
    if (closerIdx === -1) break;
    const closer = items[closerIdx];
    let openerIdx = -1;
    for (let j = closerIdx - 1; j >= 0; j -= 1) {
      const it = items[j];
      if (it.kind === 'delim' && it.ch === closer.ch && it.len > 0 && it.canOpen) { openerIdx = j; break; }
    }
    if (openerIdx === -1) { closer.canClose = false; continue; }
    const opener = items[openerIdx];
    const between = items.slice(openerIdx + 1, closerIdx);
    const use = opener.len >= 2 && closer.len >= 2 ? 2 : 1;
    const childItems = [];
    for (const b of between) {
      if (b.kind === 'delim') {
        if (b.len > 0) childItems.push({ type: 'text', text: b.ch.repeat(b.len) });
      } else {
        childItems.push(b.node);
      }
    }
    const children = mergeTextTokens(childItems);
    if (children.length === 0 || inlineTokensPlainText(children) === '') {
      closer.canClose = false;
      continue;
    }

    const wrapped = {
      kind: 'node',
      node: { type: use === 2 ? 'strong' : 'em', children },
    };
    opener.len -= use;
    closer.len -= use;

    if (opener.len === 0 && closer.len === 0) {
      items.splice(openerIdx, closerIdx - openerIdx + 1, wrapped);
    } else if (opener.len > 0 && closer.len === 0) {
      items.splice(openerIdx + 1, closerIdx - openerIdx, wrapped);
    } else if (opener.len === 0 && closer.len > 0) {
      items.splice(openerIdx, closerIdx - openerIdx, wrapped);
    } else {
      items.splice(openerIdx + 1, closerIdx - openerIdx - 1, wrapped);
    }
  }

  const tokens = [];
  for (const it of items) {
    if (it.kind === 'delim') tokens.push({ type: 'text', text: it.ch.repeat(Math.max(0, it.len)) });
    else tokens.push(it.node);
  }
  return mergeTextTokens(tokens);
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

    if (/^\s*>\s?/.test(line)) {
      const qlines = [];
      while (i < lines.length && /^\s*>\s?/.test(lines[i])) {
        qlines.push(lines[i].replace(/^\s*>\s?/, ''));
        i += 1;
      }
      blocks.push({ type: 'blockquote', text: qlines.join('\n') });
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
        || /^\s*>\s?/.test(next)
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

  const renderInlineNodes = (parent, nodes) => {
    for (const tok of nodes || []) {
      if (tok.type === 'text') {
        parent.appendChild(doc.createTextNode(tok.text));
      } else if (tok.type === 'code') {
        const el = doc.createElement('code');
        el.textContent = tok.text;
        parent.appendChild(el);
      } else if (tok.type === 'strong' || tok.type === 'em') {
        const el = doc.createElement(tok.type);
        if (Array.isArray(tok.children)) renderInlineNodes(el, tok.children);
        else el.textContent = tok.text || '';
        parent.appendChild(el);
      } else if (tok.type === 'link') {
        const safe = sanitizeHref(tok.href);
        if (safe) {
          const a = doc.createElement('a');
          a.setAttribute('href', safe);
          a.setAttribute('rel', 'noopener noreferrer');
          a.setAttribute('target', '_blank');
          if (Array.isArray(tok.children)) renderInlineNodes(a, tok.children);
          else a.textContent = tok.text || '';
          parent.appendChild(a);
        } else {
          parent.appendChild(doc.createTextNode(inlineTokensPlainText(tok.children) || tok.text || ''));
        }
      }
    }
  };

  const appendInline = (parent, inlineText) => {
    renderInlineNodes(parent, parseInline(inlineText));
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
    } else if (block.type === 'blockquote') {
      const bq = doc.createElement('blockquote');
      renderMarkdownInto(bq, block.text, doc, hooks);
      container.appendChild(bq);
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
      const tableWrap = doc.createElement('div');
      tableWrap.className = 'table-wrap';
      tableWrap.appendChild(table);
      container.appendChild(tableWrap);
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

  if (state.content === '' && state.reasoning !== '') {
    const isLength = state.finishReason === 'length';
    return {
      kind: isLength ? 'truncated-thinking' : 'reasoning-only',
      status: 'interrupted',
      badge: isLength ? 'Token limit during thinking' : 'No answer text produced',
      commitAssistant: true,
      keepVisible: true,
      removeUserBubble: false,
      markUserError: false,
      restorePrompt: false,
      retryable: true,
      incomplete: true,
      message: isLength
        ? 'Token limit reached during thinking before an answer was produced'
        : 'The model produced reasoning without final answer text',
      notice: isLength
        ? 'Token limit reached during thinking before an answer was produced. Increase Max tokens or use non-thinking mode (Reasoning effort: off), then Retry.'
        : 'The model produced reasoning but no final answer text. Try again or set Reasoning effort to off, then Retry.',
    };
  }

  if (state.finishReason && !['stop', 'tool_calls'].includes(state.finishReason)) {
    const isLength = state.finishReason === 'length';
    return {
      kind: 'truncated',
      status: 'truncated',
      badge: isLength ? 'Truncated (length limit)' : `Stopped: ${state.finishReason}`,
      commitAssistant: true,
      keepVisible: true,
      removeUserBubble: false,
      markUserError: false,
      restorePrompt: false,
      retryable: true,
      incomplete: true,
      message: isLength ? 'Response truncated by token limit' : `Response stopped (${state.finishReason})`,
      notice: isLength ? 'Response reached the token limit and may be incomplete. Retry with a higher Max tokens budget if needed.' : `Response stopped with reason: ${state.finishReason}.`,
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
      notice: 'The model returned an empty response. Try Retry, a higher Max tokens value, or Reasoning effort: off.',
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
  return { id, title, model, updatedAt: now, systemPrompt: '', params: defaultChatParams(), messages: [] };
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
  const list = Array.isArray(threadMessages) ? threadMessages : [];
  for (const m of list) {
    if (!m || (m.role !== 'user' && m.role !== 'assistant')) continue;
    if (m.status === 'error' || m.excludeFromApi === true || typeof m.content !== 'string') continue;
    if (!m.content.trim()) continue;
    out.push({ role: m.role, content: m.content });
  }
  return out;
}

export function estimateTokensDefault(text) {
  return Math.ceil(String(text ?? '').length / 4);
}

export class ContextBudgetError extends Error {
  constructor(message, details = {}) {
    super(message);
    this.name = 'ContextBudgetError';
    this.code = 'context_budget_exceeded';
    Object.assign(this, details);
  }
}

export class ParamValidationError extends Error {
  constructor(message, fieldId = '') {
    super(message);
    this.name = 'ParamValidationError';
    this.code = 'invalid_params';
    this.fieldId = fieldId;
  }
}

export function validateStopSequences(raw) {
  const lines = Array.isArray(raw)
    ? raw.map((s) => String(s ?? ''))
    : String(raw ?? '').split(/\r?\n/);
  const sequences = lines.map((s) => s.trim()).filter((s) => s.length > 0);
  if (sequences.length > 4) {
    return { valid: false, sequences: [], error: 'Stop sequences allow at most 4 entries (one per line).' };
  }
  if (sequences.some((s) => s.length > 128)) {
    return { valid: false, sequences: [], error: 'Each stop sequence must be 128 characters or fewer.' };
  }
  return { valid: true, sequences, error: '' };
}

export function sanitizeChatParams(raw) {
  const r = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  const optNum = (v) => (v === '' || v === null || v === undefined ? null : (Number.isFinite(Number(v)) ? Number(v) : null));
  const mt = optNum(r.maxTokens);
  const t = optNum(r.temperature);
  const p = optNum(r.topP);
  const k = optNum(r.topK);
  const fp = optNum(r.frequencyPenalty);
  const pp = optNum(r.presencePenalty);
  const sd = optNum(r.seed);
  let stop = '';
  if (typeof r.stop === 'string') stop = r.stop.slice(0, 1024);
  else if (Array.isArray(r.stop)) stop = r.stop.map((s) => String(s ?? '')).join('\n').slice(0, 1024);
  return {
    maxTokens: mt !== null && Number.isInteger(mt) && mt >= 1 && mt <= 32768 ? mt : 4096,
    temperature: t !== null && t >= 0 && t <= 2 ? t : null,
    topP: p !== null && p > 0 && p <= 1 ? p : null,
    topK: k !== null && Number.isInteger(k) && k >= 0 && k <= 200 ? k : null,
    frequencyPenalty: fp !== null && fp >= -2 && fp <= 2 ? fp : null,
    presencePenalty: pp !== null && pp >= -2 && pp <= 2 ? pp : null,
    seed: sd !== null && Number.isInteger(sd) && sd >= 0 && sd <= 4294967295 ? sd : null,
    reasoningEffort: typeof r.reasoningEffort === 'string' && VALID_REASONING_EFFORTS.includes(r.reasoningEffort) ? r.reasoningEffort : '',
    stop,
  };
}

export function defaultChatParams(prefs = null) {
  const p = sanitizeUserPreferences(prefs || {});
  return sanitizeChatParams({
    maxTokens: p.maxTokens,
    temperature: p.temperature,
    topP: p.topP,
    topK: p.topK,
    reasoningEffort: p.reasoningEffort,
  });
}

export function initialThreadParams(thread, prefs) {
  if (thread?.params) {
    const sp = sanitizeChatParams(thread.params);
    const untouchedDefault = JSON.stringify(sp) === JSON.stringify(defaultChatParams());
    const hasHistory = Array.isArray(thread.messages) && thread.messages.length > 0;
    if (!untouchedDefault || hasHistory) return sp;
  }
  return defaultChatParams(prefs);
}

export function filterThreads(threads, query) {
  const list = Array.isArray(threads) ? threads : [];
  const q = String(query ?? '').trim().toLowerCase();
  if (!q) return list.slice();
  return list.filter((t) => {
    if (String(t.title || '').toLowerCase().includes(q)) return true;
    const msgs = Array.isArray(t.messages) ? t.messages : [];
    return msgs.some((m) => String(m.content || '').toLowerCase().includes(q));
  });
}

export function computeContextUsage({ messages = [], systemPrompt = '', maxTokens = 4096, contextWindow = DEFAULT_CONTEXT_WINDOW, estimateTokens = estimateTokensDefault } = {}) {
  const apiMsgs = buildApiMessages(Array.isArray(messages) ? messages : [], { systemPrompt });
  let promptTokens = 0;
  for (const m of apiMsgs) promptTokens += Math.max(0, Number(estimateTokens(m.content)) || 0) + 4;
  const win = Number(contextWindow) > 0 ? Number(contextWindow) : DEFAULT_CONTEXT_WINDOW;
  const mt = Number.isInteger(Number(maxTokens)) && Number(maxTokens) > 0 ? Number(maxTokens) : 4096;
  return { promptTokens, maxTokens: mt, contextWindow: win, ratio: promptTokens / win };
}

export function threadToMarkdown(thread) {
  const t = thread && typeof thread === 'object' ? thread : {};
  const title = String(t.title || 'Untitled chat');
  const lines = [`# ${title}`, '', `Model: ${t.model || ''}`, ''];
  if (typeof t.systemPrompt === 'string' && t.systemPrompt.trim()) {
    lines.push('## System prompt', '', t.systemPrompt, '');
  }
  lines.push('---', '');
  for (const m of Array.isArray(t.messages) ? t.messages : []) {
    lines.push(m.role === 'user' ? '### User' : '### Assistant', '');
    if (m.reasoning) lines.push('<details><summary>Thinking</summary>', '', String(m.reasoning), '', '</details>', '');
    lines.push(String(m.content || ''), '');
  }
  return lines.join('\n').trimEnd() + '\n';
}

export function threadToJsonExport(thread) {
  const t = thread && typeof thread === 'object' ? thread : {};
  return JSON.stringify({
    format: 'cowabunga-thread/v1',
    title: String(t.title || 'Untitled chat'),
    model: String(t.model || ''),
    systemPrompt: String(t.systemPrompt || ''),
    params: sanitizeChatParams(t.params),
    messages: Array.isArray(t.messages) ? t.messages : [],
  }, null, 2);
}

export function validateNumericSettings({
  maxTokensRaw = '',
  temperatureRaw = '',
  topPRaw = '',
  topKRaw = '',
  freqPenaltyRaw = '',
  presPenaltyRaw = '',
  seedRaw = '',
  stopRaw = '',
} = {}) {
  const errors = [];
  const values = {
    maxTokens: 4096, temperature: null, topP: null, topK: null,
    frequencyPenalty: null, presencePenalty: null, seed: null, stop: [],
  };

  const mt = String(maxTokensRaw ?? '').trim();
  if (mt === '') {
    values.maxTokens = 4096;
  } else {
    const n = Number(mt);
    if (!Number.isInteger(n) || n < 1 || n > 32768) {
      errors.push({ fieldId: 'max-tokens', message: 'Max tokens must be an integer between 1 and 32768.' });
    } else {
      values.maxTokens = n;
    }
  }

  const t = String(temperatureRaw ?? '').trim();
  if (t === '') {
    values.temperature = null;
  } else {
    const n = Number(t);
    if (!Number.isFinite(n) || n < 0 || n > 2) {
      errors.push({ fieldId: 'temperature', message: 'Temperature must be a number between 0 and 2.' });
    } else {
      values.temperature = n;
    }
  }

  const p = String(topPRaw ?? '').trim();
  if (p === '') {
    values.topP = null;
  } else {
    const n = Number(p);
    if (!Number.isFinite(n) || n <= 0 || n > 1) {
      errors.push({ fieldId: 'top-p', message: 'Top P must be greater than 0 and at most 1.' });
    } else {
      values.topP = n;
    }
  }

  const optRange = (raw, min, max, integer, fieldId, msg) => {
    const s = String(raw ?? '').trim();
    if (s === '') return null;
    const n = Number(s);
    if (!Number.isFinite(n) || (integer && !Number.isInteger(n)) || n < min || n > max) {
      errors.push({ fieldId, message: msg });
      return null;
    }
    return n;
  };
  values.topK = optRange(topKRaw, 0, 200, true, 'top-k', 'Top K must be an integer between 0 and 200 (0 disables).');
  values.frequencyPenalty = optRange(freqPenaltyRaw, -2, 2, false, 'freq-penalty', 'Frequency penalty must be between -2 and 2.');
  values.presencePenalty = optRange(presPenaltyRaw, -2, 2, false, 'pres-penalty', 'Presence penalty must be between -2 and 2.');
  values.seed = optRange(seedRaw, 0, 4294967295, true, 'seed', 'Seed must be a non-negative integer up to 4294967295.');
  const st = validateStopSequences(stopRaw);
  if (!st.valid) errors.push({ fieldId: 'stop-sequences', message: st.error });
  values.stop = st.sequences;

  return { valid: errors.length === 0, errors, values };
}

export function applyTokenBudget(
  apiMessages,
  { contextWindow = DEFAULT_CONTEXT_WINDOW, maxTokens = 4096, estimateTokens = estimateTokensDefault } = {},
) {
  const win = Math.max(1024, Math.floor(Number(contextWindow) || DEFAULT_CONTEXT_WINDOW));
  const selectedMax = Math.max(1, Math.floor(Number(maxTokens) || 4096));
  const list = Array.isArray(apiMessages) ? apiMessages : [];
  const n = list.length;

  // One estimator call per message and prefix sums -> O(N) budget decisions.
  const prefix = new Array(n + 1);
  prefix[0] = 0;
  for (let i = 0; i < n; i += 1) {
    prefix[i + 1] = prefix[i] + Math.max(0, Number(estimateTokens(list[i].content)) || 0) + 4;
  }

  let headCount = 0;
  while (headCount < n && list[headCount].role === 'system') headCount += 1;
  const headTokens = prefix[headCount];

  const segBounds = [];
  for (let i = headCount; i < n; i += 1) {
    if (segBounds.length === 0 || list[i].role === 'user') segBounds.push(i);
  }
  segBounds.push(n);
  const k = segBounds.length - 1;
  const segPrefix = new Array(k + 1);
  segPrefix[0] = 0;
  for (let s = 0; s < k; s += 1) {
    segPrefix[s + 1] = segPrefix[s] + (prefix[segBounds[s + 1]] - prefix[segBounds[s]]);
  }

  let startSeg = 0;
  let omittedTurns = 0;
  while (startSeg < k - 1) {
    const promptTokensNow = headTokens + (segPrefix[k] - segPrefix[startSeg]);
    if (promptTokensNow + selectedMax <= win) break;
    startSeg += 1;
    omittedTurns += 1;
  }

  const promptTokens = headTokens + (segPrefix[k] - segPrefix[startSeg]);
  if (promptTokens + selectedMax > win) {
    throw new ContextBudgetError(
      `Message and fixed context need about ${promptTokens} tokens plus ${selectedMax} max_tokens, exceeding the configured context window (${win}). Shorten the prompt or lower Max tokens.`,
      { promptTokens, maxTokens: selectedMax, contextWindow: win, omittedTurns },
    );
  }

  const msgStart = k > 0 ? segBounds[startSeg] : headCount;
  const kept = [...list.slice(0, headCount), ...list.slice(msgStart)].map((m) => ({ role: m.role, content: m.content }));
  return { messages: kept, maxTokens: selectedMax, promptTokens, omittedTurns, contextWindow: win };
}

export function buildChatRequestBody({
  model,
  threadMessages,
  systemPrompt = '',
  maxTokens = 4096,
  temperature = null,
  topP = null,
  topK = null,
  frequencyPenalty = null,
  presencePenalty = null,
  seed = null,
  stop = '',
  reasoningEffort = '',
  contextWindow = DEFAULT_CONTEXT_WINDOW,
  estimateTokens = undefined,
  includeUsage = true,
}) {
  if (maxTokens !== undefined && maxTokens !== null) {
    const m = Number(maxTokens);
    if (!Number.isInteger(m) || m < 1 || m > 32768) {
      throw new ParamValidationError('Max tokens must be an integer between 1 and 32768.', 'max-tokens');
    }
  }
  if (temperature !== null && temperature !== undefined && temperature !== '') {
    const t = Number(temperature);
    if (!Number.isFinite(t) || t < 0 || t > 2) {
      throw new ParamValidationError('Temperature must be a number between 0 and 2.', 'temperature');
    }
  }
  if (topP !== null && topP !== undefined && topP !== '') {
    const p = Number(topP);
    if (!Number.isFinite(p) || p <= 0 || p > 1) {
      throw new ParamValidationError('Top P must be greater than 0 and at most 1.', 'top-p');
    }
  }

  const apiMessages = buildApiMessages(threadMessages, { systemPrompt });
  const budgeted = applyTokenBudget(apiMessages, { contextWindow, maxTokens: maxTokens ?? 4096, estimateTokens });
  const body = {
    model: typeof model === 'string' && model.trim() ? model : '',
    messages: budgeted.messages,
    stream: true,
    max_tokens: budgeted.maxTokens,
    stream_options: { include_usage: includeUsage !== false },
  };
  if (temperature !== null && temperature !== undefined && temperature !== '') {
    body.temperature = Number(temperature);
  }
  if (topP !== null && topP !== undefined && topP !== '') {
    body.top_p = Number(topP);
  }
  if (topK !== null && topK !== undefined && topK !== '') {
    const k = Number(topK);
    if (!Number.isInteger(k) || k < 0 || k > 200) throw new ParamValidationError('Top K must be an integer between 0 and 200.', 'top-k');
    body.top_k = k;
  }
  for (const [val, key, label] of [
    [frequencyPenalty, 'frequency_penalty', 'Frequency penalty'],
    [presencePenalty, 'presence_penalty', 'Presence penalty'],
  ]) {
    if (val !== null && val !== undefined && val !== '') {
      const n = Number(val);
      if (!Number.isFinite(n) || n < -2 || n > 2) throw new ParamValidationError(`${label} must be between -2 and 2.`, 'params');
      body[key] = n;
    }
  }
  if (seed !== null && seed !== undefined && seed !== '') {
    const s = Number(seed);
    if (!Number.isInteger(s) || s < 0 || s > 4294967295) throw new ParamValidationError('Seed must be a non-negative integer.', 'seed');
    body.seed = s;
  }
  const stCheck = validateStopSequences(stop);
  if (!stCheck.valid) throw new ParamValidationError(stCheck.error, 'stop-sequences');
  if (stCheck.sequences.length > 0) body.stop = stCheck.sequences;
  if (typeof reasoningEffort === 'string' && REASONING_EFFORTS.includes(reasoningEffort)) {
    body.reasoning_effort = reasoningEffort;
  }
  Object.defineProperties(body, {
    omittedTurns: { value: budgeted.omittedTurns, enumerable: false },
    promptTokens: { value: budgeted.promptTokens, enumerable: false },
    contextWindow: { value: budgeted.contextWindow, enumerable: false },
  });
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

export const USER_PREFS_STORAGE_KEY = 'cowabunga:user-preferences:v1';
export const VALID_REASONING_EFFORTS = ['', 'low', 'high', 'xhigh', 'off'];

export function sanitizeUserPreferences(raw) {
  const r = raw && typeof raw === 'object' && !Array.isArray(raw) ? raw : {};
  const mt = r.maxTokens === '' || r.maxTokens === null || r.maxTokens === undefined ? NaN : Number(r.maxTokens);
  const t = r.temperature === '' || r.temperature === null || r.temperature === undefined ? NaN : Number(r.temperature);
  const p = r.topP === '' || r.topP === null || r.topP === undefined ? NaN : Number(r.topP);
  return {
    maxTokens: Number.isInteger(mt) && mt >= 1 && mt <= 32768 ? mt : 4096,
    temperature: Number.isFinite(t) && t >= 0 && t <= 2 ? t : null,
    topP: Number.isFinite(p) && p > 0 && p <= 1 ? p : null,
    topK: (r.topK === '' || r.topK === null || r.topK === undefined ? NaN : Number(r.topK)) >= 0 && Number.isInteger(Number(r.topK)) && Number(r.topK) <= 200 ? Number(r.topK) : null,
    reasoningEffort: typeof r.reasoningEffort === 'string' && VALID_REASONING_EFFORTS.includes(r.reasoningEffort) ? r.reasoningEffort : '',
    enterToSend: typeof r.enterToSend === 'boolean' ? r.enterToSend : true,
    expandThinking: r.expandThinking === true,
    compactDensity: r.compactDensity === true,
    zenMode: r.zenMode === true,
  };
}

export function loadUserPreferences(storage) {
  try {
    const raw = storage?.getItem?.(USER_PREFS_STORAGE_KEY);
    if (!raw) return sanitizeUserPreferences({});
    return sanitizeUserPreferences(JSON.parse(raw));
  } catch {
    return sanitizeUserPreferences({});
  }
}

export function saveUserPreferences(storage, prefs) {
  const clean = sanitizeUserPreferences(prefs);
  try { storage?.setItem?.(USER_PREFS_STORAGE_KEY, JSON.stringify(clean)); } catch {}
  return clean;
}

export function validateNewKeyName(raw) {
  const name = String(raw ?? '').trim();
  if (!name) return { valid: false, name: '', error: 'Enter a name for the API key.' };
  if ([...name].length > 64) return { valid: false, name, error: 'Key name must be 64 characters or fewer.' };
  if (/[\u0000-\u001f\u007f]/.test(name)) return { valid: false, name, error: 'Key name cannot contain control characters.' };
  return { valid: true, name, error: '' };
}

export function restorePromptText(currentDraft, failedText) {
  if (typeof currentDraft === 'string' && currentDraft.trim().length > 0) return currentDraft;
  return String(failedText ?? '');
}

export function clearMatchingComposerDraft(currentDraft, retryPrompt) {
  const draft = String(currentDraft ?? '');
  const target = String(retryPrompt ?? '').trim();
  return draft.trim() === target && target.length > 0 ? '' : draft;
}

export function stripTrailingMatchingFailedUser(messages, promptText) {
  const list = Array.isArray(messages) ? messages.slice() : [];
  const target = String(promptText ?? '').trim();
  if (!target) return list;
  while (list.length) {
    const last = list[list.length - 1];
    if (last && last.role === 'user' && last.status === 'error' && last.content.trim() === target) list.pop();
    else break;
  }
  return list;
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



function jsonStringLength(str) {
  const s = String(str);
  let len = 2;
  for (let i = 0; i < s.length; i += 1) {
    const c = s.charCodeAt(i);
    if (c === 0x22 || c === 0x5c || c === 0x08 || c === 0x0c || c === 0x0a || c === 0x0d || c === 0x09) len += 2;
    else if (c < 0x20) len += 6;
    else if (c >= 0xd800 && c <= 0xdbff) {
      const next = s.charCodeAt(i + 1);
      if (next >= 0xdc00 && next <= 0xdfff) { len += 2; i += 1; } else len += 6;
    } else if (c >= 0xdc00 && c <= 0xdfff) len += 6;
    else len += 1;
  }
  return len;
}

function jsonLengthOf(v) {
  if (v === null || v === undefined) return 4;
  const t = typeof v;
  if (t === 'string') return jsonStringLength(v);
  if (t === 'number') return Number.isFinite(v) ? String(v).length : 4;
  if (t === 'boolean') return v ? 4 : 5;
  if (Array.isArray(v)) {
    let len = 2;
    for (let i = 0; i < v.length; i += 1) len += (i ? 1 : 0) + jsonLengthOf(v[i]);
    return len;
  }
  if (t === 'object') {
    let len = 1;
    let first = true;
    for (const [key, val] of Object.entries(v)) {
      if (val === undefined || typeof val === 'function') continue;
      if (!first) len += 1;
      first = false;
      len += jsonStringLength(key) + 1 + jsonLengthOf(val);
    }
    return len + 1;
  }
  return 4;
}

const VALID_MESSAGE_STATUSES = new Set(['complete', 'stopped', 'interrupted', 'error', 'truncated', 'sent']);
export const MAX_PERSIST_MESSAGES_PER_THREAD = 50_000;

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
  if (m.retryable === true) clean.retryable = true;
  if (Number.isInteger(m.omittedTurns) && m.omittedTurns > 0) clean.omittedTurns = m.omittedTurns;
  if (status === 'interrupted' && !clean.badge) clean.badge = 'Incomplete / interrupted';
  if (status === 'stopped' && !clean.badge) clean.badge = 'Stopped by user';
  if (status === 'truncated' && !clean.badge) clean.badge = 'Truncated (length limit)';
  return clean;
}

function sanitizeStoredThread(t, fallbackModel, maxMessages = MAX_PERSIST_MESSAGES_PER_THREAD) {
  if (!t || typeof t.id !== 'string' || !t.id) return null;
  const rawMsgs = Array.isArray(t.messages) ? t.messages : [];
  const windowed = rawMsgs.length > maxMessages ? rawMsgs.slice(rawMsgs.length - maxMessages) : rawMsgs;
  const messages = windowed.map(sanitizeStoredMessage).filter(Boolean);

  // Reconcile legacy plain 'sent' orphan user entries with no text answer.
  for (let i = 0; i < messages.length; i += 1) {
    const m = messages[i];
    if (m.role === 'user' && m.status === 'sent') {
      let paired = false;
      for (let j = i + 1; j < messages.length && messages[j].role !== 'user'; j += 1) {
        if (messages[j].role === 'assistant' && messages[j].content.trim()) { paired = true; break; }
      }
      if (!paired) {
        m.status = 'error';
        m.errorMessage = m.errorMessage || 'Generation did not complete (interrupted or cancelled before a reply).';
      }
    }
  }

  return {
    id: t.id,
    title: typeof t.title === 'string' && t.title.trim() ? t.title.slice(0, 100) : 'Saved chat',
    model: typeof t.model === 'string' && t.model ? t.model : fallbackModel,
    updatedAt: Number.isFinite(t.updatedAt) ? t.updatedAt : Date.now(),
    systemPrompt: typeof t.systemPrompt === 'string' ? t.systemPrompt.slice(0, 8000) : '',
    params: sanitizeChatParams(t.params),
    messages,
  };
}

function cutIndexForBudget(msgLengths, suffixSums, msgBudgetChars) {
  // Find smallest start index whose suffix of messages fits msgBudgetChars (binary search on O(N) suffix sums).
  const m = msgLengths.length;
  if (m === 0 || msgBudgetChars <= 0) return m;
  const totalWithCommas = (start) => {
    const count = m - start;
    return suffixSums[start] + (count > 0 ? count - 1 : 0);
  };
  let lo = 0;
  let hi = m;
  while (lo < hi) {
    const mid = Math.floor((lo + hi) / 2);
    if (totalWithCommas(mid) <= msgBudgetChars) hi = mid;
    else lo = mid + 1;
  }
  return lo;
}

export function serializeThreads(threads, activeThreadId, { maxThreads = 50, maxChars = 1_500_000, maxMessagesPerThread = MAX_PERSIST_MESSAGES_PER_THREAD } = {}) {
  const cap = Math.max(1000, Number(maxChars) || 1_500_000);
  const sanitized = (Array.isArray(threads) ? threads : [])
    .map((t) => sanitizeStoredThread(t, '', maxMessagesPerThread))
    .filter(Boolean)
    .slice(-maxThreads);

  const outerBase = jsonLengthOf({ version: STORAGE_VERSION, activeThreadId, threads: [] });
  const priority = sanitized.slice().sort((a, b) => {
    if (a.id === activeThreadId) return -1;
    if (b.id === activeThreadId) return 1;
    return b.updatedAt - a.updatedAt;
  });
  const selected = priority.slice(0, maxThreads);
  const perThreadInfo = new Map();
  for (const t of selected) {
    const msgLengths = t.messages.map((m) => jsonLengthOf(m));
    const suffixSums = new Array(msgLengths.length + 1);
    suffixSums[msgLengths.length] = 0;
    for (let i = msgLengths.length - 1; i >= 0; i -= 1) suffixSums[i] = suffixSums[i + 1] + msgLengths[i];
    const baseLen = jsonLengthOf({ id: t.id, title: t.title, model: t.model, updatedAt: t.updatedAt, systemPrompt: t.systemPrompt, params: t.params, messages: [] });
    perThreadInfo.set(t.id, { msgLengths, suffixSums, baseLen });
  }

  // Allocate budget across selected threads in priority order with one O(N) pass.
  let remainingChars = Math.max(100, cap - outerBase - selected.length);
  const chosenIds = new Set();
  const chosenMsgStart = new Map();
  const remainingCountByIdx = (idx) => Math.max(1, selected.length - idx);
  for (let idx = 0; idx < priority.length; idx += 1) {
    const t = priority[idx];
    if (remainingChars < 200 && idx >= maxThreads) continue;
    if (remainingChars < 50) break;
    const info = perThreadInfo.get(t.id);
    const share = Math.max(0, Math.floor(remainingChars / remainingCountByIdx(idx)) - info.baseLen - 16);
    const startIdx = cutIndexForBudget(info.msgLengths, info.suffixSums, share);
    const slice = t.messages.slice(startIdx);
    const sliceChars = (info.suffixSums[0] - info.suffixSums[startIdx]) + (slice.length > 0 ? slice.length - 1 : 0);
    const threadChars = info.baseLen + sliceChars;
    remainingChars -= threadChars + 1;
    chosenIds.add(t.id);
    chosenMsgStart.set(t.id, startIdx);
  }

  const finalThreads = sanitized
    .filter((t) => chosenIds.has(t.id))
    .map((t) => ({ ...t, messages: t.messages.slice(chosenMsgStart.get(t.id) || 0) }));
  const payload = { version: STORAGE_VERSION, activeThreadId, threads: finalThreads };
  // Exactly one full-payload stringify for the bounded selection.
  return JSON.stringify(payload);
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
  const boundedThreads = parsed.threads.slice(-50);
  const threads = boundedThreads.map((t) => sanitizeStoredThread(t, defaultModel)).filter(Boolean);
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
  const serialized = serializeThreads(threads, activeThreadId);
  try {
    storage?.setItem?.(STORAGE_KEY, serialized);
    return true;
  } catch {
    try {
      const pruned = serializeThreads(threads, activeThreadId, { maxChars: 200_000, maxThreads: 10, maxMessagesPerThread: 2_000 });
      storage?.setItem?.(STORAGE_KEY, pruned);
      return true;
    } catch {
      return false;
    }
  }
}

export class ChatRunController {
  constructor({ fetchImpl, onEvent, navigate, contextWindow = DEFAULT_CONTEXT_WINDOW } = {}) {
    if (typeof fetchImpl !== 'function') throw new TypeError('ChatRunController requires fetchImpl');
    this.fetchImpl = fetchImpl;
    this.onEvent = typeof onEvent === 'function' ? onEvent : () => {};
    this.navigate = typeof navigate === 'function' ? navigate : null;
    this.contextWindow = Number(contextWindow) || DEFAULT_CONTEXT_WINDOW;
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

  cancelActiveForSwitch(options = {}) {
    const run = this.activeRun;
    const hasOutput = run && (run.state.content !== '' || run.state.reasoning !== '');
    if (run) {
      run.stopRequested = true;
      const outcome = hasOutput
        ? {
            kind: 'stopped',
            status: 'stopped',
            badge: options.badge || 'Stopped (switched chat)',
            commitAssistant: true,
            keepVisible: true,
            removeUserBubble: false,
            markUserError: false,
            restorePrompt: false,
            retryable: false,
            incomplete: true,
            message: options.badge || 'Stopped (switched chat)',
            notice: null,
          }
        : { kind: 'stopped-empty', removeUserBubble: true, commitAssistant: false };
      if (!options.deletedThread) {
        this.commitOutcome(run, outcome);
        if (!hasOutput) {
          // commitOutcome for stopped-empty removes the unanswered user turn.
        }
      }
      run.settledOutcome = outcome;
      run.committedOutcome = true;
    }

    this.generation += 1;
    this.activeRun = null;
    if (run && !options.deletedThread) {
      this.emit('persist', { thread: run.thread, immediate: true });
    }
    if (run) run.controller.abort();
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
      this.emit('persist', { thread: run.thread, immediate: true });
      this.emit('status-announce', { text: outcome.message, viewCurrent: true });
    }
    run.controller.abort();
    return true;
  }

  async start({ thread, text, model, params = {}, fetchUrl = '/ui-api/chat' }) {
    const prompt = typeof text === 'string' ? text.trim() : '';
    if (!prompt || !thread) return { started: false, reason: 'empty' };
    if (this.activeRun) return { started: false, reason: 'busy' };

    const contextWindow = Number(params.contextWindow) || this.contextWindow || DEFAULT_CONTEXT_WINDOW;
    let payload;
    try {
      payload = buildChatRequestBody({
        model,
        threadMessages: [...thread.messages, { role: 'user', content: prompt }],
        systemPrompt: params.systemPrompt ?? thread.systemPrompt ?? '',
        maxTokens: params.maxTokens ?? 4096,
        temperature: params.temperature,
        topP: params.topP,
        topK: params.topK,
        frequencyPenalty: params.frequencyPenalty,
        presencePenalty: params.presencePenalty,
        seed: params.seed,
        stop: params.stop,
        reasoningEffort: params.reasoningEffort,
        contextWindow,
        includeUsage: params.includeUsage !== undefined ? params.includeUsage : true,
      });
    } catch (preErr) {
      const msg = preErr?.message || 'Request could not be sent locally due to validation or context size.';
      this.emit('pre-flight-error', { thread, prompt, message: msg, viewCurrent: true });
      this.emit('status-announce', { text: msg, viewCurrent: true });
      return {
        started: false,
        kind: 'preflight-failed',
        status: 'error',
        restorePrompt: true,
        retryable: false,
        message: msg,
        omittedTurns: preErr?.omittedTurns || 0,
      };
    }

    const omittedTurns = payload.omittedTurns || 0;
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
      contextWindow,
      omittedTurns,
      controller,
      state: createStreamState(),
      stopRequested: false,
      assistantCommitted: false,
      settledOutcome: null,
      committedOutcome: false,
      headersReceived: false,
      userMsg,
    };

    this.activeRun = run;
    thread.messages.push(userMsg);
    thread.updatedAt = Date.now();

    const viewCurrent = () => run.generation === this.generation;
    this.emit('user-added', { runId, threadId: thread.id, message: userMsg, viewCurrent: viewCurrent() });
    this.emit('turn-start', {
      runId,
      threadId: thread.id,
      model,
      prompt,
      run,
      omittedTurns,
      contextWindow,
      viewCurrent: viewCurrent(),
    });
    this.emit('busy-change', { busy: true, viewCurrent: true });
    this.emit('status-announce', { text: 'Generating response', viewCurrent: true });
    this.emit('persist', { thread });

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
      } else if (r.status === 401) {
        try { await r.body?.cancel?.(); } catch { /* ignore */ }
        outcome = {
          kind: 'unauthorized',
          status: 'unauthorized',
          badge: null,
          commitAssistant: false,
          keepVisible: false,
          removeUserBubble: true,
          markUserError: false,
          restorePrompt: false,
          retryable: false,
          incomplete: false,
          message: 'Session expired. Redirecting to sign in...',
          notice: null,
        };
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
      this.emit('persist', { thread, immediate: outcome.kind === 'unauthorized' });
      this.emit('status-announce', { text: outcome.message, viewCurrent: true });
      if (outcome.kind === 'unauthorized' && this.navigate) {
        this.navigate('/login');
      }
    }
    if (this.activeRun === run) {
      this.activeRun = null;
      this.emit('busy-change', { busy: false, viewCurrent: viewCurrent() });
    }
    return resolvedOutcome;
  }

  commitOutcome(run, outcome) {
    const { thread, userMsg, state } = run;
    if (outcome.kind === 'stopped-empty' || outcome.kind === 'unauthorized') {
      const idx = thread.messages.indexOf(userMsg);
      if (idx !== -1) thread.messages.splice(idx, 1);
      return;
    }
    if (outcome.markUserError) {
      userMsg.status = 'error';
      userMsg.errorMessage = outcome.message;
      return;
    }
    userMsg.status = 'complete';
    if (outcome.commitAssistant && !run.assistantCommitted) {
      const assistantMsg = { role: 'assistant', content: state.content, status: outcome.status };
      if (state.reasoning) assistantMsg.reasoning = state.reasoning;
      if (outcome.badge) assistantMsg.badge = outcome.badge;
      if (outcome.notice) assistantMsg.notice = outcome.notice;
      assistantMsg.retryable = outcome.retryable === true;
      if (run.omittedTurns > 0) assistantMsg.omittedTurns = run.omittedTurns;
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

export function usageLabel(usage) {
  if (!usage || typeof usage !== 'object') return '';
  const p = usage.prompt_tokens;
  const c = usage.completion_tokens;
  if (Number.isFinite(p) || Number.isFinite(c)) return `Tokens: ${Number(p) || 0} in / ${Number(c) || 0} out`;
  if (Number.isFinite(usage.total_tokens)) return `Tokens: ${usage.total_tokens} total`;
  return '';
}

export function renderAssistantBubbleInto(root, m, doc = globalThis.document, actions = {}) {
  if (!root || !doc) return root;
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

  if (m.omittedTurns > 0) {
    const omitNote = doc.createElement('div');
    omitNote.className = 'context-notice';
    omitNote.textContent = `Context budget: ${m.omittedTurns} earlier turn(s) omitted from this request only; saved in this chat.`;
    root.appendChild(omitNote);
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
    renderMarkdownInto(bodyEl, m.content, doc, actions.copyHooks || {});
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
    usageSpan.className = 'usage-tag';
    usageSpan.textContent = uLabel;
    meta.appendChild(usageSpan);
  }
  const copyBtn = doc.createElement('button');
  copyBtn.type = 'button';
  copyBtn.className = 'msg-copy';
  copyBtn.textContent = 'Copy';
  copyBtn.addEventListener('click', () => {
    if (actions.onCopyText) actions.onCopyText(m.content || m.reasoning || '', copyBtn);
    else copyTextToClipboard(m.content || m.reasoning || '', copyBtn, doc);
  });
  meta.appendChild(copyBtn);

  if (m.status === 'interrupted' || m.retryable === true || m.status === 'truncated') {
    const retryBtn = doc.createElement('button');
    retryBtn.type = 'button';
    retryBtn.className = 'turn-retry';
    retryBtn.textContent = 'Retry';
    retryBtn.addEventListener('click', () => actions.onRetry?.(m));
    meta.appendChild(retryBtn);
  }
  root.appendChild(meta);
  return root;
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
  const backdropEl = byId('sidebar-backdrop');
  const zenToggleBtn = byId('zen-toggle');
  const zenExitBtn = byId('zen-exit');
  const preferencesBtn = byId('preferences-btn');
  const preferencesDialog = byId('preferences-dialog');
  const preferencesCloseBtn = byId('preferences-close');
  const preferencesSaveBtn = byId('preferences-save');
  const preferencesResetBtn = byId('preferences-reset');
  const prefMaxTokensInput = byId('pref-max-tokens');
  const prefTemperatureInput = byId('pref-temperature');
  const prefTopPInput = byId('pref-top-p');
  const prefReasoningSelect = byId('pref-reasoning-effort');
  const prefTopKInput = byId('pref-top-k');
  const prefEnterToSendInput = byId('pref-enter-to-send');
  const prefExpandThinkingInput = byId('pref-expand-thinking');
  const prefCompactDensityInput = byId('pref-compact-density');
  const prefZenModeInput = byId('pref-zen-mode');
  const preferencesStatusEl = byId('preferences-status');
  const apiKeysBtn = byId('api-keys-btn');
  const apiKeysDialog = byId('api-keys-dialog');
  const apiKeysCloseBtn = byId('api-keys-close');
  const createKeyForm = byId('create-key-form');
  const newKeyNameInput = byId('new-key-name');
  const createKeyBtn = byId('create-key-btn');
  const createdKeyBox = byId('created-key-box');
  const createdKeyValueEl = byId('created-key-value');
  const copyCreatedKeyBtn = byId('copy-created-key');
  const keyActionStatusEl = byId('key-action-status');
  const refreshKeysBtn = byId('refresh-keys-btn');
  const apiKeyListEl = byId('api-key-list');
  const composerHintEl = byId('composer-hint');
  const logoutBtn = byId('logout-btn');
  const statusLiveEl = byId('status-live');
  const runStatusEl = byId('run-status');
  const modelStatusEl = byId('model-status');
  const jumpBottomBtn = byId('jump-bottom');
  const systemPromptInput = byId('system-prompt');
  const maxTokensInput = byId('max-tokens');
  const temperatureInput = byId('temperature');
  const topPInput = byId('top-p');
  const topKInput = byId('top-k');
  const freqPenaltyInput = byId('freq-penalty');
  const presPenaltyInput = byId('pres-penalty');
  const seedInput = byId('seed');
  const stopSequencesInput = byId('stop-sequences');
  const threadSearchInput = byId('thread-search');
  const resetChatParamsBtn = byId('reset-chat-params');
  const exportMdBtn = byId('export-md-btn');
  const exportJsonBtn = byId('export-json-btn');
  const contextMeterFill = byId('context-meter-fill');
  const contextMeterLabel = byId('context-meter-label');
  const reasoningSelect = byId('reasoning-effort');
  const regenerateBtn = byId('regenerate');
  const deleteLastBtn = byId('delete-last');
  const layoutEl = doc.querySelector('.app-layout');
  const paramsErrorEl = byId('params-error');
  const paramsDetailsEl = doc.querySelector('.params');

  const defaultModel = modelSelect.getAttribute('data-default-model') || modelSelect.value || '';
  const defaultContextWindow = Number(layoutEl?.getAttribute('data-context-window') || messagesEl.getAttribute('data-context-window')) || DEFAULT_CONTEXT_WINDOW;
  const modelContextSizes = new Map();
  const storage = getSafeStorage(win);
  let currentPrefs = loadUserPreferences(storage);
  const loaded = loadThreadsFromStorage(storage, defaultModel);
  let threads = loaded.threads;
  for (const t of threads) t.params = initialThreadParams(t, currentPrefs);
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

  const createLocalThread = (title = 'New chat') => {
    const t = createThread(makeLocalId(), modelSelect.value || defaultModel, title);
    t.params = defaultChatParams(currentPrefs);
    return t;
  };

  const activeThread = () => {
    let t = threads.find((item) => item.id === activeThreadId);
    if (!t) {
      t = threads[0] || null;
      if (!t) {
        t = createLocalThread('New chat');
        threads.push(t);
      }
      activeThreadId = t.id;
    }
    return t;
  };

  let persistDirty = false;
  let persistScheduled = false;
  let contextMeterFrame = null;
  const flushPersistNow = () => {
    persistDirty = false;
    saveThreadsToStorage(storage, threads, activeThreadId);
  };
  const persistNow = () => {
    persistDirty = true;
    if (persistScheduled) return;
    persistScheduled = true;
    const runFlush = () => {
      persistScheduled = false;
      if (persistDirty) flushPersistNow();
    };
    if (typeof win.queueMicrotask === 'function') win.queueMicrotask(runFlush);
    else queueMicrotask(runFlush);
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
    form.setAttribute('aria-busy', String(busy));
    messagesEl.setAttribute('aria-live', busy ? 'off' : 'polite');
    if (!busy && runStatusEl) runStatusEl.textContent = '';
    syncTurnActionsUI();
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

  const paintAssistantBubble = (root, m, thread) => {
    const out = renderAssistantBubbleInto(root, m, doc, {
      copyHooks: copyHandler,
      onCopyText: (text, btn) => copyTextToClipboard(text, btn, doc, win.navigator),
      onRetry: (msg) => retryAssistantMessage(thread, msg),
    });
    if (currentPrefs.expandThinking) {
      const det = root.querySelector?.('.thinking');
      if (det) det.open = true;
    }
    return out;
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
    if (runController.isBusy()) return Promise.resolve({ started: false, reason: 'busy' });
    const target = threads.find((t) => t.messages.includes(userMsg)) || thread;
    const idx = target.messages.indexOf(userMsg);
    const text = userMsg.content;
    if (idx !== -1) target.messages.splice(idx, 1);
    input.value = clearMatchingComposerDraft(input.value, text);
    renderActiveThread();
    return submitPrompt(text);
  };

  const retryAssistantMessage = (thread, assistantMsg) => {
    if (runController.isBusy()) return Promise.resolve({ started: false, reason: 'busy' });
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
    if (!prompt) return Promise.resolve({ started: false, reason: 'no-prompt' });
    target.messages.splice(start, count);
    input.value = clearMatchingComposerDraft(input.value, prompt);
    renderActiveThread();
    return submitPrompt(prompt);
  };

  const renderActiveThread = () => {
    const thread = activeThread();
    messagesEl.replaceChildren();
    if (thread.systemPrompt && systemPromptInput) {
      systemPromptInput.value = thread.systemPrompt;
    } else if (systemPromptInput) {
      systemPromptInput.value = '';
    }
    loadThreadParamsToForm(thread);
    scheduleContextMeter();
    if (thread.model) {
      const hasOpt = Array.from(modelSelect.options || []).some((o) => o.value === thread.model);
      if (hasOpt) modelSelect.value = thread.model;
    }
    if (!thread.messages.length) {
      messagesEl.appendChild(createPlaceholder());
      syncTurnActionsUI();
      return;
    }
    for (const m of thread.messages) {
      const div = doc.createElement('div');
      if (m.role === 'user') {
        div.className = 'msg user';
        renderUserBubbleInto(div, m, thread);
      } else {
        div.className = 'msg assistant';
        paintAssistantBubble(div, m, thread);
      }
      messagesEl.appendChild(div);
    }
    syncTurnActionsUI();
    scrollToBottomNow();
  };

  const renderSidebar = () => {
    if (!threadListEl) return;
    threadListEl.replaceChildren();
    const visible = filterThreads(threads, threadSearchInput?.value || '');
    if (visible.length === 0) {
      const emptyLi = doc.createElement('li');
      emptyLi.className = 'thread-list-empty';
      emptyLi.textContent = 'No matching chats';
      threadListEl.appendChild(emptyLi);
      return;
    }
    for (const t of visible) {
      const li = doc.createElement('li');
      li.className = 'thread-item' + (t.id === activeThreadId ? ' active' : '');
      const openBtn = doc.createElement('button');
      openBtn.type = 'button';
      openBtn.className = 'thread-open';
      openBtn.setAttribute('aria-current', t.id === activeThreadId ? 'page' : 'false');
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
        if (wasActive) runController.cancelActiveForSwitch({ deletedThread: true, reason: 'delete' });
        threads.splice(idx, 1);
        if (wasActive) {
          clearRunDomEntries();
          if (!threads.length) {
            const fresh = createLocalThread('New chat');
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
      runController.cancelActiveForSwitch({ reason: 'switch' });
      clearRunDomEntries();
      activeThreadId = id;
      flushPersistNow();
      renderActiveThread();
    }
    renderSidebar();
    if (win.innerWidth <= 640) sidebarEl?.classList.remove('open');
    syncSidebarToggle();
  };

  const runController = new ChatRunController({
    fetchImpl: (...args) => win.fetch(...args),
    navigate: (path) => win.location.assign(path),
    contextWindow: defaultContextWindow,
    onEvent: (type, p) => {
      if (type === 'busy-change') {
        if (p.viewCurrent !== false) setBusyUI(p.busy);
        return;
      }
      if (type === 'persist') {
        if (p.immediate) flushPersistNow();
        else persistNow();
        return;
      }
      if (type === 'pre-flight-error') {
        if (p.viewCurrent === false) return;
        messagesEl.querySelector('.preflight-error')?.remove();
        const banner = doc.createElement('div');
        banner.className = 'preflight-error';
        banner.setAttribute('role', 'alert');
        banner.textContent = p.message;
        messagesEl.appendChild(banner);
        input.value = restorePromptText(input.value, p.prompt);
        if (runStatusEl) runStatusEl.textContent = '';
        input.focus();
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
        }
        let trimNote = null;
        if (p.omittedTurns > 0) {
          trimNote = doc.createElement('div');
          trimNote.className = 'context-notice';
          trimNote.textContent = `Context budget: ${p.omittedTurns} earlier turn(s) omitted from this model request only. All turns stay saved in this chat.`;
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
        const usageSpan = doc.createElement('span');
        usageSpan.className = 'usage-tag';
        meta.appendChild(usageSpan);
        const copyBtn = doc.createElement('button');
        copyBtn.type = 'button';
        copyBtn.className = 'msg-copy';
        copyBtn.textContent = 'Copy';
        copyBtn.addEventListener('click', () => {
          copyTextToClipboard(p.run.state.content || p.run.state.reasoning || '', copyBtn, doc, win.navigator);
        });
        meta.appendChild(copyBtn);

        if (trimNote) outDiv.appendChild(trimNote);
        outDiv.appendChild(phaseEl);
        outDiv.appendChild(details);
        outDiv.appendChild(contentEl);
        outDiv.appendChild(meta);
        messagesEl.appendChild(outDiv);
        syncTurnActionsUI();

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
          }
        }, 1000);
        runDom.set(p.runId, entry);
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

        if (p.outcome.kind === 'unauthorized') {
          entry?.userBubble?.remove();
          entry?.outDiv?.remove();
          ensureEmptyState();
          if (runStatusEl) runStatusEl.textContent = '';
        } else if (p.outcome.kind === 'stopped-empty') {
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
          paintAssistantBubble(entry.outDiv, p.assistantMessage, thread);
          if (wasNearBottom || stickToBottom) scrollToBottomNow();
          if (runStatusEl) runStatusEl.textContent = '';
          if (p.outcome.kind === 'stopped') input.focus();
        }
        syncTurnActionsUI();
        scheduleContextMeter();
      }
    },
  });

  function syncTurnActionsUI() {
    const t = activeThread();
    const hasUserTurn = Boolean(t && t.messages.some((m) => m.role === 'user'));
    const busy = runController.isBusy();
    if (regenerateBtn) regenerateBtn.disabled = busy || !hasUserTurn;
    if (deleteLastBtn) deleteLastBtn.disabled = busy || !hasUserTurn;
  }

  function syncSidebarToggle() {
    if (!toggleSidebarBtn) return;
    const isMobile = win.innerWidth <= 640;
    const expanded = isMobile
      ? Boolean(sidebarEl?.classList.contains('open'))
      : !layoutEl?.classList.contains('sidebar-collapsed');
    toggleSidebarBtn.setAttribute('aria-expanded', String(expanded));
    toggleSidebarBtn.setAttribute('aria-label', expanded ? 'Hide conversations' : 'Show conversations');
    backdropEl?.classList.toggle('visible', isMobile && expanded);
  }

  function applyZenMode(on) {
    const enabled = Boolean(on);
    layoutEl?.classList.toggle('zen-mode', enabled);
    zenToggleBtn?.setAttribute('aria-pressed', String(enabled));
    zenExitBtn?.classList.toggle('hidden', !enabled);
    if (prefZenModeInput) prefZenModeInput.checked = enabled;
    if (enabled && sidebarEl?.classList.contains('open')) {
      sidebarEl.classList.remove('open');
      syncSidebarToggle();
    }
  }

  function applyPreferences(p, applyFields) {
    layoutEl?.classList.toggle('density-compact', Boolean(p.compactDensity));
    if (applyFields !== false) scheduleContextMeter();
    if (composerHintEl) {
      composerHintEl.textContent = p.enterToSend
        ? 'Enter to send, Shift+Enter for newline'
        : 'Use Send button to submit (Enter adds newline)';
    }
    applyZenMode(p.zenMode);
    if (p.expandThinking) {
      messagesEl.querySelectorAll?.('details.thinking')?.forEach((d) => { d.open = true; });
    }
  }

  function fillPreferencesForm(p) {
    if (prefMaxTokensInput) prefMaxTokensInput.value = String(p.maxTokens);
    if (prefTemperatureInput) prefTemperatureInput.value = p.temperature === null ? '' : String(p.temperature);
    if (prefTopPInput) prefTopPInput.value = p.topP === null ? '' : String(p.topP);
    if (prefTopKInput) prefTopKInput.value = p.topK === null || p.topK === undefined ? '' : String(p.topK);
    if (prefReasoningSelect) prefReasoningSelect.value = p.reasoningEffort;
    if (prefEnterToSendInput) prefEnterToSendInput.checked = p.enterToSend;
    if (prefExpandThinkingInput) prefExpandThinkingInput.checked = p.expandThinking;
    if (prefCompactDensityInput) prefCompactDensityInput.checked = p.compactDensity;
    if (prefZenModeInput) prefZenModeInput.checked = p.zenMode;
  }

  function readPreferencesForm() {
    return {
      maxTokens: prefMaxTokensInput ? prefMaxTokensInput.value : 4096,
      temperature: prefTemperatureInput ? prefTemperatureInput.value : '',
      topP: prefTopPInput ? prefTopPInput.value : '',
      topK: prefTopKInput ? prefTopKInput.value : '',
      reasoningEffort: prefReasoningSelect ? prefReasoningSelect.value : '',
      enterToSend: prefEnterToSendInput ? Boolean(prefEnterToSendInput.checked) : true,
      expandThinking: Boolean(prefExpandThinkingInput?.checked),
      compactDensity: Boolean(prefCompactDensityInput?.checked),
      zenMode: Boolean(prefZenModeInput?.checked),
    };
  }

  function setPrefsStatus(text, kind) {
    if (!preferencesStatusEl) return;
    preferencesStatusEl.textContent = text || '';
    preferencesStatusEl.className = 'modal-status' + (kind ? ` ${kind}` : '');
  }

  function setKeyStatus(text, kind) {
    if (!keyActionStatusEl) return;
    keyActionStatusEl.textContent = text || '';
    keyActionStatusEl.className = 'modal-status' + (kind ? ` ${kind}` : '');
  }

  function openModal(dlg) {
    if (!dlg) return;
    if (typeof dlg.showModal === 'function') {
      if (!dlg.open) dlg.showModal();
    } else {
      dlg.open = true;
      dlg.setAttribute('open', '');
    }
  }

  function closeModal(dlg) {
    if (!dlg) return;
    if (typeof dlg.close === 'function') {
      dlg.close();
    } else {
      dlg.open = false;
      dlg.removeAttribute?.('open');
    }
  }

  function clearCreatedKeyDisplay() {
    if (createdKeyValueEl) createdKeyValueEl.textContent = '';
    createdKeyBox?.classList.add('hidden');
  }

  function errorMessageFromPayload(data, status) {
    const msg = data?.error?.message || data?.message;
    return typeof msg === 'string' && msg ? msg : `Request failed (HTTP ${status})`;
  }

  async function loadApiKeys() {
    if (!apiKeyListEl) return;
    setKeyStatus('', '');
    try {
      const r = await win.fetch('/ui-api/keys', { method: 'GET', cache: 'no-store' });
      const data = await r.json().catch(() => null);
      if (!r.ok) {
        setKeyStatus(errorMessageFromPayload(data, r.status), 'error');
        return;
      }
      apiKeyListEl.replaceChildren();
      const items = Array.isArray(data?.data) ? data.data : [];
      if (!items.length) {
        const empty = doc.createElement('li');
        empty.className = 'api-key-meta';
        empty.textContent = 'No API keys found for this account.';
        apiKeyListEl.appendChild(empty);
        return;
      }
      for (const item of items) {
        const li = doc.createElement('li');
        li.className = 'api-key-item' + (item.is_active ? '' : ' revoked');

        const info = doc.createElement('div');
        info.className = 'api-key-info';

        const nameEl = doc.createElement('div');
        nameEl.className = 'api-key-name';
        nameEl.textContent = String(item.name || item.id || 'key');
        const badge = doc.createElement('span');
        badge.className = 'api-key-badge';
        badge.textContent = item.is_active ? (item.current ? 'Current session' : 'Active') : 'Revoked';
        nameEl.appendChild(badge);

        const metaEl = doc.createElement('div');
        metaEl.className = 'api-key-meta';
        metaEl.textContent = `ID: ${item.id} | Created: ${item.created_at || 'n/a'}${item.last_used_at ? ` | Last used: ${item.last_used_at}` : ''}`;

        info.appendChild(nameEl);
        info.appendChild(metaEl);
        li.appendChild(info);

        if (item.is_active) {
          const revokeBtn = doc.createElement('button');
          revokeBtn.type = 'button';
          revokeBtn.className = 'api-key-revoke';
          revokeBtn.textContent = 'Revoke';
          if (item.current) {
            revokeBtn.disabled = true;
            revokeBtn.setAttribute('title', 'This key is used by your current session');
          } else {
            let confirmTimer = null;
            revokeBtn.addEventListener('click', () => {
              if (revokeBtn.dataset.confirm === '1') {
                if (confirmTimer) clearTimeout(confirmTimer);
                revokeBtn.dataset.confirm = '0';
                revokeApiKey(String(item.id));
                return;
              }
              revokeBtn.dataset.confirm = '1';
              revokeBtn.textContent = 'Confirm revoke';
              revokeBtn.classList.add('confirm');
              confirmTimer = setTimeout(() => {
                if (revokeBtn.isConnected) {
                  revokeBtn.dataset.confirm = '0';
                  revokeBtn.textContent = 'Revoke';
                  revokeBtn.classList.remove('confirm');
                }
              }, 4000);
            });
          }
          li.appendChild(revokeBtn);
        }
        apiKeyListEl.appendChild(li);
      }
    } catch {
      setKeyStatus('Could not load API keys from the server.', 'error');
    }
  }

  async function createApiKey() {
    const v = validateNewKeyName(newKeyNameInput?.value || '');
    if (!v.valid) {
      setKeyStatus(v.error, 'error');
      newKeyNameInput?.focus?.();
      return;
    }
    if (createKeyBtn?.disabled) return;
    if (createKeyBtn) {
      createKeyBtn.disabled = true;
      createKeyBtn.textContent = 'Creating...';
    }
    setKeyStatus('Creating API key...', '');
    try {
      const r = await win.fetch('/ui-api/keys', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: v.name }),
      });
      const data = await r.json().catch(() => null);
      if (r.ok && data && typeof data.key === 'string' && data.key.length > 0) {
        if (createdKeyValueEl) createdKeyValueEl.textContent = data.key;
        createdKeyBox?.classList.remove('hidden');
        if (newKeyNameInput) newKeyNameInput.value = '';
        await loadApiKeys();
        setKeyStatus('API key created. Copy it now; it is shown only once.', 'success');
      } else {
        setKeyStatus(errorMessageFromPayload(data, r.status), 'error');
      }
    } catch {
      setKeyStatus('Could not reach the server to create a key.', 'error');
    } finally {
      if (createKeyBtn) {
        createKeyBtn.disabled = false;
        createKeyBtn.textContent = 'Create key';
      }
    }
  }

  async function revokeApiKey(keyId) {
    try {
      const r = await win.fetch(`/ui-api/keys/${encodeURIComponent(keyId)}`, { method: 'DELETE' });
      const data = await r.json().catch(() => null);
      if (r.ok) {
        await loadApiKeys();
        setKeyStatus('API key revoked.', 'success');
      } else {
        setKeyStatus(errorMessageFromPayload(data, r.status), 'error');
      }
    } catch {
      setKeyStatus('Could not reach the server to revoke key.', 'error');
    }
  }

  zenToggleBtn?.addEventListener('click', () => {
    const next = !layoutEl?.classList.contains('zen-mode');
    currentPrefs = saveUserPreferences(storage, { ...currentPrefs, zenMode: next });
    applyZenMode(next);
  });
  zenExitBtn?.addEventListener('click', () => {
    currentPrefs = saveUserPreferences(storage, { ...currentPrefs, zenMode: false });
    applyZenMode(false);
    input.focus?.();
  });

  preferencesBtn?.addEventListener('click', () => {
    currentPrefs = loadUserPreferences(storage);
    fillPreferencesForm(currentPrefs);
    setPrefsStatus('', '');
    openModal(preferencesDialog);
  });
  preferencesCloseBtn?.addEventListener('click', () => closeModal(preferencesDialog));
  preferencesDialog?.addEventListener('click', (e) => {
    if (e.target === preferencesDialog) closeModal(preferencesDialog);
  });
  preferencesResetBtn?.addEventListener('click', () => {
    fillPreferencesForm(sanitizeUserPreferences({}));
    setPrefsStatus('Defaults loaded into form. Click Save preferences to apply.', '');
  });
  preferencesSaveBtn?.addEventListener('click', () => {
    const next = sanitizeUserPreferences(readPreferencesForm());
    currentPrefs = saveUserPreferences(storage, next);
    applyPreferences(currentPrefs, true);
    fillPreferencesForm(currentPrefs);
    setPrefsStatus('Preferences saved.', 'success');
  });

  apiKeysBtn?.addEventListener('click', () => {
    clearCreatedKeyDisplay();
    setKeyStatus('', '');
    openModal(apiKeysDialog);
    loadApiKeys();
  });
  apiKeysCloseBtn?.addEventListener('click', () => {
    clearCreatedKeyDisplay();
    closeModal(apiKeysDialog);
  });
  apiKeysDialog?.addEventListener('close', clearCreatedKeyDisplay);
  apiKeysDialog?.addEventListener('click', (e) => {
    if (e.target === apiKeysDialog) {
      clearCreatedKeyDisplay();
      closeModal(apiKeysDialog);
    }
  });
  refreshKeysBtn?.addEventListener('click', () => { loadApiKeys(); });
  createKeyForm?.addEventListener('submit', (e) => {
    e.preventDefault();
    createApiKey();
  });
  copyCreatedKeyBtn?.addEventListener('click', () => {
    const val = createdKeyValueEl?.textContent || '';
    if (val) copyTextToClipboard(val, copyCreatedKeyBtn, doc, win.navigator);
  });

  win.addEventListener?.('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && (e.key === 'k' || e.key === 'K')) {
      e.preventDefault?.();
      threadSearchInput?.focus?.();
      threadSearchInput?.select?.();
      return;
    }
    if (e.altKey && !e.ctrlKey && !e.metaKey && (e.key === 'z' || e.key === 'Z')) {
      e.preventDefault?.();
      const next = !layoutEl?.classList.contains('zen-mode');
      currentPrefs = saveUserPreferences(storage, { ...currentPrefs, zenMode: next });
      applyZenMode(next);
      return;
    }
    if (e.key === 'Escape' && layoutEl?.classList.contains('zen-mode') && !preferencesDialog?.open && !apiKeysDialog?.open) {
      currentPrefs = saveUserPreferences(storage, { ...currentPrefs, zenMode: false });
      applyZenMode(false);
    }
  });

  function loadThreadParamsToForm(thread) {
    const p = sanitizeChatParams(thread?.params);
    if (thread) thread.params = p;
    if (maxTokensInput) maxTokensInput.value = String(p.maxTokens);
    if (temperatureInput) temperatureInput.value = p.temperature === null ? '' : String(p.temperature);
    if (topPInput) topPInput.value = p.topP === null ? '' : String(p.topP);
    if (topKInput) topKInput.value = p.topK === null ? '' : String(p.topK);
    if (freqPenaltyInput) freqPenaltyInput.value = p.frequencyPenalty === null ? '' : String(p.frequencyPenalty);
    if (presPenaltyInput) presPenaltyInput.value = p.presencePenalty === null ? '' : String(p.presencePenalty);
    if (seedInput) seedInput.value = p.seed === null ? '' : String(p.seed);
    if (reasoningSelect) reasoningSelect.value = p.reasoningEffort;
    if (stopSequencesInput) stopSequencesInput.value = p.stop;
  }

  function onParamFormInput() {
    const t = activeThread();
    t.params = sanitizeChatParams({
      maxTokens: maxTokensInput?.value,
      temperature: temperatureInput?.value,
      topP: topPInput?.value,
      topK: topKInput?.value,
      frequencyPenalty: freqPenaltyInput?.value,
      presencePenalty: presPenaltyInput?.value,
      seed: seedInput?.value,
      reasoningEffort: reasoningSelect?.value || '',
      stop: stopSequencesInput?.value || '',
    });
    persistNow();
    scheduleContextMeter();
  }

  function updateContextMeter() {
    const t = activeThread();
    const maxTok = Number(maxTokensInput?.value) || 4096;
    const win = modelContextSizes.get(modelSelect.value) || defaultContextWindow;
    const u = computeContextUsage({
      messages: t?.messages || [],
      systemPrompt: systemPromptInput?.value || '',
      maxTokens: maxTok,
      contextWindow: win,
    });
    if (contextMeterLabel) {
      contextMeterLabel.textContent = `Context: ~${u.promptTokens.toLocaleString()} / ${u.contextWindow.toLocaleString()} tok`;
      contextMeterLabel.setAttribute('title', `Estimated prompt tokens. Also reserving ${u.maxTokens} max output tokens.`);
    }
    if (contextMeterFill) {
      const pct = Math.max(1, Math.min(100, Math.round(u.ratio * 100)));
      contextMeterFill.setAttribute('style', `width: ${pct}%`);
      contextMeterFill.className = 'context-meter-fill' + (u.ratio > 0.9 ? ' danger' : (u.ratio > 0.75 ? ' warn' : ''));
    }
  }

  function scheduleContextMeter() {
    if (contextMeterFrame !== null && contextMeterFrame !== undefined) return;
    contextMeterFrame = scheduleFrame(() => {
      contextMeterFrame = null;
      updateContextMeter();
    });
  }

  function downloadChatExport(asJson) {
    const t = activeThread();
    const text = asJson ? threadToJsonExport(t) : threadToMarkdown(t);
    const urlApi = win.URL || (typeof URL !== 'undefined' ? URL : null);
    const BlobCtor = win.Blob || (typeof Blob !== 'undefined' ? Blob : null);
    if (!urlApi?.createObjectURL || !BlobCtor) return false;
    const blob = new BlobCtor([text], { type: asJson ? 'application/json' : 'text/markdown' });
    const url = urlApi.createObjectURL(blob);
    const a = doc.createElement('a');
    const slug = String(t.title || 'chat').replace(/[^a-zA-Z0-9_-]+/g, '-').replace(/^-+|-+$/g, '').slice(0, 60) || 'chat';
    a.setAttribute('href', url);
    a.setAttribute('download', `${slug}.${asJson ? 'json' : 'md'}`);
    doc.body?.appendChild(a);
    a.click?.();
    a.remove?.();
    setTimeout(() => { try { urlApi.revokeObjectURL(url); } catch {} }, 1000);
    return true;
  }

  for (const el of [maxTokensInput, temperatureInput, topPInput, topKInput, freqPenaltyInput, presPenaltyInput, seedInput, stopSequencesInput]) {
    el?.addEventListener('input', onParamFormInput);
  }
  reasoningSelect?.addEventListener('change', onParamFormInput);
  systemPromptInput?.addEventListener('input', scheduleContextMeter);
  threadSearchInput?.addEventListener('input', () => renderSidebar());
  resetChatParamsBtn?.addEventListener('click', () => {
    const t = activeThread();
    t.params = defaultChatParams(currentPrefs);
    loadThreadParamsToForm(t);
    persistNow();
    scheduleContextMeter();
    setStatusLive('Chat parameters reset to defaults');
  });
  exportMdBtn?.addEventListener('click', () => { downloadChatExport(false); });
  exportJsonBtn?.addEventListener('click', () => { downloadChatExport(true); });

  const paramFieldIds = ['max-tokens', 'temperature', 'top-p', 'top-k', 'freq-penalty', 'pres-penalty', 'seed', 'stop-sequences'];

  const readRawNumeric = () => ({
    maxTokensRaw: (maxTokensInput?.validity?.badInput ? 'NaN' : maxTokensInput?.value) ?? '',
    temperatureRaw: (temperatureInput?.validity?.badInput ? 'NaN' : temperatureInput?.value) ?? '',
    topPRaw: (topPInput?.validity?.badInput ? 'NaN' : topPInput?.value) ?? '',
    topKRaw: (topKInput?.validity?.badInput ? 'NaN' : topKInput?.value) ?? '',
    freqPenaltyRaw: (freqPenaltyInput?.validity?.badInput ? 'NaN' : freqPenaltyInput?.value) ?? '',
    presPenaltyRaw: (presPenaltyInput?.validity?.badInput ? 'NaN' : presPenaltyInput?.value) ?? '',
    seedRaw: (seedInput?.validity?.badInput ? 'NaN' : seedInput?.value) ?? '',
    stopRaw: stopSequencesInput?.value || '',
  });

  const clearParamErrors = () => {
    for (const id of paramFieldIds) byId(id)?.classList.remove('input-invalid');
    if (paramsErrorEl) {
      paramsErrorEl.textContent = '';
      paramsErrorEl.classList.add('hidden');
    }
  };

  const showParamErrors = (errors) => {
    clearParamErrors();
    if (paramsDetailsEl) paramsDetailsEl.open = true;
    if (paramsErrorEl) {
      paramsErrorEl.textContent = errors.map((e) => e.message).join(' ');
      paramsErrorEl.classList.remove('hidden');
    }
    for (const e of errors) byId(e.fieldId)?.classList.add('input-invalid');
    const first = byId(errors[0]?.fieldId || '');
    first?.focus();
    setStatusLive(errors[0]?.message || 'Invalid parameter settings.');
  };

  const readParams = () => {
    const v = validateNumericSettings(readRawNumeric());
    return {
      systemPrompt: systemPromptInput?.value || '',
      maxTokens: v.values.maxTokens,
      temperature: v.values.temperature,
      topP: v.values.topP,
      topK: v.values.topK,
      frequencyPenalty: v.values.frequencyPenalty,
      presencePenalty: v.values.presencePenalty,
      seed: v.values.seed,
      stop: stopSequencesInput?.value || '',
      reasoningEffort: reasoningSelect?.value || '',
      contextWindow: modelContextSizes.get(modelSelect.value) || defaultContextWindow,
    };
  };

  const submitPrompt = (text) => {
    const validation = validateNumericSettings(readRawNumeric());
    if (!validation.valid) {
      showParamErrors(validation.errors);
      return Promise.resolve({ started: false, kind: 'validation-failed', message: validation.errors[0]?.message || 'Invalid settings' });
    }
    clearParamErrors();
    messagesEl.querySelector('.preflight-error')?.remove();

    const thread = activeThread();
    if (systemPromptInput) thread.systemPrompt = systemPromptInput.value;
    thread.params = sanitizeChatParams(readParams());
    thread.model = modelSelect.value || thread.model || defaultModel;

    // Composer retry of a restored failed prompt replaces the trailing matching failed entry instead of duplicating it.
    const stripped = stripTrailingMatchingFailedUser(thread.messages, text);
    if (stripped.length !== thread.messages.length) {
      thread.messages.splice(0, thread.messages.length, ...stripped);
      renderActiveThread();
    }

    const runPromise = runController.start({
      thread,
      text,
      model: thread.model,
      params: readParams(),
    });
    if (runController.activeRun && input.value.trim() === text.trim()) input.value = '';
    return runPromise;
  };

  const handleNewChat = () => {
    runController.cancelActiveForSwitch({ reason: 'new-chat' });
    clearRunDomEntries();
    const t = createLocalThread('New chat');
    threads.push(t);
    activeThreadId = t.id;
    renderSidebar();
    renderActiveThread();
    flushPersistNow();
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
    submitPrompt(text);
  });
  if (win.__cbComposerGuard) {
    form.removeEventListener?.('submit', win.__cbComposerGuard);
    try { delete win.__cbComposerGuard; } catch { win.__cbComposerGuard = undefined; }
  }

  input.addEventListener('compositionstart', () => { isComposing = true; });
  input.addEventListener('compositionend', () => { isComposing = false; });
  input.addEventListener('keydown', (e) => {
    if (e.key !== 'Enter' || e.shiftKey) return;
    if (!currentPrefs.enterToSend) return;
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

  for (const id of paramFieldIds) {
    byId(id)?.addEventListener('input', () => {
      const el = byId(id);
      el?.classList.remove('input-invalid');
      if (!doc.querySelector('.input-invalid') && paramsErrorEl) {
        paramsErrorEl.textContent = '';
        paramsErrorEl.classList.add('hidden');
      }
    });
  }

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
    syncSidebarToggle();
  });
  closeSidebarBtn?.addEventListener('click', () => {
    sidebarEl?.classList.remove('open');
    syncSidebarToggle();
  });
  backdropEl?.addEventListener('click', () => {
    sidebarEl?.classList.remove('open');
    syncSidebarToggle();
  });
  win.addEventListener?.('keydown', (e) => {
    if (e.key === 'Escape' && win.innerWidth <= 640 && sidebarEl?.classList.contains('open')) {
      sidebarEl.classList.remove('open');
      syncSidebarToggle();
    }
  });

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
        const ctxVal = m.n_ctx ?? m.meta?.n_ctx ?? m.context_length;
        if (Number.isFinite(Number(ctxVal)) && Number(ctxVal) >= 4096) {
          modelContextSizes.set(m.id, Number(ctxVal));
        }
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

  applyPreferences(currentPrefs, true);
  setBusyUI(false);
  renderSidebar();
  renderActiveThread();
  syncSidebarToggle();
  loadModels();
  return { runController, threads, activeThreadId };
}

if (typeof document !== 'undefined') {
  initBrowserApp(document, window);
}
