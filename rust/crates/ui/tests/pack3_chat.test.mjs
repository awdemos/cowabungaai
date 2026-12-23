import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';

const srcUrl = new URL('../src/pack3_chat.js', import.meta.url);
const src = readFileSync(srcUrl, 'utf8');

await import(`data:text/javascript;base64,${Buffer.from(src).toString('base64')}`);

assert.ok(!src.includes('\u2014'), 'pack3_chat.js must not contain em-dash characters');
let externalLogic = null;
try {
  const logicSrc = readFileSync(new URL('../src/pack3_logic.js', import.meta.url), 'utf8');
  if (logicSrc.includes('validateJsonSchema')) {
    const mod = await import(`data:text/javascript;base64,${Buffer.from(logicSrc).toString('base64')}`);
    if (typeof mod.validateJsonSchema === 'function') {
      externalLogic = mod;
      globalThis.Pack3Logic = mod.Pack3Logic || mod;
    }
  }
} catch (_) {
  // F3 logic module not finished or loadable yet; local checks below still cover presets.
}

const P = globalThis.Pack3ChatPure;
const Chat = globalThis.Pack3ChatImpl;
const dispatch = globalThis.CowabungaPack3;

function minimalValidate(value, schema) {
  if (!schema || typeof schema !== 'object') return { valid: true, errors: [] };
  const errors = [];
  const types = Array.isArray(schema.type) ? schema.type : schema.type ? [schema.type] : [];
  if (types.length) {
    const t = types[0];
    const okType = t === 'object' ? value !== null && typeof value === 'object' && !Array.isArray(value)
      : t === 'array' ? Array.isArray(value)
        : t === 'integer' ? Number.isInteger(value)
          : t === 'null' ? value === null
            : typeof value === t;
    if (!okType) {
      errors.push(`expected ${t}`);
      return { valid: false, errors };
    }
  }
  if (Array.isArray(schema.enum) && !schema.enum.some((e) => JSON.stringify(e) === JSON.stringify(value))) {
    errors.push('enum mismatch');
  }
  if (typeof schema.minimum === 'number' && value < schema.minimum) errors.push('minimum');
  if (typeof schema.maximum === 'number' && value > schema.maximum) errors.push('maximum');
  if (schema.type === 'object' || (value && typeof value === 'object' && !Array.isArray(value))) {
    for (const req of schema.required || []) {
      if (!(req in value)) errors.push(`missing ${req}`);
    }
    for (const [k, sub] of Object.entries(schema.properties || {})) {
      if (k in value) {
        const r = minimalValidate(value[k], sub);
        errors.push(...r.errors);
      }
    }
  }
  if (Array.isArray(value) && schema.items) {
    for (const item of value) errors.push(...minimalValidate(item, schema.items).errors);
  }
  return { valid: errors.length === 0, errors };
}

function validatePreset(value, schema) {
  const fn = externalLogic?.validateJsonSchema || globalThis.Pack3Logic?.validateJsonSchema || minimalValidate;
  return fn(value, schema);
}

test('module attaches globals without touching DOM in Node', () => {
  assert.equal(typeof window, 'undefined');
  assert.equal(typeof document, 'undefined');
  assert.ok(Chat && typeof Chat === 'object');
  assert.ok(dispatch && typeof dispatch === 'object');
  assert.ok(P && typeof P === 'object');
  assert.equal(Chat.init(null), true);
  assert.equal(Chat.init(null), true);
  for (const key of [
    'handleSlash', 'handleWebSearchRequest', 'onComposerSubmitDuringStream', 'getExtraTools',
    'approveToolCall', 'executeTool', 'buildExtraBody', 'decorateMessageBubble',
    'onStreamProgress', 'onTurnComplete', 'onComposerInput', 'onComposerKeydown', 'openCommandPalette',
  ]) {
    assert.equal(typeof dispatch[key], 'function', `dispatcher missing ${key}`);
  }
});

