import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { fileURLToPath } from 'node:url';
import { dirname, join } from 'node:path';

const here = dirname(fileURLToPath(import.meta.url));
const jsSource = readFileSync(join(here, '../src/security_ui.js'), 'utf8');
const moduleUrl = 'data:text/javascript;base64,' + Buffer.from(jsSource, 'utf8').toString('base64');
await import(moduleUrl);

const Pure = globalThis.SecurityUIPure;

test('exports pure helpers on globalThis.SecurityUIPure without DOM', () => {
  assert.ok(Pure, 'SecurityUIPure must be exported');
  for (const fn of [
    'b64urlToBytes',
    'bytesToB64url',
    'prepareCreationOptions',
    'prepareRequestOptions',
    'credentialToJSON',
    'normalizeList',
    'parseCommaList',
    'mergeKeyPolicyFromDom',
  ]) {
    assert.equal(typeof Pure[fn], 'function', `${fn} should be a function`);
  }
});

test('b64urlToBytes and bytesToB64url roundtrip and known vectors', () => {
  const vec = Buffer.from('hello world, WebAuthn!', 'utf8');
  const expectedB64 = vec.toString('base64url');
  const decoded = Pure.b64urlToBytes(expectedB64);
  assert.ok(decoded instanceof Uint8Array);
  assert.deepEqual(Buffer.from(decoded), vec);
  assert.equal(Pure.bytesToB64url(decoded), expectedB64);

  assert.deepEqual(Array.from(Pure.b64urlToBytes('AAEC')), [0, 1, 2]);
  assert.deepEqual(Array.from(Pure.b64urlToBytes('AAECAQ==')), [0, 1, 2, 1]);
  assert.equal(Pure.bytesToB64url(new Uint8Array([])), '');
  assert.deepEqual(Array.from(Pure.b64urlToBytes('')), []);
  const ab = new Uint8Array([1, 2, 3, 250, 255]).buffer;
  assert.equal(Pure.bytesToB64url(ab), 'AQID-v8');

  assert.throws(() => Pure.b64urlToBytes('abc$def'), /Invalid base64url/);
  assert.throws(() => Pure.b64urlToBytes('abc+def'), /Invalid base64url/);
  assert.throws(() => Pure.b64urlToBytes('a'), /Invalid base64url length/);
  assert.throws(() => Pure.b64urlToBytes(123), /Expected base64url string/);
});

test('prepareCreationOptions converts binary fields and preserves other fields', () => {
  const challengeB64 = 'AQIDBAUGBwgJCgsMDQ4PEA';
  const userIdB64 = Buffer.from(new Uint8Array(16).fill(7)).toString('base64url');
  const input = {
    challenge: challengeB64,
    rp: { id: 'localhost', name: 'CowabungaAI' },
    user: { id: userIdB64, name: 'alice', displayName: 'Alice' },
    pubKeyCredParams: [{ type: 'public-key', alg: -7 }],
    timeout: 300000,
    attestation: 'none',
    excludeCredentials: [
      { id: 'AAEC', type: 'public-key', transports: ['usb'] },
      { id: 'AwQFBg', type: 'public-key' },
    ],
  };
  const prepared = Pure.prepareCreationOptions(input);
  assert.ok(prepared.challenge instanceof Uint8Array);
  assert.deepEqual(Buffer.from(prepared.challenge), Buffer.from(challengeB64, 'base64url'));
  assert.ok(prepared.user.id instanceof Uint8Array);
  assert.equal(prepared.user.id.length, 16);
  assert.equal(prepared.user.name, 'alice');
  assert.equal(prepared.rp, input.rp);
  assert.equal(prepared.timeout, 300000);
  assert.equal(prepared.excludeCredentials.length, 2);
  assert.ok(prepared.excludeCredentials[0].id instanceof Uint8Array);
  assert.deepEqual(Array.from(prepared.excludeCredentials[0].id), [0, 1, 2]);
  assert.deepEqual(prepared.excludeCredentials[0].transports, ['usb']);
  assert.equal(typeof input.challenge, 'string', 'input must not be mutated');

  const noExclude = Pure.prepareCreationOptions({ challenge: 'AQID', user: { id: userIdB64 } });
  assert.equal(noExclude.excludeCredentials, undefined);
});

test('prepareRequestOptions converts challenge and optional allowCredentials', () => {
  const input = {
    challenge: 'AQID',
    rpId: 'localhost',
    timeout: 60000,
    allowCredentials: [{ id: 'BAUG', type: 'public-key' }],
  };
  const prepared = Pure.prepareRequestOptions(input);
  assert.deepEqual(Array.from(prepared.challenge), [1, 2, 3]);
  assert.deepEqual(Array.from(prepared.allowCredentials[0].id), [4, 5, 6]);
  assert.equal(prepared.rpId, 'localhost');
  assert.equal(typeof input.allowCredentials[0].id, 'string');

  const discoverable = Pure.prepareRequestOptions({ challenge: 'AQID', rpId: 'localhost' });
  assert.deepEqual(Array.from(discoverable.challenge), [1, 2, 3]);
  assert.equal(discoverable.allowCredentials, undefined);
});

