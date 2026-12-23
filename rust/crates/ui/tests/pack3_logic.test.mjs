import test from 'node:test';
import assert from 'node:assert/strict';
import { readFile } from 'node:fs/promises';
import { fileURLToPath } from 'node:url';
import path from 'node:path';

const srcDir = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '../src');
const logicSrc = await readFile(path.join(srcDir, 'pack3_logic.js'), 'utf8');
const L = await import('data:text/javascript;base64,' + Buffer.from(logicSrc).toString('base64'));

assert.equal(typeof globalThis.window, 'undefined');
assert.equal(typeof globalThis.document, 'undefined');
const adminSrc = await readFile(path.join(srcDir, 'pack3_admin.js'), 'utf8');
await import('data:text/javascript;base64,' + Buffer.from(adminSrc).toString('base64'));
const AP = globalThis.Pack3AdminPure;
const Impl = globalThis.Pack3AdminImpl;

function makeLcg(seed = 123456789) {
  let s = seed >>> 0;
  return () => {
    s = (Math.imul(s, 1664525) + 1013904223) >>> 0;
    return s / 4294967296;
  };
}

test('module exports and globals expose every SPEC pure function', () => {
  const names = [
    'extractTemplateVars', 'fillTemplateVars', 'estimateTokens', 'contextBreakdown',
    'validateJsonSchema', 'parseJsonWithSchema', 'cosineSimilarity', 'mergeRrf',
    'parseCron', 'nextCronRun', 'matchesCron', 'fuzzyScore', 'fuzzyFilter',
    'redactPii', 'scoreEvalAnswer', 'buildBranchTreeMarkdown', 'buildChatHtmlExport',
    'validateBackupBundle', 'aggregateArenaStats', 'matchRoutingRule',
    'buildFailoverChain', 'extractMentionQuery', 'computeVimTransition',
    'textForSpeech', 'pcmToWavBytes', 'downsampleBuffer', 'runPool',
  ];
  for (const name of names) {
    assert.equal(typeof L[name], 'function', 'named export ' + name);
    assert.equal(typeof globalThis.Pack3Logic[name], 'function', 'Pack3Logic.' + name);
  }
  assert.equal(typeof Impl, 'object');
  assert.ok(AP);
});

test('extractTemplateVars trims, dedupes, preserves order and excludes input', () => {
  const s = 'Hello {{name}}, hi {{ name }} {{input}} {{ topic-1 }} {{}} {{bad$var}} {{ spaced  inner }}';
  assert.deepEqual(L.extractTemplateVars(s), ['name', 'topic-1', 'spaced  inner']);
  assert.deepEqual(L.extractTemplateVars(''), []);
  assert.deepEqual(L.extractTemplateVars(null), []);
  const long = 'x'.repeat(41);
  assert.deepEqual(L.extractTemplateVars(`{{${long}}} {{${'a'.repeat(40)}}}`), ['a'.repeat(40)]);
});

test('fillTemplateVars replaces whitespace variants and missing values', () => {
  const out = L.fillTemplateVars('Hi {{name}} / {{ other_var }} / {{missing}} / {{input}}', { name: 'Ada', other_var: 42, input: 'ctx' });
  assert.equal(out, 'Hi Ada / 42 /  / ctx');
  assert.equal(L.fillTemplateVars('{{a}}', null), '');
  assert.equal(L.fillTemplateVars('{{a}}', { a: null }), '');
});

test('estimateTokens computes non-negative ceiling length/4', () => {
  assert.equal(L.estimateTokens(''), 0);
  assert.equal(L.estimateTokens(null), 0);
  assert.equal(L.estimateTokens(undefined), 0);
  assert.equal(L.estimateTokens('abcd'), 1);
  assert.equal(L.estimateTokens('abcde'), 2);
  assert.equal(L.estimateTokens(12345678), 2);
});

test('contextBreakdown computes fields, default limit, reserve cap and thresholds', () => {
  const b = L.contextBreakdown({
    systemPrompt: 'a'.repeat(400),
    messages: [
      { role: 'user', content: 'b'.repeat(200) },
      { role: 'assistant', content: [{ type: 'text', text: 'c'.repeat(200) }, { type: 'image_url' }], tool_calls: [{ id: 't1' }] },
    ],
    ragText: 'd'.repeat(100),
    tools: [{ type: 'function', function: { name: 'x' } }],
    contextWindow: 10000,
    maxTokens: 1000,
  });
  assert.equal(b.system, 100);
  assert.ok(b.history >= 100);
  assert.equal(b.rag, 25);
  assert.ok(b.tools > 5);
  assert.equal(b.attachments, 0);
  assert.equal(b.outputReserve, 1000);
  assert.equal(b.limit, 10000);
  assert.equal(b.total, b.system + b.history + b.rag + b.tools);
  assert.equal(b.percent, Math.min(100, Math.round(((b.total + b.outputReserve) / b.limit) * 1000) / 10));
  assert.equal(b.warning, false);
  assert.equal(b.overBudget, false);

  const warn = L.contextBreakdown({ systemPrompt: 'x'.repeat(420 * 4), contextWindow: 1000, maxTokens: 400 });
  assert.ok(warn.percent >= 80 && warn.percent <= 90);
  assert.equal(warn.warning, true);
  assert.equal(warn.overBudget, false);

  const over = L.contextBreakdown({ systemPrompt: 'x'.repeat(600 * 4), contextWindow: 1000, maxTokens: 2000 });
  assert.equal(over.outputReserve, 500);
  assert.equal(over.overBudget, true);

  const def = L.contextBreakdown({});
  assert.equal(def.limit, 262144);
  assert.equal(def.outputReserve, 4096);
  assert.equal(def.total, def.tools);
  assert.equal(def.total, 1);
});