test('feedbackKeyFor is deterministic, bounded, and distinct', () => {
  const k1 = P.feedbackKeyFor('thread1', 'branch1', 3, 'Hello world');
  const k2 = P.feedbackKeyFor('thread1', 'branch1', 3, 'Hello world');
  assert.equal(k1, k2);
  assert.ok(k1.length <= 300);
  assert.notEqual(k1, P.feedbackKeyFor('thread1', 'branch1', 4, 'Hello world'));
  assert.notEqual(k1, P.feedbackKeyFor('thread1', 'branch1', 3, 'Hello world!'));
  assert.notEqual(k1, P.feedbackKeyFor('thread2', 'branch1', 3, 'Hello world'));
  const longId = 't'.repeat(1000);
  const longKeyA = P.feedbackKeyFor(longId, longId, 2, 'content A');
  const longKeyB = P.feedbackKeyFor(longId, longId, 2, 'content B');
  assert.ok(longKeyA.length <= 300);
  assert.notEqual(longKeyA, longKeyB);
});

test('precedingUserContent finds nearest preceding user text', () => {
  const messages = [
    { role: 'user', content: 'First question' },
    { role: 'assistant', content: 'First answer' },
    { role: 'user', content: [{ type: 'text', text: 'Second ' }, { type: 'image_url', url: 'x' }, { type: 'text', text: 'question' }] },
    { role: 'assistant', content: 'Second answer' },
    { role: 'tool', content: 'tool output' },
    { role: 'assistant', content: 'Tool followup' },
  ];
  assert.equal(P.precedingUserContent(messages, 0), '');
  assert.equal(P.precedingUserContent(messages, 1), 'First question');
  assert.equal(P.precedingUserContent(messages, 3), 'Second question');
  assert.equal(P.precedingUserContent(messages, 6), 'Second question');
  assert.equal(P.precedingUserContent([], 0), '');
  assert.equal(P.precedingUserContent(null, 4), '');
});

test('webOptsPayloadFromThread maps camelCase to snake_case and omits empties', () => {
  const def = P.webOptsPayloadFromThread({ webSearchOpts: {} });
  assert.deepEqual(def, { max_results: 5, fetch_full: true, redact_pii: true });
  assert.ok(!('allowed_domains' in def));
  assert.ok(!('blocked_domains' in def));
  assert.ok(!('time_range' in def));
  assert.ok(!('strict_sources' in def));

  const full = P.webOptsPayloadFromThread({
    webSearchOpts: {
      maxResults: 25,
      allowedDomains: ['Docs.RS', 'bad domain!', 'github.com'],
      blockedDomains: ['spam.example'],
      timeRange: 'week',
      fetchFull: false,
      strictSources: true,
      redactPii: false,
    },
  });
  assert.deepEqual(full, {
    max_results: 8,
    allowed_domains: ['docs.rs', 'github.com'],
    blocked_domains: ['spam.example'],
    time_range: 'week',
    fetch_full: false,
    redact_pii: false,
  });
  assert.equal(P.webOptsPayloadFromThread({ webSearchOpts: { maxResults: 0 } }).max_results, 1);
});

test('normalizeWebOpts merges partial and invalid input safely', () => {
  const n = P.normalizeWebOpts({ maxResults: 'not-a-number', timeRange: 'decade', fetchFull: false, allowedDomains: 'a.com, b.org' });
  assert.equal(n.maxResults, 5);
  assert.equal(n.timeRange, '');
  assert.equal(n.fetchFull, false);
  assert.equal(n.redactPii, true);
  assert.equal(n.strictSources, false);
  assert.deepEqual(n.allowedDomains, ['a.com', 'b.org']);
  assert.deepEqual(P.normalizeWebOpts(null), P.DEFAULT_WEB_OPTS ? { ...P.DEFAULT_WEB_OPTS } : n);
});