test('credentialToJSON uses native toJSON when available and manual fallback otherwise', () => {
  const nativeObj = { id: 'abc', rawId: 'abc', type: 'public-key', custom: true };
  assert.deepEqual(Pure.credentialToJSON({ toJSON: () => nativeObj }), nativeObj);

  const creationCred = {
    id: 'cred-id',
    rawId: new Uint8Array([1, 2, 3]),
    type: '',
    getClientExtensionResults: () => ({ credProps: { rk: true } }),
    response: {
      clientDataJSON: new Uint8Array([9, 8, 7]).buffer,
      attestationObject: new Uint8Array([4, 5, 6]),
      getTransports: () => ['internal', 'hybrid'],
    },
  };
  const j1 = Pure.credentialToJSON(creationCred);
  assert.equal(j1.id, 'cred-id');
  assert.equal(j1.rawId, 'AQID');
  assert.equal(j1.type, 'public-key');
  assert.deepEqual(j1.clientExtensionResults, { credProps: { rk: true } });
  assert.equal(j1.response.clientDataJSON, 'CQgH');
  assert.equal(j1.response.attestationObject, 'BAUG');
  assert.deepEqual(j1.response.transports, ['internal', 'hybrid']);
  assert.equal(j1.response.authenticatorData, undefined);

  const assertionCred = {
    id: 'cred-id-2',
    rawId: new Uint8Array([1, 2]),
    type: 'public-key',
    response: {
      clientDataJSON: new Uint8Array([1]).buffer,
      authenticatorData: new Uint8Array([2, 3]),
      signature: new Uint8Array([4, 5, 6]),
      userHandle: null,
    },
  };
  const j2 = Pure.credentialToJSON(assertionCred);
  assert.equal(j2.type, 'public-key');
  assert.equal(j2.response.authenticatorData, 'AgM');
  assert.equal(j2.response.signature, 'BAUG');
  assert.equal(j2.response.userHandle, null);
  assert.deepEqual(j2.clientExtensionResults, {});

  assertionCred.response.userHandle = new Uint8Array([0xaa, 0xbb]);
  assert.equal(Pure.credentialToJSON(assertionCred).response.userHandle, 'qrs');
});

test('normalizeList and parseCommaList trim, deduplicate, validate, and cap', () => {
  assert.deepEqual(Pure.parseCommaList(' a, b ,a,,  c  '), ['a', 'b', 'c']);
  assert.deepEqual(Pure.parseCommaList(''), []);
  assert.deepEqual(Pure.parseCommaList(null), []);

  const scopes = Pure.normalizeList(
    [' models:read ', 'chat:write', 'models:read', 'not:allowed'],
    5,
    32,
    (s) => ['models:read', 'chat:write'].includes(s),
  );
  assert.deepEqual(scopes, ['models:read', 'chat:write']);

  const capped = Pure.normalizeList(['a', 'b', 'c', 'd'], 2, 10, null);
  assert.deepEqual(capped, ['a', 'b']);
  assert.deepEqual(Pure.normalizeList(['abcd'], 5, 3, null), []);
});

test('mergeKeyPolicyFromDom merges scopes, models, CIDRs, and workspace and validates scopes', () => {
  const merged = Pure.mergeKeyPolicyFromDom(
    { name: 'laptop-key' },
    {
      limitScopes: true,
      scopes: ['chat:write', 'models:read', 'chat:write'],
      allowedModels: ' model-a, model-b ',
      allowedCidrs: ['10.0.0.0/8', '192.168.1.1'],
      workspaceId: 'ws-core-1',
    },
  );
  assert.deepEqual(merged, {
    name: 'laptop-key',
    scopes: ['chat:write', 'models:read'],
    allowedModels: ['model-a', 'model-b'],
    allowedCidrs: ['10.0.0.0/8', '192.168.1.1'],
    workspaceId: 'ws-core-1',
  });

  const unrestricted = Pure.mergeKeyPolicyFromDom(
    { name: 'unrestricted' },
    { limitScopes: false, scopes: [], allowedModels: '', allowedCidrs: '', workspaceId: '' },
  );
  assert.deepEqual(unrestricted, { name: 'unrestricted' });

  const zeroScopes = Pure.mergeKeyPolicyFromDom(
    { name: 'x' },
    { limitScopes: true, scopes: [] },
  );
  assert.equal(typeof zeroScopes.__error, 'string');
  assert.ok(zeroScopes.__error.includes('at least one scope'));

  const onlyInvalidScopes = Pure.mergeKeyPolicyFromDom(
    { name: 'x' },
    { limitScopes: true, scopes: ['evil:scope'] },
  );
  assert.ok(onlyInvalidScopes.__error);
});
