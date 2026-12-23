import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const appJsSource = readFileSync(join(here, '../src/app.js'), 'utf8');
const appModuleUrl = 'data:text/javascript;base64,' + Buffer.from(appJsSource, 'utf8').toString('base64');
const { ChatRunController, createThread, createStreamState } = await import(appModuleUrl);
const Pure = globalThis.Pack6RunsPure;

const enc = new TextEncoder();

test('Pack6RunsPure parseSseBlock handles id, event, multi-line data, comments', () => {
  const block = ': ignored comment\nid: 12\nevent: run_meta\ndata: {"runId":\ndata: "abc"}\n';
  const parsed = Pure.parseSseBlock(block);
  assert.deepEqual({ ...parsed }, { id: '12', event: 'run_meta', data: '{"runId":\n"abc"}' });

  const plain = Pure.parseSseBlock('data: hello\ndata: world');
  assert.equal(plain.id, null);
  assert.equal(plain.event, null);
  assert.equal(plain.data, 'hello\nworld');

  assert.equal(Pure.parseSseBlock(': keep-alive\n\n'), null);
  assert.equal(Pure.parseSseBlock('event: ping\n'), null);
  assert.deepEqual({ ...Pure.parseSseBlock('id: 9\r\ndata: [DONE]') }, { id: '9', event: null, data: '[DONE]' });
});

test('Pack6RunsPure extractSseFrames and consumeRunSseChunk handle CRLF, partial splits, and comments', () => {
  const first = ': keep-alive\r\n\r\nid: 1\nevent: run_meta\ndata: {"runId":"run-abc-123"}\r\n\r\nid: 2\ndata: {"choices":[{"delta":{"content":"hi"}}]}\n\n';
  for (const width of [1, 2, 3, 7, 17, 64]) {
    const seen = [];
    let buf = '';
    for (let i = 0; i < first.length; i += width) {
      buf += first.slice(i, i + width);
      const r = Pure.extractSseFrames(buf);
      seen.push(...r.frames);
      buf = r.rest;
    }
    assert.equal(buf, '', `no remainder for width ${width}`);
    assert.equal(seen.length, 2, `2 frames for width ${width}`);
    assert.equal(seen[0].id, '1');
    assert.equal(seen[0].event, 'run_meta');
    assert.equal(seen[1].id, '2');
    assert.equal(seen[1].data.includes('"content":"hi"'), true);
  }

  // Trailing lone CR followed by LF split.
  const st = { buffer: 'id: 5\ndata: a\r' };
  assert.equal(Pure.consumeRunSseChunk(st, '\ndata: b\r\n\r').length, 0);
  const stF = Pure.consumeRunSseChunk(st, '\n');
  assert.equal(stF.length, 1);
  assert.equal(stF[0].data, 'a\nb');
  st.buffer = 'id: 6\ndata: x\r\n';
  const f2 = Pure.consumeRunSseChunk(st, '\r\n');
  assert.equal(f2.length, 1);
  assert.equal(f2[0].id, '6');
  assert.equal(st.buffer, '');

  // Single feed accumulate works and preserves incomplete tail.
  const st2 = { buffer: '' };
  const f1 = Pure.consumeRunSseChunk(st2, 'data: partial');
  assert.equal(f1.length, 0);
  const f3 = Pure.consumeRunSseChunk(st2, '\n\ndata: [DONE]\n\n');
  assert.equal(f3.length, 2);
  assert.equal(f3[0].data, 'partial');
  assert.equal(f3[1].data, '[DONE]');
});

test('Pack6RunsPure backoff and traceparent and resume URL helpers', () => {
  assert.deepEqual([0, 1, 2, 3, 4, 10].map((a) => Pure.nextRunReconnectDelay(a)), [500, 1000, 2000, 4000, 4000, 4000]);
  const tp1 = Pure.makeTraceparent();
  const tp2 = Pure.makeTraceparent();
  const re = /^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/;
  assert.match(tp1, re);
  assert.match(tp2, re);
  assert.notEqual(tp1, tp2);
  const parts = tp1.split('-');
  assert.notEqual(parts[1], '0'.repeat(32));
  assert.notEqual(parts[2], '0'.repeat(16));

  assert.equal(Pure.buildRunResumeUrl('run-abc-123', 42), '/ui-api/runs/run-abc-123/stream?after=42');
  assert.equal(Pure.isValidServerRunId('run-abc_123'), true);
  assert.equal(Pure.isValidServerRunId('short'), false);
  assert.equal(Pure.isValidServerRunId('bad id with spaces'), false);
});

test('consumeRunSseReader streams deltas, skips meta via onFrame, stops at DONE', async () => {
  const chunks = [
    'id: 1\nevent: run_meta\ndata: {"runId":"run-x"}\n\n',
    ': keep-alive\n\nid: 2\ndata: {"choices":[{"delta":{"content":"A"}}]}\n\n',
    'id: 3\ndata: {"choices":[{"delta":{"content":"B"}}]}\n\ndata: [DONE]\n\ndata: {"choices":[{"delta":{"content":"EXTRA"}}]}\n\n',
  ];
  let i = 0;
  const reader = {
    async read() {
      if (i >= chunks.length) return { done: true, value: undefined };
      return { done: false, value: enc.encode(chunks[i++]) };
    },
    async cancel() {},
  };
  const state = createStreamState();
  const seenIds = [];
  await Pure.consumeRunSseReader(reader, state, {
    onFrame: (f) => {
      seenIds.push(f.id);
      return f.event !== 'run_meta';
    },
  });
  assert.equal(state.content, 'AB');
  assert.equal(state.sawDone, true);
  assert.equal(seenIds.includes('3'), true);
});

