const FORBIDDEN_BACKUP_KEYS = new Set(['__proto__', 'constructor', 'prototype']);
const BACKUP_KV_KINDS = new Set([
  'persona', 'routing_rule', 'collection', 'schedule', 'mcp_server',
  'openapi_tool', 'feedback', 'eval_suite', 'eval_run',
]);

function isPlainObject(v) {
  return v !== null && typeof v === 'object' && !Array.isArray(v);
}

function contentText(content) {
  if (typeof content === 'string') return content;
  if (content == null) return '';
  if (Array.isArray(content)) {
    return content.map((p) => {
      if (typeof p === 'string') return p;
      if (p && typeof p === 'object' && typeof p.text === 'string') return p.text;
      return '';
    }).filter(Boolean).join('\n');
  }
  if (typeof content === 'number' || typeof content === 'boolean') return String(content);
  try { return JSON.stringify(content); } catch { return ''; }
}

function canonicalJson(v) {
  if (v === null || typeof v !== 'object') {
    try { return JSON.stringify(v) ?? 'undefined'; } catch { return 'undefined'; }
  }
  if (Array.isArray(v)) return '[' + v.map(canonicalJson).join(',') + ']';
  const keys = Object.keys(v).sort();
  return '{' + keys.map((k) => JSON.stringify(k) + ':' + canonicalJson(v[k])).join(',') + '}';
}

function deepEqual(a, b) {
  if (a === b) return true;
  if (typeof a !== typeof b || a === null || b === null) return false;
  if (typeof a !== 'object') return false;
  return canonicalJson(a) === canonicalJson(b);
}

function htmlEscape(s) {
  return String(s == null ? '' : s).replace(/[&<>"']/g, (ch) => ({
    '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;',
  })[ch]);
}

export function extractTemplateVars(text) {
  const s = String(text == null ? '' : text);
  const re = /\{\{\s*([A-Za-z0-9_ -]{1,40}?)\s*\}\}/g;
  const out = [];
  const seen = new Set();
  let m;
  while ((m = re.exec(s)) !== null) {
    const name = m[1].trim();
    if (!name || name === 'input' || seen.has(name)) continue;
    if (!/^[A-Za-z0-9_ -]{1,40}$/.test(name)) continue;
    seen.add(name);
    out.push(name);
  }
  return out;
}

export function fillTemplateVars(template, values) {
  const s = String(template == null ? '' : template);
  return s.replace(/\{\{\s*([A-Za-z0-9_ -]{1,40}?)\s*\}\}/g, (m, rawName) => {
    const name = rawName.trim();
    if (!name || !values || typeof values !== 'object') return '';
    return String(values[name] ?? '');
  });
}

export function estimateTokens(text) {
  const s = text == null ? '' : String(text);
  return s.length ? Math.max(0, Math.ceil(s.length / 4)) : 0;
}

export function contextBreakdown(opts = {}) {
  const o = opts && typeof opts === 'object' ? opts : {};
  const limitNum = Number(o.contextWindow);
  const limit = Number.isFinite(limitNum) && limitNum > 0 ? Math.floor(limitNum) : 262144;
  const system = estimateTokens(o.systemPrompt);
  let history = 0;
  const msgs = Array.isArray(o.messages) ? o.messages : [];
  for (const m of msgs) {
    if (!m || typeof m !== 'object') continue;
    let extra = '';
    if (m.tool_calls) {
      try { extra += JSON.stringify(m.tool_calls); } catch {}
    }
    if (m.tool_call_id) extra += String(m.tool_call_id);
    history += estimateTokens(contentText(m.content) + (m.reasoning ? String(m.reasoning) : '') + extra);
  }
  const rag = estimateTokens(o.ragText == null ? '' : contentText(o.ragText));
  let toolsJson = '[]';
  try { toolsJson = JSON.stringify(o.tools || []); } catch { toolsJson = '[]'; }
  const tools = estimateTokens(toolsJson);
  const mt = Number(o.maxTokens);
  const wantedReserve = Number.isFinite(mt) && mt > 0 ? Math.floor(mt) : 4096;
  const outputReserve = Math.max(0, Math.min(wantedReserve, Math.floor(limit * 0.5)));
  const total = system + history + rag + tools;
  const percent = limit > 0 ? Math.min(100, Math.round(((total + outputReserve) / limit) * 1000) / 10) : 100;
  const overBudget = total + outputReserve > limit;
  return {
    system,
    history,
    rag,
    tools,
    attachments: 0,
    outputReserve,
    total,
    limit,
    percent,
    warning: percent >= 80 || overBudget,
    overBudget,
  };
}