test('validateJsonSchema handles types, required, nested paths and additionalProperties', () => {
  const schema = {
    type: 'object',
    required: ['name', 'age'],
    properties: {
      name: { type: 'string', minLength: 2 },
      age: { type: 'integer', minimum: 0, maximum: 120 },
      tags: { type: 'array', items: { type: 'string' }, minItems: 1, maxItems: 3, uniqueItems: true },
      nick: { type: ['string', 'null'] },
    },
    additionalProperties: false,
  };
  assert.deepEqual(L.validateJsonSchema({ name: 'Al', age: 30, tags: ['a'], nick: null }, schema), { valid: true, errors: [] });
  const bad = L.validateJsonSchema({ age: 1.5, tags: ['x', 'x'], extra: 1 }, schema);
  assert.equal(bad.valid, false);
  assert.ok(bad.errors.some((e) => e.includes('name') && e.includes('required property missing')));
  assert.ok(bad.errors.some((e) => e.startsWith('$.age:')));
  assert.ok(bad.errors.some((e) => e.includes('unique')));
  assert.ok(bad.errors.some((e) => e.includes('extra')));
  assert.ok(L.validateJsonSchema({ name: 'Al', age: 1, extra: 'ok' }, { ...schema, additionalProperties: { type: 'string' } }).valid);
  assert.equal(L.validateJsonSchema('hi', 'not-an-object-schema').valid, true);
  assert.deepEqual(L.validateJsonSchema(123, null), { valid: true, errors: [] });
  assert.equal(L.validateJsonSchema(1, true).valid, true);
  assert.equal(L.validateJsonSchema(1, false).valid, false);
});

test('validateJsonSchema items tuple, enum, const, numeric exclusives and pattern', () => {
  const tuple = { type: 'array', items: [{ type: 'string' }, { type: 'number' }], additionalItems: false };
  assert.equal(L.validateJsonSchema(['a', 2], tuple).valid, true);
  assert.equal(L.validateJsonSchema(['a', 2, 3], tuple).valid, false);
  assert.equal(L.validateJsonSchema(['a', 'b'], tuple).valid, false);

  const en = { enum: [{ a: 1, b: [2, 3] }, 'x'] };
  assert.equal(L.validateJsonSchema({ b: [2, 3], a: 1 }, en).valid, true);
  assert.equal(L.validateJsonSchema({ a: 2, b: [2, 3] }, en).valid, false);
  assert.equal(L.validateJsonSchema('fixed', { const: 'fixed' }).valid, true);
  assert.equal(L.validateJsonSchema('other', { const: 'fixed' }).valid, false);

  const nums = { type: 'number', exclusiveMinimum: 5, exclusiveMaximum: 10 };
  assert.equal(L.validateJsonSchema(5, nums).valid, false);
  assert.equal(L.validateJsonSchema(7, nums).valid, true);
  assert.equal(L.validateJsonSchema(10, nums).valid, false);
  assert.equal(L.validateJsonSchema(10, { exclusiveMinimum: true }).valid, true);

  assert.equal(L.validateJsonSchema('abc', { pattern: '^a' }).valid, true);
  assert.equal(L.validateJsonSchema('zbc', { pattern: '^a' }).valid, false);
  assert.equal(L.validateJsonSchema('zbc', { pattern: '[' }).valid, true);
  assert.equal(L.validateJsonSchema('\u{1F600}\u{1F600}', { minLength: 2, maxLength: 2 }).valid, true);
});

test('validateJsonSchema combinators anyOf allOf oneOf not and caps errors at 20', () => {
  assert.equal(L.validateJsonSchema(5, { anyOf: [{ type: 'string' }, { type: 'number' }] }).valid, true);
  assert.equal(L.validateJsonSchema(true, { anyOf: [{ type: 'string' }, { type: 'number' }] }).valid, false);
  assert.equal(L.validateJsonSchema(5, { allOf: [{ minimum: 1 }, { maximum: 10 }] }).valid, true);
  assert.equal(L.validateJsonSchema(20, { allOf: [{ minimum: 1 }, { maximum: 10 }] }).valid, false);
  assert.equal(L.validateJsonSchema(5, { oneOf: [{ type: 'number' }, { minimum: 0 }] }).valid, false);
  assert.equal(L.validateJsonSchema('s', { oneOf: [{ type: 'number' }, { type: 'string' }] }).valid, true);
  assert.equal(L.validateJsonSchema('s', { oneOf: [{ type: 'number' }, { type: 'boolean' }] }).valid, false);
  assert.equal(L.validateJsonSchema('s', { not: { type: 'string' } }).valid, false);
  assert.equal(L.validateJsonSchema(3, { not: { type: 'string' } }).valid, true);

  const manyReq = { type: 'object', required: Array.from({ length: 40 }, (_, i) => 'k' + i) };
  const capped = L.validateJsonSchema({}, manyReq);
  assert.equal(capped.errors.length, 20);
  assert.equal(capped.valid, false);
});

test('validateJsonSchema local $ref, pointer unescaping and recursion caps never hang or throw', () => {
  const sch = {
    $defs: {
      posInt: { type: 'integer', minimum: 1 },
      'a/b~c': { type: 'boolean' },
    },
    type: 'object',
    required: ['n'],
    properties: {
      n: { $ref: '#/$defs/posInt' },
      flag: { $ref: '#/$defs/a~1b~0c' },
      child: { $ref: '#' },
    },
  };
  assert.equal(L.validateJsonSchema({ n: 2, flag: true }, sch).valid, true);
  assert.equal(L.validateJsonSchema({ n: 0, flag: 'no' }, sch).valid, false);
  const cycleSchema = { type: 'object', properties: {} };
  cycleSchema.properties.self = cycleSchema;
  const cyclicValue = {};
  cyclicValue.self = cyclicValue;
  const t0 = performance.now();
  assert.doesNotThrow(() => L.validateJsonSchema(cyclicValue, cycleSchema));
  assert.doesNotThrow(() => L.validateJsonSchema({ child: { child: { child: {} } } }, sch));
  assert.ok(performance.now() - t0 < 1000);
});