function sseBodyResponse(text) {
  return new Response(text, { status: 200, headers: { 'content-type': 'text/event-stream' } });
}

test('ChatRunController resumes dropped run stream from lastSeq without duplicating user bubble', async () => {
  const calls = [];
  let chatPosts = 0;
  const fetchImpl = async (url, opts = {}) => {
    calls.push({ url: String(url), opts });
    if (String(url) === '/ui-api/chat') {
      chatPosts += 1;
      const first = 'id: 1\nevent: run_meta\ndata: {"runId":"run-client-resume-1"}\n\nid: 2\ndata: {"choices":[{"delta":{"content":"Hello "},"finish_reason":null}]}\n\n';
      let step = 0;
      const stream = new ReadableStream({
        pull(controller) {
          if (step === 0) {
            step += 1;
            controller.enqueue(enc.encode(first));
          } else {
            controller.error(new TypeError('network connection lost'));
          }
        },
      });
      return new Response(stream, { status: 200, headers: { 'content-type': 'text/event-stream' } });
    }
    if (String(url).startsWith('/ui-api/runs/run-client-resume-1/stream')) {
      return sseBodyResponse('id: 3\ndata: {"choices":[{"delta":{"content":"world"},"finish_reason":"stop"}]}\n\nid: 4\ndata: [DONE]\n\n');
    }
    throw new Error(`unexpected url ${url}`);
  };

  const rc = new ChatRunController({ fetchImpl });
  const thread = createThread('th-resume', 'm1');
  const out = await rc.start({ thread, text: 'say hello world', model: 'm1' });
  assert.equal(out.kind, 'complete', JSON.stringify(out));
  assert.equal(chatPosts, 1, 'original prompt not re-posted');
  const resumeCall = calls.find((c) => c.url.startsWith('/ui-api/runs/run-client-resume-1/stream'));
  assert.ok(resumeCall, 'resume endpoint called');
  assert.ok(resumeCall.url.includes('after=2'), `resume from after=2: ${resumeCall.url}`);
  assert.equal(thread.messages.filter((m) => m.role === 'user').length, 1);
  assert.equal(thread.messages.filter((m) => m.role === 'assistant').length, 1);
  assert.equal(thread.messages.at(-1).content, 'Hello world');
  assert.equal(thread.activeRunId, null);
});

test('ChatRunController attaches runId and traceparent for normal threads and keeps incognito non-run', async () => {
  const bodies = [];
  const headersSeen = [];
  const fetchImpl = async (_url, opts) => {
    bodies.push(JSON.parse(opts.body));
    headersSeen.push(opts.headers);
    return sseBodyResponse('data: {"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}\n\ndata: [DONE]\n\n');
  };
  const rc = new ChatRunController({ fetchImpl });

  const normal = createThread('normal-t', 'm1');
  const o1 = await rc.start({ thread: normal, text: 'hi', model: 'm1' });
  assert.equal(o1.kind, 'complete');
  assert.ok(typeof bodies[0].runId === 'string' && Pure.isValidServerRunId(bodies[0].runId));
  assert.match(headersSeen[0].traceparent, /^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);

  const incog = createThread('incog-t', 'm1');
  incog.incognito = true;
  const o2 = await rc.start({ thread: incog, text: 'secret', model: 'm1' });
  assert.equal(o2.kind, 'complete');
  assert.equal('runId' in bodies[1], false, 'incognito never persists server-side runs');
  assert.match(headersSeen[1].traceparent, /^00-[0-9a-f]{32}-[0-9a-f]{16}-01$/);
});

test('ChatRunController Stop button cancels server run before aborting reader', async () => {
  const cancels = [];
  let signalRef = null;
  const runMetaChunk = 'id: 1\nevent: run_meta\ndata: {"runId":"run-stop-server-1"}\n\n';
  const fetchImpl = async (url, opts = {}) => {
    if (String(url).endsWith('/cancel')) {
      cancels.push({ url: String(url), method: opts.method });
      return new Response('{"status":"cancelled"}', { status: 200 });
    }
    signalRef = opts.signal;
    let step = 0;
    const reader = {
      read() {
        if (step === 0) {
          step += 1;
          return Promise.resolve({ done: false, value: enc.encode(runMetaChunk) });
        }
        return new Promise((_, reject) => {
          opts.signal?.addEventListener('abort', () => {
            const err = new Error('aborted');
            err.name = 'AbortError';
            reject(err);
          }, { once: true });
        });
      },
      async cancel() {},
    };
    return { ok: true, status: 200, headers: { get: () => null }, body: { getReader: () => reader } };
  };

  const rc = new ChatRunController({ fetchImpl });
  const thread = createThread('stop-t', 'm1');
  const pending = rc.start({ thread, text: 'long output', model: 'm1' });
  await new Promise((r) => setTimeout(r, 40));
  assert.equal(signalRef.aborted, false);
  assert.equal(rc.stopActive(), true);
  const out = await pending;
  assert.equal(out.kind === 'stopped' || out.kind === 'stopped-empty', true, JSON.stringify(out));
  assert.equal(cancels.length, 1, 'server cancel called once');
  assert.equal(cancels[0].method, 'POST');
  assert.equal(cancels[0].url, '/ui-api/runs/run-stop-server-1/cancel');
});