export function validateJsonSchema(value, schema) {
  const errors = [];
  const pushErr = (msg) => { if (errors.length < 50) errors.push(msg); };

  const resolvePointer = (root, ref) => {
    if (typeof ref !== 'string' || !ref.startsWith('#/')) return undefined;
    const parts = ref.slice(2).split('/').map((p) => p.replace(/~1/g, '/').replace(/~0/g, '~'));
    let cur = root;
    for (const p of parts) {
      if (cur === null || typeof cur !== 'object') return undefined;
      if (!Object.prototype.hasOwnProperty.call(cur, p)) return undefined;
      cur = cur[p];
    }
    return cur;
  };

  const typeMatches = (v, t) => {
    switch (t) {
      case 'object': return v !== null && typeof v === 'object' && !Array.isArray(v);
      case 'array': return Array.isArray(v);
      case 'string': return typeof v === 'string';
      case 'number': return typeof v === 'number' && Number.isFinite(v);
      case 'integer': return Number.isInteger(v);
      case 'boolean': return typeof v === 'boolean';
      case 'null': return v === null;
      default: return true;
    }
  };

  const run = (v, sch, root, path, depth, refDepth) => {
    if (errors.length >= 50 || depth > 64) return;
    if (typeof sch === 'boolean') {
      if (!sch) pushErr(path + ': value not allowed by schema');
      return;
    }
    if (!isPlainObject(sch)) return;

    try {
      if (typeof sch.$ref === 'string') {
        if (refDepth >= 32) return;
        const target = resolvePointer(root, sch.$ref);
        if (target !== undefined) run(v, target, root, path, depth + 1, refDepth + 1);
        return;
      }

      if (sch.type !== undefined) {
        const types = Array.isArray(sch.type) ? sch.type.filter((t) => typeof t === 'string') : (typeof sch.type === 'string' ? [sch.type] : []);
        if (types.length && !types.some((t) => typeMatches(v, t))) {
          pushErr(path + ': expected type ' + types.join(' or '));
          return;
        }
      }

      if (Array.isArray(sch.enum)) {
        if (!sch.enum.some((item) => deepEqual(item, v))) pushErr(path + ': value not in enum');
      }
      if (Object.prototype.hasOwnProperty.call(sch, 'const')) {
        if (!deepEqual(sch.const, v)) pushErr(path + ': value does not match const');
      }

      if (typeof v === 'number' && Number.isFinite(v)) {
        if (typeof sch.minimum === 'number' && v < sch.minimum) pushErr(path + ': must be >= ' + sch.minimum);
        if (typeof sch.maximum === 'number' && v > sch.maximum) pushErr(path + ': must be <= ' + sch.maximum);
        if (typeof sch.exclusiveMinimum === 'number' && v <= sch.exclusiveMinimum) pushErr(path + ': must be > ' + sch.exclusiveMinimum);
        if (typeof sch.exclusiveMaximum === 'number' && v >= sch.exclusiveMaximum) pushErr(path + ': must be < ' + sch.exclusiveMaximum);
      }

      if (typeof v === 'string') {
        const len = [...v].length;
        if (typeof sch.minLength === 'number' && len < sch.minLength) pushErr(path + ': string shorter than minLength ' + sch.minLength);
        if (typeof sch.maxLength === 'number' && len > sch.maxLength) pushErr(path + ': string longer than maxLength ' + sch.maxLength);
        if (typeof sch.pattern === 'string') {
          try {
            const re = new RegExp(sch.pattern);
            if (!re.test(v)) pushErr(path + ': string does not match pattern ' + sch.pattern.slice(0, 60));
          } catch {}
        }
      }

      if (Array.isArray(v)) {
        if (typeof sch.minItems === 'number' && v.length < sch.minItems) pushErr(path + ': fewer than minItems ' + sch.minItems);
        if (typeof sch.maxItems === 'number' && v.length > sch.maxItems) pushErr(path + ': more than maxItems ' + sch.maxItems);
        if (sch.uniqueItems === true) {
          const seen = new Set();
          let dup = false;
          for (const item of v) {
            const k = canonicalJson(item);
            if (seen.has(k)) { dup = true; break; }
            seen.add(k);
          }
          if (dup) pushErr(path + ': items must be unique');
        }
        if (Array.isArray(sch.items)) {
          for (let i = 0; i < v.length && i < sch.items.length; i += 1) run(v[i], sch.items[i], root, path + '[' + i + ']', depth + 1, refDepth);
          if (sch.additionalItems === false && v.length > sch.items.length) pushErr(path + ': additional tuple items not allowed');
        } else if (sch.items !== undefined) {
          for (let i = 0; i < v.length; i += 1) run(v[i], sch.items, root, path + '[' + i + ']', depth + 1, refDepth);
        }
      }

      if (v !== null && typeof v === 'object' && !Array.isArray(v)) {
        if (Array.isArray(sch.required)) {
          for (const reqKey of sch.required.slice(0, 100)) {
            if (typeof reqKey === 'string' && !Object.prototype.hasOwnProperty.call(v, reqKey)) {
              pushErr(path + '.' + reqKey + ': required property missing');
            }
          }
        }
        const props = isPlainObject(sch.properties) ? sch.properties : {};
        for (const key of Object.keys(props).slice(0, 200)) {
          if (Object.prototype.hasOwnProperty.call(v, key)) run(v[key], props[key], root, path + '.' + key, depth + 1, refDepth);
        }
        if (sch.additionalProperties === false || isPlainObject(sch.additionalProperties) || typeof sch.additionalProperties === 'boolean') {
          for (const key of Object.keys(v)) {
            if (Object.prototype.hasOwnProperty.call(props, key)) continue;
            if (sch.additionalProperties === false) pushErr(path + '.' + key + ': additional property not allowed');
            else run(v[key], sch.additionalProperties, root, path + '.' + key, depth + 1, refDepth);
          }
        }
      }

      if (Array.isArray(sch.allOf)) {
        for (const sub of sch.allOf.slice(0, 50)) {
          const saved = errors.splice(0, errors.length);
          run(v, sub, root, path, depth + 1, refDepth);
          const subOk = errors.length === 0;
          errors.splice(0, errors.length, ...saved);
          if (!subOk) pushErr(path + ': failed allOf schema');
        }
      }
      if (Array.isArray(sch.anyOf)) {
        let ok = false;
        for (const sub of sch.anyOf.slice(0, 50)) {
          const saved = errors.splice(0, errors.length);
          run(v, sub, root, path, depth + 1, refDepth);
          const subFailed = errors.length > 0;
          errors.splice(0, errors.length, ...saved);
          if (!subFailed) { ok = true; break; }
        }
        if (!ok) pushErr(path + ': did not match anyOf');
      }
      if (Array.isArray(sch.oneOf)) {
        let count = 0;
        for (const sub of sch.oneOf.slice(0, 50)) {
          const saved = errors.splice(0, errors.length);
          run(v, sub, root, path, depth + 1, refDepth);
          const subOk = errors.length === 0;
          errors.splice(0, errors.length, ...saved);
          if (subOk) count += 1;
        }
        if (count !== 1) pushErr(path + ': must match exactly one schema in oneOf (matched ' + count + ')');
      }
      if (sch.not !== undefined && (isPlainObject(sch.not) || typeof sch.not === 'boolean')) {
        const saved = errors.splice(0, errors.length);
        run(v, sch.not, root, path, depth + 1, refDepth);
        const notOk = errors.length === 0;
        errors.splice(0, errors.length, ...saved);
        if (notOk) pushErr(path + ': must not match schema in not');
      }
    } catch (e) {
      pushErr(path + ': schema evaluation error');
    }
  };

  try {
    run(value, schema, schema, '$', 0, 0);
  } catch {
    errors.push('$: schema validation failed');
  }
  const out = errors.slice(0, 20);
  return { valid: out.length === 0, errors: out };
}

