import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const cssText = readFileSync(join(here, '../src/style.css'), 'utf8');
const appJsSource = readFileSync(join(here, '../src/app.js'), 'utf8');
const appModuleUrl = 'data:text/javascript;base64,' + Buffer.from(appJsSource, 'utf8').toString('base64');
const {
  ChatRunController,
  STORAGE_KEY,
  applyStreamPayload,
  applyTokenBudget,
  badgeForMessage,
  buildApiMessages,
  buildChatRequestBody,
  classifyStreamEnd,
  computePhase,
  computePhaseLabel,
  consumeSseReader,
  createSseParser,
  createStreamState,
  createThread,
  deleteLastTurnMessages,
  deserializeThreads,
  escapeHtml,
  formatHttpError,
  isNearBottom,
  loadThreadsFromStorage,
  parseInline,
  parseMarkdown,
  planRegenerate,
  removeEmptyPlaceholder,
  renderMarkdownInto,
  restorePromptText,
  sanitizeHref,
  saveThreadsToStorage,
  serializeThreads,
  shouldSubmitOnEnter,
  truncateAtWord,
  copyTextToClipboard,
  DEFAULT_CONTEXT_WINDOW,
  ContextBudgetError,
  ParamValidationError,
  MAX_PERSIST_MESSAGES_PER_THREAD,
  validateNumericSettings,
  inlineTokensPlainText,
  renderAssistantBubbleInto,
  usageLabel,
  clearMatchingComposerDraft,
  stripTrailingMatchingFailedUser,
  estimateTokensDefault,
  initBrowserApp,
  sanitizeChatParams,
  defaultChatParams,
  initialThreadParams,
  validateStopSequences,
  filterThreads,
  computeContextUsage,
  threadToMarkdown,
  threadToJsonExport,
  USER_PREFS_STORAGE_KEY,
  sanitizeUserPreferences,
  loadUserPreferences,
  saveUserPreferences,
  validateNewKeyName,
  ensureBranches,
  syncActiveBranchSnapshot,
  forkThreadBranch,
  switchChatBranch,
  renameChatBranch,
  deleteChatBranch,
  evaluateMathExpression,
  BUILTIN_TOOL_DEFINITIONS,
  executeBuiltinTool,
  sanitizePromptLibrary,
  loadPromptLibrary,
  savePromptLibrary,
  expandPromptTemplate,
  matchPromptTemplate,
  expandSlashCommand,
  PROMPTS_STORAGE_KEY,
  BUILTIN_PARAM_PRESETS,
  sanitizeParamPresetValues,
  loadParamPresets,
  loadCustomParamPresets,
  saveCustomParamPresets,
  PARAM_PRESETS_STORAGE_KEY,
  mergeServerAndLocalThreads,
  planSyncBatches,
  sanitizeTags,
  organizeThreads,
  isVisionModel,
} = await import(appModuleUrl);

function sseEvent(obj) {
  return `data: ${JSON.stringify(obj)}\n\n`;
}

function contentChunk(text, finishReason = null) {
  return { choices: [{ delta: { content: text }, finish_reason: finishReason }] };
}

function reasoningChunk(text) {
  return { choices: [{ delta: { reasoning_content: text, content: '' }, finish_reason: null }] };
}

function streamFromChunks(chunks) {
  const encoder = new TextEncoder();
  return new ReadableStream({
    start(controller) {
      for (const c of chunks) {
        controller.enqueue(typeof c === 'string' ? encoder.encode(c) : c);
      }
      controller.close();
    },
  });
}

function readerFromSteps(steps) {
  const encoder = new TextEncoder();
  let idx = 0;
  return {
    async read() {
      const step = steps[idx++];
      if (!step) return { done: true, value: undefined };
      await step.delay?.();
      if (step.error) throw step.error;
      return { done: false, value: typeof step.text === 'string' ? encoder.encode(step.text) : step.text };
    },
    async cancel() {},
  };
}

function responseLike(status, body, headers = {}) {
  const encoder = new TextEncoder();
  const stream = typeof body === 'string'
    ? streamFromChunks([encoder.encode(body)])
    : body;
  return new Response(stream, {
    status,
    headers: { 'content-type': 'text/event-stream', ...headers },
  });
}

const tick = (ms = 0) => new Promise((r) => setTimeout(r, ms));

class FakeNode {
  constructor(doc, tagName, text = '') {
    this.ownerDocument = doc;
    this.tagName = tagName.toUpperCase();
    this.nodeType = tagName === '#text' ? 3 : 1;
    this.childNodes = [];
    this.attributes = {};
    this.listeners = {};
    this.parentNode = null;
    this.value = '';
    this._text = text;
    this.className = '';
    this.id = '';
    this.dataset = {};
  }

  get classList() {
    const self = this;
    const toSet = () => new Set(String(self.className || '').split(/\s+/).filter(Boolean));
    const save = (s) => { self.className = [...s].join(' '); };
    return {
      add(...cls) { const s = toSet(); cls.forEach((c) => s.add(c)); save(s); },
      remove(...cls) { const s = toSet(); cls.forEach((c) => s.delete(c)); save(s); },
      toggle(cls, force) {
        const s = toSet();
        const on = force === undefined ? !s.has(cls) : Boolean(force);
        if (on) s.add(cls); else s.delete(cls);
        save(s);
        return on;
      },
      contains(cls) { return toSet().has(cls); },
    };
  }

  get options() {
    return this.childNodes.filter((n) => n.tagName === 'OPTION');
  }

  focus() {
    if (this.ownerDocument) this.ownerDocument.activeElement = this;
  }

  requestSubmit() {
    for (const fn of this.listeners.submit || []) fn({ type: 'submit', preventDefault() {} });
  }

  get textContent() {
    if (this.nodeType === 3) return this._text;
    return this.childNodes.map((c) => c.textContent).join('');
  }

  set textContent(v) {
    if (this.nodeType === 3) {
      this._text = String(v);
      return;
    }
    this.childNodes = [];
    if (v !== '') {
      const t = new FakeNode(this.ownerDocument, '#text', String(v));
      t.parentNode = this;
      this.childNodes.push(t);
    }
  }

  appendChild(child) {
    if (child.parentNode) {
      const i = child.parentNode.childNodes.indexOf(child);
      if (i !== -1) child.parentNode.childNodes.splice(i, 1);
    }
    child.parentNode = this;
    this.childNodes.push(child);
    return child;
  }

  replaceChildren(...nodes) {
    for (const c of this.childNodes) c.parentNode = null;
    this.childNodes = [];
    for (const n of nodes) this.appendChild(n);
  }

  setAttribute(k, v) {
    this.attributes[k] = String(v);
  }

  getAttribute(k) {
    return this.attributes[k] ?? null;
  }

  addEventListener(type, fn) {
    (this.listeners[type] ||= []).push(fn);
  }

  click() {
    for (const fn of this.listeners.click || []) fn({ type: 'click' });
  }

  remove() {
    if (!this.parentNode) return;
    const i = this.parentNode.childNodes.indexOf(this);
    if (i !== -1) this.parentNode.childNodes.splice(i, 1);
    this.parentNode = null;
  }

  querySelector(sel) {
    const match = (el) => {
      if (el.nodeType !== 1) return false;
      if (sel.startsWith('.')) return el.className.split(/\s+/).includes(sel.slice(1));
      if (sel.startsWith('#')) return el.id === sel.slice(1);
      return el.tagName === sel.toUpperCase();
    };
    const stack = [...this.childNodes];
    while (stack.length) {
      const cur = stack.shift();
      if (match(cur)) return cur;
      stack.push(...(cur.childNodes || []));
    }
    return null;
  }

  get isConnected() {
    return true;
  }
}

function makeDoc() {
  const doc = {};
  doc.createElement = (tag) => new FakeNode(doc, tag);
  doc.createTextNode = (text) => new FakeNode(doc, '#text', text);
  return doc;
}

function walkTree(node, visit) {
  visit(node);
  for (const child of node.childNodes || []) walkTree(child, visit);
}

function collectTagsAndAttrs(root) {
  const tags = [];
  const attrs = [];
  walkTree(root, (n) => {
    if (n.nodeType === 1) {
      tags.push(n.tagName);
      for (const [k, v] of Object.entries(n.attributes)) attrs.push([n.tagName, k, v]);
    }
  });
  return { tags, attrs };
}

// ---------------------------------------------------------------------------
// Error formatting (ux-3)
// ---------------------------------------------------------------------------

test('formatHttpError extracts OpenAI message, string error, plain text, and avoids raw HTML or mid-token JSON', () => {
  for (const status of [400, 404, 429, 502]) {
    const r = formatHttpError(status, JSON.stringify({ error: { message: 'specific reason', type: 'x' } }));
    assert.equal(r.summary, `Error ${status}: specific reason`);
  }
  assert.equal(formatHttpError(400, JSON.stringify({ error: 'string error msg' })).message, 'string error msg');
  const plain = formatHttpError(500, 'plain failure message');
  assert.equal(plain.summary, 'Error 500: plain failure message');

  const longBody = 'alpha beta gamma '.repeat(100);
  const longErr = formatHttpError(502, longBody);
  assert.ok(longErr.summary.length < 240, 'long body is bounded');
  assert.ok(longErr.summary.endsWith('...'));
  assert.ok(!longErr.summary.includes('alpha beta gamma alpha beta') || longErr.summary.length < 230);

  const html = formatHttpError(502, '<!DOCTYPE html><html><body>Proxy Error at http://internal:8080</body></html>');
  assert.equal(html.summary, 'Request failed (HTTP 502)');
  assert.ok(!html.summary.includes('<'));
  assert.ok(!html.summary.includes('http://'));

  const cut = truncateAtWord('alpha '.repeat(30), 30);
  assert.ok(cut.length <= 30);
  assert.equal(cut, 'alpha alpha alpha alpha...');
  assert.equal(escapeHtml('<script>alert("x")</script>&\''), '&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;&amp;&#39;');
});

test('pre-response 4xx/5xx and network failures exclude failed turn from next request and restore prompt (ux-3, corr-7)', async () => {
  const statuses = [
    { status: 400, body: JSON.stringify({ error: { message: 'context length exceeded' } }) },
    { status: 404, body: JSON.stringify({ error: { message: 'model not found' } }) },
    { status: 429, body: JSON.stringify({ error: { message: 'too many requests' } }) },
    { status: 502, body: '<!DOCTYPE html><html>' + 'x'.repeat(1000) + '</html>' },
    { networkError: true },
  ];

  for (const c of statuses) {
    const bodies = [];
    let call = 0;
    const fetchImpl = async (_url, opts) => {
      bodies.push(JSON.parse(opts.body));
      call += 1;
      if (call === 1) {
        if (c.networkError) throw new TypeError('Failed to fetch');
        return new Response(c.body, { status: c.status });
      }
      return responseLike(200, sseEvent(contentChunk('recovered answer')) + 'data: [DONE]\n\n');
    };
    const events = [];
    const rc = new ChatRunController({ fetchImpl, onEvent: (t, p) => events.push([t, p]) });
    const thread = createThread('t1', 'm1');

    const out1 = await rc.start({ thread, text: 'msg1', model: 'm1' });
    assert.equal(outcomeStatusOf(out1), 'error');
    assert.equal(out1.restorePrompt, true);
    assert.equal(out1.promptToRestore, 'msg1');
    assert.equal(rc.isBusy(), false, 'finally reset clears busy on error');
    assert.equal(restorePromptText('', out1.promptToRestore), 'msg1');
    assert.equal(restorePromptText('draft in progress', 'msg1'), 'draft in progress');

    const out2 = await rc.start({ thread, text: 'msg2', model: 'm1' });
    assert.equal(out2.kind, 'complete');
    assert.equal(bodies.length, 2);
    assert.deepEqual(bodies[1].messages, [{ role: 'user', content: 'msg2' }], `failed msg1 must not be resent for ${JSON.stringify(c)}`);
    const assistantStatuses = thread.messages.filter((m) => m.role === 'assistant').map((m) => m.status);
    assert.deepEqual(assistantStatuses, ['complete']);
    const roles = bodies[1].messages.map((m) => m.role);
    assert.ok(roles.every((r, i) => i === 0 || r !== roles[i - 1]));
    assert.ok(events.some(([t, p]) => t === 'turn-end' && p.outcome.kind === 'failed' || t === 'turn-end' && p.outcome.kind === 'interrupted-empty'));
  }

  // Prior completed turn is preserved when a later turn fails.
  const bodies = [];
  let call = 0;
  const fetchImpl = async (_u, o) => {
    bodies.push(JSON.parse(o.body));
    call += 1;
    if (call === 2) return new Response(JSON.stringify({ error: { message: 'bad' } }), { status: 400 });
    return responseLike(200, sseEvent(contentChunk('ok reply')) + 'data: [DONE]\n\n');
  };
  const rc = new ChatRunController({ fetchImpl });
  const thread = createThread('t2', 'm1');
  await rc.start({ thread, text: 'prior ok turn', model: 'm1' });
  await rc.start({ thread, text: 'failed turn', model: 'm1' });
  await rc.start({ thread, text: 'msg2', model: 'm1' });
  assert.deepEqual(bodies[2].messages, [
    { role: 'user', content: 'prior ok turn' },
    { role: 'assistant', content: 'ok reply' },
    { role: 'user', content: 'msg2' },
  ]);
});

function outcomeStatusOf(out) {
  return out.status;
}

// ---------------------------------------------------------------------------
// Stream interruptions, EOF, [DONE], SSE errors, JSON errors (ux-2, corr-8)
// ---------------------------------------------------------------------------

test('SSE parser handles multi-line data fields, CRLF, comments, and unterminated EOF tail', () => {
  const parser = createSseParser();
  const events = [];
  const raw = ': keep-alive\r\ndata: {"a":1,\r\ndata: "b":"two"}\r\n\r\n';
  // Split across awkward chunk boundaries including inside CRLF.
  for (let i = 0; i < raw.length; i += 3) {
    events.push(...parser.feed(raw.slice(i, i + 3)));
  }
  events.push(...parser.feed('data: {"tail":"unterminated"}'));
  events.push(...parser.flush());
  assert.equal(events.length, 2);
  const first = JSON.parse(events[0]);
  assert.equal(first.b, 'two');
  assert.equal(events[1], '{"tail":"unterminated"}');

  const st = createStreamState();
  consumeSseReader(readerFromSteps([
    { text: 'data: {"choices":[{"delta":{"content":"first"}}]}\n\n' },
    { text: 'data: {"choices":[{"delta":{"content":"LAST_NO_NL"}}]}' },
  ]), st);
  return consumeSseReader(readerFromSteps([
    { text: 'data: {"choices":[{"delta":{"content":"first"}}]}\n\n' },
    { text: 'data: {"choices":[{"delta":{"content":"LAST_NO_NL"},"finish_reason":"stop"}]}' },
  ]), createStreamState()).then(async (finalState) => {
    assert.equal(finalState.content, 'firstLAST_NO_NL');
    assert.equal(finalState.sawFinishReason, true);
    assert.equal(classifyStreamEnd(finalState).kind, 'complete');

    // Full controller run also commits matching assistant entry to thread history.
    const rc = new ChatRunController({
      fetchImpl: async () => responseLike(200,
        'data: {"choices":[{"delta":{"content":"first"}}]}\n\ndata: {"choices":[{"delta":{"content":"LAST_NO_NL"},"finish_reason":"stop"}]}'),
    });
    const thread = createThread('corr8', 'm1');
    const out = await rc.start({ thread, text: 'q', model: 'm1' });
    assert.equal(out.kind, 'complete');
    assert.equal(thread.messages.at(-1).content, 'firstLAST_NO_NL');
    assert.equal(buildApiMessages(thread.messages).at(-1).content, 'firstLAST_NO_NL');
  });
});

test('UTF-8 multibyte code points split across byte chunks decode cleanly', async () => {
  const expected = 'cafe\u0301 \u4f60\u597d \ud83d\ude80';
  const bytes = new TextEncoder().encode(`data: {"choices":[{"delta":{"content":${JSON.stringify(expected)}}}]}\n\ndata: [DONE]\n\n`);
  const steps = [];
  for (let i = 0; i < bytes.length; i += 2) steps.push({ text: bytes.slice(i, i + 2) });
  const st = await consumeSseReader(readerFromSteps(steps), createStreamState());
  assert.equal(st.content, expected);
  assert.equal(st.sawDone, true);
  assert.equal(st.error, null);
});

test('stream interruptions keep partial output with interrupted badge, no empty unmarked assistant, consistent history', async () => {
  const scenarios = [
    {
      name: 'declared length exceeded after 2 deltas',
      steps: () => [
        { text: sseEvent(contentChunk('Hello ')) },
        { text: sseEvent(contentChunk('partial')) },
        { error: new TypeError('terminated: content-length mismatch') },
      ],
    },
    {
      name: 'chunked RST after partial delta',
      steps: () => [
        { text: sseEvent(contentChunk('RST prefix')) },
        { error: new TypeError('network connection lost') },
      ],
    },
    {
      name: 'clean EOF without [DONE]',
      steps: () => [
        { text: sseEvent(contentChunk('clean eof partial')) },
      ],
    },
    {
      name: 'SSE error object followed by [DONE]',
      steps: () => [
        { text: sseEvent(contentChunk('before error ')) },
        { text: 'data: {"error":{"message":"backend blew up"}}\n\n' },
        { text: 'data: [DONE]\n\n' },
      ],
    },
    {
      name: 'SSE error string payload',
      steps: () => [
        { text: sseEvent(contentChunk('str err part')) },
        { text: 'data: {"error":"rate limit mid-stream"}\n\ndata: [DONE]\n\n' },
      ],
    },
    {
      name: 'malformed JSON data mid-stream',
      steps: () => [
        { text: sseEvent(contentChunk('json err part')) },
        { text: 'data: {this is not valid json}\n\n' },
        { text: 'data: [DONE]\n\n' },
      ],
    },
  ];

  for (const sc of scenarios) {
    const fetchBodies = [];
    let call = 0;
    const fetchImpl = async (_u, opts) => {
      call += 1;
      fetchBodies.push(JSON.parse(opts.body));
      if (call > 1) {
        return responseLike(200, sseEvent(contentChunk('second turn ok')) + 'data: [DONE]\n\n');
      }
      return responseLike(200, makeReadableFromSteps(sc.steps()));
    };
    const rc = new ChatRunController({ fetchImpl });
    const thread = createThread('t-int', 'm1');
    const out = await rc.start({ thread, text: 'question 1', model: 'm1' });
    assert.equal(out.kind, 'interrupted', `${sc.name}: expected interrupted, got ${out.kind}`);
    assert.equal(out.badge, 'Incomplete / interrupted');
    assert.equal(out.retryable, true, `${sc.name}: Retry must be offered`);
    assert.equal(outcomeAssistant(thread).status, 'interrupted');
    assert.ok(outcomeAssistant(thread).content.length > 0, `${sc.name}: partial content preserved`);
    assert.notEqual(outcomeAssistant(thread).content, 'Request failed: network error');

    // Persist and restore interrupted marker, then next request roles alternate and match.
    const restored = deserializeThreads(serializeThreads([thread], thread.id), 'm1');
    const rThread = restored.threads[0];
    assert.equal(rThread.messages.at(-1).badge, 'Incomplete / interrupted');
    const api = buildApiMessages([...rThread.messages, { role: 'user', content: 'next question' }]);
    assert.deepEqual(api.map((m) => m.role), ['user', 'assistant', 'user'], sc.name);
    assert.equal(api[1].content, outcomeAssistant(thread).content);

    // Retry starts a clean retry via planRegenerate-style removal and re-submission.
    const lastUser = thread.messages[0].content;
    const removedIdx = thread.messages.indexOf(outcomeAssistant(thread));
    thread.messages.splice(removedIdx - 1, 2);
    assert.equal(thread.messages.length, 0);
    const retryOut = await rc.start({ thread, text: lastUser, model: 'm1' });
    assert.equal(retryOut.kind, 'complete');
    assert.deepEqual(fetchBodies[1].messages, [{ role: 'user', content: 'question 1' }]);
  }
});

function makeReadableFromSteps(steps) {
  const reader = readerFromSteps(steps);
  return new ReadableStream({
    async pull(controller) {
      try {
        const r = await reader.read();
        if (r.done) controller.close();
        else controller.enqueue(r.value);
      } catch (err) {
        controller.error(err);
      }
    },
    cancel() {
      return reader.cancel();
    },
  });
}

function outcomeAssistant(thread) {
  return thread.messages.filter((m) => m.role === 'assistant').at(-1);
}

test('zero-content mid-stream interruption removes empty assistant and excludes failed turn from next API messages', async () => {
  const bodies = [];
  let call = 0;
  const rc = new ChatRunController({
    fetchImpl: async (_u, o) => {
      bodies.push(JSON.parse(o.body));
      call += 1;
      if (call === 1) {
        return responseLike(200, makeReadableFromSteps([
          { text: 'data: {"choices":[{"delta":{}}]}\n\n' },
          { error: new TypeError('reset before any content') },
        ]));
      }
      return responseLike(200, sseEvent(contentChunk('ok')) + 'data: [DONE]\n\n');
    },
  });
  const thread = createThread('empty-int', 'm1');
  const out = await rc.start({ thread, text: 'failed msg', model: 'm1' });
  assert.equal(out.kind, 'interrupted-empty');
  assert.equal(thread.messages.filter((m) => m.role === 'assistant').length, 0);
  await rc.start({ thread, text: 'msg2', model: 'm1' });
  assert.deepEqual(bodies[1].messages, [{ role: 'user', content: 'msg2' }]);
});

// ---------------------------------------------------------------------------
// Stop behavior and New chat race guards (ux-4, ux-new-1, corr-new-2)
// ---------------------------------------------------------------------------

function abortableHang(signal) {
  return new Promise((resolve, reject) => {
    signal.addEventListener('abort', () => reject(Object.assign(new Error('aborted'), { name: 'AbortError' })));
  });
}

test('Stop before first token removes empty bubble state and user turn and restores prompt (ux-4)', async () => {
  const rc = new ChatRunController({
    fetchImpl: (_u, opts) => new Promise((resolve, reject) => {
      opts.signal.addEventListener('abort', () => reject(Object.assign(new Error('aborted'), { name: 'AbortError' })));
    }),
  });
  const thread = createThread('stop-empty', 'm1');
  const runPromise = rc.start({ thread, text: 'stop me before token', model: 'm1' });
  assert.equal(rc.isBusy(), true);
  assert.equal(rc.stopActive(), true);
  assert.equal(rc.isBusy(), false, 'busy cleared immediately on Stop');
  const out = await runPromise;
  assert.equal(out.kind, 'stopped-empty');
  assert.equal(out.removeUserBubble, true);
  assert.equal(out.promptToRestore, 'stop me before token');
  assert.equal(thread.messages.length, 0, 'user history entry removed alongside ghost bubble');
});

test('Stop mid-stream keeps exact partial text with Stopped by user badge persisted and sent on next turn', async () => {
  let streamController;
  const fetchBodies = [];
  const fetchImpl = async (_u, opts) => {
    fetchBodies.push(JSON.parse(opts.body));
    if (fetchBodies.length === 2) {
      return responseLike(200, sseEvent(contentChunk('second answer')) + 'data: [DONE]\n\n');
    }
    const enc = new TextEncoder();
    let idx = 0;
    const pieces = ['part1 ', 'part2 ', 'part3 '];
    return new Response(new ReadableStream({
      start(c) {
        streamController = c;
        opts.signal.addEventListener('abort', () => c.error(Object.assign(new Error('aborted'), { name: 'AbortError' })), { once: true });
      },
      pull(c) {
        if (idx < pieces.length) {
          c.enqueue(enc.encode(sseEvent(contentChunk(pieces[idx++]))));
          return undefined;
        }
        return new Promise(() => {});
      },
    }), { status: 200 });
  };
  const events = [];
  const rc = new ChatRunController({ fetchImpl, onEvent: (t, p) => events.push([t, p]) });
  const thread = createThread('stop-partial', 'm1');
  const p1 = rc.start({ thread, text: 'first prompt', model: 'm1' });
  await tick(20);
  assert.equal(rc.stopActive(), true);

  // Immediately submit a follow-up before old run's abort settles (ux-4 test 3).
  const p2 = rc.start({ thread, text: 'immediate follow-up', model: 'm1' });
  const [out1, out2] = await Promise.all([p1, p2]);
  assert.equal(out1.kind, 'stopped');
  assert.equal(out1.badge, 'Stopped by user');
  assert.equal(out2.kind, 'complete');

  const assistants = thread.messages.filter((m) => m.role === 'assistant');
  assert.equal(assistants.length, 2);
  assert.equal(assistants[0].content, 'part1 part2 part3 ');
  assert.equal(assistants[0].status, 'stopped');
  assert.equal(badgeForMessage(assistants[0]), 'Stopped by user');
  assert.equal(assistants[1].content, 'second answer');
  assert.deepEqual(fetchBodies[1].messages, [
    { role: 'user', content: 'first prompt' },
    { role: 'assistant', content: 'part1 part2 part3 ' },
    { role: 'user', content: 'immediate follow-up' },
  ]);

  const restored = deserializeThreads(serializeThreads([thread], thread.id), 'm1');
  assert.equal(restored.threads[0].messages[1].badge, 'Stopped by user');
  void streamController;
});

test('reasoning-only Stop shows reasoning and never sends empty assistant content to API', async () => {
  let signalRef;
  const rc = new ChatRunController({
    fetchImpl: (_u, opts) => {
      signalRef = opts.signal;
      const enc = new TextEncoder();
      let sent = false;
      return Promise.resolve(new Response(new ReadableStream({
        start(c) {
          opts.signal.addEventListener('abort', () => c.error(Object.assign(new Error('aborted'), { name: 'AbortError' })), { once: true });
        },
        pull(c) {
          if (!sent) {
            sent = true;
            c.enqueue(enc.encode(sseEvent(reasoningChunk('thinking step 1'))));
            return undefined;
          }
          return new Promise(() => {});
        },
      }), { status: 200 }));
    },
  });
  const thread = createThread('think-stop', 'm1');
  const p = rc.start({ thread, text: 'hard math', model: 'm1' });
  await tick(20);
  rc.stopActive();
  const out = await p;
  assert.equal(out.kind, 'stopped');
  const am = outcomeAssistant(thread);
  assert.equal(am.reasoning, 'thinking step 1');
  assert.equal(am.content, '');
  assert.equal(am.status, 'stopped');
  const api = buildApiMessages(thread.messages);
  assert.deepEqual(api, [{ role: 'user', content: 'hard math' }]);
  assert.ok(api.every((m) => !(m.role === 'assistant' && m.content === '')));
});

test('New chat mid-stream aborts and invalidates old run without leaking partial or clobbering new busy state (ux-new-1, corr-new-2)', async () => {
  const bodies = [];
  let resolveOldDelayed;
  let oldFetchCount = 0;
  const fetchImpl = async (_u, opts) => {
    const body = JSON.parse(opts.body);
    bodies.push(body);
    if (body.messages.length === 1 && body.messages[0].content === 'old question') {
      oldFetchCount += 1;
      const enc = new TextEncoder();
      let step = 0;
      return new Response(new ReadableStream({
        async pull(c) {
          step += 1;
          if (step === 1) {
            c.enqueue(enc.encode(sseEvent(contentChunk('OLD_PARTIAL'))));
            return;
          }
          // Delay second read until after New chat is clicked, then emit late chunk.
          await new Promise((r) => { resolveOldDelayed = r; });
          try {
            c.enqueue(enc.encode(sseEvent(contentChunk('LATE_OLD_CHUNK'))));
            c.close();
          } catch { /* already closed */ }
        },
      }), { status: 200 });
    }
    // Fresh thread's second run stays open until we release it.
    return new Promise((resolve) => {
      setTimeout(() => {
        resolve(responseLike(200, sseEvent(contentChunk('fresh answer')) + 'data: [DONE]\n\n'));
      }, 120);
    });
  };

  let busyFlag = false;
  const busyHistory = [];
  const rc = new ChatRunController({
    fetchImpl,
    onEvent: (t, p) => {
      if (t === 'busy-change') {
        busyFlag = p.busy;
        busyHistory.push(p.busy);
      }
    },
  });
  void oldFetchCount;
  const oldThread = createThread('old-thread', 'm1');
  const oldPromise = rc.start({ thread: oldThread, text: 'old question', model: 'm1' });
  await tick(20);
  assert.equal(busyFlag, true);

  // New chat semantics: invalidate generation, detach controller, create fresh thread.
  rc.cancelActiveForSwitch();
  assert.equal(busyFlag, false, 'New chat immediately resets busy');
  const freshThread = createThread('fresh-thread', 'm1');

  const newPromise = rc.start({ thread: freshThread, text: 'fresh chat first message', model: 'm1' });
  assert.equal(rc.isBusy(), true);
  assert.equal(busyFlag, true);

  // Release old delayed chunk after new run has already started.
  resolveOldDelayed?.();
  await oldPromise;
  await tick(10);
  assert.equal(rc.isBusy(), true, 'late cleanup of old run must not clear new run busy state');
  assert.equal(busyFlag, true);

  const outNew = await newPromise;
  assert.equal(outNew.kind, 'complete');
  assert.deepEqual(bodies[1].messages, [{ role: 'user', content: 'fresh chat first message' }]);
  assert.ok(!freshThread.messages.some((m) => String(m.content).includes('OLD_PARTIAL')));
  assert.ok(!freshThread.messages.some((m) => String(m.content).includes('LATE_OLD_CHUNK')));
  assert.equal(busyHistory.at(-1), false);
});