test('buildSearchContextBlock formats numbered sources and strict toggle', () => {
  const sources = [
    { title: 'Rust Docs', url: 'https://docs.rs/abc', content: 'A'.repeat(9000) },
    { title: 'GitHub', url: 'https://github.com/x/y', content: 'Short content' },
  ];
  const normal = P.buildSearchContextBlock(sources, false, 'rust docs');
  assert.ok(normal.includes('[1]') && normal.includes('[2]'));
  assert.ok(normal.includes('Title: Rust Docs'));
  assert.ok(normal.includes('URL: https://docs.rs/abc'));
  assert.ok(normal.includes('Content:'));
  assert.ok(normal.includes('Short content'));
  assert.ok(!normal.includes('A'.repeat(9000)), 'long source content must be truncated');
  assert.ok(!normal.includes('Answer ONLY using information in the sources'));
  assert.match(normal, /cite sources inline/i);

  const strict = P.buildSearchContextBlock(sources, true, 'rust docs');
  assert.ok(strict.includes('Answer ONLY using information in the sources'));
  assert.match(strict, /\[1\]/);
});

test('buildCouncilSynthesisPrompt includes question, drafts, and error notes', () => {
  const text = P.buildCouncilSynthesisPrompt('What is 2+2?', [
    { model: 'alpha', text: 'It is 4.' },
    { model: 'beta', text: '', error: 'connection timeout' },
  ]);
  assert.ok(text.includes('What is 2+2?'));
  assert.ok(text.includes('Draft from alpha:\nIt is 4.'));
  assert.ok(text.includes('Draft from beta'));
  assert.ok(text.includes('connection timeout'));
  assert.match(text, /do not fabricate/i);
});

test('buildShareSnapshot filters roles and strips private fields', () => {
  const thread = {
    id: 'private-id',
    title: 'My Chat',
    model: 'm1',
    systemPrompt: 'Be helpful',
    secretToken: 'hidden',
    messages: [
      { role: 'user', content: 'Hi', bookmarked: true, privateNote: 'x' },
      { role: 'user', content: '   ' },
      { role: 'tool', content: 'tool stuff' },
      {
        role: 'assistant', content: 'Hello!', reasoning: 'thinking', model: 'm2', stats: { tokPerSec: 50 },
        sources: [{ title: 'Ref', url: 'https://example.com/a', secretField: 'drop' }],
      },
    ],
  };
  const snap = P.buildShareSnapshot(thread, thread.messages);
  assert.equal(snap.title, 'My Chat');
  assert.equal(snap.model, 'm1');
  assert.equal(snap.systemPrompt, 'Be helpful');
  assert.equal(snap.messages.length, 2);
  assert.deepEqual(snap.messages[0], { role: 'user', content: 'Hi' });
  const asst = snap.messages[1];
  assert.equal(asst.content, 'Hello!');
  assert.equal(asst.reasoning, 'thinking');
  assert.equal(asst.model, 'm2');
  assert.ok(Array.isArray(asst.sources) && asst.sources.length === 1);
  assert.equal(asst.sources[0].url, 'https://example.com/a');
  assert.equal(asst.sources[0].secretField, undefined);
  assert.equal(asst.stats, undefined);
  assert.equal(snap.secretToken, undefined);
  assert.equal('id' in snap, false);
  assert.deepEqual(P.buildShareSnapshot({ title: 'Empty' }, []).messages, []);
});

test('computeRms handles empty, silence, and square waves', () => {
  assert.equal(P.computeRms([]), 0);
  assert.equal(P.computeRms(new Float32Array(32)), 0);
  assert.ok(Math.abs(P.computeRms(new Float32Array(100).fill(0.5)) - 0.5) < 1e-9);
  assert.ok(Math.abs(P.computeRms([0.5, -0.5, 0.5, -0.5]) - 0.5) < 1e-9);
});