test('parseJsonWithSchema handles fences, prose wrapping, string braces and schema errors', () => {
  const schema = { type: 'object', required: ['a'], properties: { a: { type: 'number' } } };
  assert.deepEqual(L.parseJsonWithSchema('{"a":1}', schema), { ok: true, value: { a: 1 }, errors: [] });
  assert.equal(L.parseJsonWithSchema('```json\n{"a":2}\n```', schema).value.a, 2);
  assert.equal(L.parseJsonWithSchema('```\n{"a":3}\n```', schema).value.a, 3);
  const prose = L.parseJsonWithSchema('Sure, here it is:\n{"a": 4, "s": "closing } brace \\" and { opening"}\nThanks!', { type: 'object' });
  assert.equal(prose.ok, true);
  assert.equal(prose.value.a, 4);
  assert.equal(prose.value.s.includes('closing } brace'), true);

  const arr = L.parseJsonWithSchema('Result: [1, 2, [3]] end', null);
  assert.equal(arr.ok, true);
  assert.deepEqual(arr.value, [1, 2, [3]]);
  assert.equal(L.parseJsonWithSchema('42', null).value, 42);

  const badJson = L.parseJsonWithSchema('{not json', schema);
  assert.equal(badJson.ok, false);
  assert.ok(badJson.parseError);
  const badSchema = L.parseJsonWithSchema('{"b": 2}', schema);
  assert.equal(badSchema.ok, false);
  assert.ok(badSchema.errors.length >= 1);
  assert.equal(badSchema.value.b, 2);
  assert.equal(L.parseJsonWithSchema('   ', schema).ok, false);
});

test('cosineSimilarity and mergeRrf behave mathematically', () => {
  assert.ok(Math.abs(L.cosineSimilarity([1, 0], [1, 0]) - 1) < 1e-9);
  assert.ok(Math.abs(L.cosineSimilarity([1, 0], [0, 1])) < 1e-9);
  assert.ok(Math.abs(L.cosineSimilarity([1, 0], [-1, 0]) + 1) < 1e-9);
  assert.equal(L.cosineSimilarity([1], [1, 2]), 0);
  assert.equal(L.cosineSimilarity([], []), 0);
  assert.equal(L.cosineSimilarity([0, 0], [1, 1]), 0);

  const a = [{ id: 'a' }, { id: 'b' }, { id: 'c' }];
  const b = [{ id: 'b' }, { id: 'd' }];
  const merged = L.mergeRrf(a, b, (x) => x.id, 60);
  assert.equal(merged.length, 4);
  assert.equal(merged[0].key, 'b');
  const bEntry = merged.find((m) => m.key === 'b');
  assert.equal(bEntry.rankA, 2);
  assert.equal(bEntry.rankB, 1);
  assert.ok(Math.abs(bEntry.score - (1 / 62 + 1 / 61)) < 1e-12);
  for (let i = 1; i < merged.length; i += 1) assert.ok(merged[i - 1].score >= merged[i].score);
  assert.equal(L.mergeRrf(null, undefined, null).length, 0);
});

test('parseCron handles presets, steps, ranges, lists and dow 7->0 normalization', () => {
  const all = L.parseCron('* * * * *');
  assert.equal(all.minute.size, 60);
  assert.equal(all.hour.size, 24);
  assert.equal(all.dom.size, 31);
  assert.equal(all.month.size, 12);
  assert.equal(all.dow.size, 7);
  assert.equal(all.domStar, true);
  assert.equal(all.dowStar, true);

  const step = L.parseCron('*/15 9-17 * 1-12/2 1-5');
  assert.deepEqual(Array.from(step.minute).sort((x, y) => x - y), [0, 15, 30, 45]);
  assert.equal(step.hour.has(9), true);
  assert.equal(step.hour.has(17), true);
  assert.equal(step.hour.has(8), false);
  assert.equal(step.dow.size, 5);

  const mixed = L.parseCron('1,5-10,20-30/2 * * * *');
  for (const v of [1, 5, 6, 10, 20, 22, 28, 30]) assert.equal(mixed.minute.has(v), true, 'has ' + v);
  for (const v of [2, 4, 19, 21, 23, 29, 31]) assert.equal(mixed.minute.has(v), false, 'lacks ' + v);

  const dow7 = L.parseCron('0 0 * * 7');
  assert.equal(dow7.dow.has(0), true);
  assert.equal(dow7.dow.has(7), false);
  const dowBoth = L.parseCron('0 0 * * 0,7');
  assert.equal(dowBoth.dow.size, 1);

  assert.equal(L.parseCron('*/2 * * * *').domStar, true);
  assert.equal(L.parseCron('0 0 1-10/2 * *').domStar, false);
});

test('parseCron rejects malformed expressions without throwing', () => {
  const bad = [
    '', '* * * *', '* * * * * *', '60 * * * *', '* 24 * * *', '* * 0 * *', '* * 32 * *',
    '* * * 13 *', '* * * 0 *', '* * * * 8', '-1 * * * *', 'abc * * * *', '*/0 * * * *',
    '*/-2 * * * *', '*/abc * * * *', '10-5 * * * *', '0-60 * * * *', '1,,2 * * * *',
    '1, * * * *', '1- * * * *', '1/0 * * * *', '*.* * * * *', null, undefined, 42,
  ];
  for (const expr of bad) assert.equal(L.parseCron(expr), null, 'should reject ' + String(expr));
});