function extractBalancedJson(raw) {
  const tryParse = (s) => {
    try { return { found: true, value: JSON.parse(s) }; } catch { return { found: false }; }
  };
  const direct = tryParse(raw);
  if (direct.found) return direct;
  const fenceMatch = raw.match(/```(?:json|JSON)?\s*\n?([\s\S]*?)\n?\s*```/);
  if (fenceMatch) {
    const inner = tryParse(fenceMatch[1].trim());
    if (inner.found) return inner;
  }
  let starts = 0;
  for (let i = 0; i < raw.length && starts < 100; i += 1) {
    const ch = raw[i];
    if (ch !== '{' && ch !== '[') continue;
    starts += 1;
    const stack = [];
    let inStr = false;
    let esc = false;
    for (let j = i; j < raw.length && j - i <= 4000000; j += 1) {
      const c = raw[j];
      if (inStr) {
        if (esc) esc = false;
        else if (c === '\\') esc = true;
        else if (c === '"') inStr = false;
        continue;
      }
      if (c === '"') { inStr = true; continue; }
      if (c === '{') stack.push('}');
      else if (c === '[') stack.push(']');
      else if (c === '}' || c === ']') {
        if (!stack.length || stack[stack.length - 1] !== c) break;
        stack.pop();
        if (!stack.length) {
          const cand = raw.slice(i, j + 1);
          const parsed = tryParse(cand);
          if (parsed.found) return parsed;
          break;
        }
      }
    }
  }
  return { found: false };
}

export function parseJsonWithSchema(text, schema) {
  const raw = String(text == null ? '' : text).trim();
  if (!raw) return { ok: false, value: undefined, errors: [], parseError: 'Empty input: no JSON value found' };
  const extracted = extractBalancedJson(raw);
  if (!extracted.found) {
    return { ok: false, value: undefined, errors: [], parseError: 'Could not parse JSON from response' };
  }
  const value = extracted.value;
  if (schema !== null && schema !== undefined && (isPlainObject(schema) || typeof schema === 'boolean')) {
    const res = validateJsonSchema(value, schema);
    return { ok: res.valid, value, errors: res.errors };
  }
  return { ok: true, value, errors: [] };
}

export function cosineSimilarity(a, b) {
  if (!Array.isArray(a) && !(ArrayBuffer.isView(a))) return 0;
  if (!Array.isArray(b) && !(ArrayBuffer.isView(b))) return 0;
  if (!a.length || a.length !== b.length) return 0;
  let dot = 0, na = 0, nb = 0;
  for (let i = 0; i < a.length; i += 1) {
    const x = Number(a[i]) || 0;
    const y = Number(b[i]) || 0;
    dot += x * y;
    na += x * x;
    nb += y * y;
  }
  if (na <= 0 || nb <= 0) return 0;
  const sim = dot / (Math.sqrt(na) * Math.sqrt(nb));
  return Number.isFinite(sim) ? sim : 0;
}

export function mergeRrf(listA, listB, keyFn, k = 60) {
  const kk = Number.isFinite(Number(k)) && Number(k) > 0 ? Number(k) : 60;
  const keyOf = typeof keyFn === 'function' ? keyFn : (x) => (x && x.id !== undefined ? x.id : x);
  const map = new Map();
  const consume = (list, rankField) => {
    if (!Array.isArray(list)) return;
    for (let i = 0; i < list.length; i += 1) {
      const item = list[i];
      let key;
      try { key = keyOf(item, i); } catch { key = i; }
      const mapKey = typeof key === 'string' || typeof key === 'number' ? key : JSON.stringify(key);
      let entry = map.get(mapKey);
      if (!entry) {
        entry = { key, item, score: 0, rankA: null, rankB: null };
        map.set(mapKey, entry);
      }
      if (rankField === 'rankA') {
        entry.rankA = i + 1;
        entry.score += 1 / (kk + i + 1);
      } else {
        entry.rankB = i + 1;
        entry.score += 1 / (kk + i + 1);
      }
    }
  };
  consume(listA, 'rankA');
  consume(listB, 'rankB');
  return Array.from(map.values()).sort((x, y) => y.score - x.score);
}

function parseCronField(field, min, max, isDow) {
  if (typeof field !== 'string' || !field || field.includes(' ')) return null;
  const values = new Set();
  const parts = field.split(',');
  if (parts.some((p) => !p)) return null;
  for (const part of parts) {
    const bits = part.split('/');
    if (bits.length > 2) return null;
    let step = 1;
    if (bits.length === 2) {
      if (!/^\d+$/.test(bits[1])) return null;
      step = Number(bits[1]);
      if (!Number.isInteger(step) || step <= 0) return null;
    }
    const base = bits[0];
    let lo = min, hi = max;
    if (base === '*') {
      lo = min; hi = max;
    } else if (base.includes('-')) {
      const ends = base.split('-');
      if (ends.length !== 2 || !/^\d+$/.test(ends[0]) || !/^\d+$/.test(ends[1])) return null;
      lo = Number(ends[0]); hi = Number(ends[1]);
      if (lo < min || hi > max || lo > hi) return null;
    } else {
      if (!/^\d+$/.test(base)) return null;
      lo = Number(base); hi = bits.length === 2 ? max : lo;
      if (lo < min || lo > max) return null;
    }
    for (let v = lo; v <= hi; v += step) values.add(isDow && v === 7 ? 0 : v);
  }
  return values.size ? values : null;
}