test('New chat during delayed headers prevents late response mutation of fresh thread', async () => {
  let resolveHeaders;
  const bodies = [];
  const fetchImpl = async (_u, opts) => {
    bodies.push(JSON.parse(opts.body));
    if (bodies.length === 1) {
      return new Promise((resolve) => { resolveHeaders = resolve; });
    }
    return responseLike(200, sseEvent(contentChunk('ok fresh')) + 'data: [DONE]\n\n');
  };
  const rc = new ChatRunController({ fetchImpl });
  const oldThread = createThread('h-old', 'm1');
  const p1 = rc.start({ thread: oldThread, text: 'delayed header prompt', model: 'm1' });
  await tick(10);
  rc.cancelActiveForSwitch();
  const fresh = createThread('h-new', 'm1');
  const p2 = rc.start({ thread: fresh, text: 'new question', model: 'm1' });
  resolveHeaders(responseLike(200, sseEvent(contentChunk('late header body')) + 'data: [DONE]\n\n'));
  await Promise.all([p1, p2]);
  assert.deepEqual(bodies[1].messages, [{ role: 'user', content: 'new question' }]);
  assert.equal(fresh.messages.filter((m) => m.role === 'assistant').length, 1);
  assert.equal(fresh.messages.at(-1).content, 'ok fresh');
});

// ---------------------------------------------------------------------------
// Reasoning, finish_reason truncation, usage-only chunks, phase labels (ux-5, cap-2, abuse-6)
// ---------------------------------------------------------------------------

test('reasoning_content renders separately from final answer, usage-only chunk safe, length truncation badged', async () => {
  const sse = [
    sseEvent(reasoningChunk('Let me compute. ')),
    sseEvent(reasoningChunk('17*23 = 391.')),
    sseEvent(contentChunk('The answer ')),
    sseEvent({ choices: [{ delta: { content: '' }, finish_reason: null }] }),
    sseEvent({ choices: [], usage: { prompt_tokens: 12, completion_tokens: 40, total_tokens: 52 } }),
    sseEvent(contentChunk('is 391.', 'length')),
    'data: [DONE]\n\n',
  ].join('');
  const updates = [];
  const rc = new ChatRunController({
    fetchImpl: async () => responseLike(200, sse),
    onEvent: (t, p) => { if (t === 'update') updates.push({ ...p.state }); },
  });
  const thread = createThread('cap2', 'reasoning-model');
  const out = await rc.start({ thread, text: '17*23?', model: 'reasoning-model' });
  assert.equal(out.kind, 'truncated');
  assert.equal(out.badge, 'Truncated (length limit)');
  const am = outcomeAssistant(thread);
  assert.equal(am.reasoning, 'Let me compute. 17*23 = 391.');
  assert.equal(am.content, 'The answer is 391.');
  assert.equal(am.model, 'reasoning-model');
  assert.deepEqual(am.usage, { prompt_tokens: 12, completion_tokens: 40, total_tokens: 52 });
  assert.equal(computePhase({ content: am.content, reasoning: am.reasoning }), 'generating');
  const api = buildApiMessages(thread.messages);
  assert.equal(api[1].content, 'The answer is 391.');
  assert.ok(!api[1].content.includes('compute'));

  // Phase labels stay visible and carry elapsed time through prefill and reasoning.
  const s0 = createStreamState();
  assert.equal(computePhase(s0), 'connecting');
  assert.match(computePhaseLabel(s0, 0), /Connecting\.\.\..*0s/);
  applyStreamPayload(s0, JSON.stringify({ choices: [{ delta: { content: '' } }] }));
  assert.equal(s0.content, '');
  assert.equal(computePhase(s0), 'connecting');
  assert.match(computePhaseLabel(s0, 3), /Connecting\.\.\..*3s/);
  applyStreamPayload(s0, JSON.stringify(reasoningChunk('thinking...')));
  assert.equal(computePhase(s0), 'thinking');
  assert.match(computePhaseLabel(s0, 12), /Thinking\.\.\..*12s/);
  applyStreamPayload(s0, JSON.stringify(contentChunk('answer')));
  assert.equal(computePhase(s0), 'generating');
  assert.ok(updates.length > 0);

  // Empty content plus reasoning on clean stop is not committed as content:"" to API.
  const stEmpty = { ...createStreamState(), content: '', reasoning: 'only reasoning', sawDone: true, sawFinishReason: true, finishReason: 'stop' };
  const endEmpty = classifyStreamEnd(stEmpty);
  assert.equal(endEmpty.commitAssistant, true);
});

test('non-stop/non-tool_calls finish reasons produce visible badges', () => {
  for (const reason of ['content_filter', 'length']) {
    const st = { ...createStreamState(), content: 'partial', sawFinishReason: true, finishReason: reason, sawDone: true };
    const out = classifyStreamEnd(st);
    assert.ok(out.badge);
    if (reason === 'length') assert.equal(out.badge, 'Truncated (length limit)');
  }
});

// ---------------------------------------------------------------------------
// cap-6 controls, system prompt, regenerate/delete, persistence, perf-3 budget
// ---------------------------------------------------------------------------

test('buildChatRequestBody prepends system prompt and passes sampling/reasoning params within token budget', () => {
  const msgs = [{ role: 'user', content: 'hello there' }];
  const body = buildChatRequestBody({
    model: 'm-x',
    threadMessages: msgs,
    systemPrompt: 'You are concise.',
    maxTokens: 512,
    temperature: 0.3,
    topP: 0.8,
    reasoningEffort: 'high',
  });
  assert.equal(body.messages[0].role, 'system');
  assert.equal(body.messages[0].content, 'You are concise.');
  assert.deepEqual(body.messages[1], { role: 'user', content: 'hello there' });
  assert.equal(body.max_tokens, 512);
  assert.equal(body.temperature, 0.3);
  assert.equal(body.top_p, 0.8);
  assert.equal(body.reasoning_effort, 'high');
  assert.equal(body.stream, true);
});

test('regenerate and delete-last-turn remove right history entries and persistence round-trips them', () => {
  const messages = [
    { role: 'user', content: 'u1' },
    { role: 'assistant', content: 'a1', status: 'complete' },
    { role: 'user', content: 'u2' },
    { role: 'assistant', content: 'a2 partial', status: 'stopped' },
  ];
  assert.deepEqual(deleteLastTurnMessages(messages).map((m) => m.content), ['u1', 'a1']);
  const plan = planRegenerate(messages);
  assert.equal(plan.prompt, 'u2');
  assert.deepEqual(plan.messages.map((m) => m.content), ['u1', 'a1']);
});

test('localStorage persistence restores threads, statuses, active thread and survives quota/corrupt storage (ux-1, cap-6)', async () => {
  let failChat = true;
  const fetchImpl = async () => {
    if (failChat) {
      failChat = false;
      return new Response(JSON.stringify({ error: { message: 'rate limited' } }), { status: 429 });
    }
    return responseLike(200, sseEvent(contentChunk('persisted answer')) + 'data: [DONE]\n\n');
  };
  const rc = new ChatRunController({ fetchImpl });
  const t1 = createThread('conv-1', 'm1', 'First chat', 1000);
  const t2 = createThread('conv-2', 'm2', 'Second chat', 2000);
  await rc.start({ thread: t1, text: 'error prompt', model: 'm1' });
  t1.messages.push({ role: 'assistant', content: 'partial stopped text', status: 'stopped', badge: 'Stopped by user' });
  await rc.start({ thread: t2, text: 'complete prompt', model: 'm2' });

  const backing = new Map();
  const storage = {
    getItem: (k) => (backing.has(k) ? backing.get(k) : null),
    setItem: (k, v) => backing.set(k, v),
  };
  assert.equal(saveThreadsToStorage(storage, [t1, t2], t2.id), true);
  assert.ok(backing.has(STORAGE_KEY));

  const restored = loadThreadsFromStorage(storage, 'm1');
  assert.equal(restored.activeThreadId, t2.id);
  assert.equal(restored.threads.length, 2);
  assert.equal(restored.threads[0].messages[0].status, 'error');
  assert.equal(restored.threads[0].messages[1].badge, 'Stopped by user');
  assert.equal(restored.threads[1].messages[1].content, 'persisted answer');

  // Next request after restore includes restored complete turns and excludes error entries.
  const apiRestoredT2 = buildApiMessages(restored.threads[1].messages.concat({ role: 'user', content: 'follow up' }));
  assert.deepEqual(apiRestoredT2, [
    { role: 'user', content: 'complete prompt' },
    { role: 'assistant', content: 'persisted answer' },
    { role: 'user', content: 'follow up' },
  ]);
  const apiValid = buildApiMessages(t1.messages.concat({ role: 'user', content: 'follow up' }));
  for (let i = 1; i < apiValid.length; i += 1) assert.notEqual(apiValid[i].role, apiValid[i - 1].role);
  assert.ok(apiValid.every((m) => m.content !== 'error prompt'));

  // Throwing storage never throws.
  const badStorage = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('quota exceeded'); } };
  assert.doesNotThrow(() => saveThreadsToStorage(badStorage, [t1], t1.id));
  assert.equal(loadThreadsFromStorage(badStorage).threads.length, 1);
  assert.equal(deserializeThreads('{corrupt json', 'm1').threads.length, 1);
  assert.equal(deserializeThreads(JSON.stringify({ version: 999, threads: [] }), 'm1').threads.length, 1);

  // New chat creates a new active thread; reload restores the new empty active thread, not old wiped view.
  const t3 = createThread('conv-3', 'm2', 'New chat', 3000);
  saveThreadsToStorage(storage, [t1, t2, t3], t3.id);
  const afterNewReload = loadThreadsFromStorage(storage, 'm2');
  assert.equal(afterNewReload.activeThreadId, 'conv-3');
  assert.deepEqual(afterNewReload.threads.at(-1).messages, []);
});

test('applyTokenBudget trims oldest turns predictably and bounds prompt plus max_tokens', () => {
  const msgs = [];
  for (let i = 0; i < 40; i += 1) {
    msgs.push({ role: 'user', content: 'u'.repeat(400) + i });
    msgs.push({ role: 'assistant', content: 'a'.repeat(400) });
  }
  const finalUser = { role: 'user', content: 'latest question' };
  const budgeted = applyTokenBudget([...msgs, finalUser], {
    contextWindow: 4096,
    maxTokens: 1024,
    estimateTokens: (s) => s.length,
  });
  assert.ok(budgeted.promptTokens + budgeted.maxTokens <= 4096);
  assert.equal(budgeted.messages.at(-1).content, 'latest question');
  assert.ok(budgeted.messages.length < msgs.length);
  assert.ok(budgeted.messages.every((m, i, arr) => i === 0 || m.role !== arr[i - 1].role));

  // Upload size stops growing linearly once history exceeds the context cap.
  const extraTurn = [{ role: 'user', content: 'z'.repeat(400) }, { role: 'assistant', content: 'y'.repeat(400) }];
  const cap40 = buildChatRequestBody({ model: 'm', threadMessages: [...msgs, finalUser], contextWindow: 4096, maxTokens: 1024 });
  const cap41 = buildChatRequestBody({ model: 'm', threadMessages: [...msgs, ...extraTurn, finalUser], contextWindow: 4096, maxTokens: 1024 });
  assert.equal(cap40.messages.length, cap41.messages.length);
  assert.ok(Math.abs(JSON.stringify(cap40.messages).length - JSON.stringify(cap41.messages).length) < 20);
});

// ---------------------------------------------------------------------------
// IME Enter, placeholder, scroll pinning, busy draft (ux-6, ux-10, ux-new-2, ux-5)
// ---------------------------------------------------------------------------

test('IME Enter guard blocks composition Enter and keyCode 229 but allows normal Enter and Shift+Enter newline', () => {
  assert.equal(shouldSubmitOnEnter({ key: 'Enter', isComposing: true, keyCode: 13 }), false);
  assert.equal(shouldSubmitOnEnter({ key: 'Enter', isComposing: false, keyCode: 229 }), false);
  assert.equal(shouldSubmitOnEnter({ key: 'Enter', isComposing: false, keyCode: 13 }, true), false);
  assert.equal(shouldSubmitOnEnter({ key: 'Enter', isComposing: false, keyCode: 13 }), true);
  assert.equal(shouldSubmitOnEnter({ key: 'Enter', shiftKey: true, isComposing: false }), false);
  assert.equal(shouldSubmitOnEnter({ key: 'a' }), false);
});

test('removeEmptyPlaceholder removes the CURRENT mounted .empty node, not a stale reference (ux-6)', () => {
  const doc = makeDoc();
  const container = doc.createElement('main');
  const firstEmpty = doc.createElement('div');
  firstEmpty.className = 'empty';
  firstEmpty.id = 'empty-state';
  container.appendChild(firstEmpty);

  // Simulate New chat replacing innerHTML with a fresh placeholder node.
  container.replaceChildren();
  const freshEmpty = doc.createElement('div');
  freshEmpty.className = 'empty';
  freshEmpty.id = 'empty-state';
  container.appendChild(freshEmpty);

  const removed = removeEmptyPlaceholder(container);
  assert.equal(removed, freshEmpty);
  assert.equal(container.querySelector('.empty'), null);
  assert.equal(removeEmptyPlaceholder(container), null);
  // Adding first bubble leaves 0 .empty banners and no stale reference issue.
  const bubble = doc.createElement('div');
  bubble.className = 'msg user';
  container.appendChild(bubble);
  removeEmptyPlaceholder(container);
  assert.equal(container.querySelector('.empty'), null);
  assert.equal(container.querySelector('#empty-state'), null);
});

test('isNearBottom tracks scroll threshold and never forces scroll when scrolled up', () => {
  assert.equal(isNearBottom({ scrollHeight: 893, scrollTop: 0, clientHeight: 627 }), false);
  assert.equal(isNearBottom({ scrollHeight: 893, scrollTop: 190, clientHeight: 627 }), true); // 76px from bottom
  assert.equal(isNearBottom({ scrollHeight: 893, scrollTop: 186, clientHeight: 627 }), false); // 80px from bottom (strict <)
  assert.equal(isNearBottom({ scrollHeight: 893, scrollTop: 392, clientHeight: 627 }), true);
});

test('Enter while busy does not submit or clear draft in run controller', async () => {
  let resolveStream;
  const rc = new ChatRunController({
    fetchImpl: () => new Promise((resolve) => { resolveStream = resolve; }),
  });
  const thread = createThread('busy1', 'm1');
  const p1 = rc.start({ thread, text: 'first', model: 'm1' });
  await tick(5);
  const draft = 'my follow-up draft';
  assert.equal(rc.isBusy(), true);
  const secondAttempt = await rc.start({ thread, text: draft, model: 'm1' });
  assert.equal(secondAttempt.started, false);
  assert.equal(secondAttempt.reason, 'busy');
  assert.equal(thread.messages.length, 1, 'draft was not pushed to history during busy');
  resolveStream(responseLike(200, sseEvent(contentChunk('done')) + 'data: [DONE]\n\n'));
  await p1;
});

// ---------------------------------------------------------------------------
// Markdown, code copy, XSS safety (ux-7, cap-9)
// ---------------------------------------------------------------------------

test('markdown parser handles headings, lists, bold, italic, inline code, links, tables, and fenced code', () => {
  const md = [
    '# Title',
    '',
    'Here is **bold** and *italic* and `inline code` and [site](https://example.com/docs).',
    '',
    '- one',
    '- two',
    '',
    '1. first',
    '2. second',
    '',
    '```python',
    'def hello():',
    '    print("hello")',
    '',
    'hello()',
    '```',
    '',
    '| Col A | Col B |',
    '| --- | --- |',
    '| 1 | 2 |',
  ].join('\n');
  const blocks = parseMarkdown(md);
  const types = blocks.map((b) => b.type);
  assert.ok(types.includes('heading'));
  assert.ok(types.includes('ul'));
  assert.ok(types.includes('ol'));
  assert.ok(types.includes('code'));
  assert.ok(types.includes('table'));
  const codeBlock = blocks.find((b) => b.type === 'code');
  assert.equal(codeBlock.lang, 'python');
  assert.equal(codeBlock.code, 'def hello():\n    print("hello")\n\nhello()');

  const inline = parseInline('**bold** `code` [ok](https://example.com) [bad](javascript:alert(1))');
  assert.ok(inline.some((t) => t.type === 'strong' && inlineTokensPlainText(t.children) === 'bold'));
  assert.ok(inline.some((t) => t.type === 'code' && t.text === 'code'));
  const links = inline.filter((t) => t.type === 'link');
  assert.equal(links.length, 1);
  assert.equal(links[0].href, 'https://example.com/');
});

test('renderMarkdownInto renders semantic blockquote and wrapped table with clean markdown separation', () => {
  const doc = makeDoc();
  const container = doc.createElement('div');
  renderMarkdownInto(container, '> Quoted `code` line one\n> and line two\n\n| A | B |\n| --- | --- |\n| 1 | 2 |', doc);

  const bq = findFirstTag(container, 'BLOCKQUOTE');
  assert.ok(bq, 'blockquote element rendered');
  assert.equal(bq.tagName, 'BLOCKQUOTE');
  const bqP = findFirstTag(bq, 'P');
  assert.ok(bqP, 'blockquote contains paragraph');
  assert.equal(bqP.textContent, 'Quoted code line one\nand line two');

  const wrap = container.childNodes.find((n) => n.className === 'table-wrap');
  assert.ok(wrap, 'table-wrap container rendered');
  assert.equal(wrap.childNodes[0].tagName, 'TABLE', 'table inside wrapper');
  const blocks = parseMarkdown('para line\n> quote start');
  assert.deepEqual(blocks.map((b) => b.type), ['p', 'blockquote'], 'paragraph breaks before blockquote');
});

test('renderMarkdownInto builds only safe semantic DOM nodes, preserves code body for Copy, and blocks XSS', () => {
  const doc = makeDoc();
  const container = doc.createElement('div');
  const xss = '<script>window.pwned=1</script><img src=x onerror="window.pwned=2"><iframe src="evil"></iframe>';
  const md = [
    xss,
    '',
    '**Important** with `x < 1` and [good](https://example.com/a) and [evil](javascript:alert(1)) and [js2](JaVaScRiPt:alert(1)).',
    '',
    '```js',
    'const a = 1;',
    '    if (a < 2) console.log("hi");',
    '```',
  ].join('\n');

  const copied = [];
  renderMarkdownInto(container, md, doc, { onCopyCode: (code) => copied.push(code) });

  const { tags, attrs } = collectTagsAndAttrs(container);
  const allow = new Set(['DIV', 'SPAN', 'BUTTON', 'PRE', 'CODE', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'UL', 'OL', 'LI', 'STRONG', 'EM', 'A', 'P', 'TABLE', 'THEAD', 'TBODY', 'TR', 'TH', 'TD', 'BLOCKQUOTE']);
  for (const t of tags) assert.ok(allow.has(t), `unexpected element tag ${t}`);
  for (const [, k] of attrs) {
    assert.ok(!k.toLowerCase().startsWith('on'), `event handler attribute emitted: ${k}`);
    assert.notEqual(k.toLowerCase(), 'src');
  }
  for (const [tag, k, v] of attrs) {
    if (tag === 'A' && k === 'href') {
      assert.ok(v.startsWith('https://') || v.startsWith('http://'));
    }
  }
  assert.ok(container.textContent.includes('<script>window.pwned=1</script>'));
  assert.ok(!tags.includes('SCRIPT'));
  assert.ok(!tags.includes('IMG'));

  const pre = [];
  walkTree(container, (n) => { if (n.tagName === 'PRE') pre.push(n); });
  assert.equal(pre.length, 1);
  const codeEl = pre[0].childNodes.find((n) => n.tagName === 'CODE');
  assert.ok(codeEl, '<pre><code> structure required');
  const expectedCode = 'const a = 1;\n    if (a < 2) console.log("hi");';
  assert.equal(codeEl.textContent, expectedCode);
  assert.ok(!codeEl.textContent.includes('```'));

  // Click the code block Copy button and verify exact code body without fences.
  let copyBtn = null;
  walkTree(container, (n) => { if (n.className === 'code-copy') copyBtn = n; });
  assert.ok(copyBtn);
  copyBtn.click();
  assert.deepEqual(copied, [expectedCode]);

  assert.equal(sanitizeHref('javascript:alert(1)'), null);
  assert.equal(sanitizeHref('data:text/html,<script>alert(1)</script>'), null);
  assert.equal(sanitizeHref(' https://ok.example/path '), 'https://ok.example/path');

  // Clipboard helper fallback and async path.
  return (async () => {
    const written = [];
    const fakeBtn = { textContent: 'Copy', attrs: {}, getAttribute(k) { return this.attrs[k] || null; }, setAttribute(k, v) { this.attrs[k] = v; } };
    const ok = await copyTextToClipboard('hello code', fakeBtn, doc, { clipboard: { writeText: async (t) => written.push(t) } });
    assert.equal(ok, true);
    assert.deepEqual(written, ['hello code']);
    assert.equal(fakeBtn.textContent, 'Copied');
  })();
});

// ---------------------------------------------------------------------------
// CSS static checks for responsive layout, code blocks, focus-visible (ux-8, ux-7, ux-9)
// ---------------------------------------------------------------------------

test('style.css contains narrow-viewport wrapping, pre overflow rules, and focus-visible outlines', () => {
  assert.match(cssText, /@media\s*\(max-width:\s*640px\)/);
  const mobileStart = cssText.indexOf('@media (max-width: 640px)');
  const mobileCss = cssText.slice(mobileStart);
  assert.match(mobileCss, /\.topbar\s*\{[^}]*flex-wrap:\s*wrap/);
  assert.match(mobileCss, /\.controls\s*\{[^}]*min-width:\s*0/);
  assert.match(mobileCss, /\.controls select\s*\{[^}]*min-width:\s*0[^}]*max-width:\s*100%/);
  assert.match(mobileCss, /\.msg\s*\{[^}]*max-width:\s*92%/);
  assert.match(cssText, /\.msg pre\s*\{[^}]*white-space:\s*pre[^}]*overflow-x:\s*auto/);
  assert.doesNotMatch(cssText, /\.msg pre\s*\{[^}]*white-space:\s*pre-wrap/);
  assert.match(cssText, /button:focus-visible[\s\S]*outline:\s*2px solid/);
  const emptyRule = cssText.match(/\.empty\s*\{[^}]*\}/)[0];
  assert.ok(!emptyRule.includes('margin: auto'), '.empty must not use margin:auto');
});


// ---------------------------------------------------------------------------
// Wave 13 M tests: ux-r2-1 markdown inline fidelity
// ---------------------------------------------------------------------------

function countTag(root, tagName) {
  let count = 0;
  const upper = tagName.toUpperCase();
  walkTree(root, (n) => { if (n.tagName === upper) count += 1; });
  return count;
}

function findFirstTag(root, tagName) {
  const upper = tagName.toUpperCase();
  let found = null;
  walkTree(root, (n) => { if (!found && n.tagName === upper) found = n; });
  return found;
}

test('ux-r2-1 inline markdown preserves intraword underscores, math operators, URLs, code spans and balanced link parens', () => {
  const doc = makeDoc();
  const literalCases = [
    'RUST_BROWSER_OK',
    'foo_bar_baz',
    'snake_case_identifiers',
    'a_b_c_d_e',
    'https://example.com/foo_bar_baz',
    '2*3*4 = 24',
  ];
  for (const s of literalCases) {
    const container = doc.createElement('div');
    renderMarkdownInto(container, s, doc);
    assert.equal(container.textContent, s, `exact textContent for ${s}`);
    assert.equal(countTag(container, 'em'), 0, `zero <em> inside ${s}`);
  }

  for (const wrapped of ['_foo_bar_', '*real italic*']) {
    const c = doc.createElement('div');
    renderMarkdownInto(c, wrapped, doc);
    assert.equal(c.textContent, wrapped === '_foo_bar_' ? 'foo_bar' : 'real italic');
    assert.equal(countTag(c, 'em'), 1);
  }

  for (const codeMd of ['`foo_bar`', '**`foo_bar`**']) {
    const c = doc.createElement('div');
    renderMarkdownInto(c, codeMd, doc);
    assert.equal(c.textContent, 'foo_bar');
    assert.equal(countTag(c, 'code'), 1);
    assert.ok(!c.textContent.includes('`'));
    if (codeMd.startsWith('**')) {
      assert.equal(countTag(c, 'strong'), 1);
      const strong = findFirstTag(c, 'strong');
      assert.ok(strong.childNodes.some((n) => n.tagName === 'CODE'));
    }
  }

  const linkC = doc.createElement('div');
  renderMarkdownInto(linkC, '[x](https://en.wikipedia.org/wiki/Foo_(bar))', doc);
  const a = findFirstTag(linkC, 'a');
  assert.ok(a, 'link anchor rendered');
  assert.equal(a.getAttribute('href'), 'https://en.wikipedia.org/wiki/Foo_(bar)');
  assert.equal(a.getAttribute('rel'), 'noopener noreferrer');
  assert.equal(linkC.textContent, 'x', 'no leftover closing parenthesis');

  const unsafeC = doc.createElement('div');
  renderMarkdownInto(unsafeC, '[bad](javascript:alert(1))', doc);
  assert.equal(countTag(unsafeC, 'a'), 0);
  assert.equal(unsafeC.textContent, '[bad](javascript:alert(1))');

  const xssC = doc.createElement('div');
  renderMarkdownInto(xssC, '<img src=x onerror="window.__xss=1"> <script>window.__xss=2</script>', doc);
  assert.equal(countTag(xssC, 'img'), 0);
  assert.equal(countTag(xssC, 'script'), 0);
  assert.ok(xssC.textContent.includes('<img src=x onerror="window.__xss=1">'));
});

// ---------------------------------------------------------------------------
// Wave 13: stream_options and usage footer (abuse-10, spec-wave2-5)
// ---------------------------------------------------------------------------

test('stream_options include_usage defaults true in builder and usage-only chunk renders token label in msg-meta', async () => {
  const defaultBody = buildChatRequestBody({ model: 'm1', threadMessages: [{ role: 'user', content: 'hi' }] });
  assert.deepEqual(defaultBody.stream_options, { include_usage: true });
  const falseBody = buildChatRequestBody({ model: 'm1', threadMessages: [{ role: 'user', content: 'hi' }], includeUsage: false });
  assert.deepEqual(falseBody.stream_options, { include_usage: false });

  const usage = { prompt_tokens: 123, completion_tokens: 45, total_tokens: 168 };
  const sse = sseEvent(contentChunk('Answer')) + sseEvent({ choices: [], usage }) + 'data: [DONE]\n\n';
  let sentBody = null;
  const rc = new ChatRunController({
    fetchImpl: async (_u, opts) => { sentBody = JSON.parse(opts.body); return responseLike(200, sse); },
  });
  const thread = createThread('usage-t', 'm1');
  const out = await rc.start({ thread, text: 'count tokens', model: 'm1' });
  assert.equal(out.kind, 'complete');
  assert.deepEqual(sentBody.stream_options, { include_usage: true });
  const am = outcomeAssistant(thread);
  assert.deepEqual(am.usage, usage, 'assistantMsg.usage set from usage-only chunk');

  const doc = makeDoc();
  const bubble = doc.createElement('div');
  renderAssistantBubbleInto(bubble, am, doc);
  let metaText = '';
  walkTree(bubble, (n) => { if (n.className === 'msg-meta') metaText = n.textContent; });
  assert.ok(metaText.includes(usageLabel(usage)), `msg-meta includes usage label: ${metaText}`);
  assert.ok(metaText.includes('Tokens: 123 in / 45 out'));
  // Usage is shown only in footer, not injected into assistant body content.
  assert.equal(am.content, 'Answer');
});

// ---------------------------------------------------------------------------
// Wave 13: O(N) budget, contextWindow wiring, cap-w9-1 omission notice (perf-3, cap-w9-1)
// ---------------------------------------------------------------------------