test('computeNextVadState full utterance transitions and boundary timing', () => {
  const opts = { speechThreshold: 0.018, silenceMs: 900, minSpeechMs: 400 };
  const silence = { speaking: false, startedAt: null, lastVoiceAt: null, utteranceStart: null };

  const s0 = P.computeNextVadState(silence, 0.001, 500, opts);
  assert.equal(s0.event, 'none');
  assert.equal(s0.state.speaking, false);

  const s1 = P.computeNextVadState(s0.state, 0.2, 1000, opts);
  assert.equal(s1.event, 'speech_start');
  assert.equal(s1.state.speaking, true);
  assert.equal(s1.state.startedAt, 1000);

  const s2 = P.computeNextVadState(s1.state, 0.2, 1400, opts);
  assert.equal(s2.event, 'none');
  assert.equal(s2.state.speaking, true);
  assert.equal(s2.state.startedAt, 1000);
  assert.equal(s2.state.lastVoiceAt, 1400);

  const beforeBoundary = P.computeNextVadState(s2.state, 0.0, 2299, opts);
  assert.equal(beforeBoundary.event, 'none');
  assert.equal(beforeBoundary.state.speaking, true);

  // Exact boundaries: nowMs - lastVoiceAt = 900 (silenceMs) and lastVoiceAt - startedAt = 400 (minSpeechMs).
  const done = P.computeNextVadState(beforeBoundary.state, 0, 2300, opts);
  assert.equal(done.event, 'utterance_complete');
  assert.deepEqual(done.state, silence);
  const after = P.computeNextVadState(done.state, 0, 2600, opts);
  assert.equal(after.event, 'none');
  assert.equal(after.state.speaking, false);
});

test('computeNextVadState discards short clicks without emitting utterance_complete', () => {
  const opts = { speechThreshold: 0.018, silenceMs: 900, minSpeechMs: 400 };
  const clickStart = P.computeNextVadState(null, 0.5, 1000, opts);
  assert.equal(clickStart.event, 'speech_start');
  const clickEnd = P.computeNextVadState(clickStart.state, 0.1, 1050, opts);
  assert.equal(clickEnd.event, 'none');
  // Silence past 1050 + 900: duration lastVoiceAt - startedAt = 50ms < 400ms minSpeechMs
  const discarded = P.computeNextVadState(clickEnd.state, 0.0, 2000, opts);
  assert.equal(discarded.event, 'none');
  assert.equal(discarded.state.speaking, false);
  assert.deepEqual(discarded.state, { speaking: false, startedAt: null, lastVoiceAt: null, utteranceStart: null });
});

test('pcmToWav local helper writes valid PCM16 RIFF/WAVE header and samples', () => {
  const pcm = P.pcmToWavBytes || P.pcmToWav;
  const samples = new Float32Array([0, 0.5, -0.5, 1, -1]);
  const bytes = pcm(samples, 16000);
  assert.ok(bytes instanceof Uint8Array);
  assert.equal(bytes.length, 44 + samples.length * 2);
  const ascii = (off, len) => String.fromCharCode(...bytes.subarray(off, off + len));
  assert.equal(ascii(0, 4), 'RIFF');
  assert.equal(ascii(8, 4), 'WAVE');
  assert.equal(ascii(36, 4), 'data');
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  assert.equal(view.getUint32(4, true), 36 + samples.length * 2);
  assert.equal(view.getUint32(24, true), 16000);
  assert.equal(view.getUint16(22, true), 1);
  assert.equal(view.getUint16(34, true), 16);
  assert.equal(view.getUint32(40, true), samples.length * 2);
  assert.equal(view.getInt16(44, true), 0);
  assert.equal(view.getInt16(46, true), 16384);
  assert.equal(view.getInt16(48, true), -16384);
});