test('matchesCron applies Vixie dom/dow OR rule and UTC fields', () => {
  const fri13 = '0 0 13 * 5';
  assert.equal(L.matchesCron(fri13, new Date('2026-02-13T00:00:00Z')), true);
  assert.equal(L.matchesCron(fri13, new Date('2026-02-20T00:00:00Z')), true);
  assert.equal(L.matchesCron(fri13, new Date('2026-02-14T00:00:00Z')), false);
  assert.equal(L.matchesCron('0 0 13 * *', new Date('2026-02-13T00:01:00Z')), false);

  const p = L.parseCron('30 14 1-5 * 1');
  assert.equal(L.matchesCron(p, new Date('2026-02-02T14:30:00Z')), true);
  assert.equal(L.matchesCron(p, new Date('2026-02-01T14:30:00Z')), true);
  assert.equal(L.matchesCron(p, 'not a date'), false);
  assert.equal(L.matchesCron('bad expr', new Date()), false);
});

test('nextCronRun is strictly-after minute aligned, UTC and fast on sparse crons', () => {
  const base = Date.parse('2026-01-05T09:00:00Z');
  assert.equal(L.nextCronRun('0 9 * * *', base), Date.parse('2026-01-06T09:00:00Z'));
  assert.equal(L.nextCronRun('*/5 * * * *', Date.parse('2026-01-05T09:01:23.456Z')), Date.parse('2026-01-05T09:05:00Z'));
  assert.equal(L.nextCronRun('0 0 1 1 *', Date.parse('2026-06-15T12:00:00Z')), Date.parse('2027-01-01T00:00:00Z'));
  assert.equal(L.nextCronRun('0 0 30 2 *', Date.parse('2026-03-01T00:00:00Z')), null);
  const t0 = performance.now();
  const rare = L.nextCronRun('0 0 29 2 *', Date.parse('2027-06-01T00:00:00Z'));
  assert.equal(rare, Date.parse('2028-02-29T00:00:00Z'));
  assert.equal(L.nextCronRun('0 0 29 2 *', Date.parse('2026-01-01T00:00:00Z')), null);
  assert.ok(performance.now() - t0 < 200);
});

test('nextCronRun matches brute-force minute scan on 20 random cron expressions', () => {
  const rand = makeLcg(987654);
  const pickField = (min, max, starProb) => {
    const r = rand();
    if (r < starProb) return '*';
    if (r < 0.6) {
      const a = min + Math.floor(rand() * (max - min));
      const b = Math.min(max, a + Math.floor(rand() * 8));
      return `${a}-${b}`;
    }
    if (r < 0.75) {
      const n = 2 + Math.floor(rand() * 7);
      return `*/${n}`;
    }
    return String(min + Math.floor(rand() * (max - min + 1)));
  };
  for (let i = 0; i < 20; i += 1) {
    const expr = [
      pickField(0, 59, 0.7), pickField(0, 23, 0.75), pickField(1, 28, 0.6), pickField(1, 12, 0.8),
      rand() < 0.6 ? '*' : String(Math.floor(rand() * 7)),
    ].join(' ');
    const parsedExpr = L.parseCron(expr);
    const after = Date.UTC(2026, Math.floor(rand() * 12), 1 + Math.floor(rand() * 27), Math.floor(rand() * 24), Math.floor(rand() * 60), Math.floor(rand() * 59));
    let expected = null;
    for (let t = Math.floor(after / 60000) * 60000 + 60000; t <= after + 366 * 86400000; t += 60000) {
      if (L.matchesCron(parsedExpr, new Date(t))) { expected = t; break; }
    }
    const got = L.nextCronRun(expr, after);
    assert.equal(got, expected, expr + ' after ' + new Date(after).toISOString());
  }
});

test('fuzzyScore and fuzzyFilter rank exact above subsequence and keep stable order', () => {
  const exact = L.fuzzyScore('abc', 'abc');
  const subseq = L.fuzzyScore('abc', 'a1b2c');
  assert.ok(exact > subseq);
  assert.ok(subseq >= 1);
  assert.equal(L.fuzzyScore('xyz', 'abc'), -1);
  assert.equal(L.fuzzyScore('', 'abc'), 0);
  assert.ok(L.fuzzyScore('foo', 'foo bar') > L.fuzzyScore('foo', 'xxfoobar'));

  const items = ['a1b2c', 'ABC', 'zzz', 'prefix abc suffix', 'abc-def'];
  const filtered = L.fuzzyFilter('abc', items, (s) => s);
  assert.equal(filtered[0], 'ABC');
  assert.ok(filtered.includes('a1b2c'));
  assert.ok(!filtered.includes('zzz'));
  const orig = items.slice();
  const same = L.fuzzyFilter('', items, (s) => s);
  assert.deepEqual(same, orig);
  assert.notEqual(same, items);
  assert.deepEqual(items, orig);
});

test('redactPii redacts emails, SSNs and US phone formats with accurate count', () => {
  const input = 'Email me at jane.doe+test@example.co.uk or SSN 123-45-6789 or call (555) 123-4567 or +1-555-123-4567.';
  const res = L.redactPii(input);
  assert.equal(res.count, 4);
  assert.ok(res.text.includes('[EMAIL]'));
  assert.ok(res.text.includes('[SSN]'));
  assert.equal((res.text.match(/\[PHONE\]/g) || []).length, 2);
  assert.ok(!res.text.includes('jane.doe'));
  assert.ok(!res.text.includes('123-45-6789'));
  assert.deepEqual(L.redactPii('no pii here'), { text: 'no pii here', count: 0 });
});