export function parseCron(expr) {
  if (typeof expr !== 'string') return null;
  const fields = expr.trim().split(/\s+/);
  if (fields.length !== 5 || fields.some((f) => !f)) return null;
  const minute = parseCronField(fields[0], 0, 59, false);
  const hour = parseCronField(fields[1], 0, 23, false);
  const dom = parseCronField(fields[2], 1, 31, false);
  const month = parseCronField(fields[3], 1, 12, false);
  const dow = parseCronField(fields[4], 0, 7, true);
  if (!minute || !hour || !dom || !month || !dow) return null;
  return {
    minute,
    hour,
    dom,
    month,
    dow,
    domStar: fields[2].startsWith('*'),
    dowStar: fields[4].startsWith('*'),
  };
}

function cronDayMatches(p, date) {
  if (!p.month.has(date.getUTCMonth() + 1)) return false;
  const domOk = p.dom.has(date.getUTCDate());
  const dowOk = p.dow.has(date.getUTCDay());
  if (!p.domStar && !p.dowStar) return domOk || dowOk;
  return domOk && dowOk;
}

export function matchesCron(parsedOrStr, date) {
  try {
    const p = typeof parsedOrStr === 'string' ? parseCron(parsedOrStr) : parsedOrStr;
    if (!p || !(p.minute instanceof Set) || !(p.hour instanceof Set) || !(p.dom instanceof Set) || !(p.month instanceof Set) || !(p.dow instanceof Set)) return false;
    const d = date instanceof Date ? date : new Date(date);
    if (Number.isNaN(d.getTime())) return false;
    if (!p.minute.has(d.getUTCMinutes()) || !p.hour.has(d.getUTCHours())) return false;
    return cronDayMatches(p, d);
  } catch {
    return false;
  }
}

export function nextCronRun(expr, afterMs) {
  const p = typeof expr === 'string' ? parseCron(expr) : expr;
  if (!p || !(p.minute instanceof Set)) return null;
  const base = Number(afterMs);
  if (!Number.isFinite(base)) return null;
  let t = Math.floor(base / 60000) * 60000 + 60000;
  const limit = t + 366 * 86400000;
  while (t <= limit) {
    const d = new Date(t);
    if (!cronDayMatches(p, d)) {
      t = Math.floor(t / 86400000) * 86400000 + 86400000;
      continue;
    }
    if (p.hour.has(d.getUTCHours()) && p.minute.has(d.getUTCMinutes())) return t;
    t += 60000;
  }
  return null;
}

export function fuzzyScore(query, text) {
  const q = String(query == null ? '' : query).toLowerCase();
  const t = String(text == null ? '' : text).toLowerCase();
  if (!q) return 0;
  if (!t) return -1;
  const idx = t.indexOf(q);
  if (idx !== -1) {
    const wordBoundary = idx === 0 || !/[a-z0-9]/.test(t[idx - 1]);
    let score = 100 - Math.min(idx, 60) + (wordBoundary ? 15 : 0) + (t === q ? 20 : 0);
    return Math.max(50, score);
  }
  let qi = 0;
  let first = -1;
  let last = -1;
  let prevMatch = -2;
  let consec = 0;
  for (let ti = 0; ti < t.length && qi < q.length; ti += 1) {
    if (t[ti] === q[qi]) {
      if (first === -1) first = ti;
      last = ti;
      if (ti === prevMatch + 1) consec += 1;
      prevMatch = ti;
      qi += 1;
    }
  }
  if (qi < q.length) return -1;
  const spread = last - first + 1 - q.length;
  const raw = 10 + consec * 3 - spread * 2 - Math.min(first, 20);
  return Math.max(1, Math.min(49, Math.round(raw)));
}

export function fuzzyFilter(query, items, getText) {
  const arr = Array.isArray(items) ? items : [];
  const q = String(query == null ? '' : query);
  if (!q.trim()) return arr.slice();
  const scored = [];
  for (let i = 0; i < arr.length; i += 1) {
    const item = arr[i];
    let text = '';
    try { text = typeof getText === 'function' ? getText(item) : (item != null ? String(item.label ?? item) : ''); } catch { text = ''; }
    const score = fuzzyScore(q, text);
    if (score >= 0) scored.push({ item, score, index: i });
  }
  scored.sort((a, b) => b.score - a.score || a.index - b.index);
  return scored.map((s) => s.item);
}

export function redactPii(text) {
  let s = String(text == null ? '' : text);
  let count = 0;
  s = s.replace(/\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Za-z]{2,}\b/g, () => { count += 1; return '[EMAIL]'; });
  s = s.replace(/\b\d{3}-\d{2}-\d{4}\b/g, () => { count += 1; return '[SSN]'; });
  s = s.replace(/(?<!\d)(?:\+?1[-.\s]?)?\(?\d{3}\)?[-.\s]\d{3}[-.\s]\d{4}(?!\d)/g, () => { count += 1; return '[PHONE]'; });
  return { text: s, count };
}

function tokenizeWords(text) {
  return String(text || '').toLowerCase().match(/[a-z0-9]+/g) || [];
}

function tokenF1(a, b) {
  const ta = tokenizeWords(a);
  const tb = tokenizeWords(b);
  if (!ta.length || !tb.length) return 0;
  const countsB = new Map();
  for (const w of tb) countsB.set(w, (countsB.get(w) || 0) + 1);
  let overlap = 0;
  for (const w of ta) {
    const c = countsB.get(w) || 0;
    if (c > 0) { overlap += 1; countsB.set(w, c - 1); }
  }
  const p = overlap / ta.length;
  const r = overlap / tb.length;
  return p + r > 0 ? (2 * p * r) / (p + r) : 0;
}

