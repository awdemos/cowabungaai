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
assert.doesNotMatch(adminSrc, /^\s*(?:import|export)\s/m);
await import('data:text/javascript;base64,' + Buffer.from(adminSrc).toString('base64'));
const AP = globalThis.Pack3AdminPure;

test('pack3_admin.js loads with zero DOM globals and exposes existing plus new pure helpers', () => {
  assert.equal(typeof globalThis.document, 'undefined');
  assert.ok(AP);
  for (const name of [
    'parseArgsString', 'parseEnvLines', 'parseHeadersObject', 'buildPaletteItems',
    'formatEvalSuiteText', 'parseEvalItems', 'compareEvalRuns', 'esc',
    'evalGateVerdict', 'formatCostUsd', 'formatMs', 'circuitBadgeClass', 'summarizeObservability',
  ]) {
    assert.equal(typeof AP[name], 'function', name + ' must be a function');
  }
  assert.ok(Array.isArray(AP.KOKORO_VOICES));
  assert.ok(L);
});

test('evalGateVerdict handles pass thresholds, fractions, and empty results', () => {
  const passExact = AP.evalGateVerdict({ passRate: 80, avgScore: 0.7 }, { minPassRate: 0.8 });
  assert.equal(passExact.pass, true);
  assert.equal(passExact.passRate, 0.8);
  assert.equal(passExact.regressions, 0);
  assert.deepEqual(passExact.reasons, []);

  const failBelow = AP.evalGateVerdict({ passRate: 72, avgScore: 0.5 }, { minPassRate: 0.8 });
  assert.equal(failBelow.pass, false);
  assert.equal(failBelow.passRate, 0.72);
  assert.match(failBelow.reasons[0], /Pass rate 72\.0% below minimum 80\.0%/);

  const frac = AP.evalGateVerdict({ passRateFraction: 0.9 }, { minPassRate: 0.85 });
  assert.equal(frac.pass, true);

  const emptyWithRate = AP.evalGateVerdict({ passRate: 0, results: [] }, { minPassRate: 0 });
  assert.equal(Number.isNaN(emptyWithRate.passRate), false);
  assert.equal(emptyWithRate.pass, true);

  const fallbackPassed = AP.evalGateVerdict(
    { results: [{ prompt: 'a', score: 0.6 }, { prompt: 'b', score: 0.59 }, { prompt: 'c', score: 0.9 }] },
    { minPassRate: 0.6 },
  );
  assert.equal(fallbackPassed.passRate, 0.6667);
  assert.equal(fallbackPassed.pass, true);

  const keywordScored = AP.evalGateVerdict(
    { results: [{ prompt: 'k', score: 0.667, passed: true }] },
    { minPassRate: 0.8 },
  );
  assert.equal(keywordScored.pass, true);
});

test('evalGateVerdict counts pass-to-fail baseline regressions by prompt', () => {
  const baseline = {
    results: [
      { prompt: 'p1', passed: true, score: 0.9 },
      { prompt: 'p2', passed: true, score: 0.8 },
      { prompt: 'p3', passed: false, score: 0.2 },
    ],
  };
  const current = {
    passRate: 50,
    results: [
      { prompt: 'p1', passed: false, score: 0.2 },
      { prompt: 'p2', score: 0.4 },
      { prompt: 'p3', passed: true, score: 0.95 },
    ],
  };
  const strict = AP.evalGateVerdict(current, { minPassRate: 0.4, maxRegressions: 0, baseline });
  assert.equal(strict.regressions, 2);
  assert.equal(strict.pass, false);
  assert.ok(strict.reasons.some((r) => r.includes('2 regressions above allowed maximum 0')));

  const allowed = AP.evalGateVerdict(current, { minPassRate: 0.5, maxRegressions: 2, baseline });
  assert.equal(allowed.pass, true);
  assert.equal(allowed.regressions, 2);

  const noBaseline = AP.evalGateVerdict(current, { minPassRate: 0.5 });
  assert.equal(noBaseline.regressions, 0);
});

test('formatCostUsd, formatMs, circuitBadgeClass formatting rules', () => {
  assert.equal(AP.formatCostUsd(null), '-');
  assert.equal(AP.formatCostUsd(undefined), '-');
  assert.equal(AP.formatCostUsd(0), '$0.0000');
  assert.equal(AP.formatCostUsd(0.0012), '$0.0012');
  assert.equal(AP.formatCostUsd(1.23456), '$1.2346');

  assert.equal(AP.formatMs(null), '-');
  assert.equal(AP.formatMs(undefined), '-');
  assert.equal(AP.formatMs(0), '0');
  assert.equal(AP.formatMs(12.34), '12.3');
  assert.equal(AP.formatMs(100), '100');

  assert.match(AP.circuitBadgeClass('open'), /circuit-open/);
  assert.match(AP.circuitBadgeClass('closed'), /circuit-closed/);
  assert.equal(AP.circuitBadgeClass('half_open'), 'circuit-badge circuit-half-open');
  assert.equal(AP.circuitBadgeClass('half-open'), 'circuit-badge circuit-half-open');
  assert.equal(AP.circuitBadgeClass('weird'), 'circuit-badge circuit-unknown');
});

test('summarizeObservability normalizes defaults and routing models', () => {
  const s = AP.summarizeObservability({
    summary: { requests: 3, totalCostUsd: 0.01 },
    byModel: [{ model: 'm' }],
    byKey: null,
    recentRequests: [{ traceId: 'abc' }],
    routing: { models: { m: { circuit: 'half_open', queueActive: 1 } } },
    activeRuns: 2,
    otlpEnabled: true,
  });
  assert.equal(s.summary.requests, 3);
  assert.equal(s.summary.avgTtftMs, null);
  assert.equal(s.byModel.length, 1);
  assert.deepEqual(s.byKey, []);
  assert.equal(s.routingModels.m.circuit, 'half_open');
  assert.equal(s.activeRuns, 2);
  assert.equal(s.otlpEnabled, true);

  const empty = AP.summarizeObservability(null);
  assert.equal(empty.summary.requests, 0);
  assert.deepEqual(empty.routingModels, {});
});

test('pack4_observability.css contains scoped classes and no forbidden characters', async () => {
  const css = await readFile(path.join(srcDir, 'pack4_observability.css'), 'utf8');
  for (const needle of ['.obs-kpi-grid', '.circuit-badge', '.circuit-half-open', '.eval-gate-pass', '.eval-gate-fail', '.link-btn']) {
    assert.ok(css.includes(needle), 'css missing ' + needle);
  }
  assert.ok(!/[\u2014\u2018\u2019\u201c\u201d]/.test(css));
});