test('scoreEvalAnswer covers empty criteria, mustInclude, mustExclude, keywords and reference F1', () => {
  assert.deepEqual(L.scoreEvalAnswer('hello', undefined), { score: 1, passed: true, details: L.scoreEvalAnswer('hello').details });
  assert.equal(L.scoreEvalAnswer('  ', null).score, 0);
  assert.equal(L.scoreEvalAnswer('', {}).passed, false);

  const allIn = L.scoreEvalAnswer('The answer is 42 and blue', { mustInclude: ['42', 'BLUE'] });
  assert.equal(allIn.passed, true);
  assert.equal(allIn.score, 1);

  const missing = L.scoreEvalAnswer('The answer is 42', { mustInclude: ['42', 'blue'] });
  assert.equal(missing.passed, false);
  assert.ok(missing.score < allIn.score);
  assert.ok(missing.details.length > 0);

  const clean = L.scoreEvalAnswer('good clean answer', { mustExclude: ['badword'] });
  const dirty = L.scoreEvalAnswer('good badword answer', { mustExclude: ['badword'] });
  assert.equal(clean.passed, true);
  assert.equal(dirty.passed, false);
  assert.ok(dirty.score < clean.score);

  const refExact = L.scoreEvalAnswer('Paris is the capital of France', { reference: 'Paris is the capital of France' });
  assert.equal(refExact.passed, true);
  assert.ok(refExact.score > 0.99);
  const refWrong = L.scoreEvalAnswer('Completely unrelated words about bananas', { reference: 'Paris is the capital of France' });
  assert.equal(refWrong.passed, false);

  const kw = L.scoreEvalAnswer('alpha beta', { keywords: ['alpha', 'beta', 'gamma', 'delta'] });
  assert.equal(kw.passed, false);
  assert.ok(kw.score >= 0 && kw.score <= 1);
});

test('buildBranchTreeMarkdown includes every branch and synthetic branch fallback', () => {
  const md = L.buildBranchTreeMarkdown({
    title: 'My Chat', model: 'model-x', activeBranchId: 'b1',
    messages: [{ role: 'user', content: 'live a' }],
    branches: [
      { id: 'b1', name: 'Main', messages: [{ role: 'user', content: 'old' }] },
      { id: 'b2', name: 'Alt branch', messages: [{ role: 'user', content: 'q2' }, { role: 'assistant', content: 'a2', model: 'm2' }] },
    ],
  });
  assert.ok(md.startsWith('# My Chat'));
  assert.ok(md.includes('Model: model-x'));
  assert.ok(md.includes('## Branch: Main'));
  assert.ok(md.includes('## Branch: Alt branch'));
  assert.ok(md.includes('live a'));
  assert.ok(md.includes('q2') && md.includes('a2'));
  assert.ok(md.includes('### User') && md.includes('### Assistant'));

  const fallback = L.buildBranchTreeMarkdown({ title: 'Solo', messages: [{ role: 'assistant', content: 'hi' }] });
  assert.ok(fallback.includes('## Branch: Main') && fallback.includes('hi'));
});

test('buildChatHtmlExport escapes all untrusted strings and includes print support', () => {
  const evil = '<script>alert("x")</script>" onload="evil()\'';
  const html = L.buildChatHtmlExport({
    title: evil, model: '<img src=x onerror=alert(1)>', activeBranchId: 'b1',
    branches: [{ id: 'b1', name: '<b>' + evil, messages: [{ role: 'assistant', content: evil, reasoning: '<script>reason()</script>' }] }],
  });
  assert.ok(html.startsWith('<!DOCTYPE html>'));
  assert.ok(!html.includes('<script>alert'));
  assert.ok(!html.includes('<script>reason()'));
  assert.ok(!html.includes('onload="evil'));
  assert.ok(html.includes('&lt;script&gt;'));
  assert.ok(html.includes('&quot;'));
  assert.ok(html.includes('&#39;'));
  assert.ok(html.includes('<pre class="msg-body">'));
  assert.ok(html.includes('Print / Save PDF'));
  assert.ok(html.includes('@media print'));
});

test('validateBackupBundle rejects invalid/oversize inputs and strips prototype pollution keys', () => {
  for (const bad of [null, undefined, 123, 'text', [1, 2, 3]]) {
    const r = L.validateBackupBundle(bad);
    assert.equal(r.ok, false);
    assert.ok(Array.isArray(r.errors) && r.errors.length > 0);
  }
  const huge = { kv: {}, pad: 'x'.repeat(30_000_010) };
  assert.equal(L.validateBackupBundle(huge).ok, false);

  const malicious = JSON.parse('{"preferences":{"theme":"dark","__proto__":{"polluted":true},"nested":{"constructor":{"prototype":{"x":1}}}},"kv":{"persona":[{"id":"p1","__proto__":{"polluted":true}}],"not_a_kind":[{"x":1}],"schedule":[]},"chats":[{"id":"t1","__proto__":{"polluted":true}}]}');
  const res = L.validateBackupBundle(malicious);
  assert.equal(res.ok, true, JSON.stringify(res.errors));
  assert.equal(({}).polluted, undefined);
  assert.equal(Object.prototype.polluted, undefined);
  assert.equal(Object.prototype.hasOwnProperty.call(res.normalized.preferences, '__proto__'), false);
  assert.equal(Object.prototype.hasOwnProperty.call(res.normalized.kv.persona[0], '__proto__'), false);
  assert.equal(Object.prototype.hasOwnProperty.call(res.normalized.preferences.nested, 'constructor'), false);
  assert.equal(Object.prototype.hasOwnProperty.call(res.normalized.preferences.nested, 'prototype'), false);
  assert.deepEqual(Object.keys(res.normalized.kv).sort(), ['persona', 'schedule']);
  assert.equal(res.normalized.chats[0].id, 't1');

  const rawShape = L.validateBackupBundle({ preferences: { a: 1 }, kv: { collection: [{ id: 'c' }] }, chats: [] });
  assert.equal(rawShape.ok, true);
  assert.equal(rawShape.normalized.preferences.a, 1);
  const serverShape = L.validateBackupBundle({ server: { preferences: { b: 2 }, kv: { persona: [] }, chats: [{ id: 'c1' }] } });
  assert.equal(serverShape.ok, true);
  assert.equal(serverShape.normalized.preferences.b, 2);
  assert.equal(serverShape.normalized.chats.length, 1);

  const circular = {};
  circular.self = circular;
  assert.equal(L.validateBackupBundle(circular).ok, false);
  const getterTrap = {};
  Object.defineProperty(getterTrap, 'boom', { enumerable: true, get() { throw new Error('boom'); } });
  assert.doesNotThrow(() => L.validateBackupBundle(getterTrap));
  assert.equal(({}).polluted, undefined);
});