test('downsampleBuffer downsamples by factor 3 and interpolates', () => {
  const input = new Float32Array(Array.from({ length: 30 }, (_, i) => i * 0.25));
  const out = P.downsampleBuffer(input, 48000, 16000);
  assert.ok(out instanceof Float32Array);
  assert.equal(out.length, 10);
  for (let i = 0; i < 10; i++) assert.equal(out[i], input[i * 3]);
  const same = P.downsampleBuffer(input, 16000, 16000);
  assert.notEqual(same, input);
  assert.deepEqual(Array.from(same), Array.from(input));
  const interp = P.downsampleBuffer(new Float32Array([0, 10]), 2000, 4000);
  assert.ok(Math.abs(interp[1] - 5) < 1e-6);
});

test('toBase64 handles multi-chunk buffers above 65536 bytes without overflow', () => {
  const bytes = new Uint8Array(200000);
  for (let i = 0; i < bytes.length; i++) bytes[i] = (i * 37) % 256;
  const b64 = P.toBase64(bytes);
  assert.equal(b64, Buffer.from(bytes).toString('base64'));
  const roundTrip = new Uint8Array(Buffer.from(b64, 'base64'));
  assert.equal(roundTrip.length, bytes.length);
  assert.equal(roundTrip[123456], bytes[123456]);
  assert.equal(P.toBase64(new Uint8Array(0)), '');

  const wavB64 = P.encodeWavBase64(new Float32Array([0.1, 0.2, -0.1]), 16000);
  const decoded = Buffer.from(wavB64, 'base64');
  assert.equal(decoded.subarray(0, 4).toString('ascii'), 'RIFF');
});

test('conversationTranscript formats roles and truncates very long turns', () => {
  const transcript = P.conversationTranscript([
    { role: 'user', content: 'Please explain closures.' },
    { role: 'assistant', content: 'Closures capture scope.', reasoning: 'hidden' },
    { role: 'user', content: 'x'.repeat(50000) },
    { role: 'user', content: [{ type: 'text', text: 'part one' }, { text: 'part two' }] },
  ]);
  assert.ok(transcript.includes('User: Please explain closures.'));
  assert.ok(transcript.includes('Assistant: Closures capture scope.'));
  assert.ok(transcript.includes('part one part two'));
  assert.ok(transcript.length < 12000);
  assert.ok(transcript.includes('[turn truncated]'));
});

test('buildTemplateVarFormFields lists custom vars once and input last when present', () => {
  const fields = P.buildTemplateVarFormFields('Dear {{name}}, write about {{topic}} in {{ name }} tone. {{input}}');
  assert.deepEqual(fields.map((f) => f.name), ['name', 'topic', 'input']);
  const noInput = P.buildTemplateVarFormFields('Only {{tone}} here');
  assert.deepEqual(noInput.map((f) => f.name), ['tone']);
});

test('jsonSchemaPresets schemas validate positive and negative samples', () => {
  const summary = P.jsonSchemaPresets.summary;
  const review = P.jsonSchemaPresets.review;
  assert.ok(summary && review && typeof summary === 'object');
  assert.equal(validatePreset({ title: 'T', summary: 'S', key_points: ['a', 'b'], sentiment: 'neutral' }, summary).valid, true);
  assert.equal(validatePreset({ title: 'T', summary: 'S' }, summary).valid, false);
  assert.equal(validatePreset({ title: 'T', summary: 'S', key_points: ['a'], sentiment: 'angry' }, summary).valid, false);

  assert.equal(validatePreset({
    summary: 'Looks good', issues: [{ severity: 'low', description: 'minor nit', file: 'a.js' }], overall_rating: 4,
  }, review).valid, true);
  assert.equal(validatePreset({ summary: 'Bad' }, review).valid, false);
  assert.equal(validatePreset({
    summary: 'Bad', issues: [], overall_rating: 12,
  }, review).valid, false);
  assert.equal(validatePreset({
    summary: 'Custom', issues: [{ severity: 'info', description: 'note' }], overall_rating: 5,
  }, review).valid, true);
});

