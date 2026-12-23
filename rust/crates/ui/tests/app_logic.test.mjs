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
  assert.ok(inline.some((t) => t.type === 'strong' && t.text === 'bold'));
  assert.ok(inline.some((t) => t.type === 'code' && t.text === 'code'));
  const links = inline.filter((t) => t.type === 'link');
  assert.equal(links.length, 1);
  assert.equal(links[0].href, 'https://example.com/');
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
  const allow = new Set(['DIV', 'SPAN', 'BUTTON', 'PRE', 'CODE', 'H1', 'H2', 'H3', 'H4', 'H5', 'H6', 'UL', 'OL', 'LI', 'STRONG', 'EM', 'A', 'P', 'TABLE', 'THEAD', 'TBODY', 'TR', 'TH', 'TD']);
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