export function scoreEvalAnswer(answer, criteria) {
  const ans = answer == null ? '' : String(answer);
  const lower = ans.toLowerCase();
  const c = isPlainObject(criteria) ? criteria : {};
  const listOfStrings = (v) => {
    const arr = Array.isArray(v) ? v : (typeof v === 'string' && v.trim() ? [v] : []);
    return arr.map((x) => String(x)).filter((x) => x.trim().length > 0);
  };
  const mustInclude = listOfStrings(c.mustInclude);
  const mustExclude = listOfStrings(c.mustExclude);
  const keywords = listOfStrings(c.keywords);
  const reference = typeof c.reference === 'string' && c.reference.trim() ? c.reference : '';
  const details = [];

  if (!mustInclude.length && !mustExclude.length && !keywords.length && !reference) {
    const nonEmpty = ans.trim().length > 0;
    return {
      score: nonEmpty ? 1 : 0,
      passed: nonEmpty,
      details: [nonEmpty ? 'Non-empty answer (no criteria supplied)' : 'Empty answer with no criteria supplied'],
    };
  }

  let weightedSum = 0;
  let weightTotal = 0;
  let missingRequired = false;

  if (mustInclude.length) {
    const missing = mustInclude.filter((s) => !lower.includes(s.toLowerCase()));
    const coverage = (mustInclude.length - missing.length) / mustInclude.length;
    weightedSum += 2 * coverage;
    weightTotal += 2;
    if (missing.length) {
      missingRequired = true;
      details.push('Missing required phrases: ' + missing.join(', '));
    } else details.push('All mustInclude phrases found');
  }

  if (keywords.length) {
    const missing = keywords.filter((s) => !lower.includes(s.toLowerCase()));
    const coverage = (keywords.length - missing.length) / keywords.length;
    weightedSum += coverage;
    weightTotal += 1;
    details.push('Keyword coverage ' + Math.round(coverage * 100) + '%');
  }

  let f1 = 0;
  if (reference) {
    f1 = tokenF1(ans, reference);
    weightedSum += 2 * f1;
    weightTotal += 2;
    details.push('Reference F1 ' + Math.round(f1 * 100) / 100);
  }

  let violations = 0;
  for (const bad of mustExclude) {
    if (lower.includes(bad.toLowerCase())) {
      violations += 1;
      details.push('Forbidden phrase found: ' + bad);
    }
  }

  let score = weightTotal > 0 ? weightedSum / weightTotal : 1;
  score = Math.max(0, Math.min(1, score - violations * 0.25));
  score = Math.round(score * 1000) / 1000;
  const refOk = !reference || f1 >= 0.5;
  const passed = !missingRequired && violations === 0 && refOk && score >= 0.6;
  if (reference && f1 < 0.5) details.push('Reference F1 below 0.5 pass threshold');
  if (score < 0.6) details.push('Score below 0.6 pass threshold');
  return { score, passed, details };
}

function branchesOf(thread) {
  const t = isPlainObject(thread) ? thread : {};
  if (Array.isArray(t.branches) && t.branches.length) {
    return t.branches.map((b, i) => {
      const branch = isPlainObject(b) ? b : {};
      const isActive = branch.id && branch.id === t.activeBranchId;
      const messages = isActive && Array.isArray(t.messages) ? t.messages : (Array.isArray(branch.messages) ? branch.messages : []);
      return { name: String(branch.name || 'Branch ' + (i + 1)), messages };
    });
  }
  return [{ name: 'Main', messages: Array.isArray(t.messages) ? t.messages : [] }];
}

export function buildBranchTreeMarkdown(thread) {
  const t = isPlainObject(thread) ? thread : {};
  const title = String(t.title || 'Untitled chat').replace(/\s+/g, ' ').trim();
  const lines = ['# ' + title, '', 'Model: ' + String(t.model || ''), ''];
  if (typeof t.systemPrompt === 'string' && t.systemPrompt.trim()) {
    lines.push('## System prompt', '', t.systemPrompt.trim(), '');
  }
  const branches = branchesOf(t);
  for (const br of branches) {
    const cleanName = br.name.replace(/\s+/g, ' ').trim();
    lines.push('## Branch: ' + cleanName, '');
    for (const m of br.messages) {
      if (!m || typeof m !== 'object') continue;
      const role = m.role === 'user' ? 'User' : (m.role === 'assistant' ? 'Assistant' : (String(m.role || 'Message').replace(/^./, (c) => c.toUpperCase())));
      lines.push('### ' + role, '');
      const meta = [];
      if (m.model) meta.push('Model: ' + m.model);
      if (m.stats && typeof m.stats.tokPerSec === 'number') meta.push('Speed: ' + m.stats.tokPerSec + ' tok/s');
      if (meta.length) lines.push('_' + meta.join(' | ') + '_', '');
      if (m.reasoning) lines.push('<details><summary>Thinking</summary>', '', String(m.reasoning), '', '</details>', '');
      lines.push(contentText(m.content), '');
    }
  }
  return lines.join('\n').trimEnd() + '\n';
}