test('stripCodeForSpeech cleans markdown and dispatcher onTurnComplete survives throws', () => {
  const cleaned = P.stripCodeForSpeech('Hello **world** [link](https://x.test) `code`\n```js\nsecret();\n```');
  assert.ok(cleaned.includes('Hello world'));
  assert.ok(!cleaned.includes('secret()'));
  assert.ok(!cleaned.includes('https://x.test'));

  const prevAdmin = globalThis.Pack3AdminImpl;
  const origComplete = Chat.onTurnComplete;
  try {
    globalThis.Pack3AdminImpl = { onTurnComplete: async () => { throw new Error('admin boom'); } };
    Chat.onTurnComplete = () => { throw new Error('chat boom'); };
    assert.doesNotThrow(() => dispatch.onTurnComplete({ threadId: 't', reason: 'done' }));
  } finally {
    globalThis.Pack3AdminImpl = prevAdmin;
    Chat.onTurnComplete = origComplete;
  }
});

test('dispatcher handles missing Pack3AdminImpl safely', async () => {
  const prevAdmin = globalThis.Pack3AdminImpl;
  const origChatSlash = Chat.handleSlash;
  globalThis.Pack3AdminImpl = undefined;
  try {
    assert.deepEqual(dispatch.getExtraTools({}), []);
    assert.equal(await dispatch.approveToolCall('foo', '{}', {}), false);
    assert.match(await dispatch.executeTool('foo', '{}', {}), /unavailable/i);
    assert.equal(dispatch.openCommandPalette(), false);
    assert.equal(dispatch.buildExtraBody({ responseFormat: { type: 'json_object' } }).response_format.type, 'json_object');
    assert.equal(dispatch.onComposerKeydown({ key: 'ArrowDown' }), false);

    Chat.handleSlash = async () => false;
    assert.equal(await dispatch.handleSlash('unknowncmd', ''), false);
  } finally {
    Chat.handleSlash = origChatSlash;
    globalThis.Pack3AdminImpl = prevAdmin;
  }
});

test('dispatcher delegates to Pack3AdminImpl with dedupe, cap, and fallbacks', async () => {
  const prevAdmin = globalThis.Pack3AdminImpl;
  const origSlash = Chat.handleSlash;
  const origExtraBody = Chat.buildExtraBody;
  let adminSlashCalls = 0;
  let paletteCalled = 0;

  const tools = Array.from({ length: 20 }, (_, i) => ({
    type: 'function',
    function: { name: `tool_${i % 15}`, description: `t${i}`, parameters: { type: 'object' } },
  }));
  // Make sure first 14 names unique by constructing explicit duplicates of first 3.
  const mixedTools = [
    { type: 'function', function: { name: 'alpha', description: 'a', parameters: { type: 'object' } } },
    { type: 'function', function: { name: 'alpha', description: 'dup', parameters: { type: 'object' } } },
    ...Array.from({ length: 20 }, (_, i) => ({ type: 'function', function: { name: `t_${i}`, parameters: { type: 'object' } } })),
  ];
  void tools;

  globalThis.Pack3AdminImpl = {
    getExtraTools: () => mixedTools,
    approveToolCall: async (name) => name === 'ok_tool',
    executeTool: async (name, argsJson) => `ran ${name} ${argsJson}`,
    buildExtraBody: () => ({ custom_admin_key: 7 }),
    handleSlash: async (name) => {
      adminSlashCalls++;
      return name === 'admin_cmd' ? { replace: 'admin text' } : false;
    },
    openCommandPalette: () => { paletteCalled++; },
  };
  try {
    const extra = dispatch.getExtraTools({});
    assert.equal(extra.length, 12);
    assert.equal(new Set(extra.map((t) => t.function.name)).size, 12);
    assert.equal(extra[0].function.name, 'alpha');

    assert.equal(await dispatch.approveToolCall('ok_tool', '{}', {}), true);
    assert.equal(await dispatch.approveToolCall('other', '{}', {}), false);
    assert.equal(await dispatch.executeTool('t_1', '{"a":1}', {}), 'ran t_1 {"a":1}');
    assert.equal(dispatch.openCommandPalette(), true);
    assert.equal(paletteCalled, 1);

    Chat.handleSlash = async (name) => (name === 'chat_cmd' ? true : false);
    assert.equal(await dispatch.handleSlash('chat_cmd', ''), true);
    assert.equal(adminSlashCalls, 0);
    assert.deepEqual(await dispatch.handleSlash('admin_cmd', ''), { replace: 'admin text' });
    assert.equal(adminSlashCalls, 1);

    Chat.buildExtraBody = () => ({ response_format: { type: 'json_object' } });
    assert.deepEqual(dispatch.buildExtraBody({}), {
      response_format: { type: 'json_object' },
      custom_admin_key: 7,
    });
  } finally {
    globalThis.Pack3AdminImpl = prevAdmin;
    Chat.handleSlash = origSlash;
    Chat.buildExtraBody = origExtraBody;
  }
});