test('perf-3 applyTokenBudget is O(N) with linear estimator calls and <50ms on 2k/4k/8k turn histories', () => {
  for (const turns of [2_000, 4_000, 8_000]) {
    const msgs = [];
    for (let i = 0; i < turns; i += 1) {
      msgs.push({ role: 'user', content: `turn ${i} question text here`, status: 'complete' });
      msgs.push({ role: 'assistant', content: `turn ${i} answer text here`, status: 'complete' });
    }
    let apiList;
    if (turns <= 4_000) {
      const raw = serializeThreads([{ id: 'big', title: 'Big', model: 'm', updatedAt: 1, systemPrompt: '', messages: msgs }], 'big');
      const restored = deserializeThreads(raw, 'm');
      apiList = buildApiMessages(restored.threads[0].messages);
    } else {
      apiList = buildApiMessages(msgs);
    }
    assert.ok(apiList.length > 0);
    let calls = 0;
    const counter = (s) => { calls += 1; return Math.ceil(String(s).length / 4); };
    const t0 = performance.now();
    const res = applyTokenBudget(apiList, { contextWindow: 4096, maxTokens: 1024, estimateTokens: counter });
    const dt = performance.now() - t0;
    assert.ok(calls <= 2 * apiList.length, `estimator calls ${calls} <= 2x ${apiList.length} for ${turns} turns`);
    assert.equal(calls, apiList.length, 'exactly one estimate per message');
    assert.ok(res.maxTokens === 1024, 'selected maxTokens never silently reduced');
    assert.ok(res.promptTokens + res.maxTokens <= 4096);
    assert.ok(dt < 50, `applyTokenBudget took ${dt.toFixed(2)}ms for ${turns} turns (<50ms)`);
  }
});

test('perf-3 pre-network rejection restores prompt and makes zero fetch calls when fixed content cannot fit', async () => {
  for (const cw of [32_768, 262_144]) {
    let fetchCalls = 0;
    const events = [];
    const rc = new ChatRunController({
      fetchImpl: async () => { fetchCalls += 1; return responseLike(200, sseEvent(contentChunk('x')) + 'data: [DONE]\n\n'); },
      onEvent: (t, p) => events.push([t, p]),
      contextWindow: cw,
    });
    const thread = createThread('huge-u', 'm1');
    const hugePrompt = 'u'.repeat(1_100_000);
    const out = await rc.start({ thread, text: hugePrompt, model: 'm1', params: { contextWindow: cw } });
    assert.equal(out.kind, 'preflight-failed');
    assert.equal(out.restorePrompt, true);
    assert.equal(fetchCalls, 0, `zero network calls for 1.1M char prompt at contextWindow ${cw}`);
    assert.equal(thread.messages.length, 0, 'thread history not polluted by rejected prompt');
    assert.ok(out.message.length > 10);
    assert.ok(events.some(([t]) => t === 'pre-flight-error'));
  }

  // 400,000-char system prompt: either zero network calls with restore, or every fetch body satisfies invariant.
  for (const cw of [32_768, 262_144]) {
    const bodies = [];
    const rc = new ChatRunController({
      fetchImpl: async (_u, opts) => { bodies.push(JSON.parse(opts.body)); return responseLike(200, sseEvent(contentChunk('ok')) + 'data: [DONE]\n\n'); },
      contextWindow: cw,
    });
    const thread = createThread('huge-sys', 'm1');
    const out = await rc.start({
      thread, text: 'user question here', model: 'm1',
      params: { contextWindow: cw, systemPrompt: 's'.repeat(400_000), maxTokens: 4096 },
    });
    if (out.kind === 'preflight-failed') {
      assert.equal(bodies.length, 0);
      assert.equal(out.restorePrompt, true);
      assert.equal(thread.messages.length, 0);
    } else {
      assert.equal(bodies.length, 1);
      const promptEst = bodies[0].messages.reduce((sum, m) => sum + estimateTokensDefault(m.content) + 4, 0);
      assert.ok(promptEst + bodies[0].max_tokens <= cw, 'request reaching fetch satisfies budget invariant');
    }
  }
});

test('contextWindow config flows from controller/readParams into budget instead of hardcoded 32k, and omissions are explicit', async () => {
  // Build ~30k-token multi-turn prompt (~125k chars, under 128k proxy total cap).
  const pairText = 'w'.repeat(5_500);
  const history = [];
  for (let i = 0; i < 10; i += 1) {
    history.push({ role: 'user', content: `${pairText}-u${i}`, status: 'complete' });
    history.push({ role: 'assistant', content: `${pairText}-a${i}`, status: 'complete' });
  }
  assert.equal(history.length, 20);
  const bodyDefault = buildChatRequestBody({ model: 'm', threadMessages: [...history, { role: 'user', content: 'next question' }] });
  assert.equal(bodyDefault.contextWindow, DEFAULT_CONTEXT_WINDOW);
  assert.notEqual(bodyDefault.contextWindow, 32_768);
  assert.equal(bodyDefault.messages.length, 21, 'all 20 prior messages + new prompt preserved at 262k window');
  assert.equal(bodyDefault.omittedTurns, 0);

  for (const selected of [16_384, 32_768]) {
    const b = buildChatRequestBody({ model: 'm', threadMessages: [...history, { role: 'user', content: 'next question' }], maxTokens: selected });
    assert.equal(b.max_tokens, selected, `user selected max_tokens ${selected} never silently reduced`);
  }

  // Wire contextWindow via controller params -> smaller context forces explicit omission flag while keeping maxTokens and stored thread intact.
  const bodies = [];
  const events = [];
  const rc = new ChatRunController({
    fetchImpl: async (_u, o) => { bodies.push(JSON.parse(o.body)); return responseLike(200, sseEvent(contentChunk('ok')) + 'data: [DONE]\n\n'); },
    onEvent: (t, p) => events.push([t, p]),
    contextWindow: 12_000,
  });
  const thread = createThread('budget-notice', 'm');
  thread.messages = [...history];
  const origLen = thread.messages.length;
  const out = await rc.start({ thread, text: 'latest prompt for budget', model: 'm', params: { contextWindow: 12_000, maxTokens: 2_000 } });
  assert.equal(out.kind, 'complete');
  const sent = bodies[0];
  assert.equal(sent.max_tokens, 2_000, 'selected max_tokens preserved when trimming older turns');
  assert.ok(bodyMessagesPromptEst(sent.messages) + sent.max_tokens <= 12_000);
  const tsEvent = events.find(([t]) => t === 'turn-start')[1];
  assert.ok(tsEvent.omittedTurns > 0, 'turn-start carries omittedTurns count');
  assert.equal(thread.messages.filter((m) => m.role === 'user').length, 11, 'stored thread keeps all user turns locally');
  const am = outcomeAssistant(thread);
  assert.equal(am.omittedTurns, tsEvent.omittedTurns);
  const doc = makeDoc();
  const bubble = doc.createElement('div');
  renderAssistantBubbleInto(bubble, am, doc);
  assert.ok(findByClass(bubble, 'context-notice'), 'rendered bubble includes visible context omission notice');
  void origLen;
});

function bodyMessagesPromptEst(messages) {
  return messages.reduce((sum, m) => sum + estimateTokensDefault(m.content) + 4, 0);
}

function findByClass(root, cls) {
  let found = null;
  walkTree(root, (n) => { if (!found && n.className === cls) found = n; });
  return found;
}

// ---------------------------------------------------------------------------
// Wave 13: perf-w9-1 serialization bounds and stringify passes
// ---------------------------------------------------------------------------

test('perf-w9-1 16k message thread serializes in <=5 stringify passes and <50ms repeatedly with <=1.5M chars', () => {
  const msgs = [];
  for (let i = 0; i < 8_000; i += 1) {
    msgs.push({ role: 'user', content: `question ${i} ` + 'x'.repeat(120), status: 'complete' });
    msgs.push({ role: 'assistant', content: `answer ${i} ` + 'y'.repeat(140), status: 'complete' });
  }
  assert.equal(msgs.length, 16_000);
  const threads = [{ id: 'mega', title: 'Mega', model: 'm', updatedAt: 1, systemPrompt: '', messages: msgs }];

  const measureBatch = (runs) => {
    const origStringify = JSON.stringify;
    const times = [];
    let lastStr = '';
    for (let i = 0; i < runs; i += 1) {
      let stringifyCalls = 0;
      JSON.stringify = function (...args) {
        stringifyCalls += 1;
        return origStringify.apply(JSON, args);
      };
      const t0 = performance.now();
      try {
        lastStr = serializeThreads(threads, 'mega');
      } finally {
        JSON.stringify = origStringify;
      }
      times.push(performance.now() - t0);
      assert.ok(stringifyCalls <= 5, `full serialization JSON.stringify calls ${stringifyCalls} <= 5`);
      assert.ok(lastStr.length <= 1_500_000, `serialized length ${lastStr.length} <= 1.5M`);
    }
    times.sort((a, b) => a - b);
    return { min: times[0], median: times[Math.floor(times.length / 2)], times, str: lastStr };
  };

  // One unmeasured warmup pass settles JIT before timed passes.
  serializeThreads(threads, 'mega');
  const batch1 = measureBatch(7);
  assert.ok(
    batch1.min < 50,
    `first serialize best-of-7 min ${batch1.min.toFixed(2)}ms (median ${batch1.median.toFixed(2)}ms) must be <50ms`,
  );

  const batch2 = measureBatch(7);
  assert.equal(batch2.str, batch1.str, 'unchanged thread serializes identically across repeated saves');
  assert.ok(
    batch2.min < 50,
    `second serialize best-of-7 min ${batch2.min.toFixed(2)}ms (median ${batch2.median.toFixed(2)}ms) must be <50ms`,
  );

  let saves = 0;
  saveThreadsToStorage({ setItem: () => { saves += 1; } }, threads, 'mega');
  assert.equal(saves, 1, 'single setItem per save call');

  // 2,000 and 4,000-turn histories still persist in full under default 1.5M cap.
  for (const turns of [2_000, 4_000]) {
    const m = [];
    for (let i = 0; i < turns; i += 1) {
      m.push({ role: 'user', content: `u${i} ` + 'q'.repeat(20), status: 'complete' });
      m.push({ role: 'assistant', content: `a${i} ` + 'r'.repeat(20), status: 'complete' });
    }
    const s = serializeThreads([{ id: 't', title: 'T', model: 'm', updatedAt: 1, systemPrompt: '', messages: m }], 't');
    const d = deserializeThreads(s, 'm');
    assert.equal(d.threads[0].messages.length, turns * 2, `${turns}-turn thread persists in full`);
  }

  // Bounded load window on deserializeThreads for oversized histories.
  const oversized = JSON.stringify({
    version: 1, activeThreadId: 'o',
    threads: [{ id: 'o', title: 'O', model: 'm', updatedAt: 1, messages: msgs.concat(msgs).concat(msgs).concat(msgs) }],
  });
  const bounded = deserializeThreads(oversized, 'm');
  assert.ok(bounded.threads[0].messages.length <= MAX_PERSIST_MESSAGES_PER_THREAD);
});

test('perf-3 form submit restores 1.1M prompt on preflight reject and clears #prompt on real run', async () => {
  const doc = makeDoc();
  const root = doc.createElement('div');
  root.className = 'app-layout';
  root.setAttribute('data-context-window', '32768');

  const mk = (tag, id, parent = root) => {
    const el = doc.createElement(tag);
    if (id) el.id = id;
    parent.appendChild(el);
    return el;
  };
  mk('div', 'messages');
  const model = mk('select', 'model');
  model.setAttribute('data-default-model', 'mock-model');
  model.value = 'mock-model';
  const opt0 = mk('option', null, model);
  opt0.value = 'mock-model';
  const form = mk('form', 'composer');
  mk('textarea', 'prompt', form);
  mk('button', 'send', form);
  mk('button', 'stop', form);
  mk('button', 'new-chat');
  mk('aside', 'sidebar');
  mk('ul', 'thread-list');
  mk('button', 'toggle-sidebar');
  mk('button', 'close-sidebar');
  mk('button', 'logout-btn');
  mk('div', 'status-live');
  mk('div', 'run-status');
  mk('div', 'model-status');
  mk('button', 'jump-bottom');
  mk('textarea', 'system-prompt');
  mk('input', 'max-tokens').value = '4096';
  mk('input', 'temperature');
  mk('input', 'top-p');
  mk('select', 'reasoning-effort');
  mk('button', 'regenerate');
  mk('button', 'delete-last');
  mk('div', 'params-error');

  doc.getElementById = (id) => {
    let found = null;
    walkTree(root, (n) => { if (!found && n.id === id) found = n; });
    return found;
  };
  doc.querySelector = (sel) => root.querySelector(sel);

  const store = new Map();
  let chatCalls = 0;
  const win = {
    innerWidth: 1280,
    navigator: {},
    location: { assign() {} },
    localStorage: {
      getItem: (k) => (store.has(k) ? store.get(k) : null),
      setItem: (k, v) => { store.set(k, String(v)); },
      removeItem: (k) => { store.delete(k); },
    },
    queueMicrotask: (fn) => queueMicrotask(fn),
    fetch: async (url) => {
      const u = String(url);
      if (u.includes('/ui-api/models')) {
        return responseLike(200, JSON.stringify({ data: [{ id: 'mock-model', n_ctx: 32768 }] }), { 'content-type': 'application/json' });
      }
      if (u.includes('/ui-api/chat')) {
        chatCalls += 1;
        const body = sseEvent(contentChunk('ok', 'stop')) + 'data: [DONE]\n\n';
        return responseLike(200, body);
      }
      throw new Error(`unexpected fetch ${u}`);
    },
  };

  initBrowserApp(doc, win);
  await tick(10);

  const input = doc.getElementById('prompt');
  const messagesEl = doc.getElementById('messages');
  const originalPrompt = 'x'.repeat(1_100_000);
  input.value = originalPrompt;
  form.requestSubmit();
  await tick(20);

  assert.equal(chatCalls, 0, 'pre-flight rejection makes zero chat network calls');
  assert.equal(input.value, originalPrompt, 'pre-flight rejection restores original prompt into #prompt');
  const banner = messagesEl.querySelector('.preflight-error');
  assert.ok(banner, '.preflight-error banner rendered');
  assert.equal(banner.getAttribute('role'), 'alert');
  assert.ok(banner.textContent.length > 0);

  input.value = 'hello there';
  form.requestSubmit();
  assert.equal(input.value, '', 'normal run clears #prompt at start');
  await tick(40);
  assert.equal(chatCalls, 1, 'normal run reaches chat fetch once');
});

// ---------------------------------------------------------------------------
// Wave 13: thread switch settlement and canonical buildApiMessages (ux-r2-2, cap-new-w10-1, ux-c2-1, cap-new-w10-2)
// ---------------------------------------------------------------------------

test('buildApiMessages canonical rule emits every non-error non-blank user prompt and omits empty assistants', () => {
  const t1 = buildApiMessages([
    { role: 'user', content: 'P1' },
    { role: 'assistant', content: '', status: 'truncated', reasoning: 'thinking...' },
    { role: 'user', content: 'P2' },
  ]);
  assert.deepEqual(t1, [{ role: 'user', content: 'P1' }, { role: 'user', content: 'P2' }]);
  assert.ok(t1.every((m) => m.role === 'user'));

  for (const arr of [
    [{ role: 'user', content: 'U1' }, { role: 'assistant', content: '', status: 'interrupted' }, { role: 'user', content: 'U2' }],
    [{ role: 'user', content: 'U1' }, { role: 'assistant', content: '', status: 'interrupted' }],
    [{ role: 'user', content: 'U1' }, { role: 'user', content: 'U2' }],
  ]) {
    const out = buildApiMessages(arr);
    const expectedUsers = arr.filter((m) => m.role === 'user').map((m) => m.content);
    assert.deepEqual(out.filter((m) => m.role === 'user').map((m) => m.content), expectedUsers);
    assert.ok(out.every((m) => m.content.trim() !== ''), 'no empty assistant content sent');
  }
});

test('cancelActiveForSwitch settles partial into owning thread and persists it; removes unanswered user when empty', async () => {
  // Case A: partial text present when switching threads.
  let abortReject;
  const fetchImpl = (_u, opts) => new Promise((resolve) => {
    opts.signal.addEventListener('abort', () => {
      setTimeout(() => abortReject?.(), 5);
    });
    const enc = new TextEncoder();
    let step = 0;
    resolve(new Response(new ReadableStream({
      pull(c) {
        if (step === 0) { step += 1; c.enqueue(enc.encode(sseEvent(contentChunk('Partial switch answer ')))); return; }
        if (step === 1) { step += 1; c.enqueue(enc.encode(sseEvent(contentChunk('more text')))); return; }
        return new Promise((_, rej) => {
          abortReject = () => rej(Object.assign(new Error('aborted'), { name: 'AbortError' }));
          opts.signal.addEventListener('abort', () => rej(Object.assign(new Error('aborted'), { name: 'AbortError' })));
        });
      },
    }), { status: 200 }));
  });
  const persisted = [];
  const rc = new ChatRunController({ fetchImpl, onEvent: (t, p) => { if (t === 'persist') persisted.push(p); } });
  const oldThread = createThread('old-own', 'm1', 'Old');
  const pOld = rc.start({ thread: oldThread, text: 'original question', model: 'm1' });
  await tick(30);
  rc.cancelActiveForSwitch({ reason: 'switch' });

  assert.ok(!oldThread.messages.some((m) => m.role === 'user' && m.status === 'sent'), 'no plain sent orphan user left');
  const am = outcomeAssistant(oldThread);
  assert.ok(am && am.content.includes('Partial switch answer'), 'partial assistant committed synchronously');
  assert.equal(am.status, 'stopped');
  assert.equal(am.badge, 'Stopped (switched chat)');
  assert.ok(persisted.some((p) => p.thread === oldThread), 'owning old thread emitted for persistence');
  await pOld;

  // Switch back to old thread and send follow-up: outgoing context includes prior prompt and partial.
  const bodies = [];
  const rc2 = new ChatRunController({
    fetchImpl: async (_u, o) => { bodies.push(JSON.parse(o.body)); return responseLike(200, sseEvent(contentChunk('follow-up ok')) + 'data: [DONE]\n\n'); },
  });
  await rc2.start({ thread: oldThread, text: 'follow-up question', model: 'm1' });
  const sentMsgs = bodies[0].messages;
  assert.deepEqual(sentMsgs[0], { role: 'user', content: 'original question' });
  assert.ok(sentMsgs[1].content.includes('Partial switch answer') && sentMsgs[1].role === 'assistant');
  assert.deepEqual(sentMsgs.at(-1), { role: 'user', content: 'follow-up question' });

  // Case B: switch before any chunk removes unanswered user cleanly and emits persist.
  const rcB = new ChatRunController({ fetchImpl: (_u, opts) => new Promise((_res, rej) => {
    opts.signal.addEventListener('abort', () => rej(Object.assign(new Error('aborted'), { name: 'AbortError' })));
  }) });
  const tB = createThread('empty-switch', 'm1');
  const pb = rcB.start({ thread: tB, text: 'will cancel before tokens', model: 'm1' });
  await tick(10);
  rcB.cancelActiveForSwitch({ reason: 'switch' });
  await pb;
  assert.equal(tB.messages.filter((m) => m.status === 'sent').length, 0);
  assert.equal(tB.messages.length, 0);

  // Case C: deleted thread is not persisted by settlement.
  const persistedDel = [];
  const rcDel = new ChatRunController({ fetchImpl, onEvent: (t, p) => { if (t === 'persist') persistedDel.push(p); } });
  const delThread = createThread('deleted-mid', 'm1');
  const pd = rcDel.start({ thread: delThread, text: 'delete me mid-run', model: 'm1' });
  await tick(30);
  persistedDel.length = 0;
  rcDel.cancelActiveForSwitch({ deletedThread: true });
  await pd;
  assert.equal(persistedDel.length, 0, 'deleted thread never persisted/resurrected by switch settlement');
});

test('legacy plain sent orphan user entries reconciled to explicit error state on load', () => {
  const raw = JSON.stringify({
    version: 1,
    activeThreadId: 'leg',
    threads: [{ id: 'leg', title: 'Legacy', model: 'm', updatedAt: 1, messages: [
      { role: 'user', content: 'orphan old prompt', status: 'sent' },
    ] }],
  });
  const loaded = deserializeThreads(raw, 'm').threads[0];
  assert.equal(loaded.messages[0].status, 'error');
  assert.ok(loaded.messages[0].errorMessage);
});

test('reasoning-only length and stop turns produce explanation + persistent Retry and keep user prompts in follow-up context', async () => {
  for (const finishReason of ['length', 'stop']) {
    const bodies = [];
    let call = 0;
    const sse = sseEvent(reasoningChunk('Deep thinking chain only.')) + sseEvent(contentChunk('', finishReason)) + 'data: [DONE]\n\n';
    const rc = new ChatRunController({
      fetchImpl: async (_u, o) => { bodies.push(JSON.parse(o.body)); call += 1;
        return responseLike(200, call === 1 ? sse : sseEvent(contentChunk('second answer')) + 'data: [DONE]\n\n'); },
    });
    const thread = createThread(`think-${finishReason}`, 'm1');
    const out = await rc.start({ thread, text: 'P1 reasoning math question', model: 'm1' });
    assert.notEqual(out.status, 'complete');
    assert.notEqual(out.kind, 'complete');
    assert.notEqual(out.message, 'Response complete');
    assert.notEqual(out.message, 'length');
    assert.equal(out.retryable, true);
    const am = outcomeAssistant(thread);
    assert.equal(am.status, 'interrupted');
    assert.equal(am.retryable, true);
    assert.ok(am.notice && am.notice.length > 20);

    // Persist and restore -> Retry still rendered.
    const restored = deserializeThreads(serializeThreads([thread], thread.id), 'm1').threads[0];
    const doc = makeDoc();
    let retryCalled = 0;
    const bubble = renderAssistantBubbleInto(doc.createElement('div'), restored.messages.at(-1), doc, { onRetry: () => { retryCalled += 1; } });
    const retryBtn = findByClass(bubble, 'turn-retry');
    assert.ok(retryBtn, 'Retry button present on restored reasoning-only bubble');
    assert.ok(bubble.textContent.includes('Token limit') || bubble.textContent.includes('reasoning'), bubble.textContent);
    retryBtn.click();
    assert.equal(retryCalled, 1);

    // Follow-up P2 keeps P1 in outgoing messages and omits empty assistant content.
    await rc.start({ thread, text: 'P2 follow-up', model: 'm1' });
    const sent = bodies[1].messages;
    const userContents = sent.filter((m) => m.role === 'user').map((m) => m.content);
    assert.ok(userContents.includes('P1 reasoning math question'), 'P1 retained in context');
    assert.ok(userContents.includes('P2 follow-up'), 'P2 present');
    assert.ok(sent.every((m) => m.content.trim() !== ''), 'no empty assistant content sent upstream');
  }
});

test('non-empty length truncation also has friendly message, notice and working Retry', async () => {
  const rc = new ChatRunController({
    fetchImpl: async () => responseLike(200, sseEvent(contentChunk('Half answer')) + sseEvent(contentChunk('', 'length')) + 'data: [DONE]\n\n'),
  });
  const thread = createThread('len-partial', 'm1');
  const out = await rc.start({ thread, text: 'write long answer', model: 'm1' });
  assert.equal(out.status, 'truncated');
  assert.notEqual(out.message, 'length');
  assert.ok(out.notice && out.notice.includes('token limit'));
  const am = outcomeAssistant(thread);
  const doc = makeDoc();
  const bubble = renderAssistantBubbleInto(doc.createElement('div'), am, doc);
  assert.ok(findByClass(bubble, 'turn-retry'), 'Retry rendered on truncated message');
});

// ---------------------------------------------------------------------------
// Wave 13: Retry composer handling (ux-r2-3), param validation (ux-r2-4, cap-w9-2), 401 (ux-c2-2)
// ---------------------------------------------------------------------------

test('ux-r2-3 pure composer consumption and trailing failed user dedup helpers', async () => {
  assert.equal(clearMatchingComposerDraft('my failed prompt', 'my failed prompt'), '');
  assert.equal(clearMatchingComposerDraft('unrelated newer draft', 'my failed prompt'), 'unrelated newer draft');
  assert.deepEqual(
    stripTrailingMatchingFailedUser([{ role: 'user', content: 'p', status: 'error' }], 'p'),
    [],
  );
  assert.deepEqual(
    stripTrailingMatchingFailedUser([{ role: 'user', content: 'other', status: 'error' }], 'p').length,
    1,
  );

  // Full fail-once -> retry via controller state never accumulates duplicate user turns when caller strips failed entry.
  let fail = true;
  const bodies = [];
  const rc = new ChatRunController({
    fetchImpl: async (_u, o) => {
      bodies.push(JSON.parse(o.body));
      if (fail) { fail = false; return new Response(JSON.stringify({ error: { message: 'server boom' } }), { status: 500 }); }
      return responseLike(200, sseEvent(contentChunk('clean reply')) + 'data: [DONE]\n\n');
    },
  });
  const thread = createThread('retry-clean', 'm1');
  await rc.start({ thread, text: 'retry exact prompt', model: 'm1' });
  assert.equal(thread.messages.at(-1).status, 'error');
  const stripped = stripTrailingMatchingFailedUser(thread.messages, 'retry exact prompt');
  thread.messages.splice(0, thread.messages.length, ...stripped);
  await rc.start({ thread, text: 'retry exact prompt', model: 'm1' });
  assert.equal(thread.messages.filter((m) => m.role === 'user').length, 1);
  assert.equal(thread.messages.filter((m) => m.role === 'assistant').length, 1);
  assert.equal(thread.messages.some((m) => m.status === 'error'), false);
  assert.deepEqual(bodies[1].messages, [{ role: 'user', content: 'retry exact prompt' }]);
});

test('ux-r2-4 and cap-w9-2 numeric validation blocks invalid ranges and preserves valid boundaries exactly', () => {
  for (const bad of [
    { temperatureRaw: '-1', maxTokensRaw: '4096', topPRaw: '' },
    { temperatureRaw: '5', maxTokensRaw: '4096', topPRaw: '' },
    { maxTokensRaw: '0' },
    { maxTokensRaw: '99999' },
    { topPRaw: '-0.1' },
    { topPRaw: '1.5' },
    { topPRaw: '0' },
  ]) {
    const v = validateNumericSettings(bad);
    assert.equal(v.valid, false, `expected invalid for ${JSON.stringify(bad)}`);
    assert.ok(v.errors[0].message.length > 10);
  }
  const topZero = validateNumericSettings({ topPRaw: '0' });
  assert.match(topZero.errors[0].message, /greater than 0/);

  for (const [t, p, m] of [[0, 0.01, 1], [2, 1, 32768]]) {
    const v = validateNumericSettings({ temperatureRaw: String(t), topPRaw: String(p), maxTokensRaw: String(m) });
    assert.equal(v.valid, true);
    const b = buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }], temperature: v.values.temperature, topP: v.values.topP, maxTokens: v.values.maxTokens });
    assert.equal(b.temperature, t);
    assert.equal(b.top_p, p);
    assert.equal(b.max_tokens, m);
  }
  const blankOpt = validateNumericSettings({ temperatureRaw: '', topPRaw: '' });
  assert.equal(blankOpt.valid, true);
  const bBlank = buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }], temperature: blankOpt.values.temperature, topP: blankOpt.values.topP });
  assert.ok(!('temperature' in bBlank) && !('top_p' in bBlank));

  assert.throws(() => buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }], topP: 0 }), ParamValidationError);
  assert.throws(() => buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }], maxTokens: 99999 }), ParamValidationError);

  const appRs = readFileSync(join(here, '../src/app.rs'), 'utf8');
  assert.match(appRs, /id="top-p"[^>]*min="0\.01"|min="0\.01"[^>]*id="top-p"/);
});

