// CowabungaAI WebUI client logic.
// Pure state, SSE, markdown, and run-control functions are exported for Node tests.
// DOM initialization only runs in a browser environment.

export const STORAGE_KEY = 'cowabunga_ui_threads_v1';
export const DRAFTS_STORAGE_KEY = 'cowabunga:drafts:v1';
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
    toolCalls: [],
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
    } else if (typeof delta.reasoning === 'string' && delta.reasoning) {
      state.reasoning += delta.reasoning;
    }
    if (typeof delta.content === 'string' && delta.content) {
      state.content += delta.content;
    }
    if (Array.isArray(delta.tool_calls) && delta.tool_calls.length > 0) {
      if (!Array.isArray(state.toolCalls)) state.toolCalls = [];
      for (const rawTc of delta.tool_calls.slice(0, 16)) {
        if (!rawTc || typeof rawTc !== 'object') continue;
        const rawIndex = Number(rawTc.index);
        const index = Number.isInteger(rawIndex) && rawIndex >= 0 && rawIndex < 64 ? rawIndex : 0;
        let entry = state.toolCalls.find((item) => item && item.index === index);
        if (!entry) {
          entry = { index, id: '', type: 'function', function: { name: '', arguments: '' } };
          state.toolCalls.push(entry);
          state.toolCalls.sort((a, b) => a.index - b.index);
        }
        if (typeof rawTc.id === 'string' && rawTc.id && !entry.id) entry.id = rawTc.id;
        if (typeof rawTc.type === 'string' && rawTc.type) entry.type = rawTc.type;
        if (rawTc.function && typeof rawTc.function === 'object') {
          if (typeof rawTc.function.name === 'string') entry.function.name += rawTc.function.name;
          if (typeof rawTc.function.arguments === 'string') entry.function.arguments += rawTc.function.arguments;
        }
      }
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
  const messages = [];
  const mainBranch = { id: 'branch-main', name: 'Main', createdAt: now, messages };
  return {
    id,
    title,
    model,
    updatedAt: now,
    systemPrompt: '',
    params: defaultChatParams(),
    messages,
    branches: [mainBranch],
    activeBranchId: mainBranch.id,
    pinned: false,
    folder: '',
    tags: [],
    attachedDocIds: [],
    ragEnabled: false,
    toolsEnabled: false,
  };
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

function cleanToolCallsForApi(toolCalls) {
  if (!Array.isArray(toolCalls)) return [];
  const out = [];
  for (const tc of toolCalls.slice(0, 16)) {
    if (!tc || typeof tc !== 'object') continue;
    const fn = tc.function && typeof tc.function === 'object' ? tc.function : {};
    const name = typeof fn.name === 'string' ? fn.name.trim() : '';
    if (!name || !/^[A-Za-z0-9_-]{1,64}$/.test(name)) continue;
    out.push({
      id: String(tc.id || `call_${out.length + 1}`).slice(0, 128),
      type: 'function',
      function: {
        name,
        arguments: typeof fn.arguments === 'string' ? fn.arguments.slice(0, 16000) : '{}',
      },
    });
  }
  return out;
}

export function buildApiMessages(threadMessages, { systemPrompt = '', includeImages = true } = {}) {
  const out = [];
  if (typeof systemPrompt === 'string' && systemPrompt.trim()) {
    out.push({ role: 'system', content: systemPrompt });
  }
  const list = Array.isArray(threadMessages) ? threadMessages : [];
  for (const m of list) {
    if (!m || typeof m !== 'object' || m.status === 'error' || m.excludeFromApi === true) continue;
    if (m.role === 'tool') {
      if (typeof m.tool_call_id === 'string' && m.tool_call_id.trim()) {
        out.push({ role: 'tool', content: typeof m.content === 'string' ? m.content : String(m.content ?? ''), tool_call_id: m.tool_call_id.slice(0, 128) });
      }
      continue;
    }
    if (m.role === 'assistant' && Array.isArray(m.tool_calls) && m.tool_calls.length > 0) {
      const toolCalls = cleanToolCallsForApi(m.tool_calls);
      if (toolCalls.length) {
        out.push({
          role: 'assistant',
          content: typeof m.content === 'string' ? m.content : null,
          tool_calls: toolCalls,
        });
      }
      continue;
    }
    if (m.role !== 'user' && m.role !== 'assistant') continue;
    if (typeof m.content !== 'string') continue;
    if (!m.content.trim()) continue;
    if (m.role === 'user' && includeImages !== false && Array.isArray(m.images) && m.images.length > 0) {
      const imageParts = [];
      for (const im of m.images.slice(0, 16)) {
        const url = typeof im?.dataUrl === 'string' ? im.dataUrl : (typeof im?.url === 'string' ? im.url : '');
        if (url) imageParts.push({ type: 'image_url', image_url: { url } });
      }
      if (imageParts.length > 0) {
        out.push({ role: 'user', content: [{ type: 'text', text: m.content }, ...imageParts] });
        continue;
      }
    }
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

export function sanitizeTags(raw) {
  const list = Array.isArray(raw) ? raw : (typeof raw === 'string' ? raw.split(',') : []);
  const out = [];
  const seen = new Set();
  for (const item of list) {
    const tag = String(item ?? '').trim().slice(0, 24);
    if (!tag) continue;
    const key = tag.toLowerCase();
    if (seen.has(key)) continue;
    seen.add(key);
    out.push(tag);
    if (out.length >= 8) break;
  }
  return out;
}

export function organizeThreads(threads, { query = '', folder = '' } = {}) {
  const folderName = String(folder ?? '').trim();
  const base = Array.isArray(threads) ? threads : [];
  const inFolder = folderName ? base.filter((t) => String(t?.folder || '') === folderName) : base;
  const filtered = filterThreads(inFolder, query);
  return filtered
    .map((t, index) => ({ t, index }))
    .sort((a, b) => {
      const pinDiff = (b.t?.pinned === true ? 1 : 0) - (a.t?.pinned === true ? 1 : 0);
      return pinDiff || (a.index - b.index);
    })
    .map((entry) => entry.t);
}

function estimateMessageTokens(m, estimateTokens) {
  const c = m?.content;
  if (typeof c === 'string') return Math.max(0, Number(estimateTokens(c)) || 0);
  if (Array.isArray(c)) {
    let total = 0;
    for (const part of c) {
      if (part?.type === 'text') total += Math.max(0, Number(estimateTokens(String(part.text ?? ''))) || 0);
      else if (part?.type === 'image_url') total += 1100;
    }
    return total;
  }
  if (Array.isArray(m?.tool_calls) && m.tool_calls.length) {
    let total = 0;
    for (const tc of m.tool_calls) total += Math.max(0, Number(estimateTokens(String(tc?.function?.arguments || ''))) || 0) + 8;
    return total;
  }
  return Math.max(0, Number(estimateTokens(String(c ?? ''))) || 0);
}

export function computeContextUsage({ messages = [], systemPrompt = '', maxTokens = 4096, contextWindow = DEFAULT_CONTEXT_WINDOW, estimateTokens = estimateTokensDefault } = {}) {
  const apiMsgs = buildApiMessages(Array.isArray(messages) ? messages : [], { systemPrompt });
  let promptTokens = 0;
  for (const m of apiMsgs) promptTokens += estimateMessageTokens(m, estimateTokens) + 4;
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
    prefix[i + 1] = prefix[i] + estimateMessageTokens(list[i], estimateTokens) + 4;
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
  const kept = [...list.slice(0, headCount), ...list.slice(msgStart)].map((m) => {
    const item = { role: m.role, content: m.content };
    if (Array.isArray(m.tool_calls) && m.tool_calls.length) item.tool_calls = m.tool_calls;
    if (typeof m.tool_call_id === 'string' && m.tool_call_id) item.tool_call_id = m.tool_call_id;
    return item;
  });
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
  tools = null,
  toolChoice = undefined,
  messagesOverride = null,
  responseFormat = null,
  extraBody = null,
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

  const apiMessages = Array.isArray(messagesOverride)
    ? messagesOverride
    : buildApiMessages(threadMessages, { systemPrompt });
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
  if (Array.isArray(tools) && tools.length > 0) {
    body.tools = tools.slice(0, 16);
    body.tool_choice = toolChoice ?? 'auto';
  }
  if (responseFormat !== null && responseFormat !== undefined && responseFormat !== '') {
    body.response_format = responseFormat;
  }
  if (extraBody && typeof extraBody === 'object' && !Array.isArray(extraBody)) {
    for (const [key, value] of Object.entries(extraBody)) {
      if (key === 'messages' || key === 'model' || key === 'stream' || key === '__proto__' || key === 'constructor' || key === 'prototype') continue;
      if (value !== undefined) body[key] = value;
    }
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
  const extra = {};
  for (const [key, val] of Object.entries(r)) {
    if (key === '__proto__' || key === 'constructor' || key === 'prototype') continue;
    extra[key] = val;
  }
  return {
    ...extra,
    maxTokens: Number.isInteger(mt) && mt >= 1 && mt <= 32768 ? mt : 4096,
    temperature: Number.isFinite(t) && t >= 0 && t <= 2 ? t : null,
    topP: Number.isFinite(p) && p > 0 && p <= 1 ? p : null,
    topK: (r.topK === '' || r.topK === null || r.topK === undefined ? NaN : Number(r.topK)) >= 0 && Number.isInteger(Number(r.topK)) && Number(r.topK) <= 200 ? Number(r.topK) : null,
    reasoningEffort: typeof r.reasoningEffort === 'string' && VALID_REASONING_EFFORTS.includes(r.reasoningEffort) ? r.reasoningEffort : '',
    enterToSend: typeof r.enterToSend === 'boolean' ? r.enterToSend : true,
    expandThinking: r.expandThinking === true,
    compactDensity: r.compactDensity === true,
    zenMode: r.zenMode === true,
    theme: ['dark', 'light', 'contrast'].includes(r.theme) ? r.theme : 'dark',
    fontSize: ['small', 'medium', 'large'].includes(r.fontSize) ? r.fontSize : 'medium',
    syncChats: r.syncChats === true,
    toolsEnabled: r.toolsEnabled === true,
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



let branchIdCounter = 0;

function nextBranchId(thread) {
  branchIdCounter += 1;
  const existing = new Set((Array.isArray(thread?.branches) ? thread.branches : []).map((b) => b?.id));
  let candidate = `br-${Date.now().toString(36)}-${branchIdCounter.toString(36)}`;
  let suffix = 1;
  while (existing.has(candidate)) candidate = `br-${Date.now().toString(36)}-${branchIdCounter.toString(36)}-${suffix++}`;
  return candidate;
}

function cloneBranchMessages(messages) {
  const list = Array.isArray(messages) ? messages : [];
  return list.map((m) => {
    if (!m || typeof m !== 'object') return m;
    if (typeof structuredClone === 'function') {
      try { return structuredClone(m); } catch { /* fall back to JSON below */ }
    }
    return JSON.parse(JSON.stringify(m));
  });
}

export function syncActiveBranchSnapshot(thread) {
  if (!thread || typeof thread !== 'object') return thread;
  if (!Array.isArray(thread.branches)) return thread;
  const active = thread.branches.find((b) => b && b.id === thread.activeBranchId);
  if (active) active.messages = Array.isArray(thread.messages) ? thread.messages : [];
  return thread;
}

export function ensureBranches(thread) {
  if (!thread || typeof thread !== 'object') return thread;
  if (!Array.isArray(thread.messages)) thread.messages = [];
  const raw = Array.isArray(thread.branches) ? thread.branches : [];
  const branches = [];
  const seen = new Set();
  for (const b of raw) {
    if (!b || typeof b !== 'object' || typeof b.id !== 'string' || !b.id || seen.has(b.id)) continue;
    seen.add(b.id);
    branches.push({
      ...b,
      id: b.id.slice(0, 80),
      name: cleanBranchName(b.name, `Branch ${branches.length + 1}`),
      createdAt: Number.isFinite(b.createdAt) ? b.createdAt : (Number.isFinite(thread.updatedAt) ? thread.updatedAt : Date.now()),
      messages: Array.isArray(b.messages) ? b.messages : [],
    });
    if (branches.length >= 20) break;
  }
  if (!branches.length) {
    branches.push({
      id: nextBranchId(thread),
      name: 'Main',
      createdAt: Number.isFinite(thread.updatedAt) ? thread.updatedAt : Date.now(),
      messages: thread.messages,
    });
  }
  thread.branches = branches;
  if (!branches.some((b) => b.id === thread.activeBranchId)) thread.activeBranchId = branches[0].id;
  syncActiveBranchSnapshot(thread);
  return thread;
}

export function forkThreadBranch(thread, keepCount, name = '') {
  if (!thread || typeof thread !== 'object') return null;
  ensureBranches(thread);
  syncActiveBranchSnapshot(thread);
  const len = thread.messages.length;
  const numericKeep = Number(keepCount);
  const keep = Number.isFinite(numericKeep) ? Math.max(0, Math.min(len, Math.floor(numericKeep))) : len;
  const slice = cloneBranchMessages(thread.messages.slice(0, keep));
  const branch = {
    id: nextBranchId(thread),
    name: cleanBranchName(name, `Branch ${thread.branches.length + 1}`),
    createdAt: Date.now(),
    messages: slice,
  };
  thread.branches.push(branch);
  while (thread.branches.length > 20) {
    const dropIdx = thread.branches.findIndex((b) => b.id !== branch.id);
    if (dropIdx === -1) break;
    thread.branches.splice(dropIdx, 1);
  }
  thread.activeBranchId = branch.id;
  thread.messages = slice;
  return branch;
}

export function switchChatBranch(thread, branchId) {
  if (!thread || typeof thread !== 'object') return false;
  ensureBranches(thread);
  const target = thread.branches.find((b) => b.id === branchId);
  if (!target) return false;
  if (target.id === thread.activeBranchId) return true;
  syncActiveBranchSnapshot(thread);
  thread.activeBranchId = target.id;
  thread.messages = cloneBranchMessages(target.messages);
  target.messages = thread.messages;
  thread.updatedAt = Date.now();
  return true;
}

export function renameChatBranch(thread, branchId, name) {
  if (!thread || typeof thread !== 'object') return false;
  ensureBranches(thread);
  const clean = typeof name === 'string' ? name.trim() : '';
  if (!clean || [...clean].length < 1 || [...clean].length > 60) return false;
  const target = thread.branches.find((b) => b.id === branchId);
  if (!target) return false;
  target.name = clean;
  thread.updatedAt = Date.now();
  return true;
}

export function deleteChatBranch(thread, branchId) {
  if (!thread || typeof thread !== 'object') return false;
  ensureBranches(thread);
  if (thread.branches.length <= 1) return false;
  const idx = thread.branches.findIndex((b) => b.id === branchId);
  if (idx === -1) return false;
  const wasActive = branchId === thread.activeBranchId;
  thread.branches.splice(idx, 1);
  if (wasActive) {
    const neighbor = thread.branches[Math.min(idx, thread.branches.length - 1)];
    thread.activeBranchId = neighbor.id;
    thread.messages = cloneBranchMessages(neighbor.messages);
    neighbor.messages = thread.messages;
  }
  thread.updatedAt = Date.now();
  return true;
}

export function evaluateMathExpression(expr) {
  const raw = String(expr ?? '').trim();
  if (!raw || raw.length > 200) throw new Error('Expression must be between 1 and 200 characters.');
  if (!/^[0-9eE+\-*/%^().\s]+$/.test(raw)) {
    throw new Error('Only arithmetic numbers and + - * / % ^ ( ) operators are allowed');
  }
  const tokens = [];
  let pos = 0;
  while (pos < raw.length) {
    const ch = raw[pos];
    if (/\s/.test(ch)) { pos += 1; continue; }
    if ('+-*/%^()'.includes(ch)) { tokens.push({ type: ch }); pos += 1; continue; }
    const m = raw.slice(pos).match(/^(?:\d+(?:\.\d+)?|\.\d+)(?:[eE][+-]?\d+)?/);
    if (!m) throw new Error('Invalid number in expression');
    tokens.push({ type: 'num', value: Number(m[0]) });
    pos += m[0].length;
  }
  if (!tokens.length) throw new Error('Expression is empty');
  let idx = 0;
  const peek = () => tokens[idx]?.type;
  const consume = (type) => {
    if (tokens[idx]?.type !== type) throw new Error(`Expected ${type} in expression`);
    idx += 1;
  };
  const finite = (n) => {
    if (!Number.isFinite(n)) throw new Error('Math result is not finite (division by zero or overflow)');
    return n;
  };

  const parsePrimary = () => {
    if (peek() === 'num') { const v = tokens[idx++].value; return v; }
    if (peek() === '(') {
      consume('(');
      const v = parseExpression();
      consume(')');
      return v;
    }
    throw new Error('Expected a number or parenthesis');
  };
  const parsePower = () => {
    const base = parsePrimary();
    if (peek() === '^') {
      consume('^');
      const exp = parseUnary();
      return finite(Math.pow(base, exp));
    }
    return base;
  };
  const parseUnary = () => {
    if (peek() === '+') { consume('+'); return parseUnary(); }
    if (peek() === '-') { consume('-'); return finite(-parseUnary()); }
    return parsePower();
  };
  const parseTerm = () => {
    let left = parseUnary();
    while (peek() === '*' || peek() === '/' || peek() === '%') {
      const op = tokens[idx++].type;
      const right = parseUnary();
      left = finite(op === '*' ? left * right : (op === '/' ? left / right : left % right));
    }
    return left;
  };
  function parseExpression() {
    let left = parseTerm();
    while (peek() === '+' || peek() === '-') {
      const op = tokens[idx++].type;
      const right = parseTerm();
      left = finite(op === '+' ? left + right : left - right);
    }
    return left;
  }

  const result = parseExpression();
  if (idx !== tokens.length) throw new Error('Unexpected trailing tokens in expression');
  return finite(result);
}

export const BUILTIN_TOOL_DEFINITIONS = [
  {
    type: 'function',
    function: {
      name: 'calculator',
      description: 'Evaluate an arithmetic expression using +, -, *, /, %, ^ and parentheses.',
      parameters: {
        type: 'object',
        properties: { expression: { type: 'string', description: 'Arithmetic expression, e.g. (12 + 8) * 3' } },
        required: ['expression'],
      },
    },
  },
  {
    type: 'function',
    function: {
      name: 'get_current_time',
      description: 'Get the current server/browser date and time in ISO 8601 format.',
      parameters: { type: 'object', properties: {} },
    },
  },
  {
    type: 'function',
    function: {
      name: 'web_search',
      description: 'Search the web for current information and return titles, URLs, and snippets.',
      parameters: {
        type: 'object',
        properties: { query: { type: 'string', description: 'Search query' } },
        required: ['query'],
      },
    },
  },
];

export async function executeBuiltinTool(name, argsJson = '{}', fetchImpl = globalThis.fetch) {
  let args = {};
  if (typeof argsJson === 'string' && argsJson.trim()) {
    try {
      args = JSON.parse(argsJson);
    } catch {
      throw new Error('Invalid tool arguments JSON');
    }
  } else if (argsJson && typeof argsJson === 'object') {
    args = argsJson;
  }
  if (!args || typeof args !== 'object') args = {};

  if (name === 'calculator') {
    const val = evaluateMathExpression(String(args.expression ?? ''));
    return String(val);
  }
  if (name === 'get_current_time') {
    const now = new Date();
    return JSON.stringify({ iso: now.toISOString(), unixMs: now.getTime() });
  }
  if (name === 'web_search') {
    const query = String(args.query ?? '').trim().slice(0, 400);
    if (!query) throw new Error('Search query is required');
    if (typeof fetchImpl !== 'function') throw new Error('Fetch is unavailable for web search');
    const r = await fetchImpl('/ui-api/tools/web_search', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ query, max_results: 5 }),
    });
    const data = await r.json().catch(() => null);
    if (!r.ok) throw new Error(errorMessageFromPayloadPure(data, r.status, 'Web search failed'));
    const results = Array.isArray(data?.results) ? data.results.slice(0, 5) : [];
    if (!results.length) return 'No web search results found.';
    return results.map((item, i) => {
      const title = String(item?.title || `Result ${i + 1}`).slice(0, 200);
      const url = String(item?.url || '').slice(0, 1000);
      const snippet = String(item?.content || '').slice(0, 600);
      return `[${i + 1}] ${title}\nURL: ${url}\n${snippet}`;
    }).join('\n\n');
  }
  throw new Error(`Unknown tool: ${String(name)}`);
}

function errorMessageFromPayloadPure(data, status, fallback) {
  const msg = data?.error?.message || data?.message;
  return typeof msg === 'string' && msg ? msg : `${fallback} (HTTP ${status})`;
}

export const PROMPTS_STORAGE_KEY = 'cowabunga:prompt-library:v1';

export function sanitizePromptLibrary(raw) {
  const list = Array.isArray(raw) ? raw : [];
  const out = [];
  const indexByName = new Map();
  for (let i = 0; i < list.length && out.length < 100; i += 1) {
    const item = list[i];
    if (!item || typeof item !== 'object') continue;
    const name = String(item.name ?? '').trim().toLowerCase();
    const template = typeof item.template === 'string' ? item.template.slice(0, 8000) : '';
    if (!/^[a-z0-9_-]{1,40}$/.test(name) || !template.trim()) continue;
    const id = typeof item.id === 'string' && item.id ? item.id.slice(0, 80) : `prompt-${out.length + 1}-${name}`;
    const clean = { id, name, template };
    if (indexByName.has(name)) out[indexByName.get(name)] = clean;
    else {
      indexByName.set(name, out.length);
      out.push(clean);
    }
  }
  return out;
}

export function loadPromptLibrary(storage) {
  try {
    const raw = storage?.getItem?.(PROMPTS_STORAGE_KEY);
    return raw ? sanitizePromptLibrary(JSON.parse(raw)) : [];
  } catch {
    return [];
  }
}

export function savePromptLibrary(storage, list) {
  const clean = sanitizePromptLibrary(list);
  try { storage?.setItem?.(PROMPTS_STORAGE_KEY, JSON.stringify(clean)); } catch { /* quota or denied */ }
  return clean;
}

export function expandPromptTemplate(template, input) {
  const t = String(template ?? '');
  const inp = String(input ?? '');
  if (t.includes('{{input}}')) return t.replaceAll('{{input}}', inp);
  return inp.trim() ? `${t}\n\n${inp}` : t;
}

export function matchPromptTemplate(text, library) {
  const rawText = String(text ?? '');
  const m = rawText.trim().match(/^\/([a-zA-Z0-9_-]{1,40})(?:\s+([\s\S]*))?$/);
  if (!m) return { matched: false, text: rawText };
  const name = m[1].toLowerCase();
  const item = (Array.isArray(library) ? library : []).find((p) => String(p?.name || '').toLowerCase() === name);
  if (!item) return { matched: false, text: rawText };
  return { matched: true, expanded: expandPromptTemplate(item.template, m[2] ?? ''), name: item.name };
}

export function expandSlashCommand(text, library) {
  return matchPromptTemplate(text, library);
}

export const PARAM_PRESETS_STORAGE_KEY = 'cowabunga:param-presets:v1';

export const BUILTIN_PARAM_PRESETS = [
  {
    id: 'builtin-coding',
    name: 'Coding',
    builtin: true,
    values: { temperature: 0.2, topP: 0.9, topK: 20, frequencyPenalty: 0.1, presencePenalty: 0, maxTokens: 4096, reasoningEffort: 'high' },
  },
  {
    id: 'builtin-creative',
    name: 'Creative',
    builtin: true,
    values: { temperature: 1.0, topP: 0.95, topK: 40, presencePenalty: 0.6 },
  },
  {
    id: 'builtin-balanced',
    name: 'Balanced',
    builtin: true,
    values: { temperature: 0.7, topP: 0.9, topK: 40 },
  },
  {
    id: 'builtin-deterministic',
    name: 'Deterministic',
    builtin: true,
    values: { temperature: 0, topP: 1, topK: 1, seed: 0 },
  },
  {
    id: 'builtin-rag-cite',
    name: 'RAG with citations',
    builtin: true,
    values: { temperature: 0.1, topP: 0.8, topK: 10 },
  },
];

export function sanitizeParamPresetValues(values) {
  const r = values && typeof values === 'object' && !Array.isArray(values) ? values : {};
  const out = {};
  const numInRange = (key, min, max, integer) => {
    if (!Object.prototype.hasOwnProperty.call(r, key)) return;
    const v = r[key];
    if (v === '' || v === null || v === undefined) return;
    const n = Number(v);
    if (!Number.isFinite(n) || (integer && !Number.isInteger(n)) || n < min || n > max) return;
    out[key] = n;
  };
  numInRange('maxTokens', 1, 32768, true);
  numInRange('temperature', 0, 2, false);
  numInRange('topP', 0, 1, false);
  if (out.topP === 0) delete out.topP;
  numInRange('topK', 0, 200, true);
  numInRange('frequencyPenalty', -2, 2, false);
  numInRange('presencePenalty', -2, 2, false);
  numInRange('seed', 0, 4294967295, true);
  if (typeof r.reasoningEffort === 'string' && VALID_REASONING_EFFORTS.includes(r.reasoningEffort)) {
    out.reasoningEffort = r.reasoningEffort;
  }
  if (r.stop !== undefined && r.stop !== null) {
    const st = validateStopSequences(r.stop);
    if (st.valid) out.stop = st.sequences.join('\n');
  }
  return out;
}

function sanitizeCustomPreset(raw, index) {
  if (!raw || typeof raw !== 'object') return null;
  const name = String(raw.name ?? '').trim().slice(0, 40);
  const values = sanitizeParamPresetValues(raw.values);
  if (!name || Object.keys(values).length === 0) return null;
  return {
    id: typeof raw.id === 'string' && raw.id ? raw.id.slice(0, 80) : `custom-${index + 1}`,
    name,
    values,
    builtin: false,
  };
}

export function loadCustomParamPresets(storage) {
  try {
    const raw = storage?.getItem?.(PARAM_PRESETS_STORAGE_KEY);
    const parsed = raw ? JSON.parse(raw) : [];
    if (!Array.isArray(parsed)) return [];
    const out = [];
    for (let i = 0; i < parsed.length && out.length < 30; i += 1) {
      const p = sanitizeCustomPreset(parsed[i], i);
      if (p) out.push(p);
    }
    return out;
  } catch {
    return [];
  }
}

export function saveCustomParamPresets(storage, customs) {
  const clean = [];
  for (let i = 0; i < (Array.isArray(customs) ? customs.length : 0) && clean.length < 30; i += 1) {
    const p = sanitizeCustomPreset(customs[i], i);
    if (p) clean.push(p);
  }
  try { storage?.setItem?.(PARAM_PRESETS_STORAGE_KEY, JSON.stringify(clean)); } catch { /* ignore */ }
  return clean;
}

export function loadParamPresets(storage) {
  const builtins = BUILTIN_PARAM_PRESETS.map((p) => ({ id: p.id, name: p.name, values: sanitizeParamPresetValues(p.values), builtin: true }));
  return [...builtins, ...loadCustomParamPresets(storage)];
}

export function mergeServerAndLocalThreads(localThreads, serverThreads, tombstoneIds = []) {
  const tombstones = new Set((Array.isArray(tombstoneIds) ? tombstoneIds : []).map((id) => String(id)));
  const byId = new Map();
  const consider = (item) => {
    if (!item || typeof item.id !== 'string' || !item.id || item.incognito === true || tombstones.has(item.id)) return;
    const clean = sanitizeStoredThread(item, typeof item.model === 'string' ? item.model : '');
    if (!clean) return;
    const prev = byId.get(clean.id);
    if (!prev || clean.updatedAt > prev.updatedAt) byId.set(clean.id, clean);
  };
  (Array.isArray(localThreads) ? localThreads : []).forEach(consider);
  (Array.isArray(serverThreads) ? serverThreads : []).forEach(consider);
  return Array.from(byId.values())
    .sort((a, b) => (b.updatedAt - a.updatedAt) || String(a.id).localeCompare(String(b.id)))
    .slice(0, 50);
}

export function planSyncBatches(threads, maxBytes = 1_500_000, maxCount = 10) {
  const list = Array.isArray(threads) ? threads : [];
  const maxB = Number(maxBytes) > 0 ? Number(maxBytes) : 1_500_000;
  const maxC = Math.max(1, Number(maxCount) || 10);
  const batches = [];
  let current = [];
  for (const t of list) {
    const candidate = [...current, t];
    const candidateBytes = JSON.stringify({ threads: candidate }).length;
    if (current.length > 0 && (candidate.length > maxC || candidateBytes > maxB)) {
      batches.push(current);
      current = [t];
    } else {
      current = candidate;
    }
  }
  if (current.length) batches.push(current);
  return batches;
}

export function isVisionModel(modelId, modelMetaMap) {
  const id = String(modelId ?? '');
  if (!id) return false;
  if (modelMetaMap instanceof Set && modelMetaMap.has(id)) return true;
  let meta = null;
  if (modelMetaMap instanceof Map) meta = modelMetaMap.get(id) || null;
  else if (modelMetaMap && typeof modelMetaMap === 'object') {
    meta = modelMetaMap[id] || (modelMetaMap.id === id || Array.isArray(modelMetaMap.capabilities) ? modelMetaMap : null);
  }
  if (meta) {
    if (meta.vision === true || meta.meta?.vision === true) return true;
    if (Array.isArray(meta.capabilities) && meta.capabilities.some((c) => String(c).toLowerCase() === 'vision')) return true;
  }
  return /vl|vision|llava|pixtral|internvl|minicpm-v|qwen.*-v/i.test(id);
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

function toolLogSummaryString(entry) {
  if (typeof entry === 'string') return entry.slice(0, 600);
  if (entry && typeof entry === 'object') {
    const name = String(entry.name || 'tool').slice(0, 80);
    const args = String(entry.argsPreview ?? entry.arguments ?? '').slice(0, 180);
    const res = String(entry.resultPreview ?? entry.result ?? '').slice(0, 320);
    return `${name}(${args}) -> ${res}`.slice(0, 600);
  }
  return '';
}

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
  if (typeof m.runId === 'string' && /^[A-Za-z0-9_-]{6,80}$/.test(m.runId)) clean.runId = m.runId;
  if (m.usage && typeof m.usage === 'object') clean.usage = m.usage;
  if (m.retryable === true) clean.retryable = true;
  if (Number.isInteger(m.omittedTurns) && m.omittedTurns > 0) clean.omittedTurns = m.omittedTurns;
  if (Array.isArray(m.toolLog) && m.toolLog.length) {
    const logs = m.toolLog.map(toolLogSummaryString).filter(Boolean).slice(0, 20);
    if (logs.length) clean.toolLog = logs;
  }
  if (Array.isArray(m.toolCallIds) && m.toolCallIds.length) {
    clean.toolCallIds = m.toolCallIds.slice(0, 20).map((id) => String(id || '')).filter(Boolean);
  }
  if (m.stats && typeof m.stats === 'object' && !Array.isArray(m.stats)) {
    const st = {};
    for (const key of ['ttftMs', 'durationMs', 'completionTokens', 'promptTokens', 'tokPerSec']) {
      const n = Number(m.stats[key]);
      if (Number.isFinite(n) && n >= 0) st[key] = n;
    }
    if (typeof m.stats.model === 'string' && m.stats.model) st.model = m.stats.model.slice(0, 200);
    clean.stats = st;
  }
  if (m.bookmarked === true) clean.bookmarked = true;
  if (Array.isArray(m.ragCitations) && m.ragCitations.length) {
    const cites = [];
    for (const c of m.ragCitations.slice(0, 10)) {
      if (!c || typeof c !== 'object') continue;
      const docName = String(c.docName ?? c.doc_name ?? '').slice(0, 200);
      const chunkIndex = Number(c.chunkIndex ?? c.chunk_index ?? 0);
      cites.push({ docName, chunkIndex: Number.isFinite(chunkIndex) ? chunkIndex : 0 });
    }
    if (cites.length) clean.ragCitations = cites;
  }
  if (Array.isArray(m.sources) && m.sources.length) {
    const sources = [];
    for (const s of m.sources.slice(0, 16)) {
      if (!s || typeof s !== 'object') continue;
      const name = String(s.name || s.doc_name || s.docName || '').slice(0, 200);
      const title = typeof s.title === 'string' ? s.title.slice(0, 200) : '';
      if (!name && !title) continue;
      const item = {};
      if (name) item.name = name;
      if (title) item.title = title;
      if (typeof s.url === 'string' && s.url) item.url = s.url.slice(0, 1000);
      const snippet = typeof s.snippet === 'string' ? s.snippet : (typeof s.text === 'string' ? s.text : '');
      if (snippet) item.snippet = snippet.slice(0, 500);
      if (typeof s.content === 'string' && s.content) item.content = s.content.slice(0, 1500);
      if (typeof s.fullText === 'string' && s.fullText) item.fullText = s.fullText.slice(0, 2000);
      sources.push(item);
    }
    if (sources.length) clean.sources = sources;
  }
  if (Array.isArray(m.imageNames) && m.imageNames.length) {
    const names = m.imageNames.filter((n) => typeof n === 'string' && n.trim()).map((n) => n.slice(0, 200)).slice(0, 8);
    if (names.length) clean.imageNames = names;
  }
  if (status === 'interrupted' && !clean.badge) clean.badge = 'Incomplete / interrupted';
  if (status === 'stopped' && !clean.badge) clean.badge = 'Stopped by user';
  if (status === 'truncated' && !clean.badge) clean.badge = 'Truncated (length limit)';
  return clean;
}

function cleanBranchName(raw, fallback) {
  const s = typeof raw === 'string' ? raw.trim() : '';
  return s ? s.slice(0, 60) : fallback;
}

function sanitizeStoredThread(t, fallbackModel, maxMessages = MAX_PERSIST_MESSAGES_PER_THREAD, nonActiveBudget = 280_000) {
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

  const updatedAt = Number.isFinite(t.updatedAt) ? t.updatedAt : Date.now();
  const rawBranches = Array.isArray(t.branches) ? t.branches : [];
  const rawActiveId = typeof t.activeBranchId === 'string' ? t.activeBranchId : '';
  const branchCandidates = [];
  const seenBranchIds = new Set();
  for (let i = 0; i < rawBranches.length && branchCandidates.length < 20; i += 1) {
    const b = rawBranches[i];
    if (!b || typeof b !== 'object') continue;
    let id = typeof b.id === 'string' && b.id.trim() ? b.id.trim().slice(0, 80) : `branch-${i + 1}`;
    if (seenBranchIds.has(id)) id = `${id.slice(0, 70)}-${i + 1}`;
    seenBranchIds.add(id);
    branchCandidates.push({
      raw: b,
      id,
      name: cleanBranchName(b.name, branchCandidates.length === 0 ? 'Main' : `Branch ${i + 1}`),
      createdAt: Number.isFinite(b.createdAt) ? b.createdAt : (Number.isFinite(t.updatedAt) ? t.updatedAt : 1),
    });
  }

  let activeBranchId = branchCandidates.some((b) => b.id === rawActiveId) ? rawActiveId : (branchCandidates[0]?.id || 'branch-1');
  if (!branchCandidates.some((b) => b.id === activeBranchId)) {
    branchCandidates.push({ raw: { messages: [] }, id: activeBranchId, name: 'Main', createdAt: updatedAt || 1 });
  }

  const nonActiveBranches = branchCandidates
    .filter((cand) => cand.id !== activeBranchId)
    .map((cand) => {
      const rawBranchMsgs = Array.isArray(cand.raw?.messages) ? cand.raw.messages : [];
      const winMsgs = rawBranchMsgs.slice(-500).map(sanitizeStoredMessage).filter(Boolean);
      const msgLens = winMsgs.map((m) => jsonLengthOf(m));
      const suffixSums = new Array(msgLens.length + 1);
      suffixSums[msgLens.length] = 0;
      for (let i = msgLens.length - 1; i >= 0; i -= 1) suffixSums[i] = suffixSums[i + 1] + msgLens[i];
      const shellLen = jsonLengthOf({ id: cand.id, name: cand.name, createdAt: cand.createdAt, messages: [] });
      return { cand, winMsgs, msgLens, suffixSums, shellLen };
    });
  const nonActiveFixed = nonActiveBranches.reduce((acc, b) => acc + b.shellLen, 0) + Math.max(0, nonActiveBranches.length - 1);
  const nonActiveMsgPool = Math.max(0, Number(nonActiveBudget) - nonActiveFixed);
  const perBranchMsgChars = nonActiveBranches.length ? Math.floor(nonActiveMsgPool / nonActiveBranches.length) : 0;
  const branchById = new Map();
  branchById.set(activeBranchId, { id: activeBranchId, name: branchCandidates.find((b) => b.id === activeBranchId).name, createdAt: branchCandidates.find((b) => b.id === activeBranchId).createdAt, messages });
  for (const entry of nonActiveBranches) {
    const start = cutIndexForBudget(entry.msgLens, entry.suffixSums, perBranchMsgChars);
    branchById.set(entry.cand.id, {
      id: entry.cand.id,
      name: entry.cand.name,
      createdAt: entry.cand.createdAt,
      messages: entry.winMsgs.slice(start),
    });
  }
  const branches = branchCandidates.map((cand) => branchById.get(cand.id));

  const cleanFolder = typeof t.folder === 'string' ? t.folder.trim().slice(0, 60) : '';
  const attachedDocIds = [];
  if (Array.isArray(t.attachedDocIds)) {
    for (const id of t.attachedDocIds) {
      const s = typeof id === 'string' ? id.trim().slice(0, 80) : '';
      if (s && !attachedDocIds.includes(s)) attachedDocIds.push(s);
      if (attachedDocIds.length >= 50) break;
    }
  }

  const cleanStringList = (raw, maxItems, maxLen) => {
    const out = [];
    if (!Array.isArray(raw)) return out;
    for (const item of raw) {
      const s = typeof item === 'string' ? item.trim().slice(0, maxLen) : '';
      if (s && !out.includes(s)) out.push(s);
      if (out.length >= maxItems) break;
    }
    return out;
  };
  const plainObjClone = (val) => {
    if (!val || typeof val !== 'object' || Array.isArray(val)) return undefined;
    try {
      const parsed = JSON.parse(JSON.stringify(val));
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : undefined;
    } catch {
      return undefined;
    }
  };
  const clean = {
    id: t.id.slice(0, 80),
    title: typeof t.title === 'string' && t.title.trim() ? t.title.slice(0, 100) : 'Saved chat',
    model: typeof t.model === 'string' && t.model ? t.model.slice(0, 200) : fallbackModel,
    updatedAt,
    systemPrompt: typeof t.systemPrompt === 'string' ? t.systemPrompt.slice(0, 8000) : '',
    params: sanitizeChatParams(t.params),
    messages,
    branches,
    activeBranchId,
    pinned: t.pinned === true,
    folder: cleanFolder,
    tags: sanitizeTags(t.tags),
    attachedDocIds,
    ragEnabled: t.ragEnabled === true,
    toolsEnabled: t.toolsEnabled === true,
  };
  if (typeof t.personaId === 'string' && t.personaId) clean.personaId = t.personaId.slice(0, 80);
  const collectionIds = cleanStringList(t.collectionIds, 20, 80);
  if (collectionIds.length) clean.collectionIds = collectionIds;
  const enabledExternalTools = cleanStringList(t.enabledExternalTools, 32, 80);
  if (enabledExternalTools.length) clean.enabledExternalTools = enabledExternalTools;
  const responseFormat = plainObjClone(t.responseFormat);
  if (responseFormat) clean.responseFormat = responseFormat;
  const webSearchOpts = plainObjClone(t.webSearchOpts);
  if (webSearchOpts) clean.webSearchOpts = webSearchOpts;
  if (typeof t.codeInterpreterEnabled === 'boolean') clean.codeInterpreterEnabled = t.codeInterpreterEnabled;
  if (typeof t.queueBehavior === 'string' && t.queueBehavior) clean.queueBehavior = t.queueBehavior.slice(0, 40);
  if (typeof t.activeRunId === 'string' && /^[A-Za-z0-9_-]{6,80}$/.test(t.activeRunId)) {
    clean.activeRunId = t.activeRunId;
    if (Number.isInteger(t.runLastSeq) && t.runLastSeq >= 0) clean.runLastSeq = t.runLastSeq;
  }
  return clean;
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
  const rawList = (Array.isArray(threads) ? threads : []).filter((t) => t && t.incognito !== true);
  const expectedThreadCount = Math.max(1, Math.min(maxThreads, rawList.length));
  const perThreadNonActiveBudget = Math.min(
    280_000,
    Math.max(0, Math.floor((Math.max(0, cap - 200) / expectedThreadCount) * 0.35)),
  );
  const sanitized = rawList
    .map((t) => sanitizeStoredThread(t, '', maxMessagesPerThread, perThreadNonActiveBudget))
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
    const baseBranches = t.branches.map((b) => (b.id === t.activeBranchId ? { ...b, messages: [] } : b));
    const baseLen = jsonLengthOf({ ...t, messages: [], branches: baseBranches });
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
    const share = Math.max(0, Math.floor((Math.floor(remainingChars / remainingCountByIdx(idx)) - info.baseLen - 16) / 2));
    const startIdx = cutIndexForBudget(info.msgLengths, info.suffixSums, share);
    const slice = t.messages.slice(startIdx);
    const sliceChars = (info.suffixSums[0] - info.suffixSums[startIdx]) + (slice.length > 0 ? slice.length - 1 : 0);
    const threadChars = info.baseLen + 2 * sliceChars;
    remainingChars -= threadChars + 1;
    chosenIds.add(t.id);
    chosenMsgStart.set(t.id, startIdx);
  }

  const finalThreads = sanitized
    .filter((t) => chosenIds.has(t.id))
    .map((t) => {
      const sliced = t.messages.slice(chosenMsgStart.get(t.id) || 0);
      const branches = t.branches.map((b) => (b.id === t.activeBranchId ? { ...b, messages: sliced } : b));
      return { ...t, messages: sliced, branches };
    });
  const safeActiveThreadId = finalThreads.some((t) => t.id === activeThreadId)
    ? activeThreadId
    : (finalThreads[finalThreads.length - 1]?.id ?? null);
  const payload = { version: STORAGE_VERSION, activeThreadId: safeActiveThreadId, threads: finalThreads };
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
  const boundedThreads = parsed.threads.filter((t) => t && t.incognito !== true).slice(-50);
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

const BUILTIN_TOOL_NAME_SET = new Set(['calculator', 'get_current_time', 'web_search']);

function getPack3Hooks() {
  try {
    return typeof globalThis !== 'undefined' ? globalThis.CowabungaPack3 : undefined;
  } catch {
    return undefined;
  }
}

function computeTokPerSecRounded(completionTokens, textLen, durationMs) {
  const secs = Math.max(Number(durationMs) / 1000, 0.001);
  const tokens = Number(completionTokens) > 0 ? Number(completionTokens) : Math.ceil(Math.max(0, textLen) / 4);
  if (!tokens) return 0;
  return Math.round((tokens / secs) * 10) / 10;
}


function parseSseBlock(block) {
  const raw = String(block ?? '').replace(/\r\n/g, '\n').replace(/\r/g, '\n');
  let id = null;
  let event = null;
  const dataLines = [];
  for (const line of raw.split('\n')) {
    if (!line || line.startsWith(':')) continue;
    if (line.startsWith('id:')) {
      const v = line.slice(3).replace(/^ /, '');
      if (!v.includes('\u0000')) id = v;
    } else if (line.startsWith('event:')) {
      event = line.slice(6).replace(/^ /, '');
    } else if (line.startsWith('data:')) {
      dataLines.push(line.slice(5).replace(/^ /, ''));
    }
  }
  if (dataLines.length === 0) return null;
  return { id, event, data: dataLines.join('\n') };
}

function extractSseFrames(bufferStr) {
  const raw = String(bufferStr ?? '');
  const trailingCr = raw.endsWith('\r');
  const body = trailingCr ? raw.slice(0, -1) : raw;
  const norm = body.replace(/\r\n/g, '\n');
  const restParts = [];
  let rest = norm;
  let idx = rest.indexOf('\n\n');
  while (idx !== -1) {
    restParts.push(rest.slice(0, idx));
    rest = rest.slice(idx + 2);
    idx = rest.indexOf('\n\n');
  }
  const frames = [];
  for (const b of restParts) {
    const parsed = parseSseBlock(b);
    if (parsed) frames.push(parsed);
  }
  return { frames, rest: rest + (trailingCr ? '\r' : '') };
}

function consumeRunSseChunk(stateObj, textChunk) {
  const target = stateObj && typeof stateObj === 'object' ? stateObj : { buffer: '' };
  target.buffer = String(target.buffer || '') + String(textChunk ?? '');
  const { frames, rest } = extractSseFrames(target.buffer);
  target.buffer = rest;
  return frames;
}

function nextRunReconnectDelay(attempt) {
  const n = Math.max(0, Math.floor(Number(attempt) || 0));
  return Math.min(4000, 500 * (2 ** Math.min(n, 3)));
}

function randomHexBytes(byteCount) {
  const bytes = new Uint8Array(byteCount);
  const c = globalThis.crypto;
  if (c && typeof c.getRandomValues === 'function') {
    c.getRandomValues(bytes);
  } else {
    for (let i = 0; i < bytes.length; i += 1) bytes[i] = Math.floor(Math.random() * 256);
  }
  let out = '';
  for (const b of bytes) out += b.toString(16).padStart(2, '0');
  return out;
}

function makeTraceparent() {
  let traceId = randomHexBytes(16);
  let spanId = randomHexBytes(8);
  if (/^0+$/.test(traceId)) traceId = '1' + traceId.slice(1);
  if (/^0+$/.test(spanId)) spanId = '1' + spanId.slice(1);
  return `00-${traceId}-${spanId}-01`;
}

function makeServerRunId() {
  return `run-${randomHexBytes(12)}`;
}

function isValidServerRunId(s) {
  return typeof s === 'string' && /^[A-Za-z0-9_-]{6,80}$/.test(s);
}

function buildRunResumeUrl(runId, after) {
  const seq = Math.max(0, Math.floor(Number(after) || 0));
  return `/ui-api/runs/${encodeURIComponent(String(runId || ''))}/stream?after=${seq}`;
}

async function consumeRunSseReader(reader, state, { onFrame, onUpdate, maxEventChars = 1_048_576 } = {}) {
  const decoder = new TextDecoder('utf-8');
  const feedState = { buffer: '' };

  const applyFrames = (frames) => {
    let applied = 0;
    for (const frame of frames) {
      if (state.sawDone || state.error) break;
      const keep = onFrame ? onFrame(frame) : true;
      if (keep === false) continue;
      applyStreamPayload(state, frame.data);
      applied += 1;
    }
    if (applied > 0) onUpdate?.(state);
  };

  while (true) {
    const { value, done } = await reader.read();
    if (done) {
      const tail = decoder.decode();
      if (tail) applyFrames(consumeRunSseChunk(feedState, tail));
      if (feedState.buffer.trim()) {
        applyFrames(consumeRunSseChunk(feedState, '\n\n'));
      }
      break;
    }
    if (value && value.byteLength !== 0) {
      applyFrames(consumeRunSseChunk(feedState, decoder.decode(value, { stream: true })));
    }
    if (feedState.buffer.length > maxEventChars * 2) {
      state.error = state.error || 'Stream event exceeded size limit';
      try { await reader.cancel?.(); } catch { /* ignore */ }
      break;
    }
    if (state.error || state.sawDone) {
      try { await reader.cancel?.(); } catch { /* ignore */ }
      break;
    }
  }
  return state;
}

const Pack6RunsPure = {
  parseSseBlock,
  extractSseFrames,
  consumeRunSseChunk,
  nextRunReconnectDelay,
  makeTraceparent,
  makeServerRunId,
  isValidServerRunId,
  buildRunResumeUrl,
  consumeRunSseReader,
};
try { globalThis.Pack6RunsPure = Pack6RunsPure; } catch { /* ignore */ }

export class ChatRunController {
  constructor({
    fetchImpl,
    onEvent,
    navigate,
    contextWindow = DEFAULT_CONTEXT_WINDOW,
    executeTool,
    getExtraTools,
    executeExternalTool,
    approveExternalTool,
    approveToolCall,
  } = {}) {
    if (typeof fetchImpl !== 'function') throw new TypeError('ChatRunController requires fetchImpl');
    this.fetchImpl = fetchImpl;
    this.onEvent = typeof onEvent === 'function' ? onEvent : () => {};
    this.navigate = typeof navigate === 'function' ? navigate : null;
    this.contextWindow = Number(contextWindow) || DEFAULT_CONTEXT_WINDOW;
    this.executeTool = typeof executeTool === 'function'
      ? executeTool
      : (name, argsJson) => executeBuiltinTool(name, argsJson, this.fetchImpl);
    this.getExtraTools = typeof getExtraTools === 'function' ? getExtraTools : undefined;
    this.executeExternalTool = typeof executeExternalTool === 'function' ? executeExternalTool : undefined;
    this.approveExternalTool = typeof approveExternalTool === 'function'
      ? approveExternalTool
      : (typeof approveToolCall === 'function' ? approveToolCall : undefined);
    this.activeRun = null;
    this.generation = 0;
    this.runSeq = 0;
  }

  notifyTurnComplete(run, outcome) {
    if (!run || run.turnCompleteFired || !outcome) return;
    if (outcome.kind === 'preflight-failed' || outcome.kind === 'unauthorized') return;
    run.turnCompleteFired = true;
    const p3 = getPack3Hooks();
    const hook = typeof run.onTurnCompleteHook === 'function'
      ? run.onTurnCompleteHook
      : (typeof p3?.onTurnComplete === 'function' ? p3.onTurnComplete.bind(p3) : null);
    if (!hook) return;
    const info = {
      threadId: run.thread?.id || '',
      message: run.assistantMessage || null,
      stats: run.assistantMessage?.stats || null,
      reason: outcome.kind === 'complete' ? 'done' : (outcome.kind === 'stopped' || outcome.kind === 'stopped-empty' || run.stopRequested ? 'stopped' : 'error'),
      model: run.model,
    };
    try {
      const pending = hook(info);
      if (pending && typeof pending.catch === 'function') pending.catch(() => {});
    } catch { /* turn-complete hooks never break runs */ }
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
      this.notifyTurnComplete(run, run.settledOutcome);
    }
    if (run) this.cancelServerRun(run);
    if (run) run.controller.abort();
    this.emit('busy-change', { busy: false, viewCurrent: true });
  }

  cancelServerRun(run) {
    if (!run || !run.serverRunConfirmed || !isValidServerRunId(run.serverRunId)) return;
    try {
      const p = this.fetchImpl(`/ui-api/runs/${encodeURIComponent(run.serverRunId)}/cancel`, {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: '{}',
      });
      if (p && typeof p.catch === 'function') p.catch(() => {});
    } catch { /* best effort server cancel */ }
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
      this.notifyTurnComplete(run, outcome);
    }
    this.cancelServerRun(run);
    run.controller.abort();
    return true;
  }

  async start({ thread, text, model, params = {}, fetchUrl = '/ui-api/chat' }) {
    const prompt = typeof text === 'string' ? text.trim() : '';
    if (!prompt || !thread) return { started: false, reason: 'empty' };
    if (this.activeRun) return { started: false, reason: 'busy' };
    if (!Array.isArray(thread.messages)) thread.messages = [];
    const useResumableRuns = thread.incognito !== true && fetchUrl === '/ui-api/chat' && params.resumableRuns !== false;

    const contextWindow = Number(params.contextWindow) || this.contextWindow || DEFAULT_CONTEXT_WINDOW;
    const systemPrompt = params.systemPrompt ?? thread.systemPrompt ?? '';
    const p3AtStart = getPack3Hooks();
    let externalTools = [];
    try {
      const extraFn = typeof params.getExtraTools === 'function'
        ? params.getExtraTools
        : (this.getExtraTools || (typeof p3AtStart?.getExtraTools === 'function' ? p3AtStart.getExtraTools.bind(p3AtStart) : null));
      const rawExtra = extraFn ? extraFn(thread) : null;
      if (Array.isArray(rawExtra)) {
        externalTools = rawExtra.filter((tool) => tool && typeof tool === 'object' && tool.function && typeof tool.function.name === 'string' && tool.function.name.trim());
      }
    } catch {
      externalTools = [];
    }
    externalTools = externalTools.slice(0, 12);
    const combinedTools = [];
    const seenToolNames = new Set();
    for (const tool of [...(Array.isArray(params.tools) ? params.tools : []), ...externalTools]) {
      if (!tool || typeof tool !== 'object' || !tool.function || typeof tool.function.name !== 'string') continue;
      const toolName = tool.function.name.trim();
      if (!toolName || seenToolNames.has(toolName)) continue;
      seenToolNames.add(toolName);
      combinedTools.push(tool);
      if (combinedTools.length >= 16) break;
    }
    const toolsEnabled = combinedTools.length > 0;
    const extraSystemContext = typeof params.systemContext === 'string' ? params.systemContext.trim().slice(0, 20000) : '';
    const runImages = Array.isArray(params.images)
      ? params.images.filter((im) => im && typeof (im.dataUrl || im.url) === 'string' && (im.dataUrl || im.url)).slice(0, 4).map((im) => ({
          name: String(im.name || 'image').slice(0, 200),
          dataUrl: im.dataUrl || im.url,
        }))
      : [];
    const pendingUser = { role: 'user', content: prompt };
    if (runImages.length) pendingUser.images = runImages.map((im) => ({ ...im }));

    let effectiveModel = model;
    if (params.skipRouting !== true) {
      try {
        const pr = typeof globalThis !== 'undefined' ? globalThis.Pack3Routing : null;
        if (pr && typeof pr.pickModel === 'function') {
          const chosen = pr.pickModel(prompt, thread, effectiveModel);
          if (typeof chosen === 'string' && chosen.trim()) effectiveModel = chosen.trim();
        }
      } catch { /* routing lookup never blocks sends */ }
    }

    const buildBodyFor = (threadMessages, messagesOverride) => {
      const p3 = getPack3Hooks();
      let hookExtra = null;
      try {
        if (typeof p3?.buildExtraBody === 'function') hookExtra = p3.buildExtraBody(thread);
      } catch {
        hookExtra = null;
      }
      const runExtra = params.extraBody && typeof params.extraBody === 'object' && !Array.isArray(params.extraBody) ? params.extraBody : {};
      const mergedExtra = {
        ...(hookExtra && typeof hookExtra === 'object' && !Array.isArray(hookExtra) ? hookExtra : {}),
        ...runExtra,
      };
      return buildChatRequestBody({
        model: effectiveModel,
        threadMessages,
        systemPrompt,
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
        tools: toolsEnabled ? combinedTools : null,
        toolChoice: params.toolChoice,
        messagesOverride: messagesOverride || null,
        responseFormat: params.responseFormat !== undefined ? params.responseFormat : (thread?.responseFormat || null),
        extraBody: mergedExtra,
      });
    };

    let payload;
    try {
      payload = buildBodyFor([...thread.messages, pendingUser], null);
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
    if (runImages.length) {
      userMsg.images = runImages.map((im) => ({ ...im }));
      userMsg.imageNames = runImages.map((im) => im.name);
    }
    const run = {
      runId,
      generation,
      thread,
      model: effectiveModel,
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
      toolLog: [],
      toolCallIds: [],
      sources: [],
      ragCitations: [],
      extraSources: Array.isArray(params.sources) ? params.sources.slice(0, 16) : null,
      startedAt: Date.now(),
      serverRunId: null,
      serverRunConfirmed: false,
      lastSeq: 0,
      ttftMs: null,
      lastProgressAt: 0,
      turnCompleteFired: false,
      onTurnCompleteHook: typeof params.onTurnComplete === 'function' ? params.onTurnComplete : null,
    };

    this.activeRun = run;
    thread.messages.push(userMsg);
    thread.updatedAt = Date.now();

    const viewCurrent = () => run.generation === this.generation;
    this.emit('user-added', { runId, threadId: thread.id, message: userMsg, viewCurrent: viewCurrent() });
    this.emit('turn-start', {
      runId,
      threadId: thread.id,
      model: effectiveModel,
      prompt,
      run,
      omittedTurns,
      contextWindow,
      viewCurrent: viewCurrent(),
    });
    this.emit('busy-change', { busy: true, viewCurrent: true });
    this.emit('status-announce', { text: 'Generating response', viewCurrent: true });
    this.emit('persist', { thread });

    const runFrameHandler = (frame) => {
      if (frame.id !== null && /^\d+$/.test(frame.id)) {
        run.serverRunConfirmed = true;
        run.lastSeq = Math.max(run.lastSeq, Number(frame.id));
        thread.runLastSeq = run.lastSeq;
      }
      if (frame.event === 'run_meta') {
        run.serverRunConfirmed = true;
        try {
          const meta = JSON.parse(frame.data);
          if (meta && typeof meta.runId === 'string' && isValidServerRunId(meta.runId)) {
            run.serverRunId = meta.runId;
          }
        } catch { /* ignore malformed meta */ }
        if (run.serverRunId) thread.activeRunId = run.serverRunId;
        return false;
      }
      return true;
    };
    const runUpdateHandler = (s) => {
      if (!viewCurrent()) return;
      const nowMs = Date.now();
      if (run.ttftMs === null && (s.content.length > 0 || s.reasoning.length > 0)) {
        run.ttftMs = Math.max(0, nowMs - run.startedAt);
      }
      this.emit('update', { runId, threadId: thread.id, state: s, model: run.model, run, viewCurrent: true });
      if (nowMs - (run.lastProgressAt || 0) >= 150) {
        run.lastProgressAt = nowMs;
        const p3 = getPack3Hooks();
        if (typeof p3?.onStreamProgress === 'function') {
          try {
            p3.onStreamProgress({
              threadId: thread.id,
              text: s.content,
              reasoning: s.reasoning,
              startedAt: run.startedAt,
              model,
              ttftMs: run.ttftMs ?? 0,
            });
          } catch { /* progress hooks never break runs */ }
        }
      }
    };

    const workingMessages = payload.messages.map((m) => ({ ...m }));
    const contextMessages = [];
    const MAX_TOOL_ROUNDS = externalTools.length > 0 ? 5 : 3;
    let outcome = null;

    try {
      if (typeof params.ragContext === 'string' && params.ragContext.trim() && params.skipRag !== true) {
        const msg = { role: 'system', content: params.ragContext.trim().slice(0, 20000) };
        contextMessages.push(msg);
      }
      if (extraSystemContext) {
        contextMessages.push({ role: 'system', content: extraSystemContext });
      }

      const ragSpec = params.skipRag === true ? null : (params.ragQuery || (params.ragEnabled ? { query: prompt } : null));
      if (ragSpec && viewCurrent() && !run.stopRequested) {
        try {
          const ragBody = typeof ragSpec === 'string'
            ? { query: ragSpec.slice(0, 4000), top_k: 4 }
            : {
                query: String(ragSpec.query || prompt).slice(0, 4000),
                doc_ids: Array.isArray(ragSpec.doc_ids) ? ragSpec.doc_ids.slice(0, 50) : [],
                top_k: Number.isInteger(Number(ragSpec.top_k)) ? Math.max(1, Math.min(10, Number(ragSpec.top_k))) : 4,
              };
          const collectionIds = Array.isArray(ragSpec.collection_ids)
            ? ragSpec.collection_ids
            : (Array.isArray(params.collectionIds) ? params.collectionIds : thread.collectionIds);
          if (Array.isArray(collectionIds) && collectionIds.length > 0) {
            ragBody.collection_ids = collectionIds.filter((id) => typeof id === 'string' && id.trim()).slice(0, 20).map((id) => id.trim());
          }
          const rr = await this.fetchImpl('/ui-api/rag/query', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify(ragBody),
            signal: controller.signal,
          });
          if (rr?.ok) {
            const data = await rr.json().catch(() => null);
            const results = Array.isArray(data?.results) ? data.results.slice(0, 10) : [];
            if (results.length) {
              let block = 'Relevant document excerpts (cite source names when used):\n';
              for (const item of results) {
                const docName = String(item?.doc_name || item?.name || 'Document').slice(0, 200);
                const text = String(item?.text || '').slice(0, 2000);
                if (!text.trim()) continue;
                const entry = `[Source: ${docName}]\n${text}`;
                if (block.length + entry.length > 20000) break;
                block += `${entry}\n\n`;
                if (run.sources.length < 10) run.sources.push({ name: docName, doc_name: docName, snippet: text.slice(0, 300) });
                if (run.ragCitations.length < 10) {
                  const rawChunk = Number(item?.chunk_index ?? item?.chunkIndex);
                  run.ragCitations.push({ docName, chunkIndex: Number.isFinite(rawChunk) ? rawChunk : 0 });
                }
              }
              if (run.sources.length > 0 || block.length > 65) {
                contextMessages.push({ role: 'system', content: block.trim() });
              }
            }
          }
        } catch (ragErr) {
          if (controller.signal.aborted || run.stopRequested) throw ragErr;
        }
      }

      if (typeof params.webSearchQuery === 'string' && params.webSearchQuery.trim() && viewCurrent() && !run.stopRequested) {
        try {
          const ws = await this.fetchImpl('/ui-api/tools/web_search', {
            method: 'POST',
            headers: { 'Content-Type': 'application/json' },
            body: JSON.stringify({ query: params.webSearchQuery.trim().slice(0, 400), max_results: 5 }),
            signal: controller.signal,
          });
          if (ws?.ok) {
            const data = await ws.json().catch(() => null);
            const results = Array.isArray(data?.results) ? data.results.slice(0, 5) : [];
            if (results.length) {
              let block = `Web search results (cite titles or URLs when used):\n`;
              for (const item of results) {
                const title = String(item?.title || 'Result').slice(0, 200);
                const url = String(item?.url || '').slice(0, 1000);
                const snippet = String(item?.content || '').slice(0, 600);
                block += `- ${title} (${url}): ${snippet}\n`;
                if (run.sources.length < 10) run.sources.push({ name: title, title, url, snippet });
              }
              contextMessages.push({ role: 'system', content: block.trim() });
            }
          }
        } catch (wsErr) {
          if (controller.signal.aborted || run.stopRequested) throw wsErr;
        }
      }

      if (contextMessages.length) {
        let insertAt = 0;
        while (insertAt < workingMessages.length && workingMessages[insertAt].role === 'system') insertAt += 1;
        workingMessages.splice(insertAt, 0, ...contextMessages);
      }

      const attemptRunReconnects = async () => {
        if (!run.serverRunConfirmed || !run.serverRunId || run.stopRequested || controller.signal.aborted || run.state.sawDone) return false;
        for (let attempt = 0; attempt < 3; attempt += 1) {
          if (run.stopRequested || controller.signal.aborted || !viewCurrent()) return false;
          this.emit('status-announce', { text: 'Reconnecting to run...', viewCurrent: viewCurrent() });
          const delay = nextRunReconnectDelay(attempt);
          await new Promise((resolve) => { setTimeout(resolve, delay); });
          let rr;
          try {
            rr = await this.fetchImpl(buildRunResumeUrl(run.serverRunId, run.lastSeq), {
              method: 'GET',
              headers: { Accept: 'text/event-stream' },
              signal: controller.signal,
            });
          } catch {
            if (controller.signal.aborted || run.stopRequested) return false;
            continue;
          }
          if (rr?.status === 404) return false;
          if (!rr?.ok || !rr.body) continue;
          const resumeReader = rr.body.getReader();
          try {
            await consumeRunSseReader(resumeReader, run.state, { onFrame: runFrameHandler, onUpdate: runUpdateHandler });
          } catch (resumeErr) {
            try { await resumeReader.cancel?.(); } catch { /* ignore */ }
            if (run.stopRequested || resumeErr?.name === 'AbortError') return false;
            continue;
          }
          if (run.state.error) return false;
          if (run.state.sawDone || run.state.sawFinishReason) {
            this.emit('status-announce', { text: 'Reconnected to run', viewCurrent: viewCurrent() });
            return true;
          }
        }
        return false;
      };

      let roundIndex = 0;
      let toolRoundsExecuted = 0;
      const fallbackChain = (() => {
        if (params.failover === false) return [];
        try {
          const pr = typeof globalThis !== 'undefined' ? globalThis.Pack3Routing : null;
          if (!pr || typeof pr.fallbacks !== 'function') return [];
          const list = pr.fallbacks(effectiveModel, thread);
          return Array.isArray(list) ? list.filter((m) => typeof m === 'string' && m.trim() && m !== effectiveModel).slice(0, 3) : [];
        } catch { return []; }
      })();
      let fallbackIdx = 0;
      const triedModels = new Set([effectiveModel]);
      let attemptContentStart = 0;
      const producedNothing = () => run.state.content.length === attemptContentStart && !(Array.isArray(run.state.toolCalls) && run.state.toolCalls.length > 0);
      const tryNextFallback = () => {
        if (run.stopRequested || controller.signal.aborted) return false;
        while (fallbackIdx < fallbackChain.length) {
          const nextModel = fallbackChain[fallbackIdx++];
          if (!nextModel || triedModels.has(nextModel)) continue;
          triedModels.add(nextModel);
          effectiveModel = nextModel;
          run.model = nextModel;
          run.state = createStreamState();
          attemptContentStart = 0;
          roundIndex = 1;
          this.emit('status-announce', { text: `Switching to fallback model ${nextModel}`, viewCurrent: viewCurrent() });
          try { globalThis.CowabungaCore?.showToast?.(`Switching to fallback model ${nextModel}`, 'info'); } catch { /* optional */ }
          return true;
        }
        return false;
      };
      while (outcome === null) {
        if (!viewCurrent()) break;
        if (run.stopRequested || controller.signal.aborted) {
          outcome = classifyStreamEnd(run.state, { stoppedByUser: true });
          break;
        }

        let roundPayload = payload;
        if (roundIndex > 0 || contextMessages.length > 0) {
          try {
            roundPayload = buildBodyFor(null, workingMessages);
          } catch (budgetErr) {
            if (contextMessages.length > 0) {
              for (const cm of contextMessages) {
                const ci = workingMessages.indexOf(cm);
                if (ci !== -1) workingMessages.splice(ci, 1);
              }
              contextMessages.length = 0;
            }
            try {
              roundPayload = buildBodyFor(null, workingMessages);
            } catch (budgetErr2) {
              outcome = classifyStreamEnd(run.state, { preResponseError: budgetErr2?.message || budgetErr?.message || 'Context budget exceeded' });
              break;
            }
          }
        }

        const roundStartContentLen = run.state.content.length;
        attemptContentStart = roundStartContentLen;
        run.state.sawDone = false;
        run.state.sawFinishReason = false;
        run.state.finishReason = null;
        run.state.error = null;
        run.state.toolCalls = [];

        const roundServerRunId = useResumableRuns ? makeServerRunId() : null;
        const fetchBody = roundServerRunId ? { ...roundPayload, runId: roundServerRunId } : roundPayload;
        if (roundServerRunId) {
          run.serverRunId = roundServerRunId;
          run.serverRunConfirmed = false;
          run.lastSeq = 0;
          thread.activeRunId = roundServerRunId;
          thread.runLastSeq = 0;
        }
        let r;
        try {
          r = await this.fetchImpl(fetchUrl, {
            method: 'POST',
            headers: { 'Content-Type': 'application/json', traceparent: makeTraceparent() },
            body: JSON.stringify(fetchBody),
            signal: controller.signal,
          });
        } catch (fetchErr) {
          if (viewCurrent() && !run.stopRequested && !controller.signal.aborted && producedNothing() && tryNextFallback()) {
            continue;
          }
          throw fetchErr;
        }

        if (!viewCurrent()) {
          try { await r?.body?.cancel?.(); } catch { /* ignore */ }
          break;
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
          if (viewCurrent() && !run.stopRequested && producedNothing() && (r.status === 429 || r.status >= 500) && tryNextFallback()) {
            continue;
          }
          if (viewCurrent()) {
            const formatted = formatHttpError(r.status, errText);
            outcome = classifyStreamEnd(run.state, { preResponseError: formatted.summary });
          }
        } else {
          run.headersReceived = true;
          if (!run.serverRunConfirmed && r.headers?.get?.('x-run-id')) run.serverRunConfirmed = true;
          const reader = r.body.getReader();
          try {
            await consumeRunSseReader(reader, run.state, { onFrame: runFrameHandler, onUpdate: runUpdateHandler });
          } catch (streamErr) {
            try { await reader.cancel?.(); } catch { /* ignore */ }
            if (!viewCurrent()) {
              outcome = null;
            } else if (run.stopRequested || streamErr?.name === 'AbortError') {
              outcome = classifyStreamEnd(run.state, { stoppedByUser: true });
            } else {
              const resumed = !run.state.sawDone && await attemptRunReconnects();
              if (!resumed) {
                if (producedNothing() && tryNextFallback()) {
                  continue;
                }
                const reason = run.state.content || run.state.reasoning
                  ? (run.state.error || 'Connection interrupted during streaming')
                  : `Network error: ${streamErr?.name === 'TypeError' ? 'could not reach server' : 'stream read failed'}`;
                outcome = classifyStreamEnd({ ...run.state, error: run.state.error || reason }, { stoppedByUser: false });
              }
            }
          }
          if (outcome !== null || !viewCurrent()) break;

          let hardStreamError = Boolean(run.state.error) || (!run.state.sawDone && !run.state.sawFinishReason);
          if (hardStreamError && !run.state.error && run.serverRunConfirmed && !run.stopRequested && !controller.signal.aborted) {
            if (await attemptRunReconnects()) hardStreamError = false;
          }
          if (hardStreamError && producedNothing() && tryNextFallback()) {
            continue;
          }
          const roundToolCalls = Array.isArray(run.state.toolCalls)
            ? run.state.toolCalls.filter((tc) => tc && tc.function && typeof tc.function.name === 'string' && tc.function.name.trim()).slice(0, 4)
            : [];
          if (!hardStreamError && !run.stopRequested && toolsEnabled && roundToolCalls.length > 0 && toolRoundsExecuted < MAX_TOOL_ROUNDS) {
            const roundContent = run.state.content.slice(roundStartContentLen);
            const cleanedToolCalls = [];
            const toolResultMsgs = [];
            const roundLogs = [];
            const roundCallIds = [];
            for (let i = 0; i < roundToolCalls.length; i += 1) {
              if (!viewCurrent() || run.stopRequested) break;
              const tc = roundToolCalls[i];
              const callId = String(tc.id || `call_${runId}_${roundIndex}_${i}`).slice(0, 128);
              const name = tc.function.name.trim().slice(0, 64);
              const argsJson = (typeof tc.function.arguments === 'string' && tc.function.arguments.trim() ? tc.function.arguments : '{}').slice(0, 16000);
              cleanedToolCalls.push({ id: callId, type: 'function', function: { name, arguments: argsJson } });
              let resultText = '';
              let denied = false;
              try {
                if (!BUILTIN_TOOL_NAME_SET.has(name)) {
                  const ctx = { threadId: thread.id, toolCallId: callId };
                  const p3 = getPack3Hooks();
                  const approveFn = typeof params.approveExternalTool === 'function'
                    ? params.approveExternalTool
                    : (typeof params.approveToolCall === 'function'
                      ? params.approveToolCall
                      : (this.approveExternalTool || (typeof p3?.approveToolCall === 'function' ? p3.approveToolCall.bind(p3) : null)));
                  if (approveFn) {
                    try {
                      denied = !(await approveFn(name, argsJson, ctx));
                    } catch {
                      denied = true;
                    }
                  }
                  if (denied) {
                    resultText = 'Tool execution denied by user.';
                  } else {
                    const execExt = typeof params.executeExternalTool === 'function'
                      ? params.executeExternalTool
                      : (this.executeExternalTool || (typeof p3?.executeTool === 'function' ? p3.executeTool.bind(p3) : null));
                    if (execExt) resultText = String(await execExt(name, argsJson, ctx) ?? '');
                    else resultText = String(await this.executeTool(name, argsJson));
                  }
                } else {
                  resultText = String(await this.executeTool(name, argsJson));
                }
              } catch (toolErr) {
                resultText = `Tool error: ${toolErr?.message || 'tool execution failed'}`;
              }
              resultText = resultText.slice(0, 8000);
              toolResultMsgs.push({ role: 'tool', tool_call_id: callId, content: resultText });
              const summary = `${name}(${argsJson.slice(0, 180)}) -> ${resultText.slice(0, 240)}`.slice(0, 600);
              roundLogs.push(summary);
              roundCallIds.push(callId);
              this.emit('tool-call', {
                runId,
                thread,
                threadId: thread.id,
                toolCall: { id: callId, name, arguments: argsJson },
                result: resultText.slice(0, 800),
                denied,
                toolLog: summary,
                viewCurrent: viewCurrent(),
              });
            }
            if (!viewCurrent()) break;
            if (run.stopRequested) {
              outcome = classifyStreamEnd(run.state, { stoppedByUser: true });
              break;
            }
            workingMessages.push(
              { role: 'assistant', content: roundContent || null, tool_calls: cleanedToolCalls },
              ...toolResultMsgs,
            );
            run.toolLog.push(...roundLogs);
            run.toolCallIds.push(...roundCallIds);
            toolRoundsExecuted += 1;
            roundIndex += 1;
            if (run.state.content.length > roundStartContentLen) run.state.content += '\n\n';
            run.state.sawDone = false;
            run.state.sawFinishReason = false;
            run.state.finishReason = null;
            run.state.error = null;
            run.state.toolCalls = [];
            continue;
          }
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
      if (outcome.kind === 'complete' || outcome.kind === 'stopped' || outcome.kind === 'unauthorized') {
        thread.activeRunId = null;
        thread.runLastSeq = 0;
      } else if (run.serverRunId) {
        thread.activeRunId = run.serverRunId;
        thread.runLastSeq = run.lastSeq || 0;
      }
      this.emit('persist', { thread, immediate: outcome.kind === 'unauthorized' });
      this.emit('status-announce', { text: outcome.message, viewCurrent: true });
      this.notifyTurnComplete(run, outcome);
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
      const durationMs = Math.max(0, Date.now() - (Number(run.startedAt) || Date.now()));
      const completionTokens = Number(state.usage?.completion_tokens);
      const promptTokens = Number(state.usage?.prompt_tokens);
      assistantMsg.stats = {
        ttftMs: Math.max(0, Number(run.ttftMs) || 0),
        durationMs,
        completionTokens: Number.isFinite(completionTokens) && completionTokens >= 0 ? completionTokens : 0,
        promptTokens: Number.isFinite(promptTokens) && promptTokens >= 0 ? promptTokens : 0,
        tokPerSec: computeTokPerSecRounded(completionTokens, state.content.length, durationMs),
        model: run.model,
      };
      if (state.usage) assistantMsg.usage = state.usage;
      if (isValidServerRunId(run.serverRunId)) assistantMsg.runId = run.serverRunId;
      if (Array.isArray(run.toolLog) && run.toolLog.length) assistantMsg.toolLog = run.toolLog.slice(0, 20);
      if (Array.isArray(run.toolCallIds) && run.toolCallIds.length) assistantMsg.toolCallIds = run.toolCallIds.slice(0, 20);
      if (Array.isArray(run.ragCitations) && run.ragCitations.length) assistantMsg.ragCitations = run.ragCitations.slice(0, 10);
      if (Array.isArray(run.extraSources) && run.extraSources.length) {
        assistantMsg.sources = run.extraSources.slice(0, 16).map((s) => ({
          title: String(s?.title ?? s?.name ?? '').slice(0, 200),
          url: String(s?.url ?? '').slice(0, 1000),
          content: String(s?.content ?? s?.snippet ?? '').slice(0, 1500),
          fullText: String(s?.fullText ?? '').slice(0, 2000),
        })).filter((s) => s.title || s.url);
      } else if (Array.isArray(run.sources) && run.sources.length) {
        assistantMsg.sources = run.sources.slice(0, 10);
      }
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

export async function runCompletion({ model, messages, params = {}, signal, onDelta } = {}, fallbackModel = '') {
  const startedAt = Date.now();
  const chosenModel = (typeof model === 'string' && model.trim()) ? model.trim() : (fallbackModel || '');
  const p = params && typeof params === 'object' ? params : {};
  const makeResult = (overrides = {}) => ({
    ok: false,
    text: '',
    reasoning: '',
    ttftMs: 0,
    durationMs: Math.max(0, Date.now() - startedAt),
    tokPerSec: 0,
    model: chosenModel,
    ...overrides,
  });
  if (signal?.aborted) return makeResult({ error: 'Aborted' });
  const fetchFn = globalThis.fetch;
  if (typeof fetchFn !== 'function') return makeResult({ error: 'Fetch is unavailable' });

  const maxTokensRaw = p.max_tokens ?? p.maxTokens;
  const maxTokensNum = Number(maxTokensRaw);
  const body = {
    model: chosenModel,
    messages: Array.isArray(messages) ? messages : [],
    stream: true,
    stream_options: { include_usage: true },
    max_tokens: Number.isInteger(maxTokensNum) && maxTokensNum >= 1 ? maxTokensNum : 2048,
  };
  const tempVal = p.temperature;
  if (tempVal !== undefined && tempVal !== null && tempVal !== '' && Number.isFinite(Number(tempVal))) body.temperature = Number(tempVal);
  const topPRaw = p.top_p !== undefined ? p.top_p : p.topP;
  if (topPRaw !== undefined && topPRaw !== null && topPRaw !== '' && Number.isFinite(Number(topPRaw))) body.top_p = Number(topPRaw);
  const topKRaw = p.top_k !== undefined ? p.top_k : p.topK;
  if (topKRaw !== undefined && topKRaw !== null && topKRaw !== '' && Number.isFinite(Number(topKRaw))) body.top_k = Number(topKRaw);
  const rf = p.response_format !== undefined ? p.response_format : p.responseFormat;
  if (rf !== undefined && rf !== null && rf !== '') body.response_format = rf;
  const re = p.reasoning_effort !== undefined ? p.reasoning_effort : p.reasoningEffort;
  if (typeof re === 'string' && re) body.reasoning_effort = re;

  let resp;
  try {
    resp = await fetchFn('/ui-api/chat', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(body),
      signal,
    });
  } catch (err) {
    const aborted = Boolean(signal?.aborted || err?.name === 'AbortError');
    return makeResult({ error: aborted ? 'Aborted' : String(err?.message || 'Network error') });
  }

  if (!resp || !resp.ok) {
    let raw = '';
    try { raw = String(await resp?.text?.() ?? '').slice(0, 16000); } catch { raw = ''; }
    const formatted = formatHttpError(Number(resp?.status) || 0, raw);
    return makeResult({
      status: Number(resp?.status) || 0,
      error: formatted.summary || formatted.message || `HTTP ${resp?.status || 0} error`,
    });
  }

  const state = createStreamState();
  let ttftMs = null;
  const handleUpdate = (s) => {
    if (ttftMs === null && (s.content.length > 0 || s.reasoning.length > 0)) {
      ttftMs = Math.max(0, Date.now() - startedAt);
    }
    if (typeof onDelta === 'function') {
      try { onDelta(s.content, s); } catch { /* consumer delta errors ignored */ }
    }
  };

  try {
    if (typeof resp.body?.getReader === 'function') {
      await consumeSseReader(resp.body.getReader(), state, handleUpdate);
    } else {
      const raw = await resp.text();
      const parser = createSseParser();
      for (const ev of [...parser.feed(raw), ...parser.flush()]) applyStreamPayload(state, ev);
      handleUpdate(state);
    }
  } catch (err) {
    const durationMs = Math.max(0, Date.now() - startedAt);
    const aborted = Boolean(signal?.aborted || err?.name === 'AbortError');
    const promptTokens = Number(state.usage?.prompt_tokens) || 0;
    const completionTokens = Number(state.usage?.completion_tokens) || 0;
    return makeResult({
      text: state.content,
      reasoning: state.reasoning,
      usage: { promptTokens, completionTokens },
      ttftMs: ttftMs ?? 0,
      durationMs,
      error: aborted ? 'Aborted' : String(state.error || err?.message || 'Stream read failed'),
    });
  }

  const durationMs = Math.max(0, Date.now() - startedAt);
  const promptTokens = Number(state.usage?.prompt_tokens) || 0;
  const completionTokens = Number(state.usage?.completion_tokens) || 0;
  const tokPerSec = state.error ? 0 : computeTokPerSecRounded(completionTokens, state.content.length, durationMs);
  const base = {
    text: state.content,
    reasoning: state.reasoning,
    usage: { promptTokens, completionTokens },
    ttftMs: ttftMs ?? 0,
    durationMs,
    tokPerSec,
    model: chosenModel,
    status: Number(resp.status) || 200,
  };
  if (state.error) return { ...makeResult(), ...base, ok: false, error: state.error };
  const out = { ...makeResult(), ...base, ok: true };
  if (Array.isArray(state.toolCalls) && state.toolCalls.length) out.toolCalls = state.toolCalls;
  return out;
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

  if (Array.isArray(m.toolLog) && m.toolLog.length) {
    for (const [toolIdx, entry] of m.toolLog.slice(0, 20).entries()) {
      const card = doc.createElement('div');
      card.className = 'tool-call-card';
      const cardToolId = String((entry && typeof entry === 'object' ? entry.toolCallId : '') || m.toolCallIds?.[toolIdx] || '');
      card.setAttribute('data-tool-call-id', cardToolId);
      if (card.dataset) card.dataset.toolCallId = cardToolId;
      const nameEl = doc.createElement('div');
      nameEl.className = 'tool-call-name';
      const bodyPre = doc.createElement('div');
      bodyPre.className = 'tool-call-body';
      const text = toolLogSummaryString(entry);
      const paren = text.indexOf('(');
      if (typeof entry === 'string' && paren > 0 && text.endsWith(')')) {
        nameEl.textContent = text.slice(0, paren);
        bodyPre.textContent = text.slice(paren + 1, -1);
      } else if (entry && typeof entry === 'object') {
        nameEl.textContent = String(entry.name || 'tool').slice(0, 80);
        bodyPre.textContent = `${String(entry.argsPreview || '')}\n${String(entry.resultPreview || '')}`.trim();
      } else {
        nameEl.textContent = 'Tool call';
        bodyPre.textContent = text;
      }
      card.appendChild(nameEl);
      card.appendChild(bodyPre);
      root.appendChild(card);
    }
  }

  if (Array.isArray(m.sources) && m.sources.length) {
    const sourcesBox = doc.createElement('div');
    sourcesBox.className = 'rag-sources';
    for (const s of m.sources.slice(0, 10)) {
      const item = doc.createElement('div');
      item.className = 'rag-source-item';
      const name = String(s?.name || s?.title || s?.doc_name || '').slice(0, 200);
      const snippet = String(s?.snippet || s?.content || '').slice(0, 200);
      item.textContent = snippet ? `${name}: ${snippet}` : name;
      sourcesBox.appendChild(item);
    }
    root.appendChild(sourcesBox);
  }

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

  const actionsBar = doc.createElement('div');
  actionsBar.className = 'bubble-actions';
  const branchBtn = doc.createElement('button');
  branchBtn.type = 'button';
  branchBtn.className = 'bubble-action-btn';
  branchBtn.setAttribute('data-action', 'branch');
  branchBtn.textContent = 'Branch';
  branchBtn.addEventListener('click', () => actions.onBranch?.(m));
  actionsBar.appendChild(branchBtn);
  const readBtn = doc.createElement('button');
  readBtn.type = 'button';
  readBtn.className = 'bubble-action-btn';
  readBtn.setAttribute('data-action', 'read');
  readBtn.textContent = 'Read';
  readBtn.addEventListener('click', () => actions.onRead?.(m));
  actionsBar.appendChild(readBtn);
  root.appendChild(actionsBar);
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
  const folderFilterEl = byId('folder-filter');
  const promptsBtn = byId('prompts-btn');
  const promptsDialog = byId('prompts-dialog');
  const promptsCloseBtn = byId('prompts-close');
  const promptForm = byId('prompt-form');
  const promptNameInput = byId('prompt-name-input');
  const promptTemplateInput = byId('prompt-template-input');
  const promptResetBtn = byId('prompt-reset-btn');
  const promptSaveBtn = byId('prompt-save-btn');
  const promptsStatusEl = byId('prompts-status');
  const promptsListEl = byId('prompts-list');
  const branchBarEl = byId('branch-bar');
  const branchSelectEl = byId('branch-select');
  const branchNewBtn = byId('branch-new-btn');
  const branchRenameBtn = byId('branch-rename-btn');
  const branchDeleteBtn = byId('branch-delete-btn');
  const chatFolderInput = byId('chat-folder');
  const chatTagsInput = byId('chat-tags');
  const chatToolsEnabledInput = byId('chat-tools-enabled');
  const chatRagEnabledInput = byId('chat-rag-enabled');
  const paramPresetSelect = byId('param-preset-select');
  const paramPresetSaveBtn = byId('param-preset-save');
  const paramPresetDeleteBtn = byId('param-preset-delete');
  const shareChatBtn = byId('share-chat-btn');
  const shareLinkBox = byId('share-link-box');
  const shareLinkValueEl = byId('share-link-value');
  const copyShareLinkBtn = byId('copy-share-link-btn');
  const imageAttachBtn = byId('image-attach-btn');
  const imageFileInput = byId('image-file-input');
  const imagePreviewStrip = byId('image-preview-strip');
  const voiceInputBtn = byId('voice-input-btn');
  const readLastBtn = byId('read-last-btn');
  const webSearchBtn = byId('web-search-btn');
  const voiceStatusEl = byId('voice-status');
  const prefThemeSelect = byId('pref-theme');
  const prefFontSizeSelect = byId('pref-font-size');
  const prefSyncChatsInput = byId('pref-sync-chats');
  const prefToolsEnabledInput = byId('pref-tools-enabled');
  const syncChatsBtn = byId('sync-chats-btn');
  const filesBtn = byId('files-btn');
  const filesDialog = byId('files-dialog');
  const filesCloseBtn = byId('files-close');
  const fileUploadInput = byId('file-upload-input');
  const fileUploadBtn = byId('file-upload-btn');
  const filesStatusEl = byId('files-status');
  const filesListEl = byId('files-list');

  const defaultModel = modelSelect.getAttribute('data-default-model') || modelSelect.value || '';
  const defaultContextWindow = Number(layoutEl?.getAttribute('data-context-window') || messagesEl.getAttribute('data-context-window')) || DEFAULT_CONTEXT_WINDOW;
  const modelContextSizes = new Map();
  const modelMetaMap = new Map();
  const modelVisionSet = new Set();
  const storage = getSafeStorage(win);
  let currentPrefs = loadUserPreferences(storage);
  const loaded = loadThreadsFromStorage(storage, defaultModel);
  const threads = loaded.threads;
  for (const t of threads) {
    t.params = initialThreadParams(t, currentPrefs);
    ensureBranches(t);
  }
  let activeThreadId = loaded.activeThreadId;
  let stickToBottom = true;
  let isComposing = false;
  let pendingImages = [];
  let promptLibrary = loadPromptLibrary(storage);
  let editingPromptId = null;
  let activeRecognition = null;
  let speechSpeaking = false;
  let tombstoneIds = loadTombstoneIds();
  let autoSyncTimer = null;
  let syncInFlight = null;
  let syncApplying = false;
  let lastModelObjects = [];
  let draftSaveTimer = null;
  let draftSaveThreadId = null;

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
    t.toolsEnabled = currentPrefs.toolsEnabled === true;
    return t;
  };

  const TOMBSTONE_STORAGE_KEY = 'cowabunga:deleted-chats:v1';
  function loadTombstoneIds() {
    try {
      const raw = storage?.getItem?.(TOMBSTONE_STORAGE_KEY);
      const arr = raw ? JSON.parse(raw) : [];
      return Array.isArray(arr) ? arr.filter((x) => typeof x === 'string').slice(0, 200) : [];
    } catch {
      return [];
    }
  }
  function saveTombstoneIds() {
    try { storage?.setItem?.(TOMBSTONE_STORAGE_KEY, JSON.stringify(tombstoneIds.slice(0, 200))); } catch { /* ignore */ }
  }
  function recordTombstone(id) {
    if (!id || tombstoneIds.includes(id)) return;
    tombstoneIds.push(id);
    if (tombstoneIds.length > 200) tombstoneIds = tombstoneIds.slice(tombstoneIds.length - 200);
    saveTombstoneIds();
  }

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

  const readDraftsMap = () => {
    try {
      const raw = storage?.getItem?.(DRAFTS_STORAGE_KEY);
      const parsed = raw ? JSON.parse(raw) : null;
      if (!parsed || typeof parsed !== 'object' || Array.isArray(parsed)) return {};
      const out = {};
      for (const [k, v] of Object.entries(parsed)) {
        if (k === '__proto__' || k === 'constructor' || k === 'prototype') continue;
        if (typeof v === 'string' && v) out[k] = v.slice(0, 50000);
      }
      return out;
    } catch {
      return {};
    }
  };

  const writeDraftsMap = (map) => {
    try {
      const keys = Object.keys(map || {});
      const capped = {};
      for (const k of keys.slice(Math.max(0, keys.length - 200))) {
        if (typeof map[k] === 'string' && map[k]) capped[k] = map[k].slice(0, 50000);
      }
      storage?.setItem?.(DRAFTS_STORAGE_KEY, JSON.stringify(capped));
    } catch { /* storage unavailable or full */ }
  };

  const saveDraftForThread = (threadId, text, incognito = false) => {
    if (!threadId || incognito) return;
    const map = readDraftsMap();
    const value = String(text ?? '').slice(0, 50000);
    if (value) map[threadId] = value;
    else delete map[threadId];
    writeDraftsMap(map);
  };

  const saveCurrentComposerDraft = () => {
    if (draftSaveTimer !== null) {
      clearTimeout(draftSaveTimer);
      draftSaveTimer = null;
      draftSaveThreadId = null;
    }
    const t = activeThread();
    if (t && !t.incognito) saveDraftForThread(t.id, input?.value || '', false);
  };

  const clearDraftForThread = (threadId) => {
    if (!threadId) return;
    if (draftSaveTimer !== null && (!draftSaveThreadId || draftSaveThreadId === threadId)) {
      clearTimeout(draftSaveTimer);
      draftSaveTimer = null;
      draftSaveThreadId = null;
    }
    const map = readDraftsMap();
    if (Object.prototype.hasOwnProperty.call(map, threadId)) {
      delete map[threadId];
      writeDraftsMap(map);
    }
  };

  const draftForThread = (threadId) => (threadId ? (readDraftsMap()[threadId] || '') : '');

  const incognitoToggleBtn = byId('incognito-toggle');
  const syncIncognitoButton = () => {
    const t = threads.find((item) => item.id === activeThreadId);
    const on = Boolean(t && t.incognito === true);
    if (incognitoToggleBtn) {
      incognitoToggleBtn.setAttribute('aria-pressed', String(on));
      incognitoToggleBtn.classList?.toggle('active', on);
      incognitoToggleBtn.classList?.toggle('secondary-btn', !on);
    }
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
    if (!syncApplying) scheduleAutoSync();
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
      onBranch: (msg) => branchFromMessage(thread, msg),
      onRead: (msg) => speakText(msg?.content || msg?.reasoning || ''),
    });
    if (currentPrefs.expandThinking) {
      const det = root.querySelector?.('.thinking');
      if (det) det.open = true;
    }
    return out;
  };

  const renderUserBubbleInto = (root, m, thread) => {
    root.replaceChildren();
    root.className = 'msg user' + (m.status === 'error' ? ' failed' : '');
    root.textContent = m.content;
    if (Array.isArray(m.images) && m.images.length) {
      for (const im of m.images.slice(0, 4)) {
        const url = im?.dataUrl || im?.url || '';
        if (!url) continue;
        const img = doc.createElement('img');
        img.className = 'attached-image-thumb';
        img.src = url;
        img.setAttribute('src', url);
        img.setAttribute('alt', String(im.name || 'Attached image'));
        root.appendChild(img);
      }
    } else if (Array.isArray(m.imageNames) && m.imageNames.length) {
      const note = doc.createElement('div');
      note.className = 'image-note';
      note.textContent = `Image(s) from this session were not persisted: ${m.imageNames.join(', ')}`;
      root.appendChild(note);
    }
    if (m.status === 'error') {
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

  function branchFromMessage(thread, m) {
    if (runController.isBusy()) {
      setStatusLive('Stop the current response before branching.');
      return false;
    }
    const idx = thread.messages.indexOf(m);
    if (idx === -1) return false;
    const branch = forkThreadBranch(thread, idx + 1);
    if (!branch) return false;
    renderActiveThread();
    renderSidebar();
    persistNow();
    setStatusLive(`Branched into ${branch.name}`);
    input.focus?.();
    return true;
  }

  function openInlineUserEditor(thread, m, bubble) {
    if (runController.isBusy()) {
      setStatusLive('Still generating. Wait before editing a message.');
      return;
    }
    if (bubble.querySelector('.inline-edit-wrap')) return;
    const wrap = doc.createElement('div');
    wrap.className = 'inline-edit-wrap';
    const ta = doc.createElement('textarea');
    ta.className = 'inline-edit-input';
    ta.value = m.content;
    const row = doc.createElement('div');
    row.className = 'inline-edit-actions';
    const saveBtn = doc.createElement('button');
    saveBtn.type = 'button';
    saveBtn.className = 'bubble-action-btn inline-edit-save';
    saveBtn.textContent = 'Save & resend';
    const cancelBtn = doc.createElement('button');
    cancelBtn.type = 'button';
    cancelBtn.className = 'bubble-action-btn inline-edit-cancel';
    cancelBtn.textContent = 'Cancel';
    saveBtn.addEventListener('click', () => {
      const newText = ta.value.trim();
      if (!newText || runController.isBusy()) return;
      const idx = thread.messages.indexOf(m);
      if (idx === -1) return;
      forkThreadBranch(thread, idx);
      renderActiveThread();
      persistNow();
      submitPrompt(newText);
    });
    cancelBtn.addEventListener('click', () => {
      wrap.remove();
      ta.remove();
      input.focus?.();
    });
    row.appendChild(saveBtn);
    row.appendChild(cancelBtn);
    wrap.appendChild(ta);
    wrap.appendChild(row);
    bubble.appendChild(wrap);
    ta.focus?.();
  }

  function buildUserActionBar(m, thread, bubble) {
    const bar = doc.createElement('div');
    bar.className = 'bubble-actions';
    const branchBtn = doc.createElement('button');
    branchBtn.type = 'button';
    branchBtn.className = 'bubble-action-btn';
    branchBtn.setAttribute('data-action', 'branch');
    branchBtn.textContent = 'Branch';
    branchBtn.addEventListener('click', () => branchFromMessage(thread, m));
    const editBtn = doc.createElement('button');
    editBtn.type = 'button';
    editBtn.className = 'bubble-action-btn';
    editBtn.setAttribute('data-action', 'edit');
    editBtn.textContent = 'Edit';
    editBtn.addEventListener('click', () => openInlineUserEditor(thread, m, bubble));
    bar.appendChild(branchBtn);
    bar.appendChild(editBtn);
    return bar;
  }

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

  const decorateBubbleHook = (outerEl, m, thread, index) => {
    if (!outerEl) return;
    if (outerEl.dataset) outerEl.dataset.msgIndex = String(index);
    outerEl.setAttribute?.('data-msg-index', String(index));
    const p3 = getPack3Hooks();
    if (typeof p3?.decorateMessageBubble === 'function') {
      try {
        p3.decorateMessageBubble(outerEl, m, { thread, index, role: m?.role });
      } catch { /* decoration hooks never break rendering */ }
    }
  };

  const renderActiveThread = () => {
    const thread = activeThread();
    syncIncognitoButton();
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
    renderBranchBar();
    if (!thread.messages.length) {
      messagesEl.appendChild(createPlaceholder());
      syncTurnActionsUI();
      return;
    }
    for (let index = 0; index < thread.messages.length; index += 1) {
      const m = thread.messages[index];
      if (m.role === 'user') {
        const group = doc.createElement('div');
        group.className = 'turn-group';
        group.setAttribute('style', 'display:flex; flex-direction:column; align-items:flex-end; gap:4px; width:100%;');
        const div = doc.createElement('div');
        div.className = 'msg user';
        renderUserBubbleInto(div, m, thread);
        group.appendChild(div);
        group.appendChild(buildUserActionBar(m, thread, div));
        messagesEl.appendChild(group);
        decorateBubbleHook(div, m, thread, index);
      } else {
        const div = doc.createElement('div');
        div.className = 'msg assistant';
        paintAssistantBubble(div, m, thread);
        messagesEl.appendChild(div);
        decorateBubbleHook(div, m, thread, index);
      }
    }
    syncTurnActionsUI();
    scrollToBottomNow();
  };

  function renderBranchBar() {
    if (!branchBarEl && !branchSelectEl) return;
    const t = activeThread();
    ensureBranches(t);
    branchBarEl?.classList.remove('hidden');
    if (branchSelectEl) {
      branchSelectEl.replaceChildren();
      for (const b of t.branches) {
        const opt = doc.createElement('option');
        opt.value = b.id;
        opt.textContent = `${b.name} (${(b.id === t.activeBranchId ? t.messages : b.messages).length})`;
        opt.selected = b.id === t.activeBranchId;
        branchSelectEl.appendChild(opt);
      }
      branchSelectEl.value = t.activeBranchId;
    }
    if (branchDeleteBtn) branchDeleteBtn.disabled = t.branches.length <= 1;
  }

  function renderFolderFilterOptions() {
    if (!folderFilterEl) return;
    const current = folderFilterEl.value || '';
    const folders = [];
    for (const t of threads) {
      const f = typeof t.folder === 'string' ? t.folder.trim() : '';
      if (f && !folders.includes(f)) folders.push(f);
    }
    folders.sort((a, b) => a.localeCompare(b));
    folderFilterEl.replaceChildren();
    const allOpt = doc.createElement('option');
    allOpt.value = '';
    allOpt.textContent = 'All folders';
    folderFilterEl.appendChild(allOpt);
    for (const f of folders) {
      const opt = doc.createElement('option');
      opt.value = f;
      opt.textContent = f;
      folderFilterEl.appendChild(opt);
    }
    folderFilterEl.value = folders.includes(current) ? current : '';
  }

  const renderSidebar = () => {
    renderFolderFilterOptions();
    if (!threadListEl) return;
    threadListEl.replaceChildren();
    const visible = organizeThreads(threads, { query: threadSearchInput?.value || '', folder: folderFilterEl?.value || '' });
    if (visible.length === 0) {
      const emptyLi = doc.createElement('li');
      emptyLi.className = 'thread-list-empty';
      emptyLi.textContent = 'No matching chats';
      threadListEl.appendChild(emptyLi);
      return;
    }
    for (const t of visible) {
      const li = doc.createElement('li');
      li.className = 'thread-item' + (t.id === activeThreadId ? ' active' : '') + (t.pinned ? ' pinned' : '');
      if (t.incognito === true) {
        li.setAttribute('data-incognito', 'true');
        if (li.dataset) li.dataset.incognito = 'true';
      }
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
        if (li.querySelector('.thread-rename-input')) return;
        const renameInput = doc.createElement('input');
        renameInput.type = 'text';
        renameInput.className = 'thread-rename-input';
        renameInput.value = t.title;
        openBtn.classList.add('hidden');
        li.appendChild(renameInput);
        let settled = false;
        const finish = (commit) => {
          if (settled) return;
          settled = true;
          if (commit) {
            const next = renameInput.value.trim();
            if (next) {
              t.title = next.slice(0, 100);
              persistNow();
            }
          }
          renameInput.remove();
          openBtn.classList.remove('hidden');
          renderSidebar();
        };
        renameInput.addEventListener('keydown', (e) => {
          if (e.key === 'Enter') {
            e.preventDefault?.();
            finish(true);
          } else if (e.key === 'Escape') {
            e.preventDefault?.();
            finish(false);
          }
        });
        renameInput.addEventListener('blur', () => finish(true));
        renameInput.focus?.();
        renameInput.select?.();
      });

      const pinBtn = doc.createElement('button');
      pinBtn.type = 'button';
      pinBtn.className = 'thread-action pin-toggle';
      pinBtn.textContent = t.pinned ? 'Unpin' : 'Pin';
      pinBtn.setAttribute('aria-pressed', String(t.pinned === true));
      pinBtn.addEventListener('click', () => {
        t.pinned = !t.pinned;
        persistNow();
        renderSidebar();
      });

      const delBtn = doc.createElement('button');
      delBtn.type = 'button';
      delBtn.className = 'thread-action';
      delBtn.textContent = 'Delete';
      delBtn.setAttribute('aria-label', `Delete chat ${t.title}`);
      delBtn.addEventListener('click', () => {
        const idx = threads.indexOf(t);
        if (idx === -1) return;
        if (t.incognito !== true) recordTombstone(t.id);
        clearDraftForThread(t.id);
        const wasActive = t.id === activeThreadId;
        if (wasActive) runController.cancelActiveForSwitch({ deletedThread: true, reason: 'delete' });
        threads.splice(idx, 1);
        if (wasActive) {
          clearRunDomEntries();
          clearPendingImages();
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
      li.appendChild(pinBtn);
      li.appendChild(delBtn);
      threadListEl.appendChild(li);
    }
  };

  const switchThread = (id) => {
    if (!threads.some((t) => t.id === id)) return false;
    if (id !== activeThreadId) {
      saveCurrentComposerDraft();
      runController.cancelActiveForSwitch({ reason: 'switch' });
      clearRunDomEntries();
      clearPendingImages();
      activeThreadId = id;
      if (input) input.value = draftForThread(id);
      flushPersistNow();
      renderActiveThread();
      scheduleContextMeter();
    }
    renderSidebar();
    syncIncognitoButton();
    if (win.innerWidth <= 640) sidebarEl?.classList.remove('open');
    syncSidebarToggle();
    return true;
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
      if (type === 'tool-call') {
        if (p.viewCurrent === false) return;
        const entry = runDom.get(p.runId);
        if (!entry?.outDiv) return;
        const card = doc.createElement('div');
        card.className = 'tool-call-card';
        card.setAttribute('data-tool-call-id', p.toolCall?.id || '');
        if (card.dataset) card.dataset.toolCallId = String(p.toolCall?.id || '');
        const nameEl = doc.createElement('div');
        nameEl.className = 'tool-call-name';
        nameEl.textContent = p.toolCall?.name || 'tool';
        const bodyEl = doc.createElement('div');
        bodyEl.className = 'tool-call-body';
        bodyEl.textContent = `${p.toolCall?.arguments || ''}\n-> ${p.result || ''}`.slice(0, 1200);
        card.appendChild(nameEl);
        card.appendChild(bodyEl);
        entry.outDiv.appendChild(card);
        return;
      }
      if (type === 'user-added') {
        if (!p.viewCurrent) return;
        removeEmptyPlaceholder(messagesEl);
        const thread = activeThread();
        const userWrap = doc.createElement('div');
        userWrap.className = 'turn-group';
        userWrap.setAttribute('style', 'display:flex; flex-direction:column; align-items:flex-end; gap:4px; width:100%;');
        const userBubble = doc.createElement('div');
        userBubble.className = 'msg user';
        renderUserBubbleInto(userBubble, p.message, thread);
        const userActionsEl = buildUserActionBar(p.message, thread, userBubble);
        userWrap.appendChild(userBubble);
        userWrap.appendChild(userActionsEl);
        messagesEl.appendChild(userWrap);
        const userIdx = thread.messages.indexOf(p.message);
        decorateBubbleHook(userBubble, p.message, thread, userIdx >= 0 ? userIdx : 0);
        renderBranchBar();
        runDom.set(p.runId, {
          userBubble,
          userWrap,
          userActionsEl,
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
        outDiv.dataset.msgIndex = String(Array.isArray(thread.messages) ? thread.messages.length : 0);
        outDiv.setAttribute('data-msg-index', outDiv.dataset.msgIndex);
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
          if (entry?.userWrap) entry.userWrap.remove();
          entry?.userBubble?.remove();
          entry?.outDiv?.remove();
          renderBranchBar();
          ensureEmptyState();
          if (runStatusEl) runStatusEl.textContent = '';
        } else if (p.outcome.kind === 'stopped-empty') {
          if (entry?.userWrap) entry.userWrap.remove();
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
            const uIdx = thread.messages.indexOf(p.userMessage);
            decorateBubbleHook(entry.userBubble, p.userMessage, thread, uIdx >= 0 ? uIdx : 0);
          }
          input.value = restorePromptText(input.value, p.promptToRestore || p.userMessage.content);
          if (runStatusEl) runStatusEl.textContent = '';
          input.focus();
        } else if (entry?.outDiv && p.assistantMessage) {
          paintAssistantBubble(entry.outDiv, p.assistantMessage, thread);
          const aIdx = thread.messages.indexOf(p.assistantMessage);
          decorateBubbleHook(entry.outDiv, p.assistantMessage, thread, aIdx >= 0 ? aIdx : 0);
          if (wasNearBottom || stickToBottom) scrollToBottomNow();
          if (runStatusEl) runStatusEl.textContent = '';
          if (p.outcome.kind === 'stopped') input.focus();
        }
        renderBranchBar();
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
    const themeClasses = ['theme-dark', 'theme-light', 'theme-contrast'];
    const fontClasses = ['font-small', 'font-medium', 'font-large'];
    const targets = [layoutEl, doc.documentElement, doc.body];
    for (const target of targets) {
      const cl = target?.classList;
      if (!cl) continue;
      cl.remove?.(...themeClasses, ...fontClasses);
      cl.add?.(`theme-${p.theme || 'dark'}`, `font-${p.fontSize || 'medium'}`);
    }
    if (applyFields !== false) scheduleContextMeter();
    try { win?.dispatchEvent?.(new win.CustomEvent('cowabunga:prefs-changed', { detail: { ...p } })); } catch { /* optional event */ }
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
    if (prefThemeSelect) prefThemeSelect.value = p.theme;
    if (prefFontSizeSelect) prefFontSizeSelect.value = p.fontSize;
    if (prefSyncChatsInput) prefSyncChatsInput.checked = p.syncChats;
    if (prefToolsEnabledInput) prefToolsEnabledInput.checked = p.toolsEnabled;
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
      theme: prefThemeSelect ? prefThemeSelect.value : currentPrefs.theme,
      fontSize: prefFontSizeSelect ? prefFontSizeSelect.value : currentPrefs.fontSize,
      syncChats: prefSyncChatsInput ? Boolean(prefSyncChatsInput.checked) : currentPrefs.syncChats,
      toolsEnabled: prefToolsEnabledInput ? Boolean(prefToolsEnabledInput.checked) : currentPrefs.toolsEnabled,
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
    const prevSync = currentPrefs.syncChats;
    const next = sanitizeUserPreferences({ ...currentPrefs, ...readPreferencesForm() });
    currentPrefs = saveUserPreferences(storage, next);
    applyPreferences(currentPrefs, true);
    fillPreferencesForm(currentPrefs);
    setPrefsStatus('Preferences saved.', 'success');
    if (!prevSync && currentPrefs.syncChats) syncChatsNow();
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
      const p3 = getPack3Hooks();
      if (p3 && typeof p3.openCommandPalette === 'function') {
        e.preventDefault?.();
        try { p3.openCommandPalette(); } catch { /* palette hook errors ignored */ }
        return;
      }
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
    if (thread) {
      if (chatFolderInput) chatFolderInput.value = thread.folder || '';
      if (chatTagsInput) chatTagsInput.value = Array.isArray(thread.tags) ? thread.tags.join(', ') : '';
      if (chatToolsEnabledInput) chatToolsEnabledInput.checked = thread.toolsEnabled === true;
      if (chatRagEnabledInput) chatRagEnabledInput.checked = thread.ragEnabled === true;
    }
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

  const submitPrompt = (text, extraParams = {}) => {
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
    if (typeof extraParams.model === 'string' && extraParams.model.trim()) thread.model = extraParams.model.trim();
    else thread.model = modelSelect.value || thread.model || defaultModel;

    const imagesForRun = Array.isArray(extraParams.images)
      ? extraParams.images
      : (pendingImages.length ? pendingImages.map((im) => ({ ...im })) : []);
    if (imagesForRun.length > 0 && !isVisionModel(thread.model, modelMetaMap)) {
      const msg = `Model "${thread.model || 'current'}" is text-only. Switch to a vision-capable model or remove the attached images. Your prompt and images were kept.`;
      messagesEl.querySelector('.preflight-error')?.remove();
      const banner = doc.createElement('div');
      banner.className = 'preflight-error';
      banner.setAttribute('role', 'alert');
      banner.textContent = msg;
      messagesEl.appendChild(banner);
      setStatusLive(msg);
      return Promise.resolve({ started: false, kind: 'vision-model-required', status: 'error', message: msg });
    }

    // Composer retry of a restored failed prompt replaces the trailing matching failed entry instead of duplicating it.
    const stripped = stripTrailingMatchingFailedUser(thread.messages, text);
    if (stripped.length !== thread.messages.length) {
      thread.messages.splice(0, thread.messages.length, ...stripped);
      renderActiveThread();
    }

    const runParams = { ...readParams(), ...extraParams };
    if (imagesForRun.length) runParams.images = imagesForRun;
    if (runParams.tools === undefined) {
      const toolsOn = thread.toolsEnabled === true || chatToolsEnabledInput?.checked === true;
      runParams.tools = toolsOn ? BUILTIN_TOOL_DEFINITIONS : null;
      runParams.toolChoice = 'auto';
    }
    if (extraParams.skipRag === true) delete runParams.ragQuery;
    else if (thread.ragEnabled === true && runParams.ragQuery === undefined) {
      runParams.ragQuery = {
        query: String(text).trim(),
        doc_ids: Array.isArray(thread.attachedDocIds) ? thread.attachedDocIds.slice(0, 50) : [],
        top_k: 4,
      };
    }
    if (extraParams.skipRag !== true && Array.isArray(thread.collectionIds) && thread.collectionIds.length > 0) {
      runParams.collectionIds = thread.collectionIds.slice(0, 20);
    }

    const runPromise = runController.start({
      thread,
      text,
      model: thread.model,
      params: runParams,
    });
    if (runController.activeRun) {
      if (extraParams.forceClearComposer || input.value.trim() === String(text).trim()) input.value = '';
      if (imagesForRun.length) clearPendingImages();
      clearDraftForThread(thread.id);
    }
    return runPromise;
  };

  const createNewChat = (opts = {}) => {
    const o = opts && typeof opts === 'object' ? opts : {};
    saveCurrentComposerDraft();
    runController.cancelActiveForSwitch({ reason: 'new-chat' });
    clearRunDomEntries();
    clearPendingImages();
    const t = createLocalThread(typeof o.title === 'string' && o.title.trim() ? o.title.trim().slice(0, 100) : 'New chat');
    if (typeof o.model === 'string' && o.model.trim()) t.model = o.model.trim();
    if (typeof o.folder === 'string' && o.folder.trim()) t.folder = o.folder.trim().slice(0, 60);
    if (typeof o.systemPrompt === 'string' && o.systemPrompt) t.systemPrompt = o.systemPrompt.slice(0, 8000);
    if (o.incognito === true) t.incognito = true;
    threads.push(t);
    activeThreadId = t.id;
    if (input) input.value = '';
    renderSidebar();
    renderActiveThread();
    flushPersistNow();
    scheduleContextMeter();
    setStatusLive(t.incognito ? 'Incognito chat started (not saved or synced)' : 'New chat started');
    input?.focus?.();
    return t;
  };

  const handleNewChat = () => createNewChat();

  newChatBtn.addEventListener('click', handleNewChat);
  stopBtn.addEventListener('click', () => {
    runController.stopActive();
  });

  const finishSlashSubmit = (text) => {
    const promptMatch = matchPromptTemplate(text, promptLibrary);
    if (promptMatch.matched) {
      input.value = promptMatch.expanded;
      submitPrompt(promptMatch.expanded);
      return;
    }
    submitPrompt(text);
  };

  form.addEventListener('submit', (e) => {
    e.preventDefault();
    const p3 = getPack3Hooks();
    if (runController.isBusy()) {
      if (typeof p3?.onComposerSubmitDuringStream === 'function') {
        const streamDraftText = input.value.trim();
        Promise.resolve()
          .then(() => p3.onComposerSubmitDuringStream(streamDraftText))
          .then((handled) => {
            if (handled) {
              input.value = '';
              clearDraftForThread(activeThread().id);
              scheduleContextMeter();
            } else {
              setStatusLive('Still generating. Your draft is kept in the composer.');
            }
          })
          .catch(() => {});
      } else {
        setStatusLive('Still generating. Your draft is kept in the composer.');
      }
      return;
    }
    const text = input.value.trim();
    if (!text) return;
    if (text === '/branch') {
      forkFullBranchAndRender();
      input.value = '';
      clearDraftForThread(activeThread().id);
      return;
    }
    if (text === '/zen') {
      const next = !layoutEl?.classList.contains('zen-mode');
      currentPrefs = saveUserPreferences(storage, { ...currentPrefs, zenMode: next });
      applyZenMode(next);
      input.value = '';
      setStatusLive(next ? 'Zen mode enabled' : 'Zen mode disabled');
      return;
    }
    if (text === '/clear') {
      input.value = '';
      clearDraftForThread(activeThread().id);
      setStatusLive('Composer draft cleared (chat history kept).');
      return;
    }
    if (text === '/search' || text.startsWith('/search ')) {
      const query = text.slice('/search'.length).trim();
      if (!query) {
        setStatusLive('Usage: /search <query>');
        return;
      }
      if (typeof p3?.handleWebSearchRequest === 'function') {
        Promise.resolve()
          .then(() => p3.handleWebSearchRequest(query))
          .then((handled) => {
            if (handled) {
              if (input.value.trim() === text || input.value.trim() === query) input.value = '';
              clearDraftForThread(activeThread().id);
              scheduleContextMeter();
            } else {
              input.value = query;
              submitPrompt(query, { webSearchQuery: query });
            }
          })
          .catch(() => {
            input.value = query;
            submitPrompt(query, { webSearchQuery: query });
          });
        return;
      }
      input.value = query;
      submitPrompt(query, { webSearchQuery: query });
      return;
    }
    if (text.startsWith('/') && typeof p3?.handleSlash === 'function') {
      const m = text.match(/^\/([a-zA-Z0-9_-]{1,40})(?:\s+([\s\S]*))?$/);
      if (m) {
        Promise.resolve()
          .then(() => p3.handleSlash(m[1], m[2] ?? ''))
          .then((r) => {
            if (r === true) {
              input.value = '';
              clearDraftForThread(activeThread().id);
              scheduleContextMeter();
              return;
            }
            if (r && typeof r === 'object' && typeof r.replace === 'string') {
              input.value = r.replace;
              scheduleContextMeter();
              if (r.send === true) {
                clearDraftForThread(activeThread().id);
                submitPrompt(r.replace);
              }
              return;
            }
            finishSlashSubmit(text);
          })
          .catch(() => finishSlashSubmit(text));
        return;
      }
    }
    finishSlashSubmit(text);
  });
  if (win.__cbComposerGuard) {
    form.removeEventListener?.('submit', win.__cbComposerGuard);
    try { delete win.__cbComposerGuard; } catch { win.__cbComposerGuard = undefined; }
  }

  input.addEventListener('compositionstart', () => { isComposing = true; });
  input.addEventListener('compositionend', () => { isComposing = false; });
  input.addEventListener('keydown', (e) => {
    const p3 = getPack3Hooks();
    if (typeof p3?.onComposerKeydown === 'function') {
      let handled = false;
      try { handled = Boolean(p3.onComposerKeydown(e)); } catch { handled = false; }
      if (handled) return;
    }
    if (e.key !== 'Enter' || e.shiftKey) return;
    if (!currentPrefs.enterToSend) return;
    if (!shouldSubmitOnEnter(e, isComposing)) return;
    e.preventDefault();
    if (runController.isBusy()) {
      if (typeof p3?.onComposerSubmitDuringStream === 'function') form.requestSubmit();
      else setStatusLive('Still generating. Your draft is kept in the composer.');
      return;
    }
    form.requestSubmit();
  });

  input.addEventListener('input', () => {
    const p3 = getPack3Hooks();
    if (typeof p3?.onComposerInput === 'function') {
      try { p3.onComposerInput(input); } catch { /* input hook errors ignored */ }
    }
    scheduleContextMeter();
    const t = activeThread();
    if (!t || t.incognito === true) return;
    const tid = t.id;
    if (draftSaveTimer !== null) clearTimeout(draftSaveTimer);
    draftSaveThreadId = tid;
    draftSaveTimer = setTimeout(() => {
      draftSaveTimer = null;
      draftSaveThreadId = null;
      const cur = threads.find((item) => item.id === tid);
      if (cur && !cur.incognito && tid === activeThreadId) {
        saveDraftForThread(tid, input.value || '', false);
      }
    }, 250);
    draftSaveTimer?.unref?.();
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
      lastModelObjects = list.slice();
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
        const ctxVal = m.context_window ?? m.n_ctx ?? m.meta?.n_ctx ?? m.context_length;
        if (Number.isFinite(Number(ctxVal)) && Number(ctxVal) >= 4096) {
          modelContextSizes.set(m.id, Number(ctxVal));
        }
        modelMetaMap.set(m.id, m);
        if (isVisionModel(m.id, m)) modelVisionSet.add(m.id);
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

  function clearPendingImages() {
    pendingImages = [];
    renderImagePreviews();
  }

  function renderImagePreviews() {
    if (!imagePreviewStrip) return;
    imagePreviewStrip.replaceChildren();
    imagePreviewStrip.classList.toggle('hidden', pendingImages.length === 0);
    pendingImages.forEach((im, index) => {
      const chip = doc.createElement('div');
      chip.className = 'image-preview-chip';
      const img = doc.createElement('img');
      img.className = 'attached-image-thumb preview-thumb';
      img.src = im.dataUrl;
      img.setAttribute('src', im.dataUrl);
      const removeBtn = doc.createElement('button');
      removeBtn.type = 'button';
      removeBtn.className = 'remove-image secondary-btn';
      removeBtn.textContent = 'Remove';
      removeBtn.addEventListener('click', () => {
        pendingImages.splice(index, 1);
        renderImagePreviews();
      });
      chip.appendChild(img);
      chip.appendChild(removeBtn);
      imagePreviewStrip.appendChild(chip);
    });
  }

  function readFileDataUrl(file) {
    if (typeof file?.dataUrl === 'string' && file.dataUrl) return Promise.resolve(file.dataUrl);
    const ReaderCtor = win.FileReader || globalThis.FileReader;
    if (typeof ReaderCtor !== 'function') return Promise.reject(new Error('FileReader unavailable'));
    return new Promise((resolve, reject) => {
      try {
        const reader = new ReaderCtor();
        reader.onload = () => resolve(String(reader.result || ''));
        reader.onerror = () => reject(new Error('Could not read image file'));
        reader.readAsDataURL(file);
      } catch (err) {
        reject(err);
      }
    });
  }

  function downscaleImageDataUrl(dataUrl) {
    const ImgCtor = win.Image || globalThis.Image;
    const canvas = doc.createElement('canvas');
    if (typeof ImgCtor !== 'function' || typeof canvas.getContext !== 'function') return Promise.resolve(dataUrl);
    return new Promise((resolve) => {
      let done = false;
      const finish = (value) => {
        if (done) return;
        done = true;
        clearTimeout(timer);
        resolve(value || dataUrl);
      };
      const timer = setTimeout(() => finish(dataUrl), 3000);
      timer?.unref?.();
      try {
        const img = new ImgCtor();
        img.onload = () => {
          try {
            const w = Number(img.naturalWidth || img.width) || 0;
            const h = Number(img.naturalHeight || img.height) || 0;
            if (!w || !h) { finish(dataUrl); return; }
            const scale = Math.min(1, 1024 / Math.max(w, h));
            canvas.width = Math.max(1, Math.round(w * scale));
            canvas.height = Math.max(1, Math.round(h * scale));
            const ctx = canvas.getContext('2d');
            ctx?.drawImage?.(img, 0, 0, canvas.width, canvas.height);
            const out = typeof canvas.toDataURL === 'function' ? canvas.toDataURL('image/jpeg', 0.85) : dataUrl;
            finish(out || dataUrl);
          } catch {
            finish(dataUrl);
          }
        };
        img.onerror = () => finish(dataUrl);
        img.src = dataUrl;
      } catch {
        finish(dataUrl);
      }
    });
  }

  imageAttachBtn?.addEventListener('click', () => {
    imageFileInput?.click?.();
  });
  imageFileInput?.addEventListener('change', async () => {
    const files = Array.from(imageFileInput.files || []).slice(0, Math.max(0, 4 - pendingImages.length));
    let added = 0;
    for (const file of files) {
      if (Number(file?.size) > 5 * 1024 * 1024) {
        setStatusLive(`Image ${file?.name || ''} exceeds the 5 MB limit.`);
        continue;
      }
      try {
        const rawUrl = await readFileDataUrl(file);
        const dataUrl = await downscaleImageDataUrl(rawUrl);
        if (dataUrl) {
          pendingImages.push({ name: String(file?.name || 'image').slice(0, 200), dataUrl });
          added += 1;
        }
      } catch {
        setStatusLive('Could not read the selected image.');
      }
    }
    if (imageFileInput) imageFileInput.value = '';
    renderImagePreviews();
    if (added > 0) setStatusLive(`Attached ${added} image(s).`);
  });

  function setVoiceStatus(text, active = false) {
    if (voiceStatusEl) {
      voiceStatusEl.textContent = text;
      voiceStatusEl.classList.toggle('active', active);
    }
    if (text) setStatusLive(text);
  }

  function speakText(text) {
    const content = String(text || '').trim();
    if (!content) {
      setVoiceStatus('No text to read aloud.');
      return false;
    }
    const synth = win.speechSynthesis;
    if (!synth || typeof synth.speak !== 'function') {
      setVoiceStatus('Speech synthesis is not supported in this browser.');
      return false;
    }
    if (speechSpeaking) {
      try { synth.cancel?.(); } catch { /* ignore */ }
      speechSpeaking = false;
      setVoiceStatus('Speech playback stopped.');
      return false;
    }
    const UtterCtor = win.SpeechSynthesisUtterance || globalThis.SpeechSynthesisUtterance;
    const utter = typeof UtterCtor === 'function' ? new UtterCtor(content) : { text: content };
    utter.lang = 'en-US';
    utter.onend = () => { speechSpeaking = false; };
    utter.onerror = () => { speechSpeaking = false; };
    try {
      synth.speak(utter);
      speechSpeaking = true;
      setVoiceStatus('Reading reply aloud.');
      return true;
    } catch {
      speechSpeaking = false;
      setVoiceStatus('Could not start speech playback.');
      return false;
    }
  }

  voiceInputBtn?.addEventListener('click', () => {
    const SR = win.SpeechRecognition || win.webkitSpeechRecognition;
    if (!SR) {
      setVoiceStatus('Speech recognition is not supported in this browser.', false);
      return;
    }
    if (activeRecognition) {
      try { activeRecognition.stop?.(); } catch { /* ignore */ }
      activeRecognition = null;
      setVoiceStatus('Voice input stopped.', false);
      return;
    }
    try {
      const rec = new SR();
      const baseDraft = input.value || '';
      rec.lang = win.navigator?.language || 'en-US';
      rec.interimResults = true;
      rec.continuous = false;
      let lastTranscript = '';
      rec.onresult = (ev) => {
        let transcript = '';
        const results = ev?.results || [];
        for (let i = 0; i < results.length; i += 1) {
          const alt = results[i]?.[0];
          if (alt && typeof alt.transcript === 'string') transcript += alt.transcript;
        }
        lastTranscript = transcript.trim();
        input.value = (baseDraft.trim() ? `${baseDraft.trim()} ` : '') + lastTranscript;
        setVoiceStatus(lastTranscript ? `Heard: ${lastTranscript.slice(0, 60)}` : 'Listening...', true);
      };
      rec.onerror = (ev) => {
        activeRecognition = null;
        setVoiceStatus(`Voice input error: ${ev?.error || 'unavailable'}`, false);
      };
      rec.onend = () => {
        if (activeRecognition === rec) activeRecognition = null;
        if (!voiceStatusEl?.textContent.startsWith('Voice input error')) {
          setVoiceStatus(lastTranscript ? 'Voice input captured. Review and press Send.' : 'Voice input ended.', false);
        }
      };
      activeRecognition = rec;
      rec.start();
      setVoiceStatus('Listening...', true);
    } catch {
      activeRecognition = null;
      setVoiceStatus('Could not start speech recognition.', false);
    }
  });

  readLastBtn?.addEventListener('click', () => {
    const t = activeThread();
    const last = Array.isArray(t.messages)
      ? t.messages.slice().reverse().find((m) => m.role === 'assistant' && String(m.content || '').trim())
      : null;
    if (!last) setVoiceStatus('No assistant reply to read yet.');
    else speakText(last.content);
  });

  webSearchBtn?.addEventListener('click', () => {
    const p3 = getPack3Hooks();
    if (typeof p3?.handleWebSearchRequest === 'function') {
      const query = input.value.trim();
      Promise.resolve()
        .then(() => p3.handleWebSearchRequest(query))
        .then((handled) => {
          if (handled) {
            input.value = '';
            clearDraftForThread(activeThread().id);
            scheduleContextMeter();
            return;
          }
          fallbackWebSearchClick();
        })
        .catch(() => fallbackWebSearchClick());
      return;
    }
    fallbackWebSearchClick();
  });

  function fallbackWebSearchClick() {
    if (runController.isBusy()) {
      setStatusLive('Still generating. Wait for the current response to finish.');
      return;
    }
    const text = input.value.trim();
    if (!text) {
      setStatusLive('Type a prompt or search query to run web search.');
      input.focus?.();
      return;
    }
    submitPrompt(text, { webSearchQuery: text });
  }

  function forkFullBranchAndRender() {
    if (runController.isBusy()) {
      setStatusLive('Stop the current response before branching.');
      return false;
    }
    const t = activeThread();
    ensureBranches(t);
    const branch = forkThreadBranch(t, t.messages.length, `Branch ${t.branches.length + 1}`);
    renderActiveThread();
    renderSidebar();
    persistNow();
    setStatusLive(`Created ${branch?.name || 'new branch'}`);
    return true;
  }

  branchSelectEl?.addEventListener('change', () => {
    const t = activeThread();
    if (runController.isBusy()) {
      setStatusLive('Stop the current response before switching branches.');
      renderBranchBar();
      return;
    }
    if (switchChatBranch(t, branchSelectEl.value)) {
      clearPendingImages();
      renderActiveThread();
      persistNow();
      setStatusLive('Switched chat branch');
    }
  });
  branchNewBtn?.addEventListener('click', () => {
    forkFullBranchAndRender();
    input.focus?.();
  });
  branchDeleteBtn?.addEventListener('click', () => {
    if (runController.isBusy()) return;
    const t = activeThread();
    if (deleteChatBranch(t, t.activeBranchId)) {
      renderActiveThread();
      persistNow();
      setStatusLive('Deleted branch');
    } else {
      setStatusLive('Keep at least one branch in each chat.');
    }
  });
  branchRenameBtn?.addEventListener('click', () => {
    if (!branchBarEl || branchBarEl.querySelector('.branch-rename-input')) return;
    const t = activeThread();
    ensureBranches(t);
    const currentBranch = t.branches.find((b) => b.id === t.activeBranchId);
    if (!currentBranch) return;
    const inputEl = doc.createElement('input');
    inputEl.type = 'text';
    inputEl.className = 'branch-rename-input';
    inputEl.value = currentBranch.name;
    branchBarEl.appendChild(inputEl);
    let done = false;
    const finish = (save) => {
      if (done) return;
      done = true;
      if (save && renameChatBranch(t, currentBranch.id, inputEl.value)) {
        persistNow();
        setStatusLive('Renamed branch');
      }
      inputEl.remove();
      renderBranchBar();
    };
    inputEl.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault?.(); finish(true); }
      else if (e.key === 'Escape') { e.preventDefault?.(); finish(false); }
    });
    inputEl.addEventListener('blur', () => finish(true));
    inputEl.focus?.();
    inputEl.select?.();
  });

  folderFilterEl?.addEventListener('change', () => renderSidebar());
  chatFolderInput?.addEventListener('input', () => {
    const t = activeThread();
    t.folder = String(chatFolderInput.value || '').slice(0, 60);
    persistNow();
    renderFolderFilterOptions();
  });
  chatFolderInput?.addEventListener('change', () => {
    const t = activeThread();
    t.folder = String(chatFolderInput.value || '').trim().slice(0, 60);
    chatFolderInput.value = t.folder;
    persistNow();
    renderSidebar();
  });
  chatTagsInput?.addEventListener('input', () => {
    const t = activeThread();
    t.tags = sanitizeTags(chatTagsInput.value);
    persistNow();
  });
  chatTagsInput?.addEventListener('change', () => {
    const t = activeThread();
    t.tags = sanitizeTags(chatTagsInput.value);
    chatTagsInput.value = t.tags.join(', ');
    persistNow();
  });
  chatToolsEnabledInput?.addEventListener('change', () => {
    const t = activeThread();
    t.toolsEnabled = Boolean(chatToolsEnabledInput.checked);
    persistNow();
  });
  chatRagEnabledInput?.addEventListener('change', () => {
    const t = activeThread();
    t.ragEnabled = Boolean(chatRagEnabledInput.checked);
    persistNow();
  });

  let customParamPresets = loadCustomParamPresets(storage);
  function allParamPresets() {
    return [...BUILTIN_PARAM_PRESETS.map((p) => ({ ...p, values: sanitizeParamPresetValues(p.values), builtin: true })), ...customParamPresets];
  }
  function refreshParamPresetOptions() {
    if (!paramPresetSelect) return;
    const prior = paramPresetSelect.value || '';
    paramPresetSelect.replaceChildren();
    const blank = doc.createElement('option');
    blank.value = '';
    blank.textContent = 'Apply preset...';
    paramPresetSelect.appendChild(blank);
    for (const preset of allParamPresets()) {
      const opt = doc.createElement('option');
      opt.value = preset.id;
      opt.textContent = preset.name;
      paramPresetSelect.appendChild(opt);
    }
    paramPresetSelect.value = allParamPresets().some((p) => p.id === prior) ? prior : '';
    updatePresetDeleteState();
  }
  let lastPresetTargetId = '';
  function updatePresetDeleteState() {
    if (!paramPresetDeleteBtn) return;
    const target = lastPresetTargetId;
    paramPresetDeleteBtn.disabled = !target || !customParamPresets.some((p) => p.id === target);
  }
  paramPresetSelect?.addEventListener('change', () => {
    const id = paramPresetSelect.value;
    lastPresetTargetId = id;
    updatePresetDeleteState();
    if (!id) return;
    const preset = allParamPresets().find((p) => p.id === id);
    const t = activeThread();
    if (preset) {
      t.params = sanitizeChatParams({ ...t.params, ...preset.values });
      loadThreadParamsToForm(t);
      persistNow();
      scheduleContextMeter();
      setStatusLive(`Applied parameter preset: ${preset.name}`);
    }
    paramPresetSelect.value = '';
    updatePresetDeleteState();
  });
  paramPresetDeleteBtn?.addEventListener('click', () => {
    const id = lastPresetTargetId || paramPresetSelect?.value || '';
    if (!id || !customParamPresets.some((p) => p.id === id)) return;
    customParamPresets = saveCustomParamPresets(storage, customParamPresets.filter((p) => p.id !== id));
    lastPresetTargetId = '';
    if (paramPresetSelect) paramPresetSelect.value = '';
    refreshParamPresetOptions();
    setStatusLive('Deleted custom parameter preset');
  });
  paramPresetSaveBtn?.addEventListener('click', () => {
    const host = paramPresetSaveBtn.parentNode || paramPresetSelect?.parentNode;
    if (!host || host.querySelector('.preset-name-input')) return;
    const nameInput = doc.createElement('input');
    nameInput.type = 'text';
    nameInput.className = 'preset-name-input';
    nameInput.placeholder = 'Preset name';
    host.appendChild(nameInput);
    let done = false;
    const finish = (save) => {
      if (done) return;
      done = true;
      const name = nameInput.value.trim().slice(0, 40);
      nameInput.remove();
      if (save && name) {
        const t = activeThread();
        const values = sanitizeParamPresetValues({ ...t.params });
        if (Object.keys(values).length) {
          const next = customParamPresets.filter((p) => p.name.toLowerCase() !== name.toLowerCase());
          next.push({ id: `custom-${Date.now().toString(36)}-${next.length + 1}`, name, values, builtin: false });
          customParamPresets = saveCustomParamPresets(storage, next);
          refreshParamPresetOptions();
          setStatusLive(`Saved parameter preset: ${name}`);
        }
      }
    };
    nameInput.addEventListener('keydown', (e) => {
      if (e.key === 'Enter') { e.preventDefault?.(); finish(true); }
      else if (e.key === 'Escape') { e.preventDefault?.(); finish(false); }
    });
    nameInput.addEventListener('blur', () => finish(false));
    nameInput.focus?.();
  });

  function setPromptStatus(text, kind = '') {
    if (promptsStatusEl) {
      promptsStatusEl.textContent = text || '';
      promptsStatusEl.className = 'modal-status' + (kind ? ` ${kind}` : '');
    }
    if (text) setStatusLive(text);
  }

  function resetPromptForm() {
    editingPromptId = null;
    if (promptNameInput) promptNameInput.value = '';
    if (promptTemplateInput) promptTemplateInput.value = '';
  }

  function renderPromptsList() {
    if (!promptsListEl) return;
    promptsListEl.replaceChildren();
    for (const item of promptLibrary) {
      const li = doc.createElement('li');
      li.className = 'prompt-item';
      const head = doc.createElement('div');
      head.className = 'prompt-name';
      head.textContent = `/${item.name}`;
      const preview = doc.createElement('div');
      preview.className = 'prompt-preview';
      preview.textContent = item.template.length > 120 ? `${item.template.slice(0, 120)}...` : item.template;

      const insertBtn = doc.createElement('button');
      insertBtn.type = 'button';
      insertBtn.className = 'prompt-action prompt-insert secondary-btn';
      insertBtn.textContent = 'Insert';
      insertBtn.addEventListener('click', () => {
        const draft = input.value.trim();
        input.value = draft ? expandPromptTemplate(item.template, draft) : expandPromptTemplate(item.template, '');
        closeModal(promptsDialog);
        input.focus?.();
      });

      const editBtn = doc.createElement('button');
      editBtn.type = 'button';
      editBtn.className = 'prompt-action prompt-edit secondary-btn';
      editBtn.textContent = 'Edit';
      editBtn.addEventListener('click', () => {
        editingPromptId = item.id;
        if (promptNameInput) promptNameInput.value = item.name;
        if (promptTemplateInput) promptTemplateInput.value = item.template;
        promptNameInput?.focus?.();
      });

      const delBtn = doc.createElement('button');
      delBtn.type = 'button';
      delBtn.className = 'prompt-action prompt-delete secondary-btn';
      delBtn.textContent = 'Delete';
      delBtn.addEventListener('click', () => {
        promptLibrary = savePromptLibrary(storage, promptLibrary.filter((p) => p.id !== item.id));
        if (editingPromptId === item.id) resetPromptForm();
        renderPromptsList();
        setPromptStatus(`Deleted prompt /${item.name}`);
      });

      li.appendChild(head);
      li.appendChild(preview);
      li.appendChild(insertBtn);
      li.appendChild(editBtn);
      li.appendChild(delBtn);
      promptsListEl.appendChild(li);
    }
  }

  promptsBtn?.addEventListener('click', () => {
    promptLibrary = loadPromptLibrary(storage);
    renderPromptsList();
    setPromptStatus('', '');
    openModal(promptsDialog);
  });
  promptsCloseBtn?.addEventListener('click', () => closeModal(promptsDialog));
  promptsDialog?.addEventListener('click', (e) => {
    if (e.target === promptsDialog) closeModal(promptsDialog);
  });
  promptResetBtn?.addEventListener('click', () => resetPromptForm());
  promptSaveBtn?.addEventListener('click', (e) => {
    e.preventDefault?.();
    promptForm?.requestSubmit?.();
  });
  promptForm?.addEventListener('submit', (e) => {
    e.preventDefault?.();
    const name = String(promptNameInput?.value || '').trim().toLowerCase();
    const template = String(promptTemplateInput?.value || '').slice(0, 8000);
    if (!/^[a-z0-9_-]{1,40}$/.test(name) || !template.trim()) {
      setPromptStatus('Name must be 1-40 letters, digits, _ or - and template cannot be empty.', 'error');
      return;
    }
    const next = promptLibrary.slice();
    const byEdit = editingPromptId ? next.findIndex((p) => p.id === editingPromptId) : -1;
    const byName = next.findIndex((p) => p.name.toLowerCase() === name);
    const targetIdx = byEdit !== -1 ? byEdit : byName;
    const cleanTemplate = template.trim();
    if (targetIdx !== -1) {
      const existingId = next[targetIdx].id;
      next.splice(targetIdx, 1, { id: existingId, name, template: cleanTemplate });
    } else {
      next.push({ id: `p-${Date.now().toString(36)}-${next.length + 1}`, name, template: cleanTemplate });
    }
    promptLibrary = savePromptLibrary(storage, next);
    resetPromptForm();
    renderPromptsList();
    setPromptStatus(`Saved prompt /${name}`, 'success');
  });

  function reportSyncStatus(text, kind = '') {
    setPrefsStatus(text, kind);
    if (!preferencesStatusEl) setStatusLive(text);
    else setStatusLive(text);
  }

  function scheduleAutoSync() {
    if (!currentPrefs.syncChats || syncApplying) return;
    if (autoSyncTimer !== null) clearTimeout(autoSyncTimer);
    autoSyncTimer = setTimeout(() => {
      autoSyncTimer = null;
      syncChatsNow().catch(() => {});
    }, 2000);
    autoSyncTimer?.unref?.();
  }

  function syncChatsNow() {
    if (syncInFlight) return syncInFlight;
    syncInFlight = performSyncChats()
      .catch(() => {
        reportSyncStatus('Sync failed due to a network error', 'error');
        return { synced: false };
      })
      .finally(() => { syncInFlight = null; });
    return syncInFlight;
  }

  async function performSyncChats() {
    reportSyncStatus('Syncing chats...', '');
    try {
      const r = await win.fetch('/ui-api/chats', { method: 'GET', cache: 'no-store' });
      const data = await r.json().catch(() => null);
      if (r.status === 401) {
        reportSyncStatus('Sign in to sync chats', 'error');
        return { synced: false };
      }
      if (!r.ok) {
        reportSyncStatus(`Sync unavailable (HTTP ${r.status})`, 'error');
        return { synced: false };
      }
      const serverThreads = Array.isArray(data?.threads) ? data.threads : [];
      const localNonIncognito = threads.filter((t) => t.incognito !== true);
      const merged = mergeServerAndLocalThreads(localNonIncognito, serverThreads, tombstoneIds);
      const activeObj = threads.find((t) => t.id === activeThreadId) || null;
      const applyList = (nextList) => {
        syncApplying = true;
        try {
          const incognitoNow = threads.filter((item) => item.incognito === true);
          const incognitoIds = new Set(incognitoNow.map((item) => item.id));
          const keepActiveObj = runController.isBusy() && activeObj && activeObj.incognito !== true;
          const cleanNext = nextList.filter((item) => item && item.incognito !== true && !incognitoIds.has(item.id));
          threads.splice(0, threads.length, ...incognitoNow, ...cleanNext.map((item) => (keepActiveObj && item.id === activeObj.id ? activeObj : item)));
          if (activeObj && !threads.some((t) => t.id === activeObj.id) && runController.isBusy()) threads.push(activeObj);
          if (!threads.some((t) => t.id === activeThreadId)) activeThreadId = threads[0]?.id || activeThreadId;
          saveThreadsToStorage(storage, threads, activeThreadId);
        } finally {
          syncApplying = false;
        }
      };
      applyList(merged);
      if (!runController.isBusy()) renderActiveThread();
      renderSidebar();

      const pushThreads = JSON.parse(serializeThreads(threads, activeThreadId)).threads;
      const batches = planSyncBatches(pushThreads, 1_500_000, 10);
      const work = batches.length ? batches : [[]];
      const safeDeletedIds = tombstoneIds.filter((id) => !threads.some((t) => t.id === id && t.incognito === true));
      let lastThreads = null;
      for (let i = 0; i < work.length; i += 1) {
        const body = { threads: work[i], deletedIds: i === 0 ? safeDeletedIds.slice(0, 200) : [] };
        const pr = await win.fetch('/ui-api/chats/sync', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify(body),
        });
        const pdata = await pr.json().catch(() => null);
        if (pr.status === 401) {
          reportSyncStatus('Sign in to sync chats', 'error');
          return { synced: false };
        }
        if (!pr.ok) {
          reportSyncStatus(`Sync push failed (HTTP ${pr.status})`, 'error');
          return { synced: false };
        }
        if (Array.isArray(pdata?.threads)) lastThreads = pdata.threads;
      }
      tombstoneIds = [];
      saveTombstoneIds();
      if (lastThreads) {
        const finalMerged = mergeServerAndLocalThreads([], lastThreads, []);
        applyList(finalMerged);
      }
      if (!runController.isBusy()) renderActiveThread();
      renderSidebar();
      reportSyncStatus('Chats synced', 'success');
      return { synced: true };
    } catch {
      reportSyncStatus('Sync failed: could not reach the server', 'error');
      return { synced: false };
    }
  }

  syncChatsBtn?.addEventListener('click', () => { syncChatsNow().catch(() => {}); });
  prefSyncChatsInput?.addEventListener('change', () => {
    if (prefSyncChatsInput.checked) syncChatsNow().catch(() => {});
  });

  function showShareError(message) {
    if (paramsDetailsEl) paramsDetailsEl.open = true;
    if (paramsErrorEl) {
      paramsErrorEl.textContent = message;
      paramsErrorEl.classList.remove('hidden');
    }
    setStatusLive(message);
  }

  let lastCreatedShareId = null;

  shareChatBtn?.addEventListener('click', async () => {
    const t = activeThread();
    syncActiveBranchSnapshot(t);
    const snapshot = sanitizeStoredThread(t, modelSelect.value || defaultModel);
    const plain = JSON.parse(JSON.stringify(snapshot));
    try {
      const r = await win.fetch('/ui-api/shares', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ thread: plain }),
      });
      const data = await r.json().catch(() => null);
      if (r.ok && typeof data?.path === 'string' && data.path) {
        const origin = String(win.location?.origin || '').replace(/\/$/, '');
        const url = `${origin}${data.path}`;
        lastCreatedShareId = typeof data.id === 'string' && data.id ? data.id : null;
        if (shareLinkValueEl) shareLinkValueEl.textContent = url;
        shareLinkBox?.classList.remove('hidden');
        setStatusLive('Share link created');
      } else {
        showShareError(errorMessageFromPayload(data, r.status));
      }
    } catch {
      showShareError('Could not create a share link. Check your connection and try again.');
    }
  });
  copyShareLinkBtn?.addEventListener('click', () => {
    const val = shareLinkValueEl?.textContent || '';
    if (val) copyTextToClipboard(val, copyShareLinkBtn, doc, win.navigator);
  });
  byId('revoke-share-btn')?.addEventListener('click', async () => {
    if (!lastCreatedShareId) {
      showShareError('Create or regenerate a share link in this session to revoke it.');
      return;
    }
    try {
      const r = await win.fetch(`/ui-api/shares/${encodeURIComponent(lastCreatedShareId)}`, { method: 'DELETE' });
      const data = await r.json().catch(() => null);
      if (r.ok) {
        lastCreatedShareId = null;
        if (shareLinkValueEl) shareLinkValueEl.textContent = '';
        shareLinkBox?.classList.add('hidden');
        setStatusLive('Share link revoked');
      } else {
        showShareError(errorMessageFromPayload(data, r.status));
      }
    } catch {
      showShareError('Could not revoke the share link. Try again.');
    }
  });

  function setFilesStatus(text, kind = '') {
    if (filesStatusEl) {
      filesStatusEl.textContent = text || '';
      filesStatusEl.className = 'modal-status' + (kind ? ` ${kind}` : '');
    }
  }

  async function loadFiles() {
    if (!filesListEl) return [];
    try {
      const r = await win.fetch('/ui-api/files', { method: 'GET', cache: 'no-store' });
      const data = await r.json().catch(() => null);
      if (!r.ok) {
        setFilesStatus(errorMessageFromPayload(data, r.status), 'error');
        return [];
      }
      const docsList = Array.isArray(data?.data) ? data.data : [];
      filesListEl.replaceChildren();
      const t = activeThread();
      if (!Array.isArray(t.attachedDocIds)) t.attachedDocIds = [];
      for (const docItem of docsList) {
        if (!docItem || !docItem.id) continue;
        const id = String(docItem.id);
        const li = doc.createElement('li');
        const selected = t.attachedDocIds.includes(id);
        li.className = 'file-item' + (selected ? ' selected' : '');
        const checkbox = doc.createElement('input');
        checkbox.type = 'checkbox';
        checkbox.className = 'doc-select';
        checkbox.checked = selected;
        checkbox.addEventListener('change', () => {
          const active = activeThread();
          if (!Array.isArray(active.attachedDocIds)) active.attachedDocIds = [];
          const pos = active.attachedDocIds.indexOf(id);
          if (checkbox.checked && pos === -1) active.attachedDocIds.push(id);
          if (!checkbox.checked && pos !== -1) active.attachedDocIds.splice(pos, 1);
          li.classList.toggle('selected', checkbox.checked);
          persistNow();
        });
        const label = doc.createElement('div');
        label.className = 'file-item-name';
        label.textContent = String(docItem.name || id);
        const meta = doc.createElement('div');
        meta.className = 'file-item-meta';
        meta.textContent = `${Number(docItem.chunk_count) || 0} chunks | ${Number(docItem.size_bytes) || 0} bytes`;
        const removeBtn = doc.createElement('button');
        removeBtn.type = 'button';
        removeBtn.className = 'doc-delete secondary-btn';
        removeBtn.textContent = 'Remove';
        removeBtn.addEventListener('click', async () => {
          try {
            const dr = await win.fetch(`/ui-api/files/${encodeURIComponent(id)}`, { method: 'DELETE' });
            if (!dr.ok) {
              const dd = await dr.json().catch(() => null);
              setFilesStatus(errorMessageFromPayload(dd, dr.status), 'error');
              return;
            }
            for (const th of threads) {
              if (Array.isArray(th.attachedDocIds)) th.attachedDocIds = th.attachedDocIds.filter((x) => x !== id);
            }
            persistNow();
            await loadFiles();
          } catch {
            setFilesStatus('Could not delete the document.', 'error');
          }
        });
        li.appendChild(checkbox);
        li.appendChild(label);
        li.appendChild(meta);
        li.appendChild(removeBtn);
        filesListEl.appendChild(li);
      }
      if (!docsList.length) setFilesStatus('No documents uploaded yet.');
      else setFilesStatus('');
      return docsList;
    } catch {
      setFilesStatus('Could not load documents from the server.', 'error');
      return [];
    }
  }

  function readFileText(file) {
    if (typeof file?.text === 'function') return file.text();
    const ReaderCtor = win.FileReader || globalThis.FileReader;
    if (typeof ReaderCtor !== 'function') return Promise.reject(new Error('FileReader unavailable'));
    return new Promise((resolve, reject) => {
      try {
        const reader = new ReaderCtor();
        reader.onload = () => resolve(String(reader.result || ''));
        reader.onerror = () => reject(new Error('read failed'));
        reader.readAsText(file);
      } catch (err) {
        reject(err);
      }
    });
  }

  filesBtn?.addEventListener('click', () => {
    setFilesStatus('Loading documents...', '');
    openModal(filesDialog);
    loadFiles();
  });
  filesCloseBtn?.addEventListener('click', () => closeModal(filesDialog));
  filesDialog?.addEventListener('click', (e) => {
    if (e.target === filesDialog) closeModal(filesDialog);
  });
  fileUploadBtn?.addEventListener('click', async () => {
    const file = fileUploadInput?.files?.[0];
    if (!file) {
      setFilesStatus('Choose a file to upload first.', 'error');
      return;
    }
    let text = '';
    try {
      text = String(await readFileText(file) ?? '');
    } catch {
      setFilesStatus('Could not read the selected file as text.', 'error');
      return;
    }
    if (Array.from(text).length > 200_000) {
      setFilesStatus('File is too large for upload (max 200,000 characters)', 'error');
      return;
    }
    if (!text.trim()) {
      setFilesStatus('File content is empty.', 'error');
      return;
    }
    setFilesStatus('Uploading document...', '');
    try {
      const r = await win.fetch('/ui-api/files', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify({ name: String(file.name || 'document.txt').slice(0, 120), content_text: text }),
      });
      const data = await r.json().catch(() => null);
      if (!r.ok) {
        setFilesStatus(errorMessageFromPayload(data, r.status), 'error');
        return;
      }
      const newId = data?.id || data?.data?.id;
      const t = activeThread();
      if (!Array.isArray(t.attachedDocIds)) t.attachedDocIds = [];
      if (newId && !t.attachedDocIds.includes(String(newId))) t.attachedDocIds.push(String(newId));
      t.ragEnabled = true;
      if (chatRagEnabledInput) chatRagEnabledInput.checked = true;
      if (fileUploadInput) fileUploadInput.value = '';
      persistNow();
      await loadFiles();
      setFilesStatus(`Uploaded ${file.name || 'document'}`, 'success');
    } catch {
      setFilesStatus('Could not reach the server to upload the document.', 'error');
    }
  });

  function showToastMessage(message, kind = 'info') {
    const host = doc?.body || doc?.documentElement;
    if (!host || typeof doc.createElement !== 'function') return null;
    let region = byId('toast-region') || doc.querySelector?.('#toast-region');
    if (!region) {
      region = doc.createElement('div');
      region.id = 'toast-region';
      region.setAttribute?.('id', 'toast-region');
      region.className = 'toast-region';
      region.setAttribute?.('aria-live', 'polite');
      host.appendChild(region);
    }
    while ((region.childNodes?.length || 0) >= 5) {
      const first = region.childNodes[0];
      try { first.remove?.(); } catch { /* ignore */ }
      if ((region.childNodes?.length || 0) >= 5) break;
    }
    const cleanKind = String(kind || 'info').toLowerCase().replace(/[^a-z0-9-]/g, '') || 'info';
    const toast = doc.createElement('div');
    toast.className = `toast toast-${cleanKind}`;
    toast.textContent = String(message ?? '');
    region.appendChild(toast);
    const timer = setTimeout(() => {
      try { toast.remove?.(); } catch { /* already removed */ }
    }, cleanKind === 'error' ? 6000 : 3500);
    timer?.unref?.();
    return toast;
  }

  const switchModelById = (modelId) => {
    const id = String(modelId ?? '').trim();
    if (!id || !modelSelect) return false;
    const options = Array.from(modelSelect.options || []);
    let hasOpt = options.some((o) => o.value === id);
    if (!hasOpt) {
      const inRegistry = lastModelObjects.some((m) => m?.id === id) || modelMetaMap.has(id);
      if (!inRegistry) return false;
      const opt = doc.createElement('option');
      opt.value = id;
      opt.textContent = id;
      modelSelect.appendChild(opt);
      hasOpt = true;
    }
    if (!hasOpt) return false;
    modelSelect.value = id;
    const t = activeThread();
    t.model = id;
    t.updatedAt = Date.now();
    persistNow();
    scheduleContextMeter();
    return true;
  };

  modelSelect?.addEventListener('change', () => {
    const t = activeThread();
    const nextModel = modelSelect.value || t.model;
    if (nextModel && t.model !== nextModel) {
      t.model = nextModel;
      t.updatedAt = Date.now();
      persistNow();
      scheduleContextMeter();
    }
  });

  const toggleIncognito = () => {
    const t = activeThread();
    const next = !(t.incognito === true);
    t.incognito = next;
    t.updatedAt = Date.now();
    if (next) clearDraftForThread(t.id);
    flushPersistNow();
    syncIncognitoButton();
    renderSidebar();
    showToastMessage(next ? 'Incognito on for this chat: not saved or synced' : 'Incognito off: chat will be saved normally', 'info');
    return next;
  };

  incognitoToggleBtn?.addEventListener('click', () => { toggleIncognito(); });
  byId('command-palette-btn')?.addEventListener('click', () => {
    const p3 = getPack3Hooks();
    if (typeof p3?.openCommandPalette === 'function') {
      try { p3.openCommandPalette(); } catch { /* ignore */ }
    } else {
      threadSearchInput?.focus?.();
      threadSearchInput?.select?.();
    }
  });

  const updateThreadById = (threadId, fn) => {
    const t = threads.find((item) => item.id === threadId);
    if (!t || typeof fn !== 'function') return null;
    fn(t);
    ensureBranches(t);
    syncActiveBranchSnapshot(t);
    t.updatedAt = Date.now();
    if (t.id === activeThreadId) {
      if (systemPromptInput) systemPromptInput.value = t.systemPrompt || '';
      loadThreadParamsToForm(t);
      if (!runController.isBusy()) renderActiveThread();
      else renderBranchBar();
    }
    renderSidebar();
    syncIncognitoButton();
    persistNow();
    scheduleContextMeter();
    return t;
  };

  const createBranchWithMessages = (name, messages, opts = {}) => {
    const o = opts && typeof opts === 'object' ? opts : {};
    const t = o.threadId ? threads.find((item) => item.id === o.threadId) : activeThread();
    if (!t) return null;
    ensureBranches(t);
    syncActiveBranchSnapshot(t);
    const cloned = cloneBranchMessages(messages);
    const branch = {
      id: nextBranchId(t),
      name: String(name || 'Branch').slice(0, 80) || 'Branch',
      createdAt: Date.now(),
      messages: cloned,
    };
    t.branches.push(branch);
    while (t.branches.length > 20) {
      const dropIdx = t.branches.findIndex((b) => b && b.id !== branch.id);
      if (dropIdx === -1) break;
      t.branches.splice(dropIdx, 1);
    }
    t.activeBranchId = branch.id;
    t.messages = cloned;
    syncActiveBranchSnapshot(t);
    t.updatedAt = Date.now();
    if (t.id === activeThreadId && !runController.isBusy()) renderActiveThread();
    else if (t.id === activeThreadId) renderBranchBar();
    renderSidebar();
    persistNow();
    scheduleContextMeter();
    return branch.id;
  };

  const applyServerThreads = (serverThreads) => {
    const list = Array.isArray(serverThreads) ? serverThreads : [];
    let applied = 0;
    let activeReplaced = false;
    for (const item of list) {
      if (!item || typeof item.id !== 'string' || !item.id || !Number.isFinite(Number(item.updatedAt))) continue;
      const idx = threads.findIndex((t) => t.id === item.id);
      if (idx !== -1 && threads[idx].incognito === true) continue;
      const localUpdated = idx !== -1 ? (Number(threads[idx].updatedAt) || 0) : -1;
      if (idx !== -1 && Number(item.updatedAt) <= localUpdated) continue;
      let cloned;
      try { cloned = JSON.parse(JSON.stringify(item)); } catch { continue; }
      const clean = sanitizeStoredThread(cloned, typeof cloned.model === 'string' ? cloned.model : defaultModel);
      if (!clean) continue;
      clean.params = initialThreadParams(clean, currentPrefs);
      ensureBranches(clean);
      if (idx !== -1) {
        threads[idx] = clean;
        if (clean.id === activeThreadId) activeReplaced = true;
      } else {
        threads.push(clean);
      }
      applied += 1;
    }
    syncApplying = true;
    try { saveThreadsToStorage(storage, threads, activeThreadId); } finally { syncApplying = false; }
    renderSidebar();
    if (activeReplaced && !runController.isBusy()) renderActiveThread();
    return applied;
  };

  const sendPromptProgrammatic = async (text, opts = {}) => {
    const promptText = String(text ?? '').trim();
    if (!promptText) return { ok: false, error: 'Empty prompt' };
    if (runController.isBusy()) return { ok: false, error: 'Busy' };
    const o = opts && typeof opts === 'object' ? opts : {};
    if (typeof o.threadId === 'string' && o.threadId && o.threadId !== activeThreadId) {
      if (!threads.some((t) => t.id === o.threadId)) return { ok: false, error: 'Thread not found' };
      switchThread(o.threadId);
    }
    const t = activeThread();
    if (typeof o.model === 'string' && o.model.trim()) switchModelById(o.model.trim());
    const existingAssistants = new Set(t.messages.filter((m) => m && m.role === 'assistant'));
    const extra = {
      forceClearComposer: true,
      skipRag: o.skipRag === true,
    };
    if (typeof o.systemContext === 'string' && o.systemContext.trim()) extra.systemContext = o.systemContext;
    if (o.extraBody && typeof o.extraBody === 'object' && !Array.isArray(o.extraBody)) extra.extraBody = o.extraBody;
    if (Array.isArray(o.sources) && o.sources.length) extra.sources = o.sources.slice(0, 16);
    if (typeof o.model === 'string' && o.model.trim()) extra.model = o.model.trim();
    if (o.responseFormat !== undefined) extra.responseFormat = o.responseFormat;

    const outcome = await submitPrompt(promptText, extra);
    if (outcome && outcome.started === false) {
      return { ok: false, error: outcome.reason === 'busy' ? 'Busy' : (outcome.message || 'Send failed') };
    }
    const am = t.messages.find((m) => m && m.role === 'assistant' && !existingAssistants.has(m))
      || t.messages.filter((m) => m && m.role === 'assistant').at(-1)
      || null;
    const ok = outcome?.kind === 'complete';
    const result = { ok, text: am?.content ?? '' };
    if (!ok) result.error = outcome?.message || (outcome?.kind === 'stopped' ? 'Stopped by user' : 'Generation did not complete');
    return result;
  };

  const insertIntoComposerText = (text, opts = {}) => {
    if (!input) return '';
    const str = String(text ?? '');
    const cur = String(input.value || '');
    if (opts?.replace) {
      input.value = str;
    } else {
      const start = Number(input.selectionStart);
      const end = Number(input.selectionEnd);
      if (Number.isInteger(start) && Number.isInteger(end) && start >= 0 && end >= start && end <= cur.length) {
        input.value = cur.slice(0, start) + str + cur.slice(end);
        const caret = start + str.length;
        try { input.setSelectionRange?.(caret, caret); } catch { /* selection optional */ }
        input.selectionStart = caret;
        input.selectionEnd = caret;
      } else {
        const sep = cur && !/\s$/.test(cur) && str ? ' ' : '';
        input.value = cur + sep + str;
      }
    }
    try {
      if (typeof input.dispatchEvent === 'function' && typeof Event === 'function') {
        input.dispatchEvent(new Event('input', { bubbles: true }));
      }
    } catch { /* dispatch optional in test DOM */ }
    updateContextMeter();
    scheduleContextMeter();
    input.focus?.();
    return input.value;
  };

  const coreApi = {
    getThreads: () => threads.slice(),
    getActiveThread: () => (threads.find((t) => t.id === activeThreadId) || null),
    getActiveThreadId: () => activeThreadId || null,
    getModels: () => {
      if (lastModelObjects.length) return lastModelObjects.map((m) => m.id);
      return Array.from(modelSelect?.options || []).map((o) => o.value).filter((v) => typeof v === 'string' && v);
    },
    getModelObjects: () => {
      if (lastModelObjects.length) return lastModelObjects.slice();
      return coreApi.getModels().map((id) => ({ id, context_window: DEFAULT_CONTEXT_WINDOW }));
    },
    getPrefs: () => ({ ...currentPrefs }),
    updatePrefs: (patch) => {
      const p = patch && typeof patch === 'object' && !Array.isArray(patch) ? patch : {};
      currentPrefs = saveUserPreferences(storage, { ...currentPrefs, ...p });
      applyPreferences(currentPrefs, true);
      fillPreferencesForm(currentPrefs);
      scheduleContextMeter();
      return { ...currentPrefs };
    },
    isStreaming: () => runController.isBusy(),
    isThreadStreaming: (threadId) => runController.isBusy() && runController.activeRun?.thread?.id === threadId,
    switchThread: (threadId) => switchThread(threadId),
    switchModel: (modelId) => switchModelById(modelId),
    createThread: (opts = {}) => createNewChat(opts),
    toggleIncognito,
    sendPrompt: (text, opts = {}) => sendPromptProgrammatic(text, opts),
    runCompletion: (opts = {}) => runCompletion(opts, modelSelect?.value || defaultModel),
    stopGeneration: () => runController.stopActive(),
    createBranchWithMessages,
    forkBranchWithMessages: createBranchWithMessages,
    updateActiveThread: (fn) => updateThreadById(activeThreadId, fn),
    updateThread: (threadId, fn) => updateThreadById(threadId, fn),
    applyServerThreads,
    insertIntoComposer: insertIntoComposerText,
    getComposerText: () => input?.value || '',
    applyParamPreset: (name) => {
      const key = String(name ?? '').trim().toLowerCase();
      if (!key) return false;
      const preset = allParamPresets().find((p) => p.id === name || String(p.name || '').toLowerCase() === key);
      if (!preset) return false;
      const t = activeThread();
      t.params = sanitizeChatParams({ ...t.params, ...preset.values });
      loadThreadParamsToForm(t);
      persistNow();
      scheduleContextMeter();
      setStatusLive(`Applied parameter preset: ${preset.name}`);
      return true;
    },
    getLocalLibraryData: () => ({
      prompts: JSON.parse(JSON.stringify(promptLibrary)),
      paramPresets: JSON.parse(JSON.stringify(allParamPresets())),
      preferences: { ...currentPrefs },
    }),
    applyLocalLibraryData: (data) => {
      if (!data || typeof data !== 'object' || Array.isArray(data)) return false;
      if (Array.isArray(data.prompts)) {
        promptLibrary = savePromptLibrary(storage, data.prompts);
        renderPromptsList();
      }
      if (Array.isArray(data.paramPresets)) {
        customParamPresets = saveCustomParamPresets(storage, data.paramPresets.filter((p) => p && p.builtin !== true));
        refreshParamPresetOptions();
      }
      if (data.preferences && typeof data.preferences === 'object' && !Array.isArray(data.preferences)) {
        currentPrefs = saveUserPreferences(storage, { ...currentPrefs, ...data.preferences });
        applyPreferences(currentPrefs, true);
        fillPreferencesForm(currentPrefs);
      }
      return true;
    },
    escapeHtml,
    renderMarkdownInto,
    buildApiMessages,
    STORAGE_KEY,
    DEFAULT_CONTEXT_WINDOW,
    showToast: (message, kind = 'info') => showToastMessage(message, kind),
    openDialog: (id) => {
      const dlg = (id && typeof id === 'object') ? id : byId(String(id || ''));
      if (!dlg) return false;
      openModal(dlg);
      return true;
    },
    closeDialog: (id) => {
      const dlg = (id && typeof id === 'object') ? id : byId(String(id || ''));
      if (!dlg) return false;
      closeModal(dlg);
      return true;
    },
  };


  const appliedRunsStorageKey = 'cowabunga:applied-run-ids:v1';
  const readAppliedRuns = () => {
    try {
      const raw = (win.localStorage || storage)?.getItem?.(appliedRunsStorageKey);
      const parsed = raw ? JSON.parse(raw) : {};
      return parsed && typeof parsed === 'object' && !Array.isArray(parsed) ? parsed : {};
    } catch { return {}; }
  };
  const markAppliedRun = (runId) => {
    try {
      const map = readAppliedRuns();
      map[runId] = Date.now();
      const entries = Object.entries(map).sort((a, b) => Number(b[1]) - Number(a[1])).slice(0, 200);
      (win.localStorage || storage)?.setItem?.(appliedRunsStorageKey, JSON.stringify(Object.fromEntries(entries)));
    } catch { /* ignore storage errors */ }
  };
  const hasAppliedRun = (runId) => Object.prototype.hasOwnProperty.call(readAppliedRuns(), runId);

  const runDetailContent = (data) => {
    const runObj = (data && typeof data === 'object' && data.run && typeof data.run === 'object') ? data.run : data;
    const resp = runObj?.response || data?.response;
    const content = resp?.choices?.[0]?.message?.content;
    return {
      runObj: runObj || {},
      content: typeof content === 'string' ? content : '',
      usage: resp?.usage && typeof resp.usage === 'object' ? resp.usage : null,
    };
  };

  const applyCompletedRunDetail = (runId, data, { toastOnApply = true } = {}) => {
    if (!isValidServerRunId(runId)) return false;
    if (hasAppliedRun(runId)) return false;
    const { runObj, content, usage } = runDetailContent(data);
    if (!content) return false;
    let thread = threads.find((t) => t && t.activeRunId === runId) || null;
    if (!thread && typeof runObj.threadId === 'string' && runObj.threadId) {
      thread = threads.find((t) => t && t.id === runObj.threadId) || null;
    }
    if (!thread) return false;
    if (runController.isBusy() && runController.activeRun?.serverRunId === runId) return false;
    if (Array.isArray(thread.messages) && thread.messages.some((m) => m && m.runId === runId)) {
      thread.activeRunId = null;
      markAppliedRun(runId);
      return false;
    }
    if (!Array.isArray(thread.messages)) thread.messages = [];
    const lastMsg = thread.messages[thread.messages.length - 1];
    if (thread.activeRunId !== runId && lastMsg && lastMsg.role !== 'user') return false;

    const modelName = typeof runObj.model === 'string' && runObj.model ? runObj.model : thread.model;
    const assistantMsg = {
      role: 'assistant',
      content,
      status: runObj.status === 'cancelled' ? 'stopped' : 'complete',
      model: modelName,
      runId,
    };
    if (usage) assistantMsg.usage = usage;
    thread.messages.push(assistantMsg);
    thread.activeRunId = null;
    thread.runLastSeq = 0;
    thread.updatedAt = Date.now();
    syncActiveBranchSnapshot(thread);
    markAppliedRun(runId);
    persistNow();
    try { renderSidebar(); } catch { /* ignore */ }
    if (thread.id === activeThreadId) {
      try { renderActiveThread(); } catch { /* ignore */ }
    }
    if (toastOnApply) {
      try { showToastMessage('Background run finished', 'success'); } catch { /* ignore */ }
    }
    return true;
  };

  const handlePack6FanoutEvent = (msg) => {
    if (!msg || typeof msg !== 'object') return;
    const data = msg.data && typeof msg.data === 'object' ? msg.data : {};
    if (msg.type === 'run_completed' && typeof data.runId === 'string') {
      refreshRunsIndicator().catch(() => {});
      const rid = data.runId;
      win.fetch(`/ui-api/runs/${encodeURIComponent(rid)}`, { method: 'GET', cache: 'no-store' })
        .then((r) => (r?.ok ? r.json() : null))
        .then((detail) => {
          if (detail) applyCompletedRunDetail(rid, detail, { toastOnApply: true });
        })
        .catch(() => {});
    } else if (msg.type === 'run_started') {
      refreshRunsIndicator().catch(() => {});
    }
  };

  let runsIndicatorEl = null;
  let runsPanelEl = null;
  let runsPanelOpen = false;
  let knownActiveRuns = 0;

  const renderRunsPanelItems = (items) => {
    if (!runsPanelEl) return;
    while (runsPanelEl.firstChild) runsPanelEl.removeChild(runsPanelEl.firstChild);
    const headerEl = doc.createElement('div');
    headerEl.className = 'runs-panel-header';
    headerEl.textContent = 'Runs';
    runsPanelEl.appendChild(headerEl);
    const list = doc.createElement('ul');
    list.className = 'runs-panel-list';
    if (!items.length) {
      const empty = doc.createElement('div');
      empty.className = 'runs-panel-empty';
      empty.textContent = 'No runs yet';
      list.appendChild(empty);
    }
    for (const item of items.slice(0, 20)) {
      const li = doc.createElement('li');
      li.className = 'runs-panel-item';
      const row = doc.createElement('div');
      row.className = 'runs-panel-item-row';
      const modelSpan = doc.createElement('span');
      modelSpan.className = 'runs-panel-model';
      modelSpan.textContent = String(item.model || item.runId || 'model');
      const statusSpan = doc.createElement('span');
      statusSpan.className = 'runs-panel-status';
      statusSpan.textContent = String(item.status || '');
      row.appendChild(modelSpan);
      row.appendChild(statusSpan);
      li.appendChild(row);
      const btn = doc.createElement('button');
      btn.type = 'button';
      btn.className = 'runs-panel-open';
      btn.textContent = 'Open';
      btn.addEventListener('click', () => {
        const target = threads.find((t) => t.activeRunId === item.runId || (item.threadId && t.id === item.threadId));
        if (target) switchThread(target.id);
        runsPanelOpen = false;
        runsPanelEl.classList.add('hidden');
      });
      li.appendChild(btn);
      list.appendChild(li);
    }
    runsPanelEl.appendChild(list);
  };

  async function refreshRunsIndicator() {
    if (!runsIndicatorEl) return [];
    let items = [];
    try {
      const r = await win.fetch('/ui-api/runs', { method: 'GET', cache: 'no-store' });
      if (!r?.ok) return items;
      const data = await r.json().catch(() => null);
      items = Array.isArray(data?.data) ? data.data : (Array.isArray(data?.runs) ? data.runs : []);
    } catch {
      return items;
    }
    const running = items.filter((it) => it && it.status === 'running');
    knownActiveRuns = running.length;
    if (knownActiveRuns > 0) {
      runsIndicatorEl.hidden = false;
      runsIndicatorEl.classList.remove('hidden');
      runsIndicatorEl.style.display = 'inline-flex';
      const label = `${knownActiveRuns} run${knownActiveRuns === 1 ? '' : 's'} active`;
      runsIndicatorEl.textContent = label;
      runsIndicatorEl.setAttribute('aria-label', label);
    } else {
      runsIndicatorEl.hidden = true;
      runsIndicatorEl.classList.add('hidden');
      runsIndicatorEl.style.display = 'none';
      runsIndicatorEl.textContent = '';
    }
    if (runsPanelOpen) renderRunsPanelItems(items);
    return items;
  }

  try {
    const topbarControls = doc.querySelector?.('.topbar .controls') || doc.querySelector?.('.topbar');
    if (topbarControls && typeof doc.createElement === 'function') {
      runsIndicatorEl = doc.createElement('button');
      runsIndicatorEl.type = 'button';
      runsIndicatorEl.id = 'runs-indicator';
      runsIndicatorEl.className = 'hidden';
      runsIndicatorEl.hidden = true;
      runsIndicatorEl.style.display = 'none';
      runsIndicatorEl.setAttribute('aria-label', 'Active runs');
      topbarControls.insertBefore ? topbarControls.insertBefore(runsIndicatorEl, topbarControls.firstChild || null) : topbarControls.appendChild(runsIndicatorEl);

      runsPanelEl = doc.createElement('div');
      runsPanelEl.id = 'runs-panel';
      runsPanelEl.className = 'runs-panel hidden';
      doc.body?.appendChild?.(runsPanelEl) || topbarControls.appendChild(runsPanelEl);

      runsIndicatorEl.addEventListener('click', () => {
        runsPanelOpen = !runsPanelOpen;
        if (runsPanelOpen) {
          runsPanelEl.classList.remove('hidden');
          refreshRunsIndicator().catch(() => {});
        } else {
          runsPanelEl.classList.add('hidden');
        }
      });
      refreshRunsIndicator().catch(() => {});
      const interval = setInterval(() => {
        if (knownActiveRuns > 0) refreshRunsIndicator().catch(() => {});
      }, 10000);
      interval?.unref?.();

      if (typeof win.EventSource === 'function') {
        try {
          const es = new win.EventSource('/ui-api/events');
          es.onmessage = (ev) => {
            try { handlePack6FanoutEvent(JSON.parse(ev.data)); } catch { /* ignore bad frame */ }
          };
          es.onerror = () => {};
        } catch { /* events source optional */ }
      }
    }
  } catch { /* runs indicator must never break app init */ }

  try {
    const candidates = threads
      .filter((t) => t && t.incognito !== true && isValidServerRunId(t.activeRunId))
      .slice(0, 5);
    for (const thread of candidates) {
      const rid = thread.activeRunId;
      win.fetch(`/ui-api/runs/${encodeURIComponent(rid)}`, { method: 'GET', cache: 'no-store' })
        .then(async (r) => (r?.ok ? r.json() : null))
        .then((detail) => {
          if (!detail) return;
          const { runObj } = runDetailContent(detail);
          if (runObj.status === 'completed') {
            applyCompletedRunDetail(rid, detail, { toastOnApply: false });
            return;
          }
          if (runObj.status !== 'running' || thread.id !== activeThreadId || runController.isBusy()) return;
          if (runController.isBusy()) return;
          const streamState = createStreamState();
          win.fetch(buildRunResumeUrl(rid, 0), {
            method: 'GET',
            headers: { Accept: 'text/event-stream' },
          }).then(async (resp) => {
            if (!resp?.ok || !resp.body) return;
            await consumeRunSseReader(resp.body.getReader(), streamState, {});
            if (streamState.content) {
              const msg = { role: 'assistant', content: streamState.content, status: 'complete', model: runObj.model || thread.model, runId: rid };
              thread.messages.push(msg);
              syncActiveBranchSnapshot(thread);
              markAppliedRun(rid);
            }
            thread.activeRunId = null;
            persistNow();
            if (thread.id === activeThreadId) renderActiveThread();
            renderSidebar();
          }).catch(() => {});
        })
        .catch(() => {});
    }
  } catch { /* reattach best effort */ }

  coreApi.pack6RunsPure = Pack6RunsPure;
  coreApi.refreshRunsIndicator = () => refreshRunsIndicator();
  coreApi.handlePack6RunEvent = (msg) => handlePack6FanoutEvent(msg);
  coreApi.applyCompletedRunDetail = (runId, detail) => applyCompletedRunDetail(runId, detail, { toastOnApply: true });

  applyPreferences(currentPrefs, true);
  setBusyUI(false);
  refreshParamPresetOptions();
  renderImagePreviews();
  renderSidebar();
  renderActiveThread();
  if (input) input.value = draftForThread(activeThreadId);
  syncSidebarToggle();
  loadModels();
  if (currentPrefs.syncChats === true && preferencesDialog) syncChatsNow().catch(() => {});

  try { globalThis.CowabungaCore = coreApi; } catch { /* ignore */ }
  try { win.CowabungaCore = coreApi; } catch { /* ignore */ }
  if (typeof window !== 'undefined') {
    try { window.CowabungaCore = coreApi; } catch { /* ignore */ }
  }

  return { runController, threads, activeThreadId, syncChatsNow, core: coreApi };
}

if (typeof document !== 'undefined') {
  initBrowserApp(document, window);
}