test('aggregateArenaStats computes wins, rates, averages and deterministic sorting', () => {
  const rows = L.aggregateArenaStats([
    { modelA: 'm1', modelB: 'm2', winner: 'A', tokPerSecA: 20, tokPerSecB: 10, ttftMsA: 100, ttftMsB: 200 },
    { modelA: 'm1', modelB: 'm2', winner: 'tie', tokPerSecA: 40, tokPerSecB: 30 },
    { modelA: 'm2', modelB: 'm3', winner: 'B', tokPerSecB: 60 },
  ]);
  assert.equal(rows.length, 3);
  assert.equal(rows[0].model, 'm3');
  assert.equal(rows[0].winRate, 100);
  const m1 = rows.find((r) => r.model === 'm1');
  assert.equal(m1.wins, 1);
  assert.equal(m1.ties, 1);
  assert.equal(m1.winRate, 50);
  assert.equal(m1.avgTokPerSec, 30);
  const m2 = rows.find((r) => r.model === 'm2');
  assert.equal(m2.games, 3);
  assert.equal(m2.wins, 0);
  assert.equal(m2.losses, 2);
  assert.equal(m2.ties, 1);
  assert.equal(m2.winRate, 0);
  assert.equal(m2.avgTokPerSec, 20);
  assert.equal(m2.avgTtftMs, 200);
  const m3 = rows.find((r) => r.model === 'm3');
  assert.equal(m3.winRate, 100);
  assert.equal(m3.avgTtftMs, 0);
  assert.deepEqual(L.aggregateArenaStats(null), []);
});

test('matchRoutingRule filters enabled, keywords, tags, regex and invalid regex safely', () => {
  const rules = [
    { id: 'off', enabled: false, keywords: ['code'], targetModel: 'm-off' },
    { id: 'empty', keywords: ['code'], targetModel: ' ' },
    { id: 'kw', keywords: ['Code', 'rust'], targetModel: 'm-code' },
    { id: 'tag', tags: ['Research'], targetModel: 'm-research' },
    { id: 're', regex: '^\\d+\\s*\\+\\s*\\d+$', targetModel: 'm-math' },
    { id: 'badre', regex: '[unclosed', targetModel: 'm-bad' },
    { id: 'fallback', targetModel: 'm-default' },
  ];
  assert.equal(L.matchRoutingRule(rules, { text: 'Write CODE please' }), 'm-code');
  assert.equal(L.matchRoutingRule(rules, { text: 'rust ownership' }), 'm-code');
  assert.equal(L.matchRoutingRule(rules, { text: 'hello', tags: ['research'] }), 'm-research');
  assert.equal(L.matchRoutingRule(rules, { text: '12 + 30' }), 'm-math');
  assert.equal(L.matchRoutingRule(rules, { text: 'hello world' }), 'm-default');
  assert.equal(L.matchRoutingRule(rules.slice(0, 6), { text: 'hello world' }), null);
  assert.equal(L.matchRoutingRule(null, {}), null);
});

test('buildFailoverChain dedupes, orders and caps at 8 models', () => {
  const chain = L.buildFailoverChain('primary', ['fb1', 'primary', '', 'fb1', 'fb2', null, 42, 'fb3', 'fb4', 'fb5', 'fb6', 'fb7', 'fb8', 'fb9']);
  assert.deepEqual(chain, ['primary', 'fb1', 'fb2', 'fb3', 'fb4', 'fb5', 'fb6', 'fb7']);
  assert.deepEqual(L.buildFailoverChain('', ['a', 'a']), ['a']);
  assert.deepEqual(L.buildFailoverChain(null, null), []);
});

test('extractMentionQuery finds @ token only at start or after whitespace', () => {
  assert.deepEqual(L.extractMentionQuery('@', 1), { start: 0, query: '' });
  assert.deepEqual(L.extractMentionQuery('hi @alp rest', 6), { start: 3, query: 'al' });
  assert.equal(L.extractMentionQuery('me@example.com', 12), null);
  assert.deepEqual(L.extractMentionQuery('@abcdef', 3), { start: 0, query: 'ab' });
  assert.equal(L.extractMentionQuery('@' + 'a'.repeat(61), 62), null);
  assert.deepEqual(L.extractMentionQuery('@a\n@b', 5), { start: 3, query: 'b' });
  assert.deepEqual(L.extractMentionQuery('@hey', 999), { start: 0, query: 'hey' });
});

test('computeVimTransition handles normal/insert modes and documented actions', () => {
  const cases = {
    j: 'scrollDown', k: 'scrollUp', d: 'halfPageDown', u: 'halfPageUp',
    g: 'top', G: 'bottom', i: 'focusComposer', '?': 'help', Escape: null, z: null,
  };
  for (const [key, action] of Object.entries(cases)) {
    const tr = L.computeVimTransition('normal', key);
    assert.equal(tr.action, action, 'key ' + key);
    assert.equal(tr.nextMode, key === 'i' ? 'insert' : 'normal');
  }
  assert.deepEqual(L.computeVimTransition('insert', 'Escape'), { nextMode: 'normal', action: 'exitInsert' });
  assert.deepEqual(L.computeVimTransition('insert', 'j'), { nextMode: 'insert', action: null });
});