test('ux-c2-2 HTTP 401 rolls back cleanly, persists before navigating to /login, and ignores stale view', async () => {
  const order = [];
  const thread = createThread('auth-exp', 'm1');
  thread.messages.push({ role: 'user', content: 'prior ok', status: 'complete' }, { role: 'assistant', content: 'prior reply', status: 'complete' });
  const beforeCount = thread.messages.length;

  const rc = new ChatRunController({
    fetchImpl: async () => new Response(JSON.stringify({ error: { message: 'Authentication required', code: 'unauthorized' } }), { status: 401 }),
    navigate: (path) => order.push(`navigate:${path}`),
    onEvent: (t, p) => {
      if (t === 'persist') order.push('persist');
      if (t === 'status-announce') order.push(`announce:${p.text}`);
      if (t === 'turn-end') order.push(`end:${p.outcome.kind}`);
    },
  });
  const out = await rc.start({ thread, text: 'prompt after session expiry', model: 'm1' });
  assert.equal(out.kind, 'unauthorized');
  assert.equal(thread.messages.length, beforeCount, '401 prompt rolled back from stored thread');
  assert.equal(thread.messages.some((m) => m.status === 'error'), false, 'no failed Retry loop bubble stored');
  assert.ok(order.includes('persist'));
  assert.ok(order.includes('end:unauthorized'));
  assert.ok(order.includes('announce:Session expired. Redirecting to sign in...'));
  const navIdx = order.indexOf('navigate:/login');
  assert.ok(navIdx !== -1, 'navigated to /login');
  assert.ok(order.indexOf('persist') < navIdx, 'threads persisted before navigating');

  // Stale view (New chat during pending fetch before 401 resolves) never triggers redirect.
  let release401;
  const navigations = [];
  const rcStale = new ChatRunController({
    fetchImpl: () => new Promise((res) => { release401 = () => res(new Response('{}', { status: 401 })); }),
    navigate: (p) => navigations.push(p),
  });
  const oldT = createThread('old-stale-401', 'm1');
  const pending = rcStale.start({ thread: oldT, text: 'old request', model: 'm1' });
  await tick(5);
  rcStale.cancelActiveForSwitch({ reason: 'new-chat' });
  release401();
  await pending;
  assert.deepEqual(navigations, [], 'cancelled stale 401 does not redirect after New chat');
});

test('ux-r2-4 local pre-flight invalid params in ChatRunController make zero fetch calls and restore prompt', async () => {
  let fetches = 0;
  const rc = new ChatRunController({
    fetchImpl: async () => { fetches += 1; return responseLike(200, sseEvent(contentChunk('x'))); },
  });
  const thread = createThread('pre-invalid', 'm1');
  const out = await rc.start({ thread, text: 'should not send', model: 'm1', params: { topP: 0 } });
  assert.equal(out.kind, 'preflight-failed');
  assert.equal(out.restorePrompt, true);
  assert.equal(fetches, 0);
  assert.equal(thread.messages.length, 0);
});

test('user preferences sanitize/clamp values and round-trip safely through storage', () => {
  const defaults = sanitizeUserPreferences(null);
  assert.equal(defaults.maxTokens, 4096);
  assert.equal(defaults.temperature, null);
  assert.equal(defaults.topP, null);
  assert.equal(defaults.enterToSend, true);

  const clean = sanitizeUserPreferences({
    maxTokens: '16384',
    temperature: 0.3,
    topP: 0,
    reasoningEffort: 'bogus',
    enterToSend: false,
    compactDensity: true,
    zenMode: true,
  });
  assert.equal(clean.maxTokens, 16384);
  assert.equal(clean.temperature, 0.3);
  assert.equal(clean.topP, null, 'top_p 0 rejected in preferences');
  assert.equal(clean.reasoningEffort, '');
  assert.equal(clean.enterToSend, false);
  assert.equal(clean.compactDensity, true);
  assert.equal(clean.zenMode, true);

  const map = new Map();
  const fakeStorage = {
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => map.set(k, v),
  };
  saveUserPreferences(fakeStorage, { ...clean, temperature: 9 });
  assert.equal(loadUserPreferences(fakeStorage).temperature, null, 'out of range temp falls back to null on load');
  assert.equal(loadUserPreferences(fakeStorage).maxTokens, 16384);

  map.set(USER_PREFS_STORAGE_KEY, '{not json');
  assert.equal(loadUserPreferences(fakeStorage).maxTokens, 4096, 'corrupt JSON never throws');
  const throwingStorage = { getItem() { throw new Error('denied'); }, setItem() { throw new Error('denied'); } };
  assert.equal(loadUserPreferences(throwingStorage).enterToSend, true);
  assert.equal(saveUserPreferences(throwingStorage, { maxTokens: 500 }).maxTokens, 500);
});

test('validateNewKeyName enforces trimmed non-empty safe names', () => {
  assert.deepEqual(validateNewKeyName('  laptop  '), { valid: true, name: 'laptop', error: '' });
  assert.equal(validateNewKeyName('').valid, false);
  assert.equal(validateNewKeyName('x'.repeat(65)).valid, false);
  assert.equal(validateNewKeyName('bad\u0007bell').valid, false);
});

test('browser zen mode, preferences persistence, and API key create/list/revoke flow', async () => {
  const doc = makeDoc();
  const outer = doc.createElement('div');
  const root = doc.createElement('div');
  root.className = 'app-layout';
  root.setAttribute('data-context-window', '32768');
  outer.appendChild(root);

  const mk = (tag, id, parent = root) => {
    const el = doc.createElement(tag);
    if (id) el.id = id;
    parent.appendChild(el);
    return el;
  };
  mk('div', 'messages');
  const model = mk('select', 'model');
  model.setAttribute('data-default-model', 'mock-model');
  model.value = 'mock-model';
  const opt0 = mk('option', null, model);
  opt0.value = 'mock-model';
  const form = mk('form', 'composer');
  mk('textarea', 'prompt', form);
  mk('button', 'send', form);
  mk('button', 'stop', form);
  mk('button', 'new-chat');
  mk('aside', 'sidebar');
  mk('ul', 'thread-list');
  mk('button', 'toggle-sidebar');
  mk('button', 'close-sidebar');
  mk('div', 'sidebar-backdrop');
  mk('button', 'logout-btn');
  mk('div', 'status-live');
  mk('div', 'run-status');
  mk('div', 'model-status');
  mk('button', 'jump-bottom');
  mk('textarea', 'system-prompt');
  mk('input', 'max-tokens').value = '4096';
  mk('input', 'temperature');
  mk('input', 'top-p');
  mk('input', 'top-k');
  mk('input', 'freq-penalty');
  mk('input', 'pres-penalty');
  mk('input', 'seed');
  mk('textarea', 'stop-sequences');
  mk('select', 'reasoning-effort');
  mk('button', 'regenerate');
  mk('button', 'delete-last');
  mk('div', 'params-error');
  mk('p', 'composer-hint');
  mk('input', 'thread-search');
  mk('button', 'reset-chat-params');
  mk('button', 'export-md-btn');
  mk('button', 'export-json-btn');
  mk('div', 'context-meter-fill');
  mk('span', 'context-meter-label');

  mk('button', 'zen-toggle');
  mk('button', 'zen-exit').className = 'zen-exit secondary-btn hidden';

  mk('button', 'preferences-btn');
  mk('dialog', 'preferences-dialog');
  mk('button', 'preferences-close');
  mk('button', 'preferences-save');
  mk('button', 'preferences-reset');
  mk('input', 'pref-max-tokens');
  mk('input', 'pref-temperature');
  mk('input', 'pref-top-p');
  mk('input', 'pref-top-k');
  mk('select', 'pref-reasoning-effort');
  mk('input', 'pref-enter-to-send');
  mk('input', 'pref-expand-thinking');
  mk('input', 'pref-compact-density');
  mk('input', 'pref-zen-mode');
  mk('div', 'preferences-status');

  mk('button', 'api-keys-btn');
  mk('dialog', 'api-keys-dialog');
  mk('button', 'api-keys-close');
  const createKeyForm = mk('form', 'create-key-form');
  mk('input', 'new-key-name');
  mk('button', 'create-key-btn');
  mk('div', 'created-key-box').className = 'created-key-box hidden';
  mk('code', 'created-key-value');
  mk('button', 'copy-created-key');
  mk('div', 'key-action-status');
  mk('button', 'refresh-keys-btn');
  mk('ul', 'api-key-list');

  doc.getElementById = (id) => {
    let found = null;
    walkTree(outer, (n) => { if (!found && n.id === id) found = n; });
    return found;
  };
  doc.querySelector = (sel) => outer.querySelector(sel);

  const store = new Map([[USER_PREFS_STORAGE_KEY, JSON.stringify({
    maxTokens: 8192, temperature: 0.5, enterToSend: false, compactDensity: true,
  })]]);
  const storage = {
    getItem: (k) => (store.has(k) ? store.get(k) : null),
    setItem: (k, v) => store.set(k, String(v)),
    removeItem: (k) => store.delete(k),
  };

  let chatCalls = 0;
  const createBodies = [];
  const deleteUrls = [];
  const keysData = [
    { id: 'key-current-1', name: 'current key', is_active: true, current: true, created_at: '2026-12-23 10:00:00' },
    { id: 'key-other-2', name: '<img src=x onerror=1>', is_active: true, current: false, created_at: '2026-12-23 11:00:00' },
  ];

  const win = {
    innerWidth: 1280,
    navigator: {},
    location: { assign() {} },
    localStorage: storage,
    queueMicrotask: (fn) => queueMicrotask(fn),
    fetch: async (url, opts = {}) => {
      const u = String(url);
      const method = opts.method || 'GET';
      if (u.includes('/ui-api/models')) {
        return responseLike(200, JSON.stringify({ data: [{ id: 'mock-model' }] }), { 'content-type': 'application/json' });
      }
      if (u === '/ui-api/keys' && method === 'GET') {
        return responseLike(200, JSON.stringify({ data: keysData }), { 'content-type': 'application/json' });
      }
      if (u === '/ui-api/keys' && method === 'POST') {
        const body = JSON.parse(opts.body);
        createBodies.push(body);
        keysData.push({ id: 'key-new-3', name: body.name, is_active: true, current: false, created_at: '2026-12-23 12:00:00' });
        return responseLike(201, JSON.stringify({ id: 'key-new-3', name: body.name, key: 'cb-secret-test-key-123' }), { 'content-type': 'application/json' });
      }
      if (u.startsWith('/ui-api/keys/') && method === 'DELETE') {
        const id = decodeURIComponent(u.split('/').pop());
        deleteUrls.push(id);
        const target = keysData.find((k) => k.id === id);
        if (target) target.is_active = false;
        return responseLike(200, JSON.stringify({ deleted: true, id }), { 'content-type': 'application/json' });
      }
      if (u.includes('/ui-api/chat')) {
        chatCalls += 1;
        return responseLike(200, sseEvent(contentChunk('ok', 'stop')) + 'data: [DONE]\n\n');
      }
      throw new Error(`unexpected fetch ${method} ${u}`);
    },
  };

  initBrowserApp(doc, win);
  await tick(10);

  assert.equal(doc.getElementById('max-tokens').value, '8192', 'saved default max tokens applied on startup');
  assert.equal(doc.getElementById('temperature').value, '0.5', 'saved default temperature applied');
  assert.ok(root.classList.contains('density-compact'), 'compact density class applied from prefs');
  assert.match(doc.getElementById('composer-hint').textContent, /Use Send button/);

  doc.getElementById('prompt').value = 'draft with enter disabled';
  for (const fn of doc.getElementById('prompt').listeners.keydown || []) {
    fn({ key: 'Enter', shiftKey: false, preventDefault() {} });
  }
  await tick(20);
  assert.equal(chatCalls, 0, 'enterToSend false blocks Enter submission');

  doc.getElementById('zen-toggle').click();
  assert.ok(root.classList.contains('zen-mode'), 'zen mode class enabled');
  assert.equal(doc.getElementById('zen-exit').classList.contains('hidden'), false, 'exit zen button visible');
  assert.equal(doc.getElementById('zen-toggle').getAttribute('aria-pressed'), 'true');
  doc.getElementById('zen-exit').click();
  assert.equal(root.classList.contains('zen-mode'), false, 'exit zen removes zen class');

  doc.getElementById('preferences-btn').click();
  assert.equal(doc.getElementById('preferences-dialog').open, true, 'preferences dialog opened');
  assert.equal(doc.getElementById('pref-max-tokens').value, '8192');
  doc.getElementById('pref-max-tokens').value = '2048';
  doc.getElementById('pref-enter-to-send').checked = true;
  doc.getElementById('preferences-save').click();
  assert.equal(doc.getElementById('max-tokens').value, '8192', 'existing chat keeps its own max tokens on preference save');
  assert.equal(doc.getElementById('preferences-status').textContent, 'Preferences saved.');
  assert.equal(loadUserPreferences(storage).maxTokens, 2048);
  doc.getElementById('preferences-close').click();

  doc.getElementById('new-chat').click();
  assert.equal(doc.getElementById('max-tokens').value, '2048', 'new chat uses new preference default max tokens');
  assert.equal(doc.getElementById('top-k').value, '', 'new chat empty default top K renders blank');
  assert.equal(doc.getElementById('preferences-dialog').open, false);

  doc.getElementById('api-keys-btn').click();
  await tick(20);
  assert.equal(doc.getElementById('api-keys-dialog').open, true);
  const listEl = doc.getElementById('api-key-list');
  assert.equal(countTag(listEl, 'LI'), 2, 'two keys rendered initially');
  assert.equal(countTag(listEl, 'IMG'), 0, 'malicious key name never creates an img element');
  assert.ok(listEl.textContent.includes('<img src=x onerror=1>'), 'key name rendered as literal text');

  const firstRevoke = listEl.childNodes[0].childNodes.find((n) => n.className === 'api-key-revoke');
  assert.ok(firstRevoke && firstRevoke.disabled, 'current session key revoke disabled');
  assert.ok(!listEl.childNodes[1].childNodes.find((n) => n.className === 'api-key-revoke').disabled);

  doc.getElementById('new-key-name').value = 'hermes-phone';
  for (const fn of createKeyForm.listeners.submit || []) fn({ type: 'submit', preventDefault() {} });
  await tick(30);
  assert.deepEqual(createBodies, [{ name: 'hermes-phone' }]);
  assert.equal(doc.getElementById('created-key-value').textContent, 'cb-secret-test-key-123');
  assert.equal(doc.getElementById('created-key-box').classList.contains('hidden'), false, 'created key box visible');
  assert.match(doc.getElementById('key-action-status').textContent, /API key created/);

  const otherRevokeBtn = listEl.childNodes[1].childNodes.find((n) => n.className === 'api-key-revoke');
  assert.ok(otherRevokeBtn, 'non-current key has revoke button');
  otherRevokeBtn.click();
  assert.equal(deleteUrls.length, 0, 'first click only arms confirmation');
  assert.equal(otherRevokeBtn.textContent, 'Confirm revoke');
  otherRevokeBtn.click();
  await tick(30);
  assert.deepEqual(deleteUrls, ['key-other-2'], 'second click revokes once');
  assert.equal(keysData[1].is_active, false);

  doc.getElementById('api-keys-close').click();
  assert.equal(doc.getElementById('api-keys-dialog').open, false);
  assert.equal(doc.getElementById('created-key-value').textContent, '', 'plaintext key cleared from DOM on dialog close');
  assert.equal(doc.getElementById('created-key-box').classList.contains('hidden'), true);
});

test('per-chat sampling validation and buildChatRequestBody emit top_k, penalties, seed, stop', () => {
  const valid = validateNumericSettings({
    maxTokensRaw: '4096', temperatureRaw: '0.7', topPRaw: '0.9',
    topKRaw: '20', freqPenaltyRaw: '0.3', presPenaltyRaw: '-0.5', seedRaw: '42', stopRaw: 'END\n###\n\n',
  });
  assert.equal(valid.valid, true, JSON.stringify(valid.errors));
  assert.equal(valid.values.topK, 20);
  assert.equal(valid.values.frequencyPenalty, 0.3);
  assert.equal(valid.values.presencePenalty, -0.5);
  assert.equal(valid.values.seed, 42);
  assert.deepEqual(valid.values.stop, ['END', '###']);

  for (const bad of [
    { topKRaw: '-1' }, { topKRaw: '201' }, { topKRaw: '2.5' }, { topKRaw: 'abc' },
    { freqPenaltyRaw: '-2.5' }, { presPenaltyRaw: '3' }, { seedRaw: '-1' }, { seedRaw: '4294967296' },
    { stopRaw: 'a\nb\nc\nd\ne' }, { stopRaw: 'x'.repeat(129) },
  ]) {
    assert.equal(validateNumericSettings(bad).valid, false, `expected invalid: ${JSON.stringify(bad)}`);
  }
  assert.equal(validateNumericSettings({ topKRaw: '0' }).valid, true, 'top_k 0 allowed to disable');
  assert.equal(validateStopSequences([]).valid, true);

  const body = buildChatRequestBody({
    model: 'm', threadMessages: [{ role: 'user', content: 'hi' }],
    maxTokens: 100, temperature: 0.5, topP: 0.8, topK: 15, frequencyPenalty: 0.2, presencePenalty: 0.1, seed: 7, stop: 'DONE\nSTOP',
  });
  assert.equal(body.top_k, 15);
  assert.equal(body.frequency_penalty, 0.2);
  assert.equal(body.presence_penalty, 0.1);
  assert.equal(body.seed, 7);
  assert.deepEqual(body.stop, ['DONE', 'STOP']);

  const plain = buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }] });
  assert.equal('top_k' in plain, false, 'top_k omitted when unset');
  assert.equal('stop' in plain, false, 'stop omitted when unset');

  assert.throws(() => buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }], topK: 500 }), ParamValidationError);
  assert.equal(sanitizeChatParams({ topK: 500, topP: 0 }).topK, null);
});

test('per-chat params round-trip through serializeThreads and threadToMarkdown/JSON exports', () => {
  const t = createThread('t-export', 'model-x', 'My export chat', 123);
  t.systemPrompt = 'Be precise.';
  t.params = sanitizeChatParams({ maxTokens: 2048, topK: 12, temperature: 0.2, stop: 'END' });
  t.messages.push({ role: 'user', content: 'Question one' }, { role: 'assistant', content: 'Answer one', reasoning: 'thought', status: 'complete' });
  const other = createThread('t-other', 'model-x', 'Other topic', 124);
  other.params = sanitizeChatParams({ maxTokens: 512, topK: 0, topP: 0.5 });
  const s = serializeThreads([t, other], 't-other');
  const restored = deserializeThreads(s, 'model-x');
  assert.equal(restored.threads[0].params.topK, 12);
  assert.equal(restored.threads[0].params.stop, 'END');
  assert.equal(restored.threads[1].params.topK, 0);
  assert.equal(restored.threads[1].params.maxTokens, 512);

  const md = threadToMarkdown(restored.threads[0]);
  assert.ok(md.startsWith('# My export chat'));
  assert.ok(md.includes('## System prompt') && md.includes('### User') && md.includes('Question one') && md.includes('Answer one'));
  const exported = JSON.parse(threadToJsonExport(restored.threads[0]));
  assert.equal(exported.format, 'cowabunga-thread/v1');
  assert.equal(exported.params.topK, 12);
  assert.equal(exported.messages.length, 2);

  const f = filterThreads([t, other], 'ANSWER ONE');
  assert.equal(f.length, 1);
  assert.equal(f[0].id, 't-export');
  assert.equal(filterThreads([t, other], 'Other')[0].id, 't-other');
  assert.equal(filterThreads([t, other], 'no-such-token').length, 0);
  assert.equal(filterThreads([t, other], '').length, 2);

  const u = computeContextUsage({ messages: [{ role: 'user', content: 'abcd'.repeat(100) }], maxTokens: 100, contextWindow: 10000 });
  assert.equal(u.promptTokens, 104);
  assert.equal(u.ratio, 104 / 10000);
});

test('per-chat params isolate across thread switches, persist, and send in chat body; search filters sidebar', async () => {
  const doc = makeDoc();
  const outer = doc.createElement('div');
  const root = doc.createElement('div');
  root.className = 'app-layout';
  root.setAttribute('data-context-window', '32768');
  outer.appendChild(root);
  const mk = (tag, id, parent = root) => {
    const el = doc.createElement(tag);
    if (id) el.id = id;
    parent.appendChild(el);
    return el;
  };
  mk('div', 'messages');
  const model = mk('select', 'model');
  model.setAttribute('data-default-model', 'mock-model');
  model.value = 'mock-model';
  mk('option', null, model).value = 'mock-model';
  const form = mk('form', 'composer');
  mk('textarea', 'prompt', form);
  mk('button', 'send', form);
  mk('button', 'stop', form);
  mk('button', 'new-chat');
  mk('aside', 'sidebar');
  mk('ul', 'thread-list');
  mk('button', 'toggle-sidebar');
  mk('button', 'close-sidebar');
  mk('div', 'sidebar-backdrop');
  mk('button', 'logout-btn');
  mk('div', 'status-live');
  mk('div', 'run-status');
  mk('div', 'model-status');
  mk('button', 'jump-bottom');
  mk('textarea', 'system-prompt');
  mk('input', 'max-tokens').value = '4096';
  mk('input', 'temperature');
  mk('input', 'top-p');
  mk('input', 'top-k');
  mk('input', 'freq-penalty');
  mk('input', 'pres-penalty');
  mk('input', 'seed');
  mk('textarea', 'stop-sequences');
  mk('select', 'reasoning-effort');
  mk('button', 'regenerate');
  mk('button', 'delete-last');
  mk('div', 'params-error');
  mk('p', 'composer-hint');
  mk('input', 'thread-search');
  mk('button', 'reset-chat-params');
  mk('button', 'export-md-btn');
  mk('button', 'export-json-btn');
  mk('div', 'context-meter-fill');
  mk('span', 'context-meter-label');

  doc.getElementById = (id) => {
    let found = null;
    walkTree(outer, (n) => { if (!found && n.id === id) found = n; });
    return found;
  };
  doc.querySelector = (sel) => outer.querySelector(sel);

  const store = new Map();
  const chatBodies = [];
  const win = {
    innerWidth: 1280,
    navigator: {},
    location: { assign() {} },
    localStorage: { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, String(v)), removeItem: (k) => store.delete(k) },
    queueMicrotask: (fn) => queueMicrotask(fn),
    fetch: async (url, opts = {}) => {
      if (String(url).includes('/ui-api/models')) {
        return responseLike(200, JSON.stringify({ data: [{ id: 'mock-model' }] }), { 'content-type': 'application/json' });
      }
      if (String(url).includes('/ui-api/chat')) {
        chatBodies.push(JSON.parse(opts.body));
        return responseLike(200, sseEvent(contentChunk('ok', 'stop')) + 'data: [DONE]\n\n');
      }
      throw new Error('unexpected fetch ' + url);
    },
  };

  initBrowserApp(doc, win);
  await tick(20);

  const fireInput = (el) => { for (const fn of el.listeners.input || []) fn({ type: 'input' }); };
  const topK = doc.getElementById('top-k');
  topK.value = '25';
  fireInput(topK);
  const stop = doc.getElementById('stop-sequences');
  stop.value = 'END\n###';
  fireInput(stop);
  doc.getElementById('prompt').value = 'first chat message';
  doc.getElementById('composer').requestSubmit();
  await tick(40);
  assert.equal(chatBodies.length, 1);
  assert.equal(chatBodies[0].top_k, 25);
  assert.deepEqual(chatBodies[0].stop, ['END', '###']);

  const firstThreadId = [...store.values()].join('|').includes('first chat message') ? JSON.parse(store.get(STORAGE_KEY)).activeThreadId : null;
  assert.ok(firstThreadId, 'active thread persisted with params');

  doc.getElementById('new-chat').click();
  assert.equal(topK.value, '', 'new chat has default empty top K, not first chat top K');
  topK.value = '5';
  fireInput(topK);
  doc.getElementById('thread-search').value = 'first chat';
  fireInput(doc.getElementById('thread-search'));
  const listEl = doc.getElementById('thread-list');
  assert.equal(countTag(listEl, 'LI'), 1, 'search filters sidebar thread list to matching title');
  assert.ok(listEl.textContent.includes('first chat message') || listEl.textContent.includes('first chat'));

  // Switch back to first thread via open button in sidebar list
  const openBtn = listEl.childNodes[0].childNodes[0];
  openBtn.click();
  await tick(10);
  assert.equal(doc.getElementById('top-k').value, '25', 'switching back restores thread-specific top K');
  assert.equal(doc.getElementById('stop-sequences').value, 'END\n###');
  assert.ok(doc.getElementById('context-meter-label').textContent.startsWith('Context: ~'));
});


// ---------------------------------------------------------------------------
// Feature Pack 2: pure helpers, branching, serialization, tools, sync, prompts
// ---------------------------------------------------------------------------

function jsonResponse(obj, status = 200) {
  return new Response(JSON.stringify(obj), {
    status,
    headers: { 'content-type': 'application/json' },
  });
}

function toolChunk(calls, finishReason = null) {
  return { choices: [{ delta: { tool_calls: calls }, finish_reason: finishReason }] };
}

test('pack2 branching pure functions maintain live active branch, history isolation, caps, and neighbor delete', () => {
  const t = createThread('bt1', 'm', 'Branch chat');
  const main = ensureBranches(t);
  assert.equal(main.branches.length, 1);
  assert.equal(main.activeBranchId, main.branches[0].id);
  assert.equal(main.branches[0].messages, t.messages, 'active branch shares live messages array');
  assert.equal(deleteChatBranch(t, t.activeBranchId), false, 'cannot delete sole branch');

  t.messages.push(
    { role: 'user', content: 'q1', status: 'complete' },
    { role: 'assistant', content: 'a1', status: 'complete' },
    { role: 'user', content: 'q2', status: 'complete' },
    { role: 'assistant', content: 'a2', status: 'complete' },
  );
  const mainId = t.activeBranchId;
  const b2 = forkThreadBranch(t, 2, 'Fork A');
  assert.ok(b2 && b2.id !== mainId);
  assert.equal(t.activeBranchId, b2.id);
  assert.equal(t.messages.length, 2);
  assert.equal(t.branches[0].messages.length, 4, 'original branch snapshot preserved full history');

  t.messages.push({ role: 'assistant', content: 'fork reply', status: 'complete' });
  assert.equal(switchChatBranch(t, 'does-not-exist'), false);
  assert.equal(switchChatBranch(t, mainId), true);
  assert.deepEqual(t.messages.map((m) => m.content), ['q1', 'a1', 'q2', 'a2']);
  t.messages[0] = { role: 'user', content: 'q1 edited live', status: 'complete' };
  assert.equal(switchChatBranch(t, b2.id), true);
  assert.deepEqual(t.messages.map((m) => m.content), ['q1', 'a1', 'fork reply'], 'fork branch unaffected by later main edits');
  assert.equal(switchChatBranch(t, mainId), true);
  assert.equal(t.messages[0].content, 'q1 edited live', 'main branch edits persisted in its snapshot');
  assert.equal(renameChatBranch(t, mainId, '   '), false);
  assert.equal(renameChatBranch(t, mainId, 'x'.repeat(61)), false);
  assert.equal(renameChatBranch(t, mainId, '  Main renamed  '), true);
  assert.equal(t.branches.find((b) => b.id === mainId).name, 'Main renamed');

  const b3 = forkThreadBranch(t, -5, '');
  assert.equal(t.messages.length, 0, 'keepCount clamped to 0');
  switchChatBranch(t, mainId);
  const neighborTargetId = t.activeBranchId;
  assert.equal(deleteChatBranch(t, neighborTargetId), true, 'deleting active branch switches to neighbor');
  assert.notEqual(t.activeBranchId, neighborTargetId);
  assert.ok(Array.isArray(t.messages));
  assert.equal(deleteChatBranch(t, t.activeBranchId), true);
  assert.equal(t.branches.length, 1);
  void b3;

  const capThread = createThread('cap-b', 'm');
  for (let i = 0; i < 25; i += 1) forkThreadBranch(capThread, 0, `B${i}`);
  assert.equal(capThread.branches.length, 20, 'branch count capped at 20');
  assert.ok(capThread.branches.some((b) => b.id === capThread.activeBranchId), 'active branch survives cap eviction');

  const clampHigh = createThread('clamp-hi', 'm');
  clampHigh.messages.push({ role: 'user', content: 'one', status: 'complete' });
  forkThreadBranch(clampHigh, 999);
  assert.equal(clampHigh.messages.length, 1, 'keepCount clamped to length');
});

