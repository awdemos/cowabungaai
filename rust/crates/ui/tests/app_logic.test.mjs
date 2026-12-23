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