test('textForSpeech strips code fences, links, URLs and markdown and truncates', () => {
  const s = L.textForSpeech('# Title\n**Bold** and `code` [label](https://example.com) https://foo.bar\n```py\nprint(1)\n``` end');
  assert.ok(!s.includes('print(1)'));
  assert.ok(s.includes('code omitted'));
  assert.ok(s.includes('label'));
  assert.ok(s.includes('link'));
  assert.ok(!s.includes('```'));
  assert.ok(!s.includes('`'));
  assert.ok(!s.includes('**'));
  assert.ok(!s.includes('https://'));
  assert.ok(!s.includes('#'));
  assert.equal(L.textForSpeech('a'.repeat(5000)).length, 4000);
  assert.equal(L.textForSpeech(''), '');
});

test('pcmToWavBytes writes valid 44-byte RIFF/WAVE PCM16 header and samples', () => {
  const input = new Float32Array([0, 1, -1, 0.5, 2.5, -2.5]);
  const wav = L.pcmToWavBytes(input, 22050);
  assert.ok(wav instanceof Uint8Array);
  assert.equal(wav.length, 44 + 2 * input.length);
  const ascii = (off, len) => String.fromCharCode(...wav.slice(off, off + len));
  assert.equal(ascii(0, 4), 'RIFF');
  assert.equal(ascii(8, 4), 'WAVE');
  assert.equal(ascii(12, 4), 'fmt ');
  assert.equal(ascii(36, 4), 'data');
  const view = new DataView(wav.buffer, wav.byteOffset, wav.byteLength);
  assert.equal(view.getUint32(4, true), 36 + 2 * input.length);
  assert.equal(view.getUint16(20, true), 1);
  assert.equal(view.getUint16(22, true), 1);
  assert.equal(view.getUint32(24, true), 22050);
  assert.equal(view.getUint16(34, true), 16);
  assert.equal(view.getInt16(44, true), 0);
  assert.equal(view.getInt16(46, true), 32767);
  assert.equal(view.getInt16(48, true), -32768);
  assert.equal(view.getInt16(50, true), Math.round(0.5 * 32767));
  assert.equal(view.getInt16(52, true), 32767);
  assert.equal(view.getInt16(54, true), -32768);
});

test('downsampleBuffer interpolates to target ratio and handles identity/empty', () => {
  const input = new Float32Array(480);
  for (let i = 0; i < input.length; i += 1) input[i] = i / input.length;
  const out = L.downsampleBuffer(input, 48000, 16000);
  assert.ok(out instanceof Float32Array);
  assert.equal(out.length, 160);
  assert.ok(Math.abs(out[1] - (3 / input.length)) < 1e-6);
  const same = L.downsampleBuffer(input, 16000, 16000);
  assert.equal(same.length, input.length);
  assert.notEqual(same, input);
  assert.equal(L.downsampleBuffer(new Float32Array(0), 48000, 16000).length, 0);
});

test('runPool preserves input order, caps concurrency and isolates per-item errors', async () => {
  let active = 0;
  let maxActive = 0;
  const items = Array.from({ length: 12 }, (_, i) => i);
  const results = await L.runPool(items, 3, async (n, idx) => {
    assert.equal(n, idx);
    active += 1;
    maxActive = Math.max(maxActive, active);
    await new Promise((r) => setTimeout(r, 5 + (11 - n) * 2));
    active -= 1;
    if (n === 4 || n === 9) throw new Error('boom-' + n);
    return n * 10;
  });
  assert.equal(maxActive, 3);
  assert.equal(results.length, items.length);
  for (let i = 0; i < items.length; i += 1) {
    if (i === 4 || i === 9) assert.deepEqual(results[i], { error: 'boom-' + i });
    else assert.equal(results[i], i * 10);
  }

  const oneAtATime = await L.runPool([1, 2, 3], 0, async (x) => x + 1);
  assert.deepEqual(oneAtATime, [2, 3, 4]);
  assert.deepEqual(await L.runPool([], 4, async () => 1), []);
});

test('Pack3AdminPure.parseArgsString parses JSON arrays and shell-quoted words', () => {
  assert.deepEqual(AP.parseArgsString('["-m", "my server", "--flag"]'), ['-m', 'my server', '--flag']);
  assert.deepEqual(AP.parseArgsString('--name "hello world" \'single quoted\' plain ""'), ['--name', 'hello world', 'single quoted', 'plain', '']);
  assert.deepEqual(AP.parseArgsString('"say \\"hi\\""'), ['say "hi"']);
  assert.deepEqual(AP.parseArgsString(''), []);
  assert.deepEqual(AP.parseArgsString(null), []);
  assert.ok(Array.isArray(AP.parseArgsString('[not json')));
});

test('Pack3AdminPure env and headers parsers validate inputs', () => {
  assert.deepEqual(AP.parseEnvLines('A=1\n# comment\nBAD-KEY=x\nB=hello=world\n\n'), { A: '1', B: 'hello=world' });
  assert.deepEqual(AP.parseHeadersObject('').value, {});
  assert.equal(AP.parseHeadersObject('{"Authorization":"Bearer x"}').ok, true);
  assert.equal(AP.parseHeadersObject('{bad').ok, false);
  assert.equal(AP.parseHeadersObject('[1,2]').ok, false);
  assert.equal(AP.parseHeadersObject('{"X-Num": 5}').ok, false);
});

test('Pack3AdminPure.buildPaletteItems handles array and map shapes for presets and prompts', () => {
  const base = { threads: [{ id: 't1', title: 'Chat One' }], models: ['m1', 'm2'] };
  const fromArrays = AP.buildPaletteItems({
    ...base,
    paramPresets: [{ name: 'Coding', id: 'builtin-coding' }, { name: 'Creative' }],
    prompts: [{ name: 'summarize', template: 'Sum: {{input}}' }],
    includeActions: false,
  });
  const labels = fromArrays.map((i) => i.kind + ':' + i.label);
  assert.deepEqual(labels, ['Chat:Chat One', 'Model:m1', 'Model:m2', 'Preset:Coding', 'Preset:Creative', 'Prompt:summarize']);

  const fromMaps = AP.buildPaletteItems({
    ...base,
    presets: { Coding: { temperature: 0.2 }, Fast: { temperature: 1 } },
    prompts: { greet: 'Hello {{input}}', verbose: { name: 'verbose', template: 'Long' } },
  });
  assert.ok(fromMaps.some((i) => i.kind === 'Preset' && i.label === 'Fast'));
  assert.ok(fromMaps.some((i) => i.kind === 'Prompt' && i.label === 'greet' && i.data.template === 'Hello {{input}}'));
  const actions = fromMaps.filter((i) => i.kind === 'Action');
  assert.ok(actions.length >= 18);
});