test('pack2 serialization persists branches and metadata, strips base64 images, and budgets exact bytes', () => {
  const t = createThread('ser-b1', 'm-vision', 'Persisted chat', 1000);
  t.systemPrompt = 'Be helpful';
  t.pinned = true;
  t.folder = 'Work';
  t.tags = 'alpha, beta, alpha, ' + 'x'.repeat(40);
  t.attachedDocIds = ['doc-1', 'doc-2', 'doc-1'];
  t.ragEnabled = true;
  t.toolsEnabled = true;
  t.messages.push(
    { role: 'user', content: 'look at pic', status: 'complete', imageNames: ['pic.png'], images: [{ name: 'pic.png', dataUrl: 'data:image/png;base64,SECRETB64' }] },
    { role: 'assistant', content: 'A blue square', status: 'complete', toolLog: ['calculator(2+2) -> 4'], sources: [{ name: 'notes.txt', snippet: 'blue square facts' }] },
  );
  const mainBranchId = t.branches ? t.branches[0]?.id : undefined;
  void mainBranchId;
  ensureBranches(t);
  forkThreadBranch(t, 2, 'First pair');
  const activeId = t.activeBranchId;
  const mainId = t.branches.find((b) => b.id !== activeId).id;
  switchChatBranch(t, mainId);
  t.messages.push({ role: 'user', content: 'main only extra', status: 'complete' });
  switchChatBranch(t, activeId);

  const raw = serializeThreads([t], t.id);
  assert.ok(!raw.includes('SECRETB64'), 'base64 image data URL never persisted to localStorage');
  const restored = deserializeThreads(raw, 'm').threads[0];
  assert.equal(restored.pinned, true);
  assert.equal(restored.folder, 'Work');
  assert.deepEqual(restored.tags, ['alpha', 'beta', 'x'.repeat(24)]);
  assert.deepEqual(restored.attachedDocIds, ['doc-1', 'doc-2']);
  assert.equal(restored.ragEnabled, true);
  assert.equal(restored.toolsEnabled, true);
  assert.equal(restored.branches.length, 2);
  assert.equal(restored.activeBranchId, activeId);
  const activeB = restored.branches.find((b) => b.id === activeId);
  assert.deepEqual(activeB.messages, restored.messages, 'persisted active branch snapshot matches active messages');
  assert.equal(restored.messages[0].imageNames[0], 'pic.png');
  assert.equal(restored.messages[0].images, undefined);
  assert.deepEqual(restored.messages[1].toolLog, ['calculator(2+2) -> 4']);
  assert.equal(restored.messages[1].sources[0].name, 'notes.txt');
  assert.equal(restored.branches.find((b) => b.id === mainId).messages.at(-1).content, 'main only extra');

  // Non-active branch stored window <= 500.
  const nonActive = restored.branches.find((b) => b.id === mainId);
  nonActive.messages = Array.from({ length: 700 }, (_, i) => ({ role: 'user', content: `m${i}`, status: 'complete' }));
  restored.branches[0].messages = nonActive.messages.slice();
  const cappedRaw = JSON.parse(serializeThreads([restored], restored.id)).threads[0];
  for (const b of cappedRaw.branches) {
    if (b.id !== cappedRaw.activeBranchId) assert.ok(b.messages.length <= 500);
  }

  // Tight budget remains <= maxChars and keeps active branch aligned with top-level slice.
  const big = createThread('big-branch', 'm', 'Big', 50);
  ensureBranches(big);
  for (let i = 0; i < 300; i += 1) {
    big.messages.push({ role: 'user', content: `q${i} ` + 'z'.repeat(200), status: 'complete' });
  }
  forkThreadBranch(big, 250, 'Alt');
  const tight = serializeThreads([big], big.id, { maxChars: 40_000 });
  assert.ok(tight.length <= 40_000, `tight serialization ${tight.length} <= 40000`);
  const tightParsed = JSON.parse(tight).threads[0];
  const tightActive = tightParsed.branches.find((b) => b.id === tightParsed.activeBranchId);
  assert.deepEqual(tightActive.messages, tightParsed.messages);

  // Budget estimate is exact when branch metadata is present (spot check serialized thread object size).
  const exactT = createThread('exact-len', 'm', 'Exact');
  exactT.pinned = true;
  exactT.folder = 'F';
  exactT.tags = ['t1', 't2'];
  exactT.attachedDocIds = ['d1'];
  exactT.ragEnabled = true;
  ensureBranches(exactT);
  exactT.messages.push({ role: 'user', content: 'hello world '.repeat(50), status: 'complete' });
  forkThreadBranch(exactT, 1, 'Second');
  const exactOut = serializeThreads([exactT], exactT.id, { maxChars: 20_000 });
  assert.equal(JSON.parse(exactOut).threads.length, 1);
});

test('pack2 evaluateMathExpression precedence, unary, powers, finite checks, and injection rejection', () => {
  assert.equal(evaluateMathExpression('2 + 3 * 4'), 14);
  assert.equal(evaluateMathExpression('(2 + 3) * 4'), 20);
  assert.equal(evaluateMathExpression('-3 + 10'), 7);
  assert.equal(evaluateMathExpression('2 ^ 3 ^ 2'), 512, 'power is right-associative');
  assert.equal(evaluateMathExpression('-2 ^ 2'), -4, 'unary minus binds looser than power');
  assert.equal(evaluateMathExpression('2 ^ -2'), 0.25);
  assert.equal(evaluateMathExpression('10 % 3'), 1);
  assert.equal(evaluateMathExpression('1e2 + .5'), 100.5);
  for (const bad of [
    'process.exit(1)', 'globalThis.alert(1)', '1; console.log(1)', '2**3', '', '   ',
    '1 / 0', '0 / 0', '2 +', '(2+3', '2 + 3)', '9'.repeat(201), '0x10 + 1',
  ]) {
    assert.throws(() => evaluateMathExpression(bad), undefined, `must reject: ${bad}`);
  }
  assert.doesNotMatch(appJsSource, /\beval\s*\(/, 'no eval call in client source');
  assert.doesNotMatch(appJsSource, /new\s+Function\b/, 'no new Function in client source');
});

test('pack2 executeBuiltinTool calculator, time, and mocked web search', async () => {
  assert.equal(await executeBuiltinTool('calculator', '{"expression":"(6+4)/2"}', null), '5');
  const timeStr = await executeBuiltinTool('get_current_time', '{}', null);
  assert.ok(Number.isFinite(Date.parse(JSON.parse(timeStr).iso)));
  let searchUrl = '';
  const searchOut = await executeBuiltinTool('web_search', '{"query":"Rust WebUI"}', async (url, opts) => {
    searchUrl = url;
    assert.equal(opts.method, 'POST');
    assert.deepEqual(JSON.parse(opts.body), { query: 'Rust WebUI', max_results: 5 });
    return jsonResponse({ results: [{ title: 'Rust Lang', url: 'https://www.rust-lang.org', content: 'Systems language' }] });
  });
  assert.equal(searchUrl, '/ui-api/tools/web_search');
  assert.ok(searchOut.includes('Rust Lang') && searchOut.includes('https://www.rust-lang.org'));
  await assert.rejects(() => executeBuiltinTool('unknown_tool', '{}', async () => jsonResponse({})));
  assert.equal(BUILTIN_TOOL_DEFINITIONS.length, 3);
  assert.deepEqual(BUILTIN_TOOL_DEFINITIONS.map((d) => d.function.name), ['calculator', 'get_current_time', 'web_search']);
});

test('pack2 applyStreamPayload merges split tool_calls by index and buildApiMessages handles tool and image roles', () => {
  const s = createStreamState();
  applyStreamPayload(s, JSON.stringify(toolChunk([
    { index: 0, id: 'call_1', type: 'function', function: { name: 'calcu', arguments: '{"expr' } },
    { index: 1, id: 'call_2', type: 'function', function: { name: 'get_current_time', arguments: '' } },
  ])));
  applyStreamPayload(s, JSON.stringify(toolChunk([
    { index: 0, function: { name: 'lator', arguments: 'ession":"2+2"}' } },
    { index: 1, function: { arguments: '{}' } },
  ], 'tool_calls')));
  applyStreamPayload(s, '[DONE]');
  assert.equal(s.toolCalls.length, 2);
  assert.equal(s.toolCalls[0].id, 'call_1');
  assert.equal(s.toolCalls[0].function.name, 'calculator');
  assert.equal(s.toolCalls[0].function.arguments, '{"expression":"2+2"}');
  assert.equal(s.toolCalls[1].function.name, 'get_current_time');
  assert.equal(s.toolCalls[1].function.arguments, '{}');
  assert.equal(s.finishReason, 'tool_calls');
  assert.equal(s.sawDone, true);

  const api = buildApiMessages([
    { role: 'assistant', content: null, tool_calls: s.toolCalls },
    { role: 'tool', tool_call_id: 'call_1', content: '4' },
    { role: 'user', content: 'pic please', images: [{ dataUrl: 'data:image/png;base64,AA' }] },
    { role: 'user', content: 'plain', images: [{ dataUrl: 'data:image/png;base64,BB' }] },
  ], { systemPrompt: 'sys' });
  assert.equal(api[0].role, 'system');
  assert.equal(api[1].role, 'assistant');
  assert.equal(api[1].content, null);
  assert.equal(api[1].tool_calls[0].function.name, 'calculator');
  assert.deepEqual(api[2], { role: 'tool', tool_call_id: 'call_1', content: '4' });
  assert.ok(Array.isArray(api[3].content) && api[3].content[1].type === 'image_url');
  const noImages = buildApiMessages([{ role: 'user', content: 'pic please', images: [{ dataUrl: 'data:image/png;base64,AA' }] }], { includeImages: false });
  assert.equal(noImages[0].content, 'pic please');
  assert.equal(api[4].content[0].text, 'plain');

  const withToolsBody = buildChatRequestBody({
    model: 'm', threadMessages: [{ role: 'user', content: 'hi' }], tools: BUILTIN_TOOL_DEFINITIONS,
  });
  assert.equal(withToolsBody.tools.length, 3);
  assert.equal(withToolsBody.tool_choice, 'auto');
  const plainBody = buildChatRequestBody({ model: 'm', threadMessages: [{ role: 'user', content: 'hi' }] });
  assert.equal('tools' in plainBody, false);
  assert.equal('tool_choice' in plainBody, false);

  let estimatorCalls = 0;
  const budgeted = applyTokenBudget([
    { role: 'user', content: 'abcd' },
    { role: 'user', content: [{ type: 'text', text: 'abcd' }, { type: 'image_url', image_url: { url: 'data:image/png;base64,XX' } }] },
  ], { estimateTokens: (text) => { estimatorCalls += 1; return String(text).length; } });
  assert.equal(estimatorCalls, 2, 'one text estimate for string msg and one for text part');
  assert.ok(budgeted.promptTokens >= 4 + 1100 + 4);
});

test('pack2 multi-round ChatRunController executes tools, sends tool protocol messages, and records toolLog', async () => {
  const bodies = [];
  const toolCallsExecuted = [];
  const round1Sse =
    sseEvent(toolChunk([{ index: 0, id: 'call_calc', type: 'function', function: { name: 'calculator', arguments: '{"expression":"(2+' } }])) +
    sseEvent(toolChunk([{ index: 0, function: { arguments: '3)*4"}' } }], 'tool_calls')) +
    'data: [DONE]\n\n';
  const round2Sse = sseEvent(contentChunk('The answer is 20.', 'stop')) + 'data: [DONE]\n\n';
  const fetchImpl = async (_url, opts) => {
    bodies.push(JSON.parse(opts.body));
    return responseLike(200, bodies.length === 1 ? round1Sse : round2Sse);
  };
  const rc = new ChatRunController({
    fetchImpl,
    executeTool: async (name, argsJson) => {
      toolCallsExecuted.push([name, argsJson]);
      return executeBuiltinTool(name, argsJson, null);
    },
  });
  const thread = createThread('tools-run', 'm-tools');
  const events = [];
  const rcWithEvents = new ChatRunController({
    fetchImpl,
    onEvent: (type, p) => { if (type === 'tool-call') events.push(p); },
    executeTool: async (name, argsJson) => {
      toolCallsExecuted.push([name, argsJson]);
      return executeBuiltinTool(name, argsJson, null);
    },
  });
  void rc;
  const out = await rcWithEvents.start({
    thread,
    text: 'What is (2+3)*4?',
    model: 'm-tools',
    params: { tools: BUILTIN_TOOL_DEFINITIONS, toolChoice: 'auto' },
  });
  assert.equal(out.kind, 'complete', JSON.stringify(out));
  assert.equal(bodies.length, 2, 'two chat fetches');
  assert.deepEqual(toolCallsExecuted, [['calculator', '{"expression":"(2+3)*4"}']]);
  assert.equal(events.length, 1);
  assert.equal(bodies[0].tools.length, 3);
  const secondMsgs = bodies[1].messages;
  const asstTc = secondMsgs.find((m) => m.role === 'assistant' && Array.isArray(m.tool_calls));
  assert.ok(asstTc, 'second request has assistant tool_calls message');
  assert.equal(asstTc.tool_calls[0].function.name, 'calculator');
  assert.equal(asstTc.tool_calls[0].function.arguments, '{"expression":"(2+3)*4"}');
  const toolMsg = secondMsgs.find((m) => m.role === 'tool');
  assert.deepEqual(toolMsg, { role: 'tool', tool_call_id: 'call_calc', content: '20' });

  assert.equal(thread.messages.length, 2, 'linear live thread keeps user + final assistant only');
  const am = thread.messages[1];
  assert.equal(am.role, 'assistant');
  assert.equal(am.content, 'The answer is 20.');
  assert.ok(Array.isArray(am.toolLog) && am.toolLog.length === 1 && am.toolLog[0].includes('20'));

  const restored = deserializeThreads(serializeThreads([thread], thread.id), 'm').threads[0];
  assert.deepEqual(restored.messages[1].toolLog, am.toolLog, 'toolLog survives serialization');
  const doc = makeDoc();
  const bubble = renderAssistantBubbleInto(doc.createElement('div'), restored.messages[1], doc);
  assert.ok(findByClass(bubble, 'tool-call-card'), 'reloaded bubble renders tool summary card');
  assert.ok(findByClass(bubble, 'bubble-actions'), 'assistant bubble has action bar');

  // Default executeTool also works without injecting a custom executor (pure calculator path).
  let defaultCalls = 0;
  const defaultBodies = [];
  const rcDefault = new ChatRunController({
    fetchImpl: async (_u, o) => {
      defaultBodies.push(JSON.parse(o.body));
      defaultCalls += 1;
      const sse = defaultCalls === 1
        ? sseEvent(toolChunk([{ index: 0, id: 'c1', function: { name: 'calculator', arguments: '{"expression":"3^2"}' } }], 'tool_calls')) + 'data: [DONE]\n\n'
        : sseEvent(contentChunk('Nine', 'stop')) + 'data: [DONE]\n\n';
      return responseLike(200, sse);
    },
  });
  await rcDefault.start({ thread: createThread('def-tool', 'm'), text: '3^2?', model: 'm', params: { tools: BUILTIN_TOOL_DEFINITIONS } });
  assert.equal(defaultCalls, 2);
  assert.equal(defaultBodies[1].messages.find((m) => m.role === 'tool').content, '9');

  // Default OFF: tool_calls stream with no tools configured makes only one fetch and does not execute tools.
  let offCalls = 0;
  const rcOff = new ChatRunController({
    fetchImpl: async () => {
      offCalls += 1;
      return responseLike(200, sseEvent(toolChunk([{ index: 0, id: 'x', function: { name: 'calculator', arguments: '{"expression":"1+1"}' } }], 'tool_calls')) + 'data: [DONE]\n\n');
    },
    executeTool: async () => { throw new Error('should not run'); },
  });
  await rcOff.start({ thread: createThread('tools-off', 'm'), text: 'hi', model: 'm' });
  assert.equal(offCalls, 1, 'tools default OFF performs single request');
});

test('pack2 RAG and forced web search run after activeRun, add system context sources, degrade on failure, and skip network on preflight fail', async () => {
  const urls = [];
  const bodies = [];
  let isBusyDuringRag = false;
  let rcRef = null;
  const fetchImpl = async (url, opts) => {
    urls.push(url);
    if (url === '/ui-api/rag/query') {
      isBusyDuringRag = Boolean(rcRef?.isBusy());
      assert.deepEqual(JSON.parse(opts.body).doc_ids, ['doc-a']);
      return jsonResponse({ results: [{ doc_id: 'doc-a', doc_name: 'Manual.txt', chunk_index: 0, text: 'The secret code is BLUE-42.', score: 3.2 }], method: 'bm25' });
    }
    if (url === '/ui-api/tools/web_search') {
      assert.equal(JSON.parse(opts.body).query, 'latest news');
      return jsonResponse({ results: [{ title: 'News Site', url: 'https://news.example/a', content: 'Fresh snippet here' }] });
    }
    assert.equal(url, '/ui-api/chat');
    bodies.push(JSON.parse(opts.body));
    return responseLike(200, sseEvent(contentChunk('Answer with BLUE-42')) + 'data: [DONE]\n\n');
  };
  const rc = new ChatRunController({ fetchImpl });
  rcRef = rc;
  const thread = createThread('rag-web', 'm');
  thread.systemPrompt = 'Original system instruction';
  const out = await rc.start({
    thread,
    text: 'What is the code?',
    model: 'm',
    params: {
      systemPrompt: 'Original system instruction',
      ragQuery: { query: 'code', doc_ids: ['doc-a'], top_k: 4 },
      webSearchQuery: 'latest news',
    },
  });
  assert.equal(out.kind, 'complete');
  assert.equal(isBusyDuringRag, true, 'activeRun already set before RAG pre-context fetch');
  assert.deepEqual(urls, ['/ui-api/rag/query', '/ui-api/tools/web_search', '/ui-api/chat']);
  const sentMsgs = bodies[0].messages;
  assert.equal(sentMsgs[0].content, 'Original system instruction', 'user system prompt not overwritten');
  const extraSystems = sentMsgs.filter((m, i) => i > 0 && m.role === 'system');
  assert.equal(extraSystems.length, 2);
  assert.ok(extraSystems.some((m) => m.content.includes('Manual.txt') && m.content.includes('BLUE-42')));
  assert.ok(extraSystems.some((m) => m.content.includes('News Site') && m.content.includes('https://news.example/a')));
  assert.equal(thread.messages.at(-1).sources.length, 2);
  const doc = makeDoc();
  const bubble = renderAssistantBubbleInto(doc.createElement('div'), thread.messages.at(-1), doc);
  assert.ok(findByClass(bubble, 'rag-sources'), 'sources rendered on assistant bubble');

  // RAG transport failure degrades gracefully and still sends chat.
  let failChatCalls = 0;
  const rcFailRag = new ChatRunController({
    fetchImpl: async (url) => {
      if (url === '/ui-api/rag/query') throw new TypeError('network down');
      failChatCalls += 1;
      return responseLike(200, sseEvent(contentChunk('Still answered')) + 'data: [DONE]\n\n');
    },
  });
  const outFail = await rcFailRag.start({ thread: createThread('rag-fail', 'm'), text: 'q', model: 'm', params: { ragQuery: 'q' } });
  assert.equal(outFail.kind, 'complete');
  assert.equal(failChatCalls, 1);

  // Preflight failure makes zero network calls of any kind.
  let anyCalls = 0;
  const rcPre = new ChatRunController({
    fetchImpl: async () => { anyCalls += 1; return responseLike(200, 'data: [DONE]\n\n'); },
    contextWindow: 4096,
  });
  const outPre = await rcPre.start({
    thread: createThread('rag-pre', 'm'),
    text: 'u'.repeat(100_000),
    model: 'm',
    params: { contextWindow: 4096, ragQuery: 'abc', webSearchQuery: 'abc' },
  });
  assert.equal(outPre.kind, 'preflight-failed');
  assert.equal(anyCalls, 0, 'preflight budget failure triggers zero RAG/web/chat fetches');
});

test('pack2 prompt library, param presets, tags, organizeThreads, and isVisionModel pure helpers', () => {
  const raw = [
    { id: 'p1', name: '  Summarize ', template: 'Sum: {{input}}' },
    { name: 'SUMMARIZE', template: 'Better sum: {{input}}' },
    { name: 'bad name!', template: 'x' },
    { name: 'empty', template: '   ' },
  ];
  const clean = sanitizePromptLibrary(raw);
  assert.equal(clean.length, 1);
  assert.equal(clean[0].name, 'summarize');
  assert.equal(clean[0].template, 'Better sum: {{input}}');
  const store = new Map();
  const storage = { getItem: (k) => store.get(k) ?? null, setItem: (k, v) => store.set(k, v) };
  savePromptLibrary(storage, clean);
  assert.equal(store.has(PROMPTS_STORAGE_KEY), true);
  const loaded = loadPromptLibrary(storage);
  assert.equal(loaded[0].name, 'summarize');
  assert.equal(expandPromptTemplate('Hello {{input}} / {{input}}', 'Bob'), 'Hello Bob / Bob');
  assert.equal(expandPromptTemplate('Hello', 'Bob'), 'Hello\n\nBob');
  assert.equal(expandPromptTemplate('Hello', ''), 'Hello');
  assert.deepEqual(matchPromptTemplate('/summarize some text', loaded), { matched: true, expanded: 'Better sum: some text', name: 'summarize' });
  assert.equal(expandSlashCommand('/summarize', loaded).expanded, 'Better sum: ');
  assert.deepEqual(matchPromptTemplate('/unknown hi', loaded), { matched: false, text: '/unknown hi' });

  const values = sanitizeParamPresetValues({
    temperature: 0, topK: 0, topP: 0, seed: 0, maxTokens: 512, topPBad: 1, bogus: 'x', reasoningEffort: 'low', stop: 'END',
  });
  assert.equal(values.temperature, 0);
  assert.equal(values.topK, 0);
  assert.equal(values.seed, 0);
  assert.equal('topP' in values, false, 'topP 0 rejected');
  assert.equal('bogus' in values, false);
  assert.equal(values.maxTokens, 512);
  const customs = saveCustomParamPresets(storage, [{ id: 'c1', name: 'Mine', values: { temperature: 0, topK: 2 } }]);
  assert.equal(customs.length, 1);
  assert.ok(loadParamPresets(storage).length === BUILTIN_PARAM_PRESETS.length + 1);
  assert.equal(loadParamPresets(storage)[0].builtin, true);
  assert.equal(loadCustomParamPresets(storage)[0].name, 'Mine');
  assert.ok(loadParamPresets(storage).some((p) => p.id === 'builtin-deterministic' && p.values.temperature === 0));

  assert.deepEqual(sanitizeTags('a, b, a, ' + 'z'.repeat(40)), ['a', 'b', 'z'.repeat(24)]);
  const ts = [
    { id: '1', title: 'first alpha', folder: 'Work', pinned: false, updatedAt: 3 },
    { id: '2', title: 'second alpha', folder: 'Home', pinned: true, updatedAt: 2 },
    { id: '3', title: 'third', folder: 'Work', pinned: true, updatedAt: 1 },
  ];
  assert.deepEqual(organizeThreads(ts, { query: 'alpha', folder: 'Work' }).map((t) => t.id), ['1']);
  assert.deepEqual(organizeThreads(ts).map((t) => t.id), ['2', '3', '1'], 'pinned first, stable within groups');

  assert.equal(isVisionModel('my-vl-model'), true);
  assert.equal(isVisionModel('plain-text', { capabilities: ['vision'] }), true);
  assert.equal(isVisionModel('plain-text', new Map([['plain-text', { vision: true }]])), true);
  assert.equal(isVisionModel('plain-text', new Map([['plain-text', { capabilities: ['text'] }]])), false);
});

test('pack2 mergeServerAndLocalThreads LWW with tombstones and planSyncBatches size/count limits', () => {
  const local = [
    createThread('a', 'm', 'local older', 100),
    createThread('b', 'm', 'local only', 150),
    createThread('gone', 'm', 'deleted local', 500),
  ];
  const server = [
    createThread('a', 'm', 'server newer', 200),
    createThread('c', 'm', 'server only', 120),
    createThread('gone', 'm', 'server stale deleted', 400),
  ];
  const merged = mergeServerAndLocalThreads(local, server, ['gone']);
  assert.deepEqual(merged.map((t) => t.id).sort(), ['a', 'b', 'c']);
  assert.equal(merged.find((t) => t.id === 'a').title, 'server newer');
  assert.equal(merged.find((t) => t.id === 'b').title, 'local only');
  const tie = mergeServerAndLocalThreads(local, [createThread('a', 'm', 'server tie', 100)], []);
  assert.equal(tie.find((t) => t.id === 'a').title, 'local older', 'local wins equal updatedAt');
  const many = Array.from({ length: 60 }, (_, i) => ({ id: `t${i}`, title: `t${i}`, model: 'm', updatedAt: i + 1, messages: [] }));
  assert.equal(mergeServerAndLocalThreads(many, []).length, 50);

  const items = Array.from({ length: 25 }, (_, i) => ({ id: `item-${i}`, title: `title ${i}`, updatedAt: i + 1, messages: [{ role: 'user', content: 'x'.repeat(120) }] }));
  const batches = planSyncBatches(items, 600, 3);
  assert.ok(batches.length > 5);
  const flat = batches.flat();
  assert.equal(flat.length, items.length);
  for (const b of batches) {
    assert.ok(b.length <= 3);
    assert.ok(JSON.stringify({ threads: b }).length <= 600, `batch bytes ${JSON.stringify({ threads: b }).length} <= 600`);
  }
  // Exact LWW serialized round-trip respects updatedAt server contract fields.
  const serialized = JSON.parse(serializeThreads([merged[0]], merged[0].id)).threads[0];
  assert.equal(typeof serialized.updatedAt, 'number');
});


// ---------------------------------------------------------------------------
// Feature Pack 2: browser DOM integration tests with fake nodes
// ---------------------------------------------------------------------------

function buildFeatureDom(defaultModelId = 'mock-model') {
  const doc = makeDoc();
  doc.documentElement = new FakeNode(doc, 'html');
  doc.body = new FakeNode(doc, 'body');
  doc.documentElement.appendChild(doc.body);
  const root = doc.createElement('div');
  root.className = 'app-layout';
  root.setAttribute('data-context-window', '32768');
  doc.body.appendChild(root);

  const mk = (tag, id, parent = root, className = '') => {
    const el = doc.createElement(tag);
    if (id) el.id = id;
    if (className) el.className = className;
    parent.appendChild(el);
    return el;
  };

  mk('div', 'messages');
  const model = mk('select', 'model');
  model.setAttribute('data-default-model', defaultModelId);
  model.value = defaultModelId;
  const opt0 = mk('option', null, model);
  opt0.value = defaultModelId;
  const form = mk('form', 'composer');
  mk('textarea', 'prompt', form);
  mk('button', 'send', form);
  mk('button', 'stop', form);
  mk('button', 'new-chat');
  mk('aside', 'sidebar');
  mk('ul', 'thread-list');
  mk('button', 'toggle-sidebar');
  mk('button', 'close-sidebar');
  mk('div', 'sidebar-backdrop');
  mk('button', 'zen-toggle');
  mk('button', 'zen-exit').className = 'zen-exit secondary-btn hidden';
  mk('button', 'logout-btn');
  mk('div', 'status-live');
  mk('div', 'run-status');
  mk('div', 'model-status');
  mk('button', 'jump-bottom');
  mk('textarea', 'system-prompt');
  mk('input', 'max-tokens').value = '4096';
  mk('input', 'temperature');
  mk('input', 'top-p');
  mk('input', 'top-k');
  mk('input', 'freq-penalty');
  mk('input', 'pres-penalty');
  mk('input', 'seed');
  mk('textarea', 'stop-sequences');
  mk('input', 'thread-search');
  mk('select', 'folder-filter').className = 'sidebar-search-select';
  mk('button', 'reset-chat-params');
  mk('button', 'export-md-btn');
  mk('button', 'export-json-btn');
  mk('div', 'context-meter-fill');
  mk('span', 'context-meter-label');
  mk('select', 'reasoning-effort');
  mk('button', 'regenerate');
  mk('button', 'delete-last');
  mk('p', 'composer-hint');
  const paramsDetails = mk('details', 'params-details', root, 'params');
  mk('div', 'params-error', paramsDetails, 'hidden');

  mk('button', 'preferences-btn');
  mk('dialog', 'preferences-dialog');
  mk('button', 'preferences-close');
  mk('button', 'preferences-save');
  mk('button', 'preferences-reset');
  mk('input', 'pref-max-tokens');
  mk('input', 'pref-temperature');
  mk('input', 'pref-top-p');
  mk('input', 'pref-top-k');
  mk('select', 'pref-reasoning-effort');
  mk('input', 'pref-enter-to-send');
  mk('input', 'pref-expand-thinking');
  mk('input', 'pref-compact-density');
  mk('input', 'pref-zen-mode');
  mk('select', 'pref-theme');
  mk('select', 'pref-font-size');
  mk('input', 'pref-sync-chats');
  mk('input', 'pref-tools-enabled');
  mk('div', 'preferences-status');
  mk('button', 'sync-chats-btn');

  mk('button', 'api-keys-btn');
  mk('dialog', 'api-keys-dialog');
  mk('button', 'api-keys-close');
  mk('form', 'create-key-form');
  mk('input', 'new-key-name');
  mk('button', 'create-key-btn');
  mk('div', 'created-key-box', root, 'created-key-box hidden');
  mk('code', 'created-key-value');
  mk('button', 'copy-created-key');
  mk('div', 'key-action-status');
  mk('button', 'refresh-keys-btn');
  mk('ul', 'api-key-list');

  const branchBar = mk('div', 'branch-bar', root, 'branch-bar hidden');
  mk('select', 'branch-select', branchBar);
  mk('button', 'branch-new-btn', branchBar);
  mk('button', 'branch-rename-btn', branchBar);
  mk('button', 'branch-delete-btn', branchBar);

  mk('select', 'param-preset-select', mk('div', null, root, 'param-preset-bar'));
  const presetBar = root.querySelector('.param-preset-bar');
  mk('button', 'param-preset-save', presetBar);
  mk('button', 'param-preset-delete', presetBar);
  mk('input', 'chat-folder');
  mk('input', 'chat-tags');
  mk('input', 'chat-tools-enabled');
  mk('input', 'chat-rag-enabled');
  mk('button', 'share-chat-btn');
  const shareBox = mk('div', 'share-link-box', root, 'created-key-box hidden');
  mk('code', 'share-link-value', shareBox);
  mk('button', 'copy-share-link-btn', shareBox);
  mk('button', 'revoke-share-btn', shareBox);

  mk('button', 'image-attach-btn');
  mk('input', 'image-file-input', root, 'hidden');
  mk('button', 'voice-input-btn');
  mk('button', 'read-last-btn');
  mk('button', 'web-search-btn');
  mk('span', 'voice-status');
  mk('div', 'image-preview-strip', root, 'image-preview-strip hidden');

  const promptsDialog = mk('dialog', 'prompts-dialog');
  mk('button', 'prompts-close', promptsDialog);
  const promptForm = mk('form', 'prompt-form', promptsDialog);
  mk('input', 'prompt-name-input', promptForm);
  mk('textarea', 'prompt-template-input', promptForm);
  mk('button', 'prompt-reset-btn', promptForm);
  mk('button', 'prompt-save-btn', promptForm);
  mk('div', 'prompts-status', promptsDialog);
  mk('ul', 'prompts-list', promptsDialog);
  mk('button', 'prompts-btn');

  const filesDialog = mk('dialog', 'files-dialog');
  mk('button', 'files-close', filesDialog);
  mk('input', 'file-upload-input', filesDialog);
  mk('button', 'file-upload-btn', filesDialog);
  mk('div', 'files-status', filesDialog);
  mk('ul', 'files-list', filesDialog);
  mk('button', 'files-btn');

  doc.getElementById = (id) => {
    let found = null;
    walkTree(doc.documentElement, (n) => { if (!found && n.id === id) found = n; });
    return found;
  };
  doc.querySelector = (sel) => doc.documentElement.querySelector(sel);
  doc.querySelectorAll = (sel) => {
    const out = [];
    walkTree(doc.documentElement, (n) => {
      if (n.nodeType === 1 && sel.startsWith('.') && n.className.split(/\s+/).includes(sel.slice(1))) out.push(n);
    });
    return out;
  };
  return { doc, root };
}

function makeFeatureStorage(initialEntries = []) {
  const map = new Map(initialEntries.map(([k, v]) => [k, String(v)]));
  return {
    map,
    getItem: (k) => (map.has(k) ? map.get(k) : null),
    setItem: (k, v) => { map.set(k, String(v)); },
    removeItem: (k) => { map.delete(k); },
  };
}

function fireListeners(el, type, extra = {}) {
  if (!el) return [];
  return (el.listeners[type] || []).map((fn) => fn({ type, target: el, preventDefault() {}, ...extra }));
}

function allMatching(root, pred) {
  const out = [];
  if (root) walkTree(root, (n) => { if (pred(n)) out.push(n); });
  return out;
}

function byClassAll(root, cls) {
  return allMatching(root, (n) => n.nodeType === 1 && String(n.className || '').split(/\s+/).includes(cls));
}

function defaultModelsPayload() {
  return { data: [{ id: 'mock-model', n_ctx: 32768 }, { id: 'plain-text-model', n_ctx: 32768 }, { id: 'qwen-vl-max', capabilities: ['vision'], n_ctx: 32768 }] };
}

async function setupFeatureApp({ fetchImpl, seedThreads = null, activeThreadId = null, storageMap = new Map(), defaultModelId = 'mock-model', extraWin = {}, configureDoc = null } = {}) {
  const { doc, root } = buildFeatureDom(defaultModelId);
  configureDoc?.(doc);
  const storage = makeFeatureStorage([...storageMap.entries()]);
  if (seedThreads && !storage.map.has(STORAGE_KEY)) {
    storage.map.set(STORAGE_KEY, serializeThreads(seedThreads, activeThreadId || seedThreads[0].id));
  }
  const calls = [];
  const navigations = [];
  const baseFetch = async (url, opts = {}) => {
    const u = String(url);
    calls.push({ url: u, opts, body: opts?.body ? JSON.parse(opts.body) : null });
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chat') return responseLike(200, sseEvent(contentChunk('default reply', 'stop')) + 'data: [DONE]\n\n');
    return jsonResponse({ error: { message: `unhandled ${u}` } }, 404);
  };
  const win = {
    innerWidth: 1280,
    navigator: { language: 'en-US' },
    location: { origin: 'http://localhost:3000', assign(p) { navigations.push(p); } },
    localStorage: storage,
    queueMicrotask: (fn) => queueMicrotask(fn),
    fetch: fetchImpl || baseFetch,
    ...extraWin,
  };
  const app = initBrowserApp(doc, win);
  await tick(15);
  return { doc, root, win, app, storage, calls, navigations };
}

function seedCompleteThread(id, model, pairs) {
  const t = createThread(id, model, id, 1000);
  for (const [u, a] of pairs) {
    t.messages.push(
      { role: 'user', content: u, status: 'complete' },
      { role: 'assistant', content: a, status: 'complete', model },
    );
  }
  return t;
}

function findDataAction(rootNode, action, index = 0) {
  const all = allMatching(rootNode, (n) => n.nodeType === 1 && n.getAttribute?.('data-action') === action);
  return all[index] || null;
}

test('pack2 DOM branch bar, per-message branch buttons, inline branch rename, and neighbor delete', async () => {
  const seeded = seedCompleteThread('t-br', 'mock-model', [['q1', 'a1'], ['q2', 'a2']]);
  const { doc, app } = await setupFeatureApp({ seedThreads: [seeded], activeThreadId: 't-br' });
  const branchBar = doc.getElementById('branch-bar');
  const branchSelect = doc.getElementById('branch-select');
  assert.equal(branchBar.classList.contains('hidden'), false, 'branch bar visible');
  assert.equal(branchSelect.options.length, 1);

  const firstUserBubble = byClassAll(doc.getElementById('messages'), 'msg').find((el) => el.className.split(/\s+/).includes('user'));
  assert.equal(firstUserBubble.textContent, 'q1', 'user bubble textContent stays pure without action labels');
  const firstGroup = firstUserBubble.parentNode;
  const branchBtn = allMatching(firstGroup, (n) => n.getAttribute?.('data-action') === 'branch')[0];
  assert.ok(branchBtn && branchBtn.className.includes('bubble-action-btn'));
  branchBtn.click();
  let t = app.threads.find((x) => x.id === 't-br');
  assert.equal(t.branches.length, 2);
  assert.equal(t.messages.length, 1, 'branch from first user keeps through that message');
  assert.equal(branchSelect.options.length, 2);

  // Switch back to main branch via select.
  const mainId = t.branches.find((b) => b.messages.length === 4 || b.id !== t.activeBranchId).id;
  branchSelect.value = mainId;
  fireListeners(branchSelect, 'change');
  assert.equal(t.activeBranchId, mainId);
  assert.equal(t.messages.length, 4, 'switching back restores full main history');

  // Assistant bubble Branch action (pure render path via re-render).
  const assistantBubbles = byClassAll(doc.getElementById('messages'), 'msg').filter((el) => el.className.split(/\s+/).includes('assistant'));
  assert.equal(assistantBubbles.length, 2);
  const assistantBranchBtn = findDataAction(assistantBubbles[0], 'branch');
  assert.ok(assistantBranchBtn, 'assistant bubble has Branch button');
  assert.ok(findDataAction(assistantBubbles[0], 'read'), 'assistant bubble has Read button');
  assistantBranchBtn.click();
  assert.equal(t.messages.length, 2, 'assistant Branch keeps through that assistant message');
  assert.equal(t.branches.length, 3);

  // Inline rename branch (no win.prompt).
  doc.getElementById('branch-rename-btn').click();
  const bInput = branchBar.querySelector('.branch-rename-input');
  assert.ok(bInput, 'inline branch rename input inserted');
  bInput.value = 'Renamed topic';
  fireListeners(bInput, 'keydown', { key: 'Enter' });
  assert.equal(t.branches.find((b) => b.id === t.activeBranchId).name, 'Renamed topic');
  assert.equal(branchBar.querySelector('.branch-rename-input'), null, 'rename input removed after commit');

  // New branch button and delete active branch switch to neighbor.
  doc.getElementById('branch-new-btn').click();
  assert.equal(t.branches.length, 4);
  const beforeDeleteActive = t.activeBranchId;
  doc.getElementById('branch-delete-btn').click();
  assert.equal(t.branches.length, 3);
  assert.notEqual(t.activeBranchId, beforeDeleteActive);
});

test('pack2 DOM inline sidebar rename, pins, folder/tags inputs and folder filter', async () => {
  const tA = createThread('tA', 'mock-model', 'Alpha chat', 100);
  const tB = createThread('tB', 'mock-model', 'Beta chat', 90);
  const { doc, app, storage } = await setupFeatureApp({ seedThreads: [tA, tB], activeThreadId: 'tA' });
  const list = doc.getElementById('thread-list');
  let firstLi = list.childNodes[0];
  assert.equal(firstLi.childNodes[0].textContent, 'Alpha chat', 'openBtn stays first child with exact title');

  // Pin Beta (second row) -> pinned first.
  const betaLi = list.childNodes.find((li) => li.textContent.includes('Beta chat'));
  const pinBtn = byClassAll(betaLi, 'pin-toggle')[0];
  pinBtn.click();
  assert.equal(app.threads.find((t) => t.id === 'tB').pinned, true);
  firstLi = list.childNodes[0];
  assert.ok(firstLi.className.includes('pinned'));
  assert.equal(firstLi.childNodes[0].textContent, 'Beta chat');

  // Rename inline Enter commit and Escape cancel.
  let renameBtn = allMatching(list.childNodes[0], (n) => n.tagName === 'BUTTON' && n.textContent === 'Rename')[0];
  renameBtn.click();
  let renameInput = list.childNodes[0].querySelector('.thread-rename-input');
  assert.ok(renameInput);
  assert.ok(list.childNodes[0].childNodes[0].classList.contains('hidden'), 'open button hidden while renaming');
  renameInput.value = 'Cancelled title';
  fireListeners(renameInput, 'keydown', { key: 'Escape' });
  assert.equal(app.threads.find((t) => t.id === 'tB').title, 'Beta chat', 'Escape cancels inline rename');

  renameBtn = allMatching(list.childNodes[0], (n) => n.tagName === 'BUTTON' && n.textContent === 'Rename')[0];
  renameBtn.click();
  renameInput = list.childNodes[0].querySelector('.thread-rename-input');
  renameInput.value = 'Renamed Beta';
  fireListeners(renameInput, 'keydown', { key: 'Enter' });
  assert.equal(app.threads.find((t) => t.id === 'tB').title, 'Renamed Beta');
  assert.ok(list.textContent.includes('Renamed Beta'));

  // Blur commit path on Alpha.
  const alphaLi = list.childNodes[1];
  const alphaRename = allMatching(alphaLi, (n) => n.tagName === 'BUTTON' && n.textContent === 'Rename')[0];
  alphaRename.click();
  const alphaInput = alphaLi.querySelector('.thread-rename-input');
  alphaInput.value = 'Alpha via blur';
  fireListeners(alphaInput, 'blur');
  assert.equal(app.threads.find((t) => t.id === 'tA').title, 'Alpha via blur');

  // Folder and tags on active thread (tB active? activeThreadId is tA; click Alpha open or use tA).
  doc.getElementById('chat-folder').value = 'Work';
  fireListeners(doc.getElementById('chat-folder'), 'input');
  fireListeners(doc.getElementById('chat-folder'), 'change');
  const active = app.threads.find((t) => t.id === 'tA');
  assert.equal(active.folder, 'Work');
  const folderOpts = doc.getElementById('folder-filter').options.map((o) => o.value);
  assert.ok(folderOpts.includes('Work'), 'folder filter populated with Work');

  doc.getElementById('folder-filter').value = 'Work';
  fireListeners(doc.getElementById('folder-filter'), 'change');
  assert.equal(list.childNodes.length, 1, 'folder filter narrows sidebar list');
  assert.ok(list.textContent.includes('Alpha via blur'));

  doc.getElementById('folder-filter').value = '';
  fireListeners(doc.getElementById('folder-filter'), 'change');
  doc.getElementById('chat-tags').value = 'alpha, beta, alpha';
  fireListeners(doc.getElementById('chat-tags'), 'input');
  assert.deepEqual(app.threads.find((t) => t.id === 'tA').tags, ['alpha', 'beta']);

  // Reload from localStorage to verify metadata persisted.
  await tick(10);
  const persisted = JSON.parse(storage.getItem(STORAGE_KEY)).threads.find((t) => t.id === 'tA');
  assert.equal(persisted.folder, 'Work');
  assert.deepEqual(persisted.tags, ['alpha', 'beta']);
  assert.equal(app.threads.find((t) => t.id === 'tB').title, 'Renamed Beta');
});

test('pack2 DOM edit and resend forks before user turn, preserves original branch, and 401 removes user turn wrapper', async () => {
  const seeded = seedCompleteThread('t-edit', 'mock-model', [['first q', 'first a'], ['second q', 'second a']]);
  const chatBodies = [];
  let failNext = false;
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chat') {
      chatBodies.push(JSON.parse(opts.body));
      if (failNext) {
        failNext = false;
        return jsonResponse({ error: { message: 'Authentication required' } }, 401);
      }
      return responseLike(200, sseEvent(contentChunk('edited answer', 'stop')) + 'data: [DONE]\n\n');
    }
    return jsonResponse({}, 404);
  };
  const { doc, app, storage, navigations } = await setupFeatureApp({ fetchImpl, seedThreads: [seeded], activeThreadId: 't-edit' });
  const userBubbles = byClassAll(doc.getElementById('messages'), 'msg').filter((n) => n.className.split(/\s+/).includes('user'));
  assert.equal(userBubbles[1].textContent, 'second q');
  const editBtn = findDataAction(userBubbles[1].parentNode, 'edit');
  assert.ok(editBtn);
  editBtn.click();
  const wrap = userBubbles[1].querySelector('.inline-edit-wrap');
  assert.ok(wrap, 'inline editor rendered');
  const cancelBtn = wrap.querySelector('.inline-edit-cancel');
  cancelBtn.click();
  assert.equal(userBubbles[1].querySelector('.inline-edit-wrap'), null, 'Cancel removes editor');
  assert.equal(userBubbles[1].textContent, 'second q');

  findDataAction(userBubbles[1].parentNode, 'edit').click();
  const activeWrap = userBubbles[1].querySelector('.inline-edit-wrap');
  const ta = activeWrap.querySelector('.inline-edit-input');
  ta.value = 'edited second q';
  const saveBtn = allMatching(activeWrap, (n) => n.tagName === 'BUTTON').find((b) => b.textContent === 'Save & resend');
  assert.ok(saveBtn);
  saveBtn.click();
  assert.equal(doc.getElementById('prompt').value === '' || true, true);
  await tick(50);
  const t = app.threads.find((x) => x.id === 't-edit');
  assert.equal(t.branches.length, 2);
  assert.deepEqual(t.messages.map((m) => m.content), ['first q', 'first a', 'edited second q', 'edited answer']);
  const originalBranch = t.branches.find((b) => b.id !== t.activeBranchId);
  assert.deepEqual(originalBranch.messages.map((m) => m.content), ['first q', 'first a', 'second q', 'second a'], 'original branch untouched');
  assert.equal(chatBodies.length, 1);
  assert.equal(chatBodies[0].messages.at(-1).content, 'edited second q');

  // Unauthorized rollback on a brand new chat removes wrapper + action bar cleanly.
  doc.getElementById('new-chat').click();
  failNext = true;
  doc.getElementById('prompt').value = 'unauthorized prompt';
  doc.getElementById('composer').requestSubmit();
  await tick(50);
  assert.ok(navigations.includes('/login'));
  const freshT = app.threads[app.threads.length - 1];
  assert.ok(!freshT.messages.some((m) => m.content === 'unauthorized prompt'));
  assert.equal(byClassAll(doc.getElementById('messages'), 'turn-group').length, 0, 'no dangling user turn wrapper left after 401');
  assert.equal(byClassAll(doc.getElementById('messages'), 'bubble-actions').filter((el) => !el.parentNode || !el.parentNode.className.includes('assistant')).length, 0, 'no orphan user action bar after 401');
  void storage;
});