test('Chat pure-backed hook methods behave safely in Node', async () => {
  assert.equal(await Chat.handleSlash('nonexistent-slash', ''), false);
  assert.deepEqual(Chat.buildExtraBody({}), {});
  assert.deepEqual(Chat.buildExtraBody({ responseFormat: { type: 'json_object' } }), { response_format: { type: 'json_object' } });
  assert.equal(Chat.onComposerKeydown({ key: 'Enter' }), false);
  assert.equal(await dispatch.handleWebSearchRequest('   '), true);
});


test('Prompt editor pure variable collection and preview rendering handle duplicates, proto keys, and $ patterns literally', () => {
  const P = globalThis.Pack3ChatPure;
  assert.deepEqual(P.collectTemplateVarNames('Hello {{name}} {{ name }} {{input}} {{__proto__}} {{bad}}'), ['name', 'input', 'bad']);
  assert.deepEqual(P.collectTemplateVarNames('No vars here'), []);
  const vals = { audience: 'devs', note: 'cost is $& and $\'`$,', input: 'abc' };
  const out = P.renderPromptPreview('To {{audience}}: {{note}} / missing={{missing}} / in={{input}}', vals);
  assert.equal(out, 'To devs: cost is $& and $\'`$, / missing= / in=abc');
});

test('Prompt editor revision history push dedupes consecutive, caps at 20, and restores safely', () => {
  const P = globalThis.Pack3ChatPure;
  let h = [];
  h = P.pushPromptRevision(h, 'p', 'v1', 100);
  assert.equal(h.length, 1);
  h = P.pushPromptRevision(h, 'p', 'v1', 200);
  assert.equal(h.length, 1, 'identical consecutive template not duplicated');
  h = P.pushPromptRevision(h, 'p', 'v2', 300);
  assert.equal(h.length, 2);
  assert.equal(h[0].template, 'v2');
  const restored = P.restorePromptRevision(h, 1);
  assert.deepEqual(restored, { name: 'p', template: 'v1', savedAt: 100 });
  assert.equal(P.restorePromptRevision(h, -1), null);
  assert.equal(P.restorePromptRevision(h, 99), null);
  assert.equal(P.restorePromptRevision(null, 0), null);
  let many = [];
  for (let i = 0; i < 30; i += 1) many = P.pushPromptRevision(many, 'p', `tpl-${i}`, i);
  assert.equal(many.length, 20);
  assert.equal(many[0].template, 'tpl-29');
});

test('Prompt editor name normalization accepts slash-safe names and rejects invalid ones', () => {
  const P = globalThis.Pack3ChatPure;
  assert.equal(P.normalizePromptNameInput('  My_Slash-1 '), 'my_slash-1');
  assert.equal(P.normalizePromptNameInput('bad name'), null);
  assert.equal(P.normalizePromptNameInput(''), null);
  assert.equal(P.normalizePromptNameInput('a'.repeat(41)), null);
  assert.equal(P.normalizePromptNameInput('ok-name_2'), 'ok-name_2');
});