test('Pack3AdminPure.parseEvalItems and formatEvalSuiteText validate and round-trip', () => {
  const raw = '[{"prompt":" 2+2? ","mustInclude":["4","bad"],"reference":"4","extra":true},{"prompt":"p2","mustExclude":["x"]}]';
  const parsed = AP.parseEvalItems(raw);
  assert.equal(parsed.ok, true);
  assert.equal(parsed.items.length, 2);
  assert.equal(parsed.items[0].prompt, '2+2?');
  assert.deepEqual(parsed.items[0].mustInclude, ['4', 'bad']);
  assert.equal(parsed.items[0].extra, undefined);
  const round = AP.parseEvalItems(AP.formatEvalSuiteText(parsed.items));
  assert.equal(round.ok, true);
  assert.deepEqual(round.items, parsed.items);

  assert.equal(AP.parseEvalItems('not json').ok, false);
  assert.equal(AP.parseEvalItems('{}').ok, false);
  assert.equal(AP.parseEvalItems('[{"prompt":""}]').ok, false);
  assert.equal(AP.parseEvalItems('[{"prompt":"x","mustInclude":[1]}]').ok, false);
  assert.equal(AP.parseEvalItems(Array.from({ length: 51 }, (_, i) => ({ prompt: 'p' + i }))).ok, false);
  assert.equal(AP.parseEvalItems([{ prompt: 'direct array' }]).ok, true);
});

test('Pack3AdminPure.compareEvalRuns computes deltas and per-prompt rows', () => {
  const runA = {
    avgScore: 0.5, passRate: 50, avgTokPerSec: 20,
    results: [{ prompt: 'p1', score: 0.4 }, { prompt: 'p2', score: 0.6 }, { prompt: 'onlyA', score: 1 }],
  };
  const runB = {
    avgScore: 0.75, passRate: 62.5, avgTokPerSec: 25.5,
    results: [{ prompt: 'p1', score: 0.9 }, { prompt: 'p2', score: 0.5 }],
  };
  const cmp = AP.compareEvalRuns(runA, runB);
  assert.equal(cmp.avgScoreDelta, 0.25);
  assert.equal(cmp.passRateDelta, 12.5);
  assert.equal(cmp.avgTokPerSecDelta, 5.5);
  assert.equal(cmp.rows.length, 3);
  const r1 = cmp.rows.find((r) => r.prompt === 'p1');
  assert.equal(r1.scoreA, 0.4);
  assert.equal(r1.scoreB, 0.9);
  assert.equal(r1.delta, 0.5);
  const onlyA = cmp.rows.find((r) => r.prompt === 'onlyA');
  assert.equal(onlyA.scoreB, null);
  assert.doesNotThrow(() => AP.compareEvalRuns(null, null));
});

test('pack3_admin.js has no syntax import/export statements and loads with zero DOM globals', () => {
  assert.equal(typeof globalThis.window, 'undefined');
  assert.equal(typeof globalThis.document, 'undefined');
  assert.equal(typeof globalThis.Pack3AdminPure.parseArgsString, 'function');
  assert.doesNotThrow(() => globalThis.Pack3AdminImpl.init && globalThis.Pack3AdminImpl.init({}));
});


test('Pack3Routing real implementation picks rules and fallback order from localStorage and prefs', async () => {
  const fsMod = await import('node:fs');
  const pathMod = await import('node:path');
  const urlMod = await import('node:url');
  const dir = pathMod.dirname(urlMod.fileURLToPath(import.meta.url));
  const store = new Map();
  store.set('cowabunga:routing-rules:v1', JSON.stringify([
    { id: 'r1', keywords: ['poem', 'poetry'], targetModel: 'poet-model', enabled: true },
    { id: 'r2', keywords: ['poem'], targetModel: 'disabled-model', enabled: false },
  ]));
  globalThis.localStorage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };
  globalThis.CowabungaCore = {
    getPrefs: () => ({ routingEnabled: true, fallbackEnabled: true, fallbackModels: ['model-b', 'model-c'] }),
    getModels: () => ['model-a', 'model-b', 'model-c', 'poet-model'],
    getModelObjects: () => [{ id: 'model-a' }, { id: 'model-b' }],
  };
  try {
    const src = fsMod.readFileSync(pathMod.join(dir, '../src/pack3_admin.js'), 'utf8');
    const modUrl = 'data:text/javascript;base64,' + Buffer.from(src + '\n//# sourceURL=pack3-admin-routing-test.js').toString('base64');
    await import(modUrl);
    const pr = globalThis.Pack3Routing;
    assert.equal(typeof pr, 'object');
    assert.equal(pr.pickModel('Write me a poem about the sea', {}, 'model-a'), 'poet-model');
    assert.equal(pr.pickModel('Just arithmetic please', {}, 'model-a'), 'model-a');
    assert.deepEqual(pr.fallbacks('model-a', {}), ['model-b', 'model-c']);
    assert.deepEqual(pr.fallbacks('model-b', {}), ['model-c']);
    assert.equal(pr.pickModel('poem', { routingEnabled: false }, 'model-a'), 'model-a');
  } finally {
    delete globalThis.Pack3Routing;
    delete globalThis.Pack3RoutingPure;
    delete globalThis.localStorage;
    delete globalThis.CowabungaCore;
  }
});