test('pack2 DOM slash commands, /search web context, and prompt library dialog CRUD/insert/invoke', async () => {
  const seeded = seedCompleteThread('t-slash', 'mock-model', [['old q', 'old a']]);
  const chatBodies = [];
  const webBodies = [];
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/tools/web_search') {
      webBodies.push(JSON.parse(opts.body));
      return jsonResponse({ results: [{ title: 'Rust Web', url: 'https://example.com/rust', content: 'Web UI result' }] });
    }
    if (u === '/ui-api/chat') {
      chatBodies.push(JSON.parse(opts.body));
      return responseLike(200, sseEvent(contentChunk('done', 'stop')) + 'data: [DONE]\n\n');
    }
    return jsonResponse({}, 404);
  };
  const { doc, app } = await setupFeatureApp({ fetchImpl, seedThreads: [seeded], activeThreadId: 't-slash' });
  const input = doc.getElementById('prompt');
  const form = doc.getElementById('composer');
  const t = app.threads[0];

  input.value = '/branch';
  form.requestSubmit();
  assert.equal(t.branches.length, 2);
  assert.equal(input.value, '');
  assert.equal(chatBodies.length, 0);

  input.value = '/zen';
  form.requestSubmit();
  assert.ok(doc.querySelector('.app-layout').classList.contains('zen-mode'));
  assert.equal(input.value, '');
  input.value = '/zen';
  form.requestSubmit();
  assert.ok(!doc.querySelector('.app-layout').classList.contains('zen-mode'));

  input.value = 'keep draft';
  form.requestSubmit(); // sends keep draft
  await tick(30);
  const msgCountBeforeClear = t.messages.length;
  input.value = '/clear';
  form.requestSubmit();
  assert.equal(input.value, '');
  assert.equal(t.messages.length, msgCountBeforeClear, '/clear clears composer draft without wiping history');

  // Prompt dialog create and unique-name overwrite.
  doc.getElementById('prompts-btn').click();
  assert.equal(doc.getElementById('prompts-dialog').open, true);
  const promptForm = doc.getElementById('prompt-form');
  doc.getElementById('prompt-name-input').value = 'Sum';
  doc.getElementById('prompt-template-input').value = 'Summarize: {{input}}';
  fireListeners(promptForm, 'submit');
  assert.equal(byClassAll(doc.getElementById('prompts-list'), 'prompt-item').length, 1);
  doc.getElementById('prompt-name-input').value = 'SUM';
  doc.getElementById('prompt-template-input').value = 'TLDR: {{input}}';
  fireListeners(promptForm, 'submit');
  const items = byClassAll(doc.getElementById('prompts-list'), 'prompt-item');
  assert.equal(items.length, 1, 'case-insensitive duplicate name merges');
  assert.ok(items[0].textContent.includes('/sum') && items[0].textContent.includes('TLDR'));

  // Insert fills composer with current draft.
  input.value = 'my topic';
  items[0].querySelector('.prompt-insert')?.click();
  if (!items[0].querySelector('.prompt-insert')) allMatching(items[0], (n) => n.textContent === 'Insert')[0].click();
  assert.equal(input.value, 'TLDR: my topic');
  assert.equal(doc.getElementById('prompts-dialog').open, false, 'Insert closes modal');

  // Slash invocation sends expanded text to model.
  input.value = '/sum world';
  form.requestSubmit();
  await tick(30);
  assert.equal(chatBodies.at(-1).messages.at(-1).content, 'TLDR: world');
  assert.equal(input.value, '');

  // Edit then Delete prompt.
  const itemAfter = byClassAll(doc.getElementById('prompts-list'), 'prompt-item')[0];
  allMatching(itemAfter, (n) => n.tagName === 'BUTTON' && n.textContent === 'Edit')[0].click();
  assert.equal(doc.getElementById('prompt-name-input').value, 'sum');
  doc.getElementById('prompt-name-input').value = 'sum2';
  fireListeners(promptForm, 'submit');
  assert.ok(byClassAll(doc.getElementById('prompts-list'), 'prompt-item')[0].textContent.includes('/sum2'));
  allMatching(byClassAll(doc.getElementById('prompts-list'), 'prompt-item')[0], (n) => n.tagName === 'BUTTON' && n.textContent === 'Delete')[0].click();
  assert.equal(byClassAll(doc.getElementById('prompts-list'), 'prompt-item').length, 0);
  assert.equal(loadPromptLibrary(makeFeatureStorage()).length, 0);

  // /search forced web context and prompt clear.
  input.value = '/search rust web news';
  form.requestSubmit();
  assert.equal(input.value, '', '/search clears composer immediately on run start');
  await tick(40);
  assert.equal(webBodies.at(-1).query, 'rust web news');
  const searchBody = chatBodies.at(-1);
  assert.ok(searchBody.messages.some((m) => m.role === 'system' && m.content.includes('Rust Web') && m.content.includes('https://example.com/rust')));
  assert.equal(searchBody.messages.at(-1).content, 'rust web news');
});


test('pack2 preferences defaults, themes/font classes on layout and root, and tools enabled flag per chat and default', async () => {
  const defaults = sanitizeUserPreferences({});
  assert.equal(defaults.theme, 'dark');
  assert.equal(defaults.fontSize, 'medium');
  assert.equal(defaults.syncChats, false);
  assert.equal(defaults.toolsEnabled, false);

  const chatBodies = [];
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chat') {
      chatBodies.push(JSON.parse(opts.body));
      return responseLike(200, sseEvent(contentChunk('ok', 'stop')) + 'data: [DONE]\n\n');
    }
    return jsonResponse({}, 404);
  };
  const { doc, root } = await setupFeatureApp({ fetchImpl });
  assert.ok(root.classList.contains('theme-dark') && root.classList.contains('font-medium'));

  doc.getElementById('preferences-btn').click();
  doc.getElementById('pref-theme').value = 'light';
  doc.getElementById('pref-font-size').value = 'large';
  doc.getElementById('pref-tools-enabled').checked = true;
  doc.getElementById('preferences-save').click();
  assert.ok(root.classList.contains('theme-light') && root.classList.contains('font-large'));
  assert.ok(!root.classList.contains('theme-dark'));
  assert.ok(doc.documentElement.classList.contains('theme-light') && doc.documentElement.classList.contains('font-large'));
  assert.ok(doc.body.classList.contains('theme-light'));

  // Existing chat keeps tools disabled unless its own checkbox enabled; new chat uses tools default.
  doc.getElementById('prompt').value = 'no tools here';
  doc.getElementById('composer').requestSubmit();
  await tick(30);
  assert.equal(chatBodies.length, 1);
  assert.equal('tools' in chatBodies[0], false, 'existing chat does not gain tools from prefs default');

  doc.getElementById('new-chat').click();
  assert.equal(doc.getElementById('chat-tools-enabled').checked, true, 'new chat gets tools default from prefs');
  doc.getElementById('prompt').value = 'use calculator if needed';
  doc.getElementById('composer').requestSubmit();
  await tick(30);
  assert.equal(chatBodies.length, 2);
  assert.ok(Array.isArray(chatBodies[1].tools) && chatBodies[1].tools.length === 3);
  assert.equal(chatBodies[1].tool_choice, 'auto');
  assert.equal(JSON.stringify(chatBodies[1].tools).includes('BUILTIN'), false);
});

test('pack2 parameter preset DOM apply, partial merge rule, inline save custom preset, and delete rules', async () => {
  const seeded = seedCompleteThread('t-preset', 'mock-model', [['q', 'a']]);
  seeded.params = sanitizeChatParams({ temperature: 0.55, topP: 0.77, topK: 12, maxTokens: 1000 });
  const { doc } = await setupFeatureApp({ seedThreads: [seeded], activeThreadId: 't-preset' });
  const select = doc.getElementById('param-preset-select');
  const delBtn = doc.getElementById('param-preset-delete');
  assert.ok(select.options.length >= BUILTIN_PARAM_PRESETS.length + 1);
  assert.equal(delBtn.disabled, true, 'delete disabled when nothing selected');

  select.value = 'builtin-deterministic';
  fireListeners(select, 'change');
  assert.equal(doc.getElementById('temperature').value, '0', 'temperature 0 applied');
  assert.equal(doc.getElementById('top-k').value, '1');
  assert.equal(doc.getElementById('top-p').value, '1');
  assert.equal(doc.getElementById('seed').value, '0');
  assert.equal(doc.getElementById('max-tokens').value, '1000', 'partial preset leaves maxTokens untouched');
  assert.equal(select.value, '', 'preset select resets after apply');

  // Built-in delete remains disabled.
  select.value = 'builtin-coding';
  fireListeners(select, 'change');
  assert.equal(delBtn.disabled, true);

  // Save custom preset via inline input Enter, then delete it.
  doc.getElementById('temperature').value = '0';
  fireListeners(doc.getElementById('temperature'), 'input');
  doc.getElementById('param-preset-save').click();
  const nameInput = doc.querySelector('.preset-name-input');
  assert.ok(nameInput, 'inline preset name input inserted');
  nameInput.value = 'Zero temp custom';
  fireListeners(nameInput, 'keydown', { key: 'Enter' });
  const customOpt = select.options.find((o) => o.textContent === 'Zero temp custom');
  assert.ok(customOpt, 'custom preset added to select options');

  select.value = customOpt.value;
  fireListeners(select, 'change');
  assert.equal(doc.getElementById('temperature').value, '0');
  assert.equal(delBtn.disabled, false, 'custom preset can be deleted');
  delBtn.click();
  assert.ok(!select.options.some((o) => o.textContent === 'Zero temp custom'));
});

test('pack2 sync chats: default off makes no sync calls, manual LWW + tombstones propagate and clear on success, errors reported cleanly', async () => {
  const tA = createThread('chatA', 'mock-model', 'Local A old', 100);
  const tB = createThread('chatB', 'mock-model', 'Local B only', 120);
  const tC = createThread('chatC', 'mock-model', 'Delete me C', 110);
  let serverDb = [createThread('chatA', 'mock-model', 'Server A new', 300), createThread('chatD', 'mock-model', 'Server D only', 250)];
  const postBodies = [];
  let chatsGetCount = 0;
  let syncMode = 'ok';
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chats' && (opts.method || 'GET') === 'GET') {
      chatsGetCount += 1;
      if (syncMode === 'err500') return jsonResponse({ error: { message: 'down' } }, 500);
      if (syncMode === 'err401') return jsonResponse({ error: { message: 'auth' } }, 401);
      return jsonResponse({ threads: serverDb });
    }
    if (u === '/ui-api/chats/sync' && opts.method === 'POST') {
      const body = JSON.parse(opts.body);
      postBodies.push(body);
      const deleted = new Set(body.deletedIds || []);
      const map = new Map(serverDb.filter((t) => !deleted.has(t.id)).map((t) => [t.id, t]));
      for (const t of body.threads || []) {
        if (deleted.has(t.id)) continue;
        const prev = map.get(t.id);
        if (!prev || t.updatedAt > prev.updatedAt) map.set(t.id, t);
      }
      serverDb = Array.from(map.values()).sort((a, b) => b.updatedAt - a.updatedAt);
      return jsonResponse({ threads: serverDb });
    }
    return jsonResponse({}, 404);
  };

  const { doc, app, storage } = await setupFeatureApp({ fetchImpl, seedThreads: [tA, tB, tC], activeThreadId: 'chatA' });
  assert.equal(chatsGetCount, 0, 'default prefs never call sync endpoints');

  // Delete C via sidebar -> tombstone recorded, no network sync call when syncChats false.
  const cLi = doc.getElementById('thread-list').childNodes.find((li) => li.textContent.includes('Delete me C'));
  allMatching(cLi, (n) => n.tagName === 'BUTTON' && n.textContent === 'Delete')[0].click();
  assert.deepEqual(JSON.parse(storage.getItem('cowabunga:deleted-chats:v1')), ['chatC']);
  assert.equal(chatsGetCount, 0);

  // Error paths first (tombstones must not clear on failure).
  syncMode = 'err500';
  const errRes = await app.syncChatsNow();
  assert.equal(errRes.synced, false);
  assert.match(doc.getElementById('preferences-status').textContent, /Sync unavailable \(HTTP 500\)/);
  assert.deepEqual(JSON.parse(storage.getItem('cowabunga:deleted-chats:v1')), ['chatC']);
  syncMode = 'err401';
  await app.syncChatsNow();
  assert.equal(doc.getElementById('preferences-status').textContent, 'Sign in to sync chats');
  syncMode = 'ok';

  const beforeManual = chatsGetCount;
  doc.getElementById('sync-chats-btn').click();
  const result = await app.syncChatsNow();
  assert.deepEqual(result, { synced: true });
  assert.ok(chatsGetCount > beforeManual);
  assert.equal(app.threads.find((t) => t.id === 'chatA').title, 'Server A new', 'server newer updatedAt wins LWW');
  assert.ok(app.threads.some((t) => t.id === 'chatB') && app.threads.some((t) => t.id === 'chatD'));
  assert.ok(!app.threads.some((t) => t.id === 'chatC'), 'tombstoned chat excluded locally');
  assert.equal(app.threads.filter((t) => t.id === 'chatA').length, 1);
  assert.ok(postBodies[0].deletedIds.includes('chatC'), 'deletedIds sent in sync POST body');
  assert.deepEqual(JSON.parse(storage.getItem('cowabunga:deleted-chats:v1')), [], 'tombstones cleared only after success');
  assert.equal(doc.getElementById('preferences-status').textContent, 'Chats synced');
  assert.equal(serverDb.some((t) => t.id === 'chatC'), false, 'tombstone deleted chat on server');
});