export function buildChatHtmlExport(thread) {
  const t = isPlainObject(thread) ? thread : {};
  const title = String(t.title || 'Untitled chat');
  const branches = branchesOf(t);
  const branchNames = branches.map((b) => b.name).join(', ');
  const sections = branches.map((br) => {
    const cards = br.messages.map((m) => {
      if (!m || typeof m !== 'object') return '';
      const role = m.role === 'user' ? 'user' : 'assistant';
      const roleLabel = role === 'user' ? 'User' : (m.role === 'assistant' ? 'Assistant' : String(m.role || 'Message'));
      const modelLine = m.model ? '<div class="msg-meta">' + htmlEscape(m.model) + '</div>' : '';
      const reasoning = m.reasoning ? '<details class="reasoning"><summary>Thinking</summary><pre class="msg-body">' + htmlEscape(m.reasoning) + '</pre></details>' : '';
      return '<article class="msg ' + role + '"><div class="msg-role">' + htmlEscape(roleLabel) + '</div>' + modelLine + reasoning + '<pre class="msg-body">' + htmlEscape(contentText(m.content)) + '</pre></article>';
    }).join('\n');
    return '<section class="branch"><h2>Branch: ' + htmlEscape(br.name) + '</h2>\n' + cards + '\n</section>';
  }).join('\n');

  return '<!DOCTYPE html>\n<html lang="en"><head><meta charset="utf-8">' +
    '<meta name="viewport" content="width=device-width, initial-scale=1">' +
    '<title>' + htmlEscape(title) + '</title>\n<style>\n' +
    'body { font-family: system-ui, -apple-system, "Segoe UI", sans-serif; background: #f7f8fb; color: #172033; max-width: 900px; margin: 0 auto; padding: 24px 16px 60px; line-height: 1.55; }\n' +
    'header { display: flex; align-items: flex-start; justify-content: space-between; gap: 16px; flex-wrap: wrap; margin-bottom: 20px; }\n' +
    'h1 { font-size: 22px; margin: 0 0 6px; } h2 { font-size: 17px; margin: 24px 0 12px; }\n' +
    '.subtitle { color: #5b6474; font-size: 13px; margin: 0; }\n' +
    '.print-btn { background: #2563eb; color: #fff; border: 0; border-radius: 8px; padding: 10px 16px; font-size: 14px; cursor: pointer; }\n' +
    '.msg { background: #ffffff; border: 1px solid #dfe3ec; border-radius: 10px; padding: 12px 16px; margin: 10px 0; }\n' +
    '.msg.user { background: #eef4ff; border-color: #cbd8f6; }\n' +
    '.msg-role { font-weight: 600; font-size: 12px; text-transform: uppercase; letter-spacing: 0.04em; color: #475569; margin-bottom: 6px; }\n' +
    '.msg-meta { font-size: 12px; color: #64748b; margin-bottom: 6px; }\n' +
    '.msg-body { font-family: ui-monospace, SFMono-Regular, Menlo, Consolas, monospace; white-space: pre-wrap; word-wrap: break-word; overflow-wrap: anywhere; font-size: 13.5px; line-height: 1.55; margin: 0; background: transparent; }\n' +
    '.reasoning { margin: 6px 0; color: #555; }\n' +
    '@media print { body { background: #ffffff; color: #000000; max-width: none; padding: 0; } .print-btn { display: none !important; } .msg { break-inside: avoid; border-color: #cccccc; background: #ffffff; } details { display: block; } }\n' +
    '</style>\n</head><body>\n' +
    '<header><div><h1>' + htmlEscape(title) + '</h1><p class="subtitle">Model: ' + htmlEscape(t.model || '') + ' | Branches: ' + htmlEscape(branchNames || 'Main') + ' | Exported: ' + htmlEscape(new Date().toISOString()) + '</p></div>' +
    '<button class="print-btn" type="button" onclick="window.print()">Print / Save PDF</button></header>\n' +
    sections + '\n</body></html>\n';
}

function sanitizeJsonValue(val, depth = 0) {
  if (depth > 40) return null;
  if (val === null || typeof val === 'string' || typeof val === 'boolean') return val;
  if (typeof val === 'number') return Number.isFinite(val) ? val : null;
  if (Array.isArray(val)) {
    const out = [];
    for (const item of val) {
      if (typeof item === 'function' || typeof item === 'symbol' || item === undefined) continue;
      out.push(sanitizeJsonValue(item, depth + 1));
    }
    return out;
  }
  if (typeof val === 'object') {
    const out = {};
    for (const k of Object.keys(val)) {
      if (FORBIDDEN_BACKUP_KEYS.has(k)) continue;
      const sv = sanitizeJsonValue(val[k], depth + 1);
      if (sv !== undefined) out[k] = sv;
    }
    return out;
  }
  return undefined;
}

export function validateBackupBundle(obj) {
  const fail = (errors) => ({ ok: false, errors });
  try {
    if (!isPlainObject(obj)) return fail(['Backup bundle must be a JSON object']);
    let serialized;
    try { serialized = JSON.stringify(obj); } catch { return fail(['Backup bundle is not serializable JSON']); }
    if (serialized.length > 30000000) return fail(['Backup bundle exceeds 30 MB size limit']);

    const errors = [];
    const server = isPlainObject(obj.server) ? obj.server : null;
    const rawPrefs = obj.preferences !== undefined ? obj.preferences : (server ? server.preferences : undefined);
    let preferences;
    if (rawPrefs !== undefined && rawPrefs !== null) {
      if (isPlainObject(rawPrefs)) preferences = sanitizeJsonValue(rawPrefs);
      else errors.push('preferences must be an object');
    }

    const rawKv = obj.kv !== undefined ? obj.kv : (server ? server.kv : undefined);
    const kv = {};
    if (rawKv !== undefined && rawKv !== null) {
      if (!isPlainObject(rawKv)) errors.push('kv must be an object mapping kinds to arrays');
      else {
        for (const kind of Object.keys(rawKv)) {
          if (!BACKUP_KV_KINDS.has(kind)) continue;
          const list = rawKv[kind];
          if (!Array.isArray(list)) { errors.push('kv.' + kind + ' must be an array'); continue; }
          kv[kind] = sanitizeJsonValue(list) || [];
        }
      }
    }

    const rawChats = obj.chats !== undefined ? obj.chats : (server ? server.chats : undefined);
    let chats;
    if (rawChats !== undefined && rawChats !== null) {
      if (!Array.isArray(rawChats)) errors.push('chats must be an array');
      else chats = (sanitizeJsonValue(rawChats) || []).filter((c) => isPlainObject(c));
    }

    let browser;
    if (isPlainObject(obj.browser)) browser = sanitizeJsonValue(obj.browser);

    if (errors.length) return fail(errors);
    const normalized = { kv };
    if (preferences !== undefined) normalized.preferences = preferences;
    if (browser !== undefined) normalized.browser = browser;
    if (chats !== undefined) normalized.chats = chats;
    return { ok: true, errors: [], normalized };
  } catch (e) {
    return fail(['Invalid backup bundle: ' + String(e && e.message || e)]);
  }
}