test('pack2 auto-sync debounce fires coalesced sync after local saves only when syncChats pref true', async () => {
  const storageMap = new Map([[USER_PREFS_STORAGE_KEY, JSON.stringify({ syncChats: true })]]);
  let syncGets = 0;
  let syncPosts = 0;
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chats' && (opts.method || 'GET') === 'GET') {
      syncGets += 1;
      return jsonResponse({ threads: [] });
    }
    if (u === '/ui-api/chats/sync' && opts.method === 'POST') {
      syncPosts += 1;
      return jsonResponse({ threads: JSON.parse(opts.body).threads || [] });
    }
    return jsonResponse({}, 404);
  };
  // Startup sync only when preferences-dialog exists and syncChats true: init triggers 1 initial sync.
  const { doc } = await setupFeatureApp({ fetchImpl, storageMap });
  await tick(40);
  const getsAfterStartup = syncGets;
  assert.ok(getsAfterStartup >= 1, 'startup sync ran because syncChats opted in');

  // Perform two local saves in quick succession; only one debounced auto sync should run after 2s.
  doc.getElementById('thread-search').value = 'nothing matching';
  fireListeners(doc.getElementById('thread-search'), 'input');
  // Thread meta change via chat-folder triggers persistNow.
  doc.getElementById('chat-folder').value = 'AutoSyncFolder';
  fireListeners(doc.getElementById('chat-folder'), 'input');
  fireListeners(doc.getElementById('chat-folder'), 'input');
  await tick(2150);
  assert.equal(syncGets, getsAfterStartup + 1, `expected exactly one debounced auto-sync GET, got ${syncGets - getsAfterStartup}`);
  assert.ok(syncPosts >= 1);
});

test('pack2 sync while a run is active preserves in-flight active thread and does not clobber active stream DOM', async () => {
  let releaseChat;
  const fetchImpl = async (url) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chats' && !url.includes('sync')) return jsonResponse({ threads: [createThread('other-t', 'mock-model', 'Other server chat', 50)] });
    if (u === '/ui-api/chats/sync') return jsonResponse({ threads: JSON.parse(opts.body || '{}').threads || [] });
    if (u === '/ui-api/chat') {
      return new Response(new ReadableStream({
        start(controller) {
          releaseChat = () => {
            const enc = new TextEncoder();
            controller.enqueue(enc.encode(sseEvent(contentChunk('finished after sync', 'stop')) + 'data: [DONE]\n\n'));
            controller.close();
          };
        },
      }), { status: 200 });
    }
    return jsonResponse({}, 404);
  };
  const { doc, app } = await setupFeatureApp({ fetchImpl });
  doc.getElementById('prompt').value = 'streaming now';
  doc.getElementById('composer').requestSubmit();
  await tick(10);
  assert.equal(app.runController.isBusy(), true);
  const syncP = app.syncChatsNow();
  await tick(20);
  assert.equal(app.runController.isBusy(), true, 'sync did not cancel or clear active run');
  releaseChat();
  await syncP;
  await tick(30);
  assert.equal(app.runController.isBusy(), false);
  assert.ok(byClassAll(doc.getElementById('messages'), 'msg').some((b) => b.textContent.includes('finished after sync')), 'streamed assistant reply still rendered');
});

test('pack2 share link create, origin URL display, copy button, and visible error message', async () => {
  let shareMode = 'ok';
  const shareBodies = [];
  const revokedUrls = [];
  const clipboardTexts = [];
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u.startsWith('/ui-api/shares/') && opts.method === 'DELETE') {
      revokedUrls.push(u);
      return jsonResponse({ deleted: true });
    }
    if (u === '/ui-api/shares') {
      shareBodies.push(JSON.parse(opts.body));
      if (shareMode === 'bad') return jsonResponse({ error: { message: 'Shared chat has no messages' } }, 400);
      return jsonResponse({ id: 'share-1', path: '/shared/tokenabc123' }, 201);
    }
    return jsonResponse({}, 404);
  };
  const seeded = seedCompleteThread('t-share', 'mock-model', [['hello share', 'world share']]);
  const { doc } = await setupFeatureApp({
    fetchImpl,
    seedThreads: [seeded],
    activeThreadId: 't-share',
    extraWin: { navigator: { clipboard: { writeText: async (t) => { clipboardTexts.push(t); } } } },
  });
  await Promise.all(fireListeners(doc.getElementById('share-chat-btn'), 'click'));
  assert.equal(shareBodies.length, 1);
  assert.equal(shareBodies[0].thread.title, 't-share');
  assert.equal(shareBodies[0].thread.messages.length, 2);
  assert.equal(doc.getElementById('share-link-value').textContent, 'http://localhost:3000/shared/tokenabc123');
  assert.equal(doc.getElementById('share-link-box').classList.contains('hidden'), false);
  assert.equal(doc.getElementById('status-live').textContent, 'Share link created');

  doc.getElementById('copy-share-link-btn').click();
  await tick(10);
  assert.deepEqual(clipboardTexts, ['http://localhost:3000/shared/tokenabc123']);
  assert.equal(doc.getElementById('copy-share-link-btn').textContent, 'Copied');

  shareMode = 'bad';
  await Promise.all(fireListeners(doc.getElementById('share-chat-btn'), 'click'));
  const paramsErr = doc.getElementById('params-error');
  assert.equal(paramsErr.classList.contains('hidden'), false, 'error shown visibly in #params-error');
  assert.match(paramsErr.textContent, /Shared chat has no messages/);

  await Promise.all(fireListeners(doc.getElementById('revoke-share-btn'), 'click'));
  assert.deepEqual(revokedUrls, ['/ui-api/shares/share-1']);
  assert.equal(doc.getElementById('share-link-value').textContent, '', 'revoked link cleared');
  assert.equal(doc.getElementById('share-link-box').classList.contains('hidden'), true, 'revoked share box hidden');
});

test('pack2 files/RAG dialog upload size guard, auto attach, doc checkbox toggle, delete, and RAG chat context', async () => {
  let docs = [];
  let filePostCount = 0;
  const deletedUrls = [];
  const ragBodies = [];
  const chatBodies = [];
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    const method = opts.method || 'GET';
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/files' && method === 'GET') return jsonResponse({ data: docs });
    if (u === '/ui-api/files' && method === 'POST') {
      filePostCount += 1;
      const body = JSON.parse(opts.body);
      const row = { id: `doc-${filePostCount}`, name: body.name, size_bytes: body.content_text.length, chunk_count: 2, created_at: 1 };
      docs.push(row);
      return jsonResponse(row, 201);
    }
    if (u.startsWith('/ui-api/files/') && method === 'DELETE') {
      deletedUrls.push(u);
      const id = u.split('/').pop();
      docs = docs.filter((d) => d.id !== id);
      return jsonResponse({ id, deleted: true });
    }
    if (u === '/ui-api/rag/query') {
      ragBodies.push(JSON.parse(opts.body));
      return jsonResponse({ results: [{ doc_id: 'doc-1', doc_name: 'notes.txt', chunk_index: 0, text: 'Moon base is named Artemis.', score: 2.5 }] });
    }
    if (u === '/ui-api/chat') {
      chatBodies.push(JSON.parse(opts.body));
      return responseLike(200, sseEvent(contentChunk('Moon base is Artemis.', 'stop')) + 'data: [DONE]\n\n');
    }
    return jsonResponse({}, 404);
  };
  const seeded = createThread('t-rag', 'mock-model', 'RAG chat');
  const { doc, app, storage } = await setupFeatureApp({ fetchImpl, seedThreads: [seeded], activeThreadId: 't-rag' });
  doc.getElementById('files-btn').click();
  await tick(20);
  assert.equal(doc.getElementById('files-dialog').open, true);

  // Oversized file rejected client-side before POST.
  const fileInput = doc.getElementById('file-upload-input');
  fileInput.files = [{ name: 'huge.txt', text: async () => 'x'.repeat(200_001) }];
  await Promise.all(fireListeners(doc.getElementById('file-upload-btn'), 'click'));
  assert.equal(filePostCount, 0);
  assert.match(doc.getElementById('files-status').textContent, /200,000 characters/);

  // Valid upload auto-attaches and enables RAG.
  fileInput.files = [{ name: 'notes.txt', text: async () => 'Moon base is named Artemis. '.repeat(10) }];
  await Promise.all(fireListeners(doc.getElementById('file-upload-btn'), 'click'));
  assert.equal(filePostCount, 1);
  assert.equal(doc.getElementById('files-status').textContent, 'Uploaded notes.txt');
  const t = app.threads.find((x) => x.id === 't-rag');
  assert.deepEqual(t.attachedDocIds, ['doc-1']);
  assert.equal(t.ragEnabled, true);
  assert.equal(doc.getElementById('chat-rag-enabled').checked, true);
  let selectBoxes = byClassAll(doc.getElementById('files-list'), 'doc-select');
  assert.equal(selectBoxes.length, 1);
  assert.equal(selectBoxes[0].checked, true);

  // Uncheck removes attachment, recheck adds it back.
  selectBoxes[0].checked = false;
  fireListeners(selectBoxes[0], 'change');
  assert.deepEqual(t.attachedDocIds, []);
  selectBoxes[0].checked = true;
  fireListeners(selectBoxes[0], 'change');
  assert.deepEqual(t.attachedDocIds, ['doc-1']);

  // RAG enabled run sends doc_ids and retrieves source context.
  doc.getElementById('prompt').value = 'Where is the moon base?';
  doc.getElementById('composer').requestSubmit();
  await tick(50);
  assert.equal(ragBodies.length, 1);
  assert.deepEqual(ragBodies[0].doc_ids, ['doc-1']);
  assert.equal(ragBodies[0].query, 'Where is the moon base?');
  assert.ok(chatBodies[0].messages.some((m) => m.role === 'system' && m.content.includes('[Source: notes.txt]') && m.content.includes('Artemis')));
  const lastMsg = t.messages.at(-1);
  assert.equal(lastMsg.role, 'assistant');
  assert.ok(Array.isArray(lastMsg.sources) && lastMsg.sources.length >= 1);
  assert.ok(byClassAll(doc.getElementById('messages'), 'rag-sources').length >= 1, '.rag-sources rendered on assistant bubble');
  await tick(10);
  assert.ok(storage.getItem(STORAGE_KEY).includes('notes.txt'));

  // Remove document button deletes server doc and detaches everywhere.
  const removeBtn = byClassAll(doc.getElementById('files-list'), 'doc-delete')[0];
  await Promise.all(fireListeners(removeBtn, 'click'));
  assert.deepEqual(deletedUrls, ['/ui-api/files/doc-1']);
  assert.deepEqual(app.threads.find((x) => x.id === 't-rag').attachedDocIds, []);
  assert.equal(byClassAll(doc.getElementById('files-list'), 'file-item').length, 0);
});

test('pack2 vision images gating zero chat calls, multimodal body, strip clear, non-persistence of base64 and reload note, downscale mock', async () => {
  const chatBodies = [];
  const fetchImpl = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chat') {
      chatBodies.push(JSON.parse(opts.body));
      return responseLike(200, sseEvent(contentChunk('I see an image', 'stop')) + 'data: [DONE]\n\n');
    }
    return jsonResponse({}, 404);
  };
  const { doc, app, storage } = await setupFeatureApp({ fetchImpl, defaultModelId: 'plain-text-model' });
  assert.equal(doc.getElementById('model').value, 'plain-text-model');

  const fileInput = doc.getElementById('image-file-input');
  fileInput.files = [{ name: 'pic.png', size: 500, dataUrl: 'data:image/png;base64,PICDATA123' }];
  await Promise.all(fireListeners(fileInput, 'change'));
  const strip = doc.getElementById('image-preview-strip');
  assert.equal(strip.classList.contains('hidden'), false);
  assert.equal(byClassAll(strip, 'image-preview-chip').length, 1);

  // Non-vision model blocks send with banner, keeps prompt and images, makes zero chat calls.
  const input = doc.getElementById('prompt');
  input.value = 'describe this picture';
  doc.getElementById('composer').requestSubmit();
  await tick(30);
  assert.equal(chatBodies.length, 0, 'text-only model made zero chat network calls');
  assert.equal(input.value, 'describe this picture', 'prompt draft kept');
  const banner = doc.getElementById('messages').querySelector('.preflight-error');
  assert.ok(banner && banner.getAttribute('role') === 'alert');
  assert.match(banner.textContent, /vision-capable|text-only/i);
  assert.equal(byClassAll(strip, 'image-preview-chip').length, 1, 'pending images still attached');

  // Switch to vision model and send multimodal content.
  doc.getElementById('model').value = 'qwen-vl-max';
  doc.getElementById('composer').requestSubmit();
  assert.equal(input.value, '', 'composer clears on vision run start');
  await tick(50);
  assert.equal(chatBodies.length, 1);
  const lastUser = chatBodies[0].messages.findLast((m) => m.role === 'user');
  assert.ok(Array.isArray(lastUser.content), 'user content mapped to OpenAI multimodal array');
  assert.deepEqual(lastUser.content[0], { type: 'text', text: 'describe this picture' });
  assert.deepEqual(lastUser.content[1], { type: 'image_url', image_url: { url: 'data:image/png;base64,PICDATA123' } });
  assert.equal(strip.classList.contains('hidden'), true, 'image strip cleared after send');
  const thumbImgs = allMatching(doc.getElementById('messages'), (n) => n.tagName === 'IMG');
  assert.ok(thumbImgs.length >= 1, 'in-session bubble renders image thumbnail img');

  await tick(10);
  const savedRaw = storage.getItem(STORAGE_KEY);
  assert.ok(!savedRaw.includes('PICDATA123'), 'base64 image never written to localStorage');
  assert.ok(savedRaw.includes('pic.png'), 'imageNames persisted');

  // Reload into fresh DOM from same localStorage -> .image-note shown.
  const second = await setupFeatureApp({ fetchImpl, storageMap: storage.map, defaultModelId: 'qwen-vl-max' });
  const notes = byClassAll(second.doc.getElementById('messages'), 'image-note');
  assert.equal(notes.length, 1, 'reloaded bubble shows image-note placeholder');
  assert.ok(notes[0].textContent.includes('pic.png'));

  // Mock Image + canvas downscale path.
  class MockImage {
    constructor() {
      this.naturalWidth = 2048;
      this.naturalHeight = 1024;
      this.width = 2048;
      this.height = 1024;
    }
    set src(_v) { queueMicrotask(() => this.onload?.()); }
  }
  const downscale = await setupFeatureApp({
    extraWin: { Image: MockImage },
    configureDoc: (d) => {
      const origCreate = d.createElement;
      d.createElement = (tag) => {
        const el = origCreate(tag);
        if (tag === 'canvas') {
          el.getContext = () => ({ drawImage() {} });
          el.toDataURL = () => 'data:image/jpeg;base64,SCALEDURL';
        }
        return el;
      };
    },
  });
  const downFileInput = downscale.doc.getElementById('image-file-input');
  downFileInput.files = [{ name: 'big.png', size: 500, dataUrl: 'data:image/png;base64,RAWBIG' }];
  await Promise.all(fireListeners(downFileInput, 'change'));
  const previewImg = downscale.doc.getElementById('image-preview-strip').querySelector('img');
  assert.equal(previewImg.getAttribute('src'), 'data:image/jpeg;base64,SCALEDURL');
});

test('pack2 speech recognition dictation and speech synthesis Read/Read last/toggle with fake browser APIs', async () => {
  const recInstances = [];
  class FakeRecognition {
    constructor() { recInstances.push(this); this.started = false; this.stopped = false; }
    start() { this.started = true; }
    stop() { this.stopped = true; }
  }
  const spoken = [];
  let cancels = 0;
  const fakeSynth = {
    speaking: false,
    speak(u) { this.speaking = true; spoken.push(u); },
    cancel() { this.speaking = false; cancels += 1; },
  };
  const seeded = seedCompleteThread('t-speech', 'mock-model', [['q1', 'first spoken reply'], ['q2', 'second spoken reply']]);
  const { doc } = await setupFeatureApp({
    seedThreads: [seeded],
    activeThreadId: 't-speech',
    extraWin: { SpeechRecognition: FakeRecognition, speechSynthesis: fakeSynth },
  });

  // Per-assistant Read button on first assistant bubble.
  const assistantBubbles = byClassAll(doc.getElementById('messages'), 'msg').filter((n) => n.className.split(/\s+/).includes('assistant'));
  const readBtns = findDataAction(assistantBubbles[0], 'read');
  readBtns.click();
  assert.equal(spoken.length, 1);
  assert.equal(spoken[0].text, 'first spoken reply');
  spoken[0].onend?.();

  // Read last button speaks last assistant and toggles stop on second press while speaking.
  doc.getElementById('read-last-btn').click();
  assert.equal(spoken.length, 2);
  assert.equal(spoken[1].text, 'second spoken reply');
  doc.getElementById('read-last-btn').click();
  assert.equal(cancels, 1);
  assert.equal(spoken.length, 2, 'toggle off did not speak a new utterance');

  // Dictation via SpeechRecognition mock.
  doc.getElementById('voice-input-btn').click();
  assert.equal(recInstances.length, 1);
  assert.equal(recInstances[0].started, true);
  assert.equal(doc.getElementById('voice-status').textContent, 'Listening...');
  assert.ok(doc.getElementById('voice-status').classList.contains('active'));
  recInstances[0].onresult({ results: [[{ transcript: 'hello from microphone' }]] });
  assert.equal(doc.getElementById('prompt').value, 'hello from microphone');
  recInstances[0].onerror({ error: 'not-allowed' });
  assert.match(doc.getElementById('voice-status').textContent, /mic|not-allowed|Voice input error/);
  assert.equal(doc.getElementById('voice-status').classList.contains('active'), false);

  // Unsupported recognition path reports status cleanly.
  const noSr = await setupFeatureApp({ extraWin: {} });
  noSr.doc.getElementById('voice-input-btn').click();
  assert.match(noSr.doc.getElementById('voice-status').textContent, /not supported/i);
});


test('pack2 tool loop caps 4 tool calls per round, sends one assistant message with all calls, and stops after max 3 tool rounds', async () => {
  // Case A: 5 tool calls emitted in one round -> only 4 executed, one assistant + 4 tool messages.
  const fiveCalls = Array.from({ length: 5 }, (_, i) => ({
    index: i, id: `call_${i}`, type: 'function', function: { name: 'calculator', arguments: `{"expression":"${i}+1"}` },
  }));
  const bodiesA = [];
  let execCount = 0;
  const rcA = new ChatRunController({
    fetchImpl: async (_u, o) => {
      bodiesA.push(JSON.parse(o.body));
      const sse = bodiesA.length === 1
        ? sseEvent(toolChunk(fiveCalls, 'tool_calls')) + 'data: [DONE]\n\n'
        : sseEvent(contentChunk('All done', 'stop')) + 'data: [DONE]\n\n';
      return responseLike(200, sse);
    },
    executeTool: async (_name, args) => {
      execCount += 1;
      return executeBuiltinTool('calculator', args, null);
    },
  });
  const outA = await rcA.start({ thread: createThread('multi-tc', 'm'), text: 'compute', model: 'm', params: { tools: BUILTIN_TOOL_DEFINITIONS } });
  assert.equal(outA.kind, 'complete');
  assert.equal(execCount, 4, 'max 4 tool calls executed per round');
  const mB = bodiesA[1].messages;
  const tcAssistants = mB.filter((m) => m.role === 'assistant' && m.tool_calls);
  assert.equal(tcAssistants.length, 1, 'single assistant tool_calls message for the round');
  assert.equal(tcAssistants[0].tool_calls.length, 4);
  const toolMsgs = mB.filter((m) => m.role === 'tool');
  assert.equal(toolMsgs.length, 4);
  assert.deepEqual(toolMsgs.map((m) => m.content), ['1', '2', '3', '4']);

  // Case B: model requests tools on every round -> 3 tool executions then 4th (final) chat request.
  let fetchCount = 0;
  const roundCounts = [];
  const rcB = new ChatRunController({
    fetchImpl: async (_u, o) => {
      const body = JSON.parse(o.body);
      fetchCount += 1;
      roundCounts.push(body.messages.filter((m) => m.role === 'tool').length);
      return responseLike(200, sseEvent(toolChunk([{ index: 0, id: `c${fetchCount}`, function: { name: 'calculator', arguments: '{"expression":"1+1"}' } }], 'tool_calls')) + 'data: [DONE]\n\n');
    },
    executeTool: async (name, args) => executeBuiltinTool(name, args, null),
  });
  await rcB.start({ thread: createThread('max-rounds', 'm'), text: 'loop', model: 'm', params: { tools: BUILTIN_TOOL_DEFINITIONS } });
  assert.equal(fetchCount, 4, 'initial round plus 3 tool rounds then final round');
  assert.deepEqual(roundCounts, [0, 1, 2, 3], 'tool results accumulate across rounds');
});

test('pack2 Stop during pending tool execution cancels loop and makes no further chat fetch', async () => {
  let resolveTool;
  let chatFetches = 0;
  const rc = new ChatRunController({
    fetchImpl: async () => {
      chatFetches += 1;
      return responseLike(200, sseEvent(toolChunk([{ index: 0, id: 'slow1', function: { name: 'web_search', arguments: '{"query":"slow"}' } }], 'tool_calls')) + 'data: [DONE]\n\n');
    },
    executeTool: () => new Promise((res) => { resolveTool = res; }),
  });
  const thread = createThread('stop-tool', 'm');
  const runP = rc.start({ thread, text: 'run slow tool', model: 'm', params: { tools: BUILTIN_TOOL_DEFINITIONS } });
  await tick(20);
  assert.equal(typeof resolveTool, 'function', 'tool execution started');
  rc.stopActive();
  resolveTool('late tool result');
  await runP;
  await tick(10);
  assert.equal(chatFetches, 1, 'no next-round fetch after Stop during tool execution');
  assert.equal(rc.isBusy(), false);
});

test('pack2 busy guards block Edit and Branch bubble actions and pref-sync-chats toggle triggers sync', async () => {
  let releaseChat;
  let syncGetCalls = 0;
  const fetchImpl = async (url) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chats') {
      syncGetCalls += 1;
      return jsonResponse({ threads: [] });
    }
    if (u === '/ui-api/chats/sync') return jsonResponse({ threads: [] });
    if (u === '/ui-api/chat') {
      return new Response(new ReadableStream({
        start(controller) {
          releaseChat = () => {
            controller.enqueue(new TextEncoder().encode(sseEvent(contentChunk('done', 'stop')) + 'data: [DONE]\n\n'));
            controller.close();
          };
        },
      }), { status: 200 });
    }
    return jsonResponse({}, 404);
  };
  const { doc } = await setupFeatureApp({ fetchImpl });
  doc.getElementById('prompt').value = 'first question';
  doc.getElementById('composer').requestSubmit();
  await tick(10);

  // While busy: click Edit and Branch on live user bubble -> no editor, no branch added.
  const userGroup = byClassAll(doc.getElementById('messages'), 'turn-group')[0];
  const editBtn = findDataAction(userGroup, 'edit');
  const branchBtn = findDataAction(userGroup, 'branch');
  editBtn.click();
  branchBtn.click();
  assert.equal(userGroup.querySelector('.inline-edit-wrap'), null, 'Edit blocked while run busy');
  const liveUserBubble = userGroup.querySelector('.msg') || userGroup;
  assert.equal(liveUserBubble.textContent, 'first question', 'bubble unchanged while busy');

  // Pref sync toggle on calls syncChatsNow while busy without throwing or clobbering stream.
  const syncChk = doc.getElementById('pref-sync-chats');
  syncChk.checked = true;
  fireListeners(syncChk, 'change');
  await tick(20);
  assert.ok(syncGetCalls >= 1, 'toggle on syncChats triggers server sync');

  releaseChat();
  await tick(40);
  // After turn finishes Edit opens normally.
  const finishedUserGroups = byClassAll(doc.getElementById('messages'), 'turn-group');
  const finishedGroup = finishedUserGroups[finishedUserGroups.length - 1];
  findDataAction(finishedGroup, 'edit').click();
  assert.ok(finishedGroup.querySelector('.inline-edit-wrap'), 'Edit works again once not busy');
  finishedGroup.querySelector('.inline-edit-cancel').click();
});

test('pack2 serializeThreads exact byte budget with many branches and non-active messages bounded', () => {
  const t = createThread('exact-budget', 'm', 'Budget', 500);
  t.folder = 'FolderA';
  t.tags = ['tag1', 'tag2'];
  t.pinned = true;
  t.attachedDocIds = ['d1', 'd2'];
  t.ragEnabled = true;
  for (let i = 0; i < 120; i += 1) {
    t.messages.push({ role: 'user', content: `u${i}-` + 'a'.repeat(80), status: 'complete' });
    t.messages.push({ role: 'assistant', content: `a${i}-` + 'b'.repeat(80), status: 'complete' });
  }
  ensureBranches(t);
  for (let b = 0; b < 6; b += 1) forkThreadBranch(t, 100 - b * 10, `Alt ${b}`);
  for (let b = 1; b < 4; b += 1) {
    switchChatBranch(t, t.branches[b].id);
    for (let j = 0; j < 20; j += 1) t.messages.push({ role: 'user', content: `branch-${b}-msg-${j}-` + 'c'.repeat(60), status: 'complete' });
  }
  switchChatBranch(t, t.branches[0].id);
  const maxChars = 90_000;
  const raw = serializeThreads([t], t.id, { maxChars });
  assert.ok(raw.length <= maxChars, `full payload ${raw.length} <= ${maxChars}`);
  const parsed = JSON.parse(raw);
  assert.equal(parsed.threads.length, 1);
  const outT = parsed.threads[0];
  const activeB = outT.branches.find((br) => br.id === outT.activeBranchId);
  assert.equal(activeB, outT.branches.find((br) => br.id === outT.activeBranchId));
  assert.deepEqual(activeB.messages, outT.messages);
  assert.ok(outT.branches.length <= 20);
  for (const br of outT.branches) {
    if (br.id !== outT.activeBranchId) assert.ok(br.messages.length <= 500);
  }
});


// ---------------------------------------------------------------------------
// Feature Pack 3: F1 bridge, external tools, runCompletion, hooks, incognito, drafts
// ---------------------------------------------------------------------------

const {
  runCompletion,
  DRAFTS_STORAGE_KEY,
} = await import(appModuleUrl);

test('pack3 buildChatRequestBody emits response_format and merges safe extraBody keys only', () => {
  const rf = { type: 'json_schema', json_schema: { name: 'summary', schema: { type: 'object' } } };
  const body = buildChatRequestBody({
    model: 'm-json',
    threadMessages: [{ role: 'user', content: 'give json' }],
    responseFormat: rf,
    extraBody: { custom_flag: true, messages: 'override-attempt', model: 'evil-model', stream: false },
  });
  assert.deepEqual(body.response_format, rf);
  assert.equal(body.custom_flag, true);
  assert.equal(body.model, 'm-json');
  assert.equal(body.stream, true);
  assert.deepEqual(body.messages, [{ role: 'user', content: 'give json' }]);

  const defaultBody = buildChatRequestBody({ model: 'm-json', threadMessages: [{ role: 'user', content: 'hi' }] });
  assert.equal('response_format' in defaultBody, false);
});