export function aggregateArenaStats(records) {
  const map = new Map();
  const ensure = (model) => {
    let s = map.get(model);
    if (!s) {
      s = { model, wins: 0, losses: 0, ties: 0, games: 0, tpsSum: 0, tpsN: 0, ttftSum: 0, ttftN: 0 };
      map.set(model, s);
    }
    return s;
  };
  for (const r of (Array.isArray(records) ? records : [])) {
    if (!r || typeof r !== 'object') continue;
    const ma = typeof r.modelA === 'string' && r.modelA.trim() ? r.modelA.trim() : '';
    const mb = typeof r.modelB === 'string' && r.modelB.trim() ? r.modelB.trim() : '';
    if (!ma || !mb) continue;
    const sa = ensure(ma);
    const sb = ensure(mb);
    sa.games += 1;
    sb.games += 1;
    const w = r.winner;
    if (w === 'A' || w === 1 || w === '1') { sa.wins += 1; sb.losses += 1; }
    else if (w === 'B' || w === 2 || w === '2') { sb.wins += 1; sa.losses += 1; }
    else if (w === 'tie') { sa.ties += 1; sb.ties += 1; }
    if (typeof r.tokPerSecA === 'number' && Number.isFinite(r.tokPerSecA)) { sa.tpsSum += r.tokPerSecA; sa.tpsN += 1; }
    if (typeof r.tokPerSecB === 'number' && Number.isFinite(r.tokPerSecB)) { sb.tpsSum += r.tokPerSecB; sb.tpsN += 1; }
    if (typeof r.ttftMsA === 'number' && Number.isFinite(r.ttftMsA)) { sa.ttftSum += r.ttftMsA; sa.ttftN += 1; }
    if (typeof r.ttftMsB === 'number' && Number.isFinite(r.ttftMsB)) { sb.ttftSum += r.ttftMsB; sb.ttftN += 1; }
  }
  const out = Array.from(map.values()).map((s) => ({
    model: s.model,
    wins: s.wins,
    losses: s.losses,
    ties: s.ties,
    games: s.games,
    winRate: s.games ? Math.round((s.wins / s.games) * 1000) / 10 : 0,
    avgTokPerSec: s.tpsN ? Math.round((s.tpsSum / s.tpsN) * 10) / 10 : 0,
    avgTtftMs: s.ttftN ? Math.round(s.ttftSum / s.ttftN) : 0,
  }));
  out.sort((a, b) => b.winRate - a.winRate || b.games - a.games || (a.model < b.model ? -1 : (a.model > b.model ? 1 : 0)));
  return out;
}

export function matchRoutingRule(rules, context = {}) {
  if (!Array.isArray(rules)) return null;
  const ctx = isPlainObject(context) ? context : {};
  const text = String(ctx.text || '').toLowerCase();
  const tags = Array.isArray(ctx.tags) ? ctx.tags.map((t) => String(t).toLowerCase()) : [];
  for (const rule of rules) {
    if (!rule || typeof rule !== 'object' || rule.enabled === false) continue;
    if (typeof rule.targetModel !== 'string' || !rule.targetModel.trim()) continue;
    const keywords = (Array.isArray(rule.keywords) ? rule.keywords : (typeof rule.keywords === 'string' ? rule.keywords.split(',') : []))
      .map((k) => String(k).trim().toLowerCase()).filter(Boolean);
    const ruleTags = (Array.isArray(rule.tags) ? rule.tags : (typeof rule.tags === 'string' ? rule.tags.split(',') : []))
      .map((t) => String(t).trim().toLowerCase()).filter(Boolean);
    if (keywords.length && !keywords.some((k) => text.includes(k))) continue;
    if (ruleTags.length && !ruleTags.some((t) => tags.includes(t))) continue;
    if (typeof rule.regex === 'string' && rule.regex.trim()) {
      if (rule.regex.length > 200) continue;
      try {
        if (!new RegExp(rule.regex, 'i').test(String(ctx.text || ''))) continue;
      } catch {
        continue;
      }
    }
    return rule.targetModel;
  }
  return null;
}

export function buildFailoverChain(primaryModel, fallbacks) {
  const out = [];
  const seen = new Set();
  const push = (m) => {
    if (typeof m !== 'string') return;
    const clean = m.trim();
    if (!clean || seen.has(clean)) return;
    seen.add(clean);
    out.push(clean);
  };
  push(primaryModel);
  if (Array.isArray(fallbacks)) for (const f of fallbacks) { if (out.length < 8) push(f); }
  return out.slice(0, 8);
}

export function extractMentionQuery(value, cursorPos) {
  const v = String(value == null ? '' : value);
  const rawPos = cursorPos === undefined || cursorPos === null ? v.length : Number(cursorPos);
  if (!Number.isFinite(rawPos)) return null;
  const pos = Math.max(0, Math.min(v.length, Math.floor(rawPos)));
  let s = pos;
  while (s > 0 && !/\s/.test(v[s - 1])) s -= 1;
  if (s >= pos || v[s] !== '@') return null;
  if (s > 0 && !/\s/.test(v[s - 1])) return null;
  const query = v.slice(s + 1, pos);
  if (/\s/.test(query) || query.length > 60) return null;
  return { start: s, query };
}