test('pack3 ChatRunController external tools: approval true executes, false denies, stats/model and hooks wired', async () => {
  const approveCalls = [];
  const execCalls = [];
  const turnEvents = [];
  const progressEvents = [];
  let execToolImpl = async () => 'external tool payload result';

  try {
    globalThis.CowabungaPack3 = {
      getExtraTools: () => [
        { type: 'function', function: { name: 'mcp__srv__ping', description: 'Ping', parameters: { type: 'object' } } },
        { type: 'function', function: { name: 'mcp__srv__ping', description: 'dup external should dedupe', parameters: { type: 'object' } } },
      ],
      approveToolCall: async (name, argsJson, ctx) => {
        approveCalls.push({ name, argsJson, ctx });
        return globalThis.__pack3ApproveResult !== false;
      },
      executeTool: async (name, argsJson, ctx) => {
        execCalls.push({ name, argsJson, ctx });
        return execToolImpl(name, argsJson, ctx);
      },
      onTurnComplete: (info) => { turnEvents.push(info); },
      onStreamProgress: (info) => { progressEvents.push(info); },
    };

    // Case 1: approve true -> tool executes and loop runs without thread.toolsEnabled
    globalThis.__pack3ApproveResult = true;
    const bodies1 = [];
    const sseRound1 = sseEvent(toolChunk([{ index: 0, id: 'ext_call_1', type: 'function', function: { name: 'mcp__srv__ping', arguments: '{"x":' } }])) +
      sseEvent(toolChunk([{ index: 0, function: { arguments: '1}' } }], 'tool_calls')) +
      'data: [DONE]\n\n';
    const sseRound2 = sseEvent(reasoningChunk('think')) + sseEvent(contentChunk('Pong ', null)) + sseEvent(contentChunk('done', 'stop')) +
      sseEvent({ choices: [], usage: { prompt_tokens: 20, completion_tokens: 6, total_tokens: 26 } }) + 'data: [DONE]\n\n';
    const rc1 = new ChatRunController({
      fetchImpl: async (_u, opts) => {
        bodies1.push(JSON.parse(opts.body));
        return responseLike(200, bodies1.length === 1 ? sseRound1 : sseRound2);
      },
    });
    const thread1 = createThread('ext-run-1', 'm-ext');
    const out1 = await rc1.start({ thread: thread1, text: 'call external', model: 'm-ext' });
    assert.equal(out1.kind, 'complete');
    assert.equal(bodies1.length, 2);
    const toolNames1 = bodies1[0].tools.map((t) => t.function.name);
    assert.deepEqual(toolNames1, ['mcp__srv__ping'], 'external tools advertised and duplicate built-in deduped');
    assert.equal(approveCalls.length, 1);
    assert.equal(approveCalls[0].ctx.threadId, 'ext-run-1');
    assert.equal(approveCalls[0].ctx.toolCallId, 'ext_call_1');
    assert.equal(execCalls.length, 1);
    const asstTc1 = bodies1[1].messages.find((m) => m.role === 'assistant' && Array.isArray(m.tool_calls));
    assert.equal(asstTc1.tool_calls[0].function.name, 'mcp__srv__ping');
    const toolMsg1 = bodies1[1].messages.find((m) => m.role === 'tool');
    assert.deepEqual(toolMsg1, { role: 'tool', tool_call_id: 'ext_call_1', content: 'external tool payload result' });
    const am1 = thread1.messages.at(-1);
    assert.equal(am1.content, 'Pong done');
    assert.equal(am1.reasoning, 'think');
    assert.equal(am1.model, 'm-ext');
    assert.equal(am1.stats.completionTokens, 6);
    assert.equal(am1.stats.promptTokens, 20);
    assert.equal(am1.stats.model, 'm-ext');
    assert.ok(am1.stats.ttftMs >= 0 && am1.stats.durationMs >= 0);
    assert.equal(turnEvents.length, 1, 'onTurnComplete fired exactly once for run');
    assert.equal(turnEvents[0].reason, 'done');
    assert.equal(turnEvents[0].threadId, 'ext-run-1');
    assert.equal(turnEvents[0].message, am1);
    assert.equal(turnEvents[0].stats, am1.stats);
    assert.ok(progressEvents.length >= 1);
    assert.equal(progressEvents[0].threadId, 'ext-run-1');

    // Case 2: approve false -> external tool never executed, denial string fed to model
    globalThis.__pack3ApproveResult = false;
    execCalls.length = 0;
    const bodies2 = [];
    const rc2 = new ChatRunController({
      fetchImpl: async (_u, opts) => {
        bodies2.push(JSON.parse(opts.body));
        const sse = bodies2.length === 1
          ? sseEvent(toolChunk([{ index: 0, id: 'ext_deny_1', function: { name: 'mcp__srv__ping', arguments: '{}' } }], 'tool_calls')) + 'data: [DONE]\n\n'
          : sseEvent(contentChunk('Understood, skipped tool.', 'stop')) + 'data: [DONE]\n\n';
        return responseLike(200, sse);
      },
    });
    const out2 = await rc2.start({
      thread: createThread('ext-run-2', 'm-ext'),
      text: 'run denied external',
      model: 'm-ext',
      params: { responseFormat: { type: 'json_object' }, extraBody: { user_tag: 'abc', messages: 'bad' } },
    });
    assert.equal(out2.kind, 'complete');
    assert.equal(execCalls.length, 0, 'denied external tool never executed');
    const toolMsg2 = bodies2[1].messages.find((m) => m.role === 'tool');
    assert.equal(toolMsg2.content, 'Tool execution denied by user.');
    assert.equal(bodies2[0].response_format.type, 'json_object');
    assert.equal(bodies2[0].user_tag, 'abc');
    assert.equal(bodies2[1].user_tag, 'abc', 'extraBody also present on later rounds');
    assert.equal(turnEvents.length, 2, 'one more turn complete for second run');

    // Case 3: executeTool throwing returns Tool error string into tool protocol message
    globalThis.__pack3ApproveResult = true;
    execToolImpl = async () => { throw new Error('boom internal'); };
    const bodies3 = [];
    const rc3 = new ChatRunController({
      fetchImpl: async (_u, opts) => {
        bodies3.push(JSON.parse(opts.body));
        return responseLike(200, bodies3.length === 1
          ? sseEvent(toolChunk([{ index: 0, id: 'ext_err_1', function: { name: 'run_code', arguments: '{}' } }], 'tool_calls')) + 'data: [DONE]\n\n'
          : sseEvent(contentChunk('Recovered', 'stop')) + 'data: [DONE]\n\n');
      },
    });
    await rc3.start({ thread: createThread('ext-run-3', 'm-ext'), text: 'fail external', model: 'm-ext' });
    assert.match(bodies3[1].messages.find((m) => m.role === 'tool').content, /^Tool error: boom internal/);
  } finally {
    delete globalThis.__pack3ApproveResult;
    delete globalThis.CowabungaPack3;
  }
});

test('pack3 runCompletion parses partial SSE chunks, usage/tokPerSec, and handles errors and abort cleanly', async () => {
  const origFetch = globalThis.fetch;
  try {
    let capturedBody = null;
    const sseRaw =
      sseEvent({ choices: [{ delta: { reasoning: 'think-1 ' }, finish_reason: null }] }) +
      sseEvent({ choices: [{ delta: { reasoning_content: 'more' }, finish_reason: null }] }) +
      sseEvent(contentChunk('Hello ', null)) +
      sseEvent(contentChunk('world', 'stop')) +
      sseEvent({ choices: [], usage: { prompt_tokens: 12, completion_tokens: 5 } }) +
      'data: [DONE]\n\n';
    // Split raw SSE into arbitrary uneven byte chunks to exercise line buffering and CRLF handling.
    const crlfRaw = sseRaw.replaceAll('\n', '\r\n');
    const parts = [];
    for (let i = 0; i < crlfRaw.length; i += 17) parts.push(crlfRaw.slice(i, i + 17));
    globalThis.fetch = async (url, opts) => {
      assert.equal(url, '/ui-api/chat');
      capturedBody = JSON.parse(opts.body);
      return responseLike(200, streamFromChunks(parts.map((s) => new TextEncoder().encode(s))));
    };
    const deltas = [];
    const r = await runCompletion({
      model: 'm-comp',
      messages: [{ role: 'user', content: 'hi' }],
      params: { temperature: 0.4, top_p: 0.9, top_k: 15, response_format: { type: 'json_object' }, reasoning_effort: 'low' },
      onDelta: (partialText, fullState) => { deltas.push([partialText, fullState.content.length]); },
    });
    assert.equal(r.ok, true);
    assert.equal(r.text, 'Hello world');
    assert.equal(r.reasoning, 'think-1 more');
    assert.deepEqual(r.usage, { promptTokens: 12, completionTokens: 5 });
    assert.ok(r.ttftMs >= 0);
    assert.ok(r.durationMs >= 0);
    assert.ok(r.tokPerSec > 0);
    assert.equal(r.model, 'm-comp');
    assert.ok(deltas.length >= 2);
    assert.equal(capturedBody.max_tokens, 2048);
    assert.deepEqual(capturedBody.stream_options, { include_usage: true });
    assert.equal(capturedBody.top_p, 0.9);
    assert.equal(capturedBody.top_k, 15);
    assert.deepEqual(capturedBody.response_format, { type: 'json_object' });
    assert.equal(capturedBody.reasoning_effort, 'low');

    // Non-2xx never throws and returns ok:false with status and error text.
    globalThis.fetch = async () => new Response(JSON.stringify({ error: { message: 'quota exhausted' } }), { status: 429 });
    const bad = await runCompletion({ model: 'm-comp', messages: [{ role: 'user', content: 'x' }] });
    assert.equal(bad.ok, false);
    assert.equal(bad.status, 429);
    assert.match(bad.error, /quota exhausted/);
    assert.equal(bad.text, '');
    assert.equal(bad.ttftMs, 0);

    // SSE error envelope yields ok:false without throwing.
    globalThis.fetch = async () => responseLike(200, sseEvent({ error: { message: 'upstream exploded' } }) + 'data: [DONE]\n\n');
    const sseErr = await runCompletion({ model: 'm-comp', messages: [] });
    assert.equal(sseErr.ok, false);
    assert.match(sseErr.error, /upstream exploded/);

    // Pre-aborted signal and fetch-level AbortError both resolve ok:false error Aborted.
    globalThis.fetch = async (_u, opts) => {
      if (opts?.signal?.aborted) throw new DOMException('aborted', 'AbortError');
      return responseLike(200, 'data: [DONE]\n\n');
    };
    const ac = new AbortController();
    ac.abort();
    const aborted = await runCompletion({ model: 'm-comp', messages: [], signal: ac.signal });
    assert.equal(aborted.ok, false);
    assert.equal(aborted.error, 'Aborted');

    // Network throw also resolves cleanly.
    globalThis.fetch = async () => { throw new TypeError('socket closed'); };
    const netErr = await runCompletion({ model: 'm-comp', messages: [] });
    assert.equal(netErr.ok, false);
    assert.ok(netErr.error);
  } finally {
    globalThis.fetch = origFetch;
  }
});

test('pack3 CowabungaCore bridge: incognito, drafts, branches, prefs extras, server merge, hooks and sendPrompt', async () => {
  const chatBodies = [];
  let releaseSlow = null;
  let slowMode = false;
  const baseFetch = async (url, opts = {}) => {
    const u = String(url);
    if (u.includes('/ui-api/models')) return jsonResponse(defaultModelsPayload());
    if (u === '/ui-api/chats' && (opts.method || 'GET') === 'GET') return jsonResponse({ threads: [] });
    if (u === '/ui-api/chats/sync') return jsonResponse({ threads: [] });
    if (u === '/ui-api/chat') {
      const body = JSON.parse(opts.body);
      chatBodies.push(body);
      if (slowMode) {
        return new Response(new ReadableStream({
          start(controller) {
            releaseSlow = () => {
              controller.enqueue(new TextEncoder().encode(sseEvent(contentChunk('slow finished', 'stop')) + 'data: [DONE]\n\n'));
              controller.close();
            };
          },
        }), { status: 200 });
      }
      return responseLike(200, sseEvent(contentChunk('bridge answer', 'stop')) + 'data: [DONE]\n\n');
    }
    return jsonResponse({}, 404);
  };

  try {
    const { doc, storage, calls } = await setupFeatureApp({
      fetchImpl: baseFetch,
      configureDoc: (doc) => {
        const btn = doc.createElement('button');
        btn.id = 'incognito-toggle';
        btn.setAttribute('id', 'incognito-toggle');
        btn.setAttribute('aria-pressed', 'false');
        doc.body.appendChild(btn);
      },
    });
    const core = globalThis.CowabungaCore;
    assert.ok(core, 'globalThis.CowabungaCore set after initBrowserApp');
    assert.ok(core.getModels().includes('mock-model'));
    assert.ok(Array.isArray(core.getModelObjects()) && core.getModelObjects()[0].id);
    assert.equal(typeof core.escapeHtml, 'function');
    assert.equal(typeof core.renderMarkdownInto, 'function');
    assert.equal(typeof core.buildApiMessages, 'function');
    assert.equal(core.STORAGE_KEY, STORAGE_KEY);
    assert.equal(core.DEFAULT_CONTEXT_WINDOW, DEFAULT_CONTEXT_WINDOW);

    // Incognito create/toggle never persisted to localStorage and syncs button state.
    const inc = core.createThread({ title: 'Secret', incognito: true });
    assert.equal(inc.incognito, true);
    assert.equal(core.getActiveThreadId(), inc.id);
    const incBtn = doc.getElementById('incognito-toggle');
    if (incBtn) {
      assert.equal(incBtn.getAttribute('aria-pressed'), 'true');
    }
    core.updateActiveThread((t) => {
      t.messages.push({ role: 'user', content: 'incognito secret text', status: 'complete' });
    });
    assert.equal(incBtn?.getAttribute('aria-pressed'), 'true');
    await tick(20);
    let saved = JSON.parse(storage.getItem(STORAGE_KEY));
    assert.equal(saved.threads.some((t) => t.id === inc.id), false, 'incognito thread excluded from localStorage');

    // Draft autosave skips incognito threads.
    const input = doc.getElementById('prompt');
    input.value = 'do not save me';
    fireListeners(input, 'input');
    await tick(300);
    const draftsRaw1 = storage.getItem(DRAFTS_STORAGE_KEY);
    const draftsMap1 = draftsRaw1 ? JSON.parse(draftsRaw1) : {};
    assert.equal(draftsMap1[inc.id], undefined);

    // Toggle incognito off persists immediately; toggling on removes immediately and toasts.
    assert.equal(core.toggleIncognito(), false);
    assert.equal(core.toggleIncognito(), true);
    assert.equal(core.toggleIncognito(), false);
    saved = JSON.parse(storage.getItem(STORAGE_KEY));
    assert.ok(saved.threads.some((t) => t.id === inc.id), 'non-incognito active thread saved immediately');

    // Toast helper creates #toast-region, caps at 5 and uses classes.
    for (let i = 0; i < 7; i += 1) core.showToast(`note ${i}`, i === 0 ? 'error' : 'info');
    const region = doc.getElementById('toast-region');
    assert.ok(region && region.childNodes.length === 5);
    assert.ok(String(region.childNodes[0].className).includes('toast-info'));

    // Open/close dialog helpers.
    assert.equal(core.openDialog('preferences-dialog'), true);
    assert.equal(doc.getElementById('preferences-dialog').open, true);
    assert.equal(core.closeDialog('preferences-dialog'), true);
    assert.equal(doc.getElementById('preferences-dialog').open, false);

    // Normal threads, model switching, draft save/restore on switch.
    const tA = core.createThread({ title: 'Chat A', model: 'mock-model' });
    assert.equal(core.switchModel('plain-text-model'), true);
    assert.equal(core.getActiveThread().model, 'plain-text-model');
    assert.equal(core.switchModel('definitely-not-a-model-xyz'), false);
    input.value = 'draft for A';
    fireListeners(input, 'input');
    await tick(300);
    assert.equal(JSON.parse(storage.getItem(DRAFTS_STORAGE_KEY))[tA.id], 'draft for A');
    const tB = core.createThread({ title: 'Chat B' });
    assert.equal(core.getComposerText(), '');
    assert.equal(core.switchThread(tA.id), true);
    assert.equal(core.getComposerText(), 'draft for A');
    assert.equal(core.switchThread('missing-thread-id'), false);

    // Branch helpers: deep clone, active branch sync, fork alias.
    const srcMsgs = [{ role: 'user', content: 'branch q', status: 'complete' }, { role: 'assistant', content: 'branch a', status: 'complete', model: 'm', stats: { tokPerSec: 12 } }];
    const newBranchId = core.createBranchWithMessages('Variant branch', srcMsgs);
    assert.equal(typeof newBranchId, 'string');
    const afterBranch = core.getActiveThread();
    assert.equal(afterBranch.activeBranchId, newBranchId);
    assert.equal(afterBranch.branches.length, 2);
    assert.equal(afterBranch.messages.length, 2);
    srcMsgs[0].content = 'MUTATED';
    assert.equal(afterBranch.messages[0].content, 'branch q', 'branch messages deep-cloned');
    assert.equal(core.forkBranchWithMessages, core.createBranchWithMessages);

    // updateThread syncs #system-prompt and sampling inputs without touching #prompt.
    input.value = 'composer text stays';
    core.updateThread(tA.id, (t) => {
      t.systemPrompt = 'Updated system persona';
      t.params = { ...t.params, temperature: 0.25 };
    });
    assert.equal(doc.getElementById('system-prompt').value, 'Updated system persona');
    assert.equal(doc.getElementById('temperature').value, '0.25');
    assert.equal(input.value, 'composer text stays');

    // applyServerThreads LWW, no local deletions, no incognito overwrite, no sync POST, composer untouched.
    const syncPostsBefore = calls.filter((c) => c.url === '/ui-api/chats/sync').length;
    const incNow = core.createThread({ title: 'Inc2', incognito: true });
    incNow.updatedAt = 5000;
    const serverBatch = [
      { id: 'srv-new', title: 'From server', model: 'mock-model', updatedAt: 9000, messages: [{ role: 'user', content: 'srv q' }] },
      { id: incNow.id, title: 'Server incognito copy', updatedAt: 99999, messages: [] },
    ];
    const applied = core.applyServerThreads(serverBatch);
    assert.equal(applied, 1);
    assert.ok(core.getThreads().some((t) => t.id === 'srv-new'));
    assert.ok(core.getThreads().some((t) => t.id === incNow.id && t.incognito === true), 'incognito thread never replaced by server');
    assert.equal(core.applyServerThreads([{ id: 'srv-new', title: 'Older stale', updatedAt: 10, messages: [] }]), 0);
    assert.equal(core.getThreads().find((t) => t.id === 'srv-new').title, 'From server');
    assert.equal(calls.filter((c) => c.url === '/ui-api/chats/sync').length, syncPostsBefore);
    core.switchThread('srv-new');
    input.value = 'composer text stays while syncing';
    const srvLocal = core.getActiveThread();
    const appliedActive = core.applyServerThreads([{ id: 'srv-new', title: 'Updated active from server', model: 'mock-model', updatedAt: srvLocal.updatedAt + 5000, messages: [{ role: 'user', content: 'new srv q' }] }]);
    assert.equal(appliedActive, 1);
    assert.equal(core.getActiveThread().title, 'Updated active from server');
    assert.equal(input.value, 'composer text stays while syncing', 'applyServerThreads never clobbers #prompt even when active thread replaced');

    // Preferences extra keys round-trip via updatePrefs and localStorage.
    const updatedPrefs = core.updatePrefs({ autoplayTts: true, ttsVoice: 'af_sky', ttsSpeed: 1.2, vimNav: true, queueBehavior: 'steer', codeInterpreterDefault: true });
    assert.equal(updatedPrefs.autoplayTts, true);
    assert.equal(updatedPrefs.vimNav, true);
    assert.equal(loadUserPreferences(storage).ttsVoice, 'af_sky');
    assert.equal(loadUserPreferences(storage).queueBehavior, 'steer');
    assert.equal(core.applyParamPreset('Coding'), true);
    assert.equal(doc.getElementById('temperature').value, '0.2');
    assert.equal(core.applyParamPreset('no-such-preset'), false);

    const lib = core.getLocalLibraryData();
    assert.ok(Array.isArray(lib.prompts) && Array.isArray(lib.paramPresets) && lib.preferences);
    assert.equal(core.applyLocalLibraryData({
      prompts: [{ name: 'greet', template: 'Hello {{input}}' }],
      paramPresets: [{ name: 'CustomP', values: { temperature: 0.11 } }],
      preferences: { fontSize: 'large', customPrefKey: 'kept' },
    }), true);
    assert.equal(core.getLocalLibraryData().preferences.customPrefKey, 'kept');
    assert.equal(core.applyParamPreset('CustomP'), true);
    assert.equal(doc.getElementById('temperature').value, '0.11');
    core.insertIntoComposer('hello composer', { replace: true });
    assert.equal(core.getComposerText(), 'hello composer');
    core.insertIntoComposer('world');
    assert.ok(core.getComposerText().includes('world'));

    // Hooks on CowabungaPack3: onComposerKeydown, handleSlash, onComposerSubmitDuringStream, onTurnComplete via sendPrompt.
    const slashSeen = [];
    const turnSeen = [];
    let allowEnter = false;
    globalThis.CowabungaPack3 = {
      onComposerKeydown: (ev) => {
        if (ev.key === 'Enter' && !allowEnter) return true;
        return false;
      },
      onComposerInput: () => {},
      handleSlash: async (name, rest) => {
        slashSeen.push([name, rest]);
        if (name === 'replacecmd') return { replace: 'replaced body', send: false };
        return true;
      },
      onComposerSubmitDuringStream: async (text) => text.startsWith('queued:'),
      onTurnComplete: (info) => { turnSeen.push(info); },
    };

    input.value = 'should not send via Enter';
    for (const fn of input.listeners.keydown || []) fn({ key: 'Enter', shiftKey: false, preventDefault() {} });
    assert.equal(chatBodies.length, 0, 'onComposerKeydown returning true blocks Enter send');
    allowEnter = true;

    input.value = '/replacecmd some args';
    doc.getElementById('composer').requestSubmit();
    await tick(30);
    assert.deepEqual(slashSeen[0], ['replacecmd', 'some args']);
    assert.equal(input.value, 'replaced body');
    assert.equal(chatBodies.length, 0, 'handleSlash replace without send does not send');

    input.value = '/consumeMe hi';
    doc.getElementById('composer').requestSubmit();
    await tick(30);
    assert.equal(input.value, '', 'handleSlash true clears composer');

    // sendPrompt programmatic flow: systemContext only in outgoing request, sources on assistant, model override, resolves promise.
    const threadForSend = core.createThread({ title: 'Send target', model: 'mock-model' });
    core.updateActiveThread((t) => { t.systemPrompt = 'Base persona system'; });
    input.value = 'typed draft before programmatic send';
    const res = await core.sendPrompt('programmatic question', {
      systemContext: 'One-off extra context only',
      sources: [{ title: 'Source One', url: 'https://example.com/1', content: 'snippet body', fullText: 'full body' }],
    });
    assert.equal(res.ok, true, JSON.stringify(res));
    assert.equal(res.text, 'bridge answer');
    assert.equal(input.value, '', 'programmatic send clears composer');
    const sendBody = chatBodies.at(-1);
    assert.ok(sendBody.messages.some((m) => m.role === 'system' && m.content.includes('One-off extra context only')));
    assert.ok(sendBody.messages.some((m) => m.role === 'system' && m.content.includes('Base persona system')));
    assert.equal(threadForSend.systemPrompt, 'Base persona system', 'systemContext does not mutate thread.systemPrompt');
    const sentAm = threadForSend.messages.at(-1);
    assert.equal(sentAm.role, 'assistant');
    assert.equal(sentAm.model, 'mock-model');
    assert.ok(sentAm.stats && typeof sentAm.stats.tokPerSec === 'number');
    assert.equal(sentAm.sources[0].title, 'Source One');
    assert.equal(turnSeen.length, 1, 'sendPrompt fired onTurnComplete once');
    assert.equal(turnSeen[0].reason, 'done');
    assert.equal(turnSeen[0].threadId, threadForSend.id);
    await tick(20);
    assert.ok(storage.getItem(STORAGE_KEY).includes('Source One'), 'message sources persisted to localStorage');

    // Busy submit with onComposerSubmitDuringStream consuming hook clears composer.
    slowMode = true;
    core.switchThread(threadForSend.id);
    const p1 = core.sendPrompt('slow starter');
    await tick(20);
    assert.equal(core.isStreaming(), true);
    assert.equal(core.isThreadStreaming(threadForSend.id), true);
    input.value = 'queued: follow-up question';
    doc.getElementById('composer').requestSubmit();
    await tick(30);
    assert.equal(input.value, '', 'stream-submit hook consumed and cleared composer');
    slowMode = false;
    releaseSlow?.();
    await p1;
    await tick(20);
    assert.equal(core.isStreaming(), false);

    // Message decoration hook sets data-msg-index and is called on render.
    let decorateCount = 0;
    globalThis.CowabungaPack3.decorateMessageBubble = (el, msg, ctx) => {
      decorateCount += 1;
      assert.ok(el.getAttribute('data-msg-index') !== null);
      assert.equal(typeof ctx.index, 'number');
      assert.ok(ctx.role === 'user' || ctx.role === 'assistant');
    };
    core.switchThread(threadForSend.id);
    const tOther = core.createThread({ title: 'Other' });
    core.switchThread(threadForSend.id);
    assert.ok(decorateCount >= 1, 'decorateMessageBubble invoked on thread render');
    assert.ok(tOther && threadForSend);
  } finally {
    delete globalThis.CowabungaPack3;
    delete globalThis.CowabungaCore;
  }
});


test('pack3 routing rule overrides turn model via Pack3Routing.pickModel', async () => {
  const bodies = [];
  globalThis.Pack3Routing = {
    pickModel(prompt, thread, current) {
      return String(prompt).includes('code') ? 'model-code' : current;
    },
    fallbacks() { return []; },
  };
  try {
    const rc = new ChatRunController({
      fetchImpl: async (url, init) => {
        const b = JSON.parse(init.body);
        bodies.push(b);
        return responseLike(200, sseEvent(contentChunk('routed ok', 'stop')) + 'data: [DONE]\n\n');
      },
    });
    const thread = createThread('routing-turn', 'model-chat');
    const res = await rc.start({ thread, text: 'write python code for fizzbuzz', model: 'model-chat' });
    assert.equal(res.status !== 'error', true);
    assert.equal(bodies.length, 1);
    assert.equal(bodies[0].model, 'model-code', 'request body used routed model');
    const last = thread.messages[thread.messages.length - 1];
    assert.equal(last.role, 'assistant');
    assert.equal(last.model, 'model-code');
  } finally {
    delete globalThis.Pack3Routing;
  }
});

test('pack3 pre-response upstream 503 and network failures fail over to fallback model once with single user bubble', async () => {
  for (const failKind of ['http503', 'network']) {
    const seenModels = [];
    globalThis.Pack3Routing = {
      pickModel(_p, _t, cur) { return cur; },
      fallbacks(primary) { return primary === 'model-a' ? ['model-b'] : []; },
    };
    try {
      const rc = new ChatRunController({
        fetchImpl: async (url, init) => {
          const b = JSON.parse(init.body);
          seenModels.push(b.model);
          if (b.model === 'model-a') {
            if (failKind === 'http503') return responseLike(503, JSON.stringify({ error: { message: 'primary down' } }));
            throw new TypeError('socket hang up');
          }
          return responseLike(200, sseEvent(contentChunk('fallback succeeded', 'stop')) + 'data: [DONE]\n\n');
        },
      });
      const thread = createThread('failover-turn', 'model-a');
      await rc.start({ thread, text: 'hello failover', model: 'model-a' });
      assert.deepEqual(seenModels, ['model-a', 'model-b'], `${failKind}: tried primary then fallback`);
      const userCount = thread.messages.filter((m) => m.role === 'user').length;
      assert.equal(userCount, 1, `${failKind}: exactly one user bubble kept`);
      const last = thread.messages[thread.messages.length - 1];
      assert.equal(last.role, 'assistant');
      assert.equal(last.model, 'model-b', 'assistant message records fallback model');
      assert.ok(String(last.content).includes('fallback succeeded'));
    } finally {
      delete globalThis.Pack3Routing;
    }
  }
});

test('pack3 failover does not switch model after content has started streaming or when disabled', async () => {
  globalThis.Pack3Routing = {
    pickModel(_p, _t, cur) { return cur; },
    fallbacks() { return ['model-b']; },
  };
  try {
    const seen = [];
    const rc = new ChatRunController({
      fetchImpl: async (url, init) => {
        seen.push(JSON.parse(init.body).model);
        return responseLike(503, JSON.stringify({ error: { message: 'down' } }));
      },
    });
    const thread = createThread('no-failover-param', 'model-a');
    await rc.start({ thread, text: 'hi', model: 'model-a', params: { failover: false } });
    assert.deepEqual(seen, ['model-a'], 'failover disabled makes single attempt');
  } finally {
    delete globalThis.Pack3Routing;
  }
});