export function computeVimTransition(mode, key) {
  const m = mode === 'insert' ? 'insert' : 'normal';
  if (m === 'insert') {
    if (key === 'Escape') return { nextMode: 'normal', action: 'exitInsert' };
    return { nextMode: 'insert', action: null };
  }
  switch (key) {
    case 'j': return { nextMode: 'normal', action: 'scrollDown' };
    case 'k': return { nextMode: 'normal', action: 'scrollUp' };
    case 'd': return { nextMode: 'normal', action: 'halfPageDown' };
    case 'u': return { nextMode: 'normal', action: 'halfPageUp' };
    case 'g': return { nextMode: 'normal', action: 'top' };
    case 'G': return { nextMode: 'normal', action: 'bottom' };
    case 'i': return { nextMode: 'insert', action: 'focusComposer' };
    case 'Escape': return { nextMode: 'normal', action: null };
    case '?': return { nextMode: 'normal', action: 'help' };
    default: return { nextMode: 'normal', action: null };
  }
}

export function textForSpeech(text) {
  let s = String(text == null ? '' : text);
  s = s.replace(/```[\s\S]*?```/g, ' (code omitted) ');
  s = s.replace(/```[\s\S]*$/g, ' (code omitted) ');
  s = s.replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1');
  s = s.replace(/https?:\/\/\S+/g, ' link ');
  s = s.replace(/`+/g, '');
  s = s.replace(/^\s{0,3}#{1,6}\s*/gm, '');
  s = s.replace(/[*_~]+/g, '');
  s = s.replace(/\s+/g, ' ').trim();
  return s.slice(0, 4000);
}

export function pcmToWavBytes(samplesFloat32, sampleRate) {
  const samples = samplesFloat32 instanceof Float32Array ? samplesFloat32 : Float32Array.from(samplesFloat32 || []);
  const sr = Number.isFinite(Number(sampleRate)) && Number(sampleRate) > 0 ? Math.round(Number(sampleRate)) : 16000;
  const n = samples.length;
  const buf = new ArrayBuffer(44 + n * 2);
  const view = new DataView(buf);
  const writeStr = (off, str) => { for (let i = 0; i < str.length; i += 1) view.setUint8(off + i, str.charCodeAt(i)); };
  writeStr(0, 'RIFF');
  view.setUint32(4, 36 + n * 2, true);
  writeStr(8, 'WAVE');
  writeStr(12, 'fmt ');
  view.setUint32(16, 16, true);
  view.setUint16(20, 1, true);
  view.setUint16(22, 1, true);
  view.setUint32(24, sr, true);
  view.setUint32(28, sr * 2, true);
  view.setUint16(32, 2, true);
  view.setUint16(34, 16, true);
  writeStr(36, 'data');
  view.setUint32(40, n * 2, true);
  for (let i = 0; i < n; i += 1) {
    const raw = Number(samples[i]);
    const s = Number.isFinite(raw) ? Math.max(-1, Math.min(1, raw)) : 0;
    const int16 = s < 0 ? Math.max(-32768, Math.round(s * 32768)) : Math.min(32767, Math.round(s * 32767));
    view.setInt16(44 + i * 2, int16, true);
  }
  return new Uint8Array(buf);
}

export function downsampleBuffer(inputFloat32, inputSampleRate, targetSampleRate) {
  const input = inputFloat32 instanceof Float32Array ? inputFloat32 : Float32Array.from(inputFloat32 || []);
  const inRate = Number(inputSampleRate);
  const outRate = Number(targetSampleRate);
  if (!Number.isFinite(inRate) || !Number.isFinite(outRate) || inRate <= 0 || outRate <= 0 || inRate === outRate) {
    return new Float32Array(input);
  }
  const outLen = Math.max(0, Math.round(input.length * outRate / inRate));
  const out = new Float32Array(outLen);
  if (!input.length || !outLen) return out;
  const ratio = inRate / outRate;
  for (let i = 0; i < outLen; i += 1) {
    const pos = i * ratio;
    const idx = Math.floor(pos);
    const frac = pos - idx;
    const s0 = input[Math.min(idx, input.length - 1)];
    const s1 = input[Math.min(idx + 1, input.length - 1)];
    out[i] = s0 + (s1 - s0) * frac;
  }
  return out;
}

export async function runPool(items, concurrency, worker) {
  const arr = Array.isArray(items) ? items.slice() : [];
  if (!arr.length) return [];
  const limitNum = Math.floor(Number(concurrency));
  const limit = Number.isFinite(limitNum) ? Math.max(1, limitNum) : 1;
  const results = new Array(arr.length);
  let next = 0;
  const runner = async () => {
    while (next < arr.length) {
      const i = next;
      next += 1;
      try {
        results[i] = await worker(arr[i], i);
      } catch (err) {
        results[i] = { error: String((err && err.message) || err) };
      }
    }
  };
  const runners = [];
  for (let k = 0; k < Math.min(limit, arr.length); k += 1) runners.push(runner());
  await Promise.all(runners);
  return results;
}

export const Pack3Logic = {
  extractTemplateVars,
  fillTemplateVars,
  estimateTokens,
  contextBreakdown,
  validateJsonSchema,
  parseJsonWithSchema,
  cosineSimilarity,
  mergeRrf,
  parseCron,
  nextCronRun,
  matchesCron,
  fuzzyScore,
  fuzzyFilter,
  redactPii,
  scoreEvalAnswer,
  buildBranchTreeMarkdown,
  buildChatHtmlExport,
  validateBackupBundle,
  aggregateArenaStats,
  matchRoutingRule,
  buildFailoverChain,
  extractMentionQuery,
  computeVimTransition,
  textForSpeech,
  pcmToWavBytes,
  downsampleBuffer,
  runPool,
};

if (typeof globalThis !== 'undefined') globalThis.Pack3Logic = Pack3Logic;

export default Pack3Logic;
