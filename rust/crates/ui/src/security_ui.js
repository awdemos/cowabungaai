(function () {
  'use strict';

  var VALID_SCOPES = ['models:read', 'chat:write', 'tools:execute', 'keys:manage', 'admin:read'];
  var B64_CHARS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  var B64_LOOKUP = (function () {
    var map = Object.create(null);
    for (var i = 0; i < B64_CHARS.length; i += 1) map[B64_CHARS.charAt(i)] = i;
    return map;
  })();

  function b64urlToBytes(s) {
    if (typeof s !== 'string') throw new Error('Expected base64url string');
    if (!/^[A-Za-z0-9_-]*={0,2}$/.test(s)) throw new Error('Invalid base64url characters');
    var unpadded = s.replace(/=+$/, '');
    if (unpadded.length % 4 === 1) throw new Error('Invalid base64url length');
    var b64 = unpadded.replace(/-/g, '+').replace(/_/g, '/');
    while (b64.length % 4 !== 0) b64 += '=';
    var outLen = (b64.length / 4) * 3 - (b64.endsWith('==') ? 2 : b64.endsWith('=') ? 1 : 0);
    var out = new Uint8Array(outLen);
    var o = 0;
    for (var i = 0; i < b64.length; i += 4) {
      var c0 = B64_LOOKUP[b64.charAt(i)] || 0;
      var c1 = B64_LOOKUP[b64.charAt(i + 1)] || 0;
      var c2 = b64.charAt(i + 2) === '=' ? 0 : (B64_LOOKUP[b64.charAt(i + 2)] || 0);
      var c3 = b64.charAt(i + 3) === '=' ? 0 : (B64_LOOKUP[b64.charAt(i + 3)] || 0);
      var triple = (c0 << 18) | (c1 << 12) | (c2 << 6) | c3;
      if (o < outLen) out[o++] = (triple >> 16) & 255;
      if (o < outLen) out[o++] = (triple >> 8) & 255;
      if (o < outLen) out[o++] = triple & 255;
    }
    return out;
  }

  function bytesToB64url(buf) {
    var bytes;
    if (buf instanceof Uint8Array) {
      bytes = buf;
    } else if (typeof ArrayBuffer !== 'undefined' && buf instanceof ArrayBuffer) {
      bytes = new Uint8Array(buf);
    } else if (buf && ArrayBuffer.isView(buf)) {
      bytes = new Uint8Array(buf.buffer, buf.byteOffset, buf.byteLength);
    } else {
      throw new Error('Expected ArrayBuffer or Uint8Array');
    }
    var parts = [];
    for (var i = 0; i < bytes.length; i += 3) {
      var b0 = bytes[i];
      var b1 = i + 1 < bytes.length ? bytes[i + 1] : 0;
      var b2 = i + 2 < bytes.length ? bytes[i + 2] : 0;
      var triple = (b0 << 16) | (b1 << 8) | b2;
      var chunk = B64_CHARS.charAt((triple >> 18) & 63) + B64_CHARS.charAt((triple >> 12) & 63);
      if (i + 1 < bytes.length) chunk += B64_CHARS.charAt((triple >> 6) & 63);
      if (i + 2 < bytes.length) chunk += B64_CHARS.charAt(triple & 63);
      parts.push(chunk);
    }
    return parts.join('').replace(/\+/g, '-').replace(/\//g, '_');
  }

  function prepareCreationOptions(publicKeyObj) {
    var pk = publicKeyObj || {};
    var copy = {};
    for (var k in pk) {
      if (Object.prototype.hasOwnProperty.call(pk, k)) copy[k] = pk[k];
    }
    copy.challenge = b64urlToBytes(pk.challenge);
    copy.user = {};
    if (pk.user && typeof pk.user === 'object') {
      for (var uk in pk.user) {
        if (Object.prototype.hasOwnProperty.call(pk.user, uk)) copy.user[uk] = pk.user[uk];
      }
    }
    copy.user.id = b64urlToBytes(pk.user && pk.user.id);
    if (Array.isArray(pk.excludeCredentials)) {
      copy.excludeCredentials = pk.excludeCredentials.map(function (c) {
        var item = {};
        for (var ck in c) {
          if (Object.prototype.hasOwnProperty.call(c, ck)) item[ck] = c[ck];
        }
        item.id = b64urlToBytes(c.id);
        return item;
      });
    }
    return copy;
  }

  function prepareRequestOptions(publicKeyObj) {
    var pk = publicKeyObj || {};
    var copy = {};
    for (var k in pk) {
      if (Object.prototype.hasOwnProperty.call(pk, k)) copy[k] = pk[k];
    }
    copy.challenge = b64urlToBytes(pk.challenge);
    if (Array.isArray(pk.allowCredentials)) {
      copy.allowCredentials = pk.allowCredentials.map(function (c) {
        var item = {};
        for (var ck in c) {
          if (Object.prototype.hasOwnProperty.call(c, ck)) item[ck] = c[ck];
        }
        item.id = b64urlToBytes(c.id);
        return item;
      });
    }
    return copy;
  }

  function credentialToJSON(cred) {
    if (!cred) throw new Error('Missing credential');
    if (typeof cred.toJSON === 'function') {
      return cred.toJSON();
    }
    var response = cred.response || {};
    var ext = typeof cred.getClientExtensionResults === 'function'
      ? cred.getClientExtensionResults()
      : {};
    var out = {
      id: cred.id,
      rawId: bytesToB64url(cred.rawId),
      type: cred.type || 'public-key',
      clientExtensionResults: ext
    };
    if (cred.authenticatorAttachment !== undefined) {
      out.authenticatorAttachment = cred.authenticatorAttachment;
    }
    var r = {
      clientDataJSON: bytesToB64url(response.clientDataJSON)
    };
    if (response.attestationObject !== undefined) {
      r.attestationObject = bytesToB64url(response.attestationObject);
      if (typeof response.getTransports === 'function') {
        r.transports = response.getTransports();
      }
    }
    if (response.authenticatorData !== undefined) {
      r.authenticatorData = bytesToB64url(response.authenticatorData);
    }
    if (response.signature !== undefined) {
      r.signature = bytesToB64url(response.signature);
    }
    if (response.userHandle !== undefined) {
      r.userHandle = response.userHandle === null ? null : bytesToB64url(response.userHandle);
    } else if (response.authenticatorData !== undefined) {
      r.userHandle = null;
    }
    out.response = r;
    return out;
  }

  function normalizeList(raw, maxItems, maxItemLen, regexTest) {
    var source;
    if (Array.isArray(raw)) {
      source = raw;
    } else if (typeof raw === 'string') {
      source = raw.split(',');
    } else {
      return [];
    }
    var max = typeof maxItems === 'number' && maxItems > 0 ? maxItems : source.length;
    var maxLen = typeof maxItemLen === 'number' && maxItemLen > 0 ? maxItemLen : 0;
    var out = [];
    var seen = Object.create(null);
    for (var i = 0; i < source.length && out.length < max; i += 1) {
      var item = source[i];
      if (typeof item !== 'string') continue;
      var t = item.trim();
      if (!t) continue;
      if (maxLen > 0 && t.length > maxLen) continue;
      if (regexTest instanceof RegExp) {
        regexTest.lastIndex = 0;
        if (!regexTest.test(t)) continue;
      } else if (typeof regexTest === 'function' && !regexTest(t)) {
        continue;
      }
      if (seen[t]) continue;
      seen[t] = true;
      out.push(t);
    }
    return out;
  }

  function parseCommaList(text) {
    if (typeof text !== 'string') return [];
    return normalizeList(text, 0, 0, null);
  }

  function mergeKeyPolicyFromDom(bodyObj, policyValues) {
    var out = {};
    var body = bodyObj && typeof bodyObj === 'object' ? bodyObj : {};
    for (var k in body) {
      if (Object.prototype.hasOwnProperty.call(body, k)) out[k] = body[k];
    }
    var pv = policyValues || {};
    if (pv.limitScopes) {
      var chosen = normalizeList(pv.scopes, VALID_SCOPES.length, 32, function (s) {
        return VALID_SCOPES.indexOf(s) !== -1;
      });
      if (chosen.length === 0) {
        return { __error: 'Select at least one scope or uncheck Restrict permissions.' };
      }
      out.scopes = chosen;
    }
    var models = normalizeList(pv.allowedModels, 32, 200, null);
    if (models.length > 0) out.allowedModels = models;
    var cidrs = normalizeList(pv.allowedCidrs, 32, 128, null);
    if (cidrs.length > 0) out.allowedCidrs = cidrs;
    if (typeof pv.workspaceId === 'string' && pv.workspaceId.trim() !== '') {
      out.workspaceId = pv.workspaceId.trim();
    }
    return out;
  }

  globalThis.SecurityUIPure = {
    b64urlToBytes: b64urlToBytes,
    bytesToB64url: bytesToB64url,
    prepareCreationOptions: prepareCreationOptions,
    prepareRequestOptions: prepareRequestOptions,
    credentialToJSON: credentialToJSON,
    normalizeList: normalizeList,
    parseCommaList: parseCommaList,
    mergeKeyPolicyFromDom: mergeKeyPolicyFromDom
  };

  if (typeof window === 'undefined' || typeof document === 'undefined') {
    return;
  }

  function postJSON(url, payload) {
    return fetch(url, {
      method: 'POST',
      credentials: 'same-origin',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify(payload || {})
    }).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (data) {
        return { ok: r.ok, status: r.status, data: data };
      });
    });
  }

  function getJSON(url) {
    return fetch(url, { credentials: 'same-origin' }).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (data) {
        return { ok: r.ok, status: r.status, data: data };
      });
    });
  }

  function delJSON(url) {
    return fetch(url, { method: 'DELETE', credentials: 'same-origin' }).then(function (r) {
      return r.json().catch(function () { return {}; }).then(function (data) {
        return { ok: r.ok, status: r.status, data: data };
      });
    });
  }

  function errMsg(data, fallback) {
    if (data && typeof data.error === 'string' && data.error) return data.error;
    if (data && data.error && typeof data.error.message === 'string') return data.error.message;
    if (data && typeof data.message === 'string' && data.message) return data.message;
    return fallback;
  }

  function el(tag, attrs, text) {
    var node = document.createElement(tag);
    if (attrs) {
      Object.keys(attrs).forEach(function (k) {
        if (k === 'class') node.className = attrs[k];
        else node.setAttribute(k, attrs[k]);
      });
    }
    if (text !== undefined) node.textContent = text;
    return node;
  }

  function canUseWebAuthn() {
    return Boolean(window.isSecureContext) && typeof window.PublicKeyCredential !== 'undefined';
  }

  function initLoginButton() {
    var btn = document.getElementById('passkey-login-btn');
    if (!btn || btn.getAttribute('data-wired') === '1') return;
    btn.setAttribute('data-wired', '1');
    var statusEl = document.getElementById('passkey-login-status');
    function setStatus(msg) {
      if (statusEl) statusEl.textContent = msg || '';
    }
    if (!canUseWebAuthn()) {
      btn.disabled = true;
      setStatus('Passkeys require HTTPS or localhost');
      return;
    }
    btn.addEventListener('click', function () {
      if (btn.disabled) return;
      btn.disabled = true;
      setStatus('Waiting for your passkey...');
      postJSON('/login/passkey/auth/start', {}).then(function (start) {
        if (!start.ok) throw new Error(errMsg(start.data, 'Passkey sign-in could not start'));
        var pk = start.data.options && (start.data.options.publicKey || start.data.options);
        return navigator.credentials.get({ publicKey: prepareRequestOptions(pk) }).then(function (cred) {
          if (!cred) throw new Error('Passkey prompt was cancelled');
          return postJSON('/login/passkey/auth/finish', {
            flowId: start.data.flowId,
            credential: credentialToJSON(cred)
          });
        });
      }).then(function (finish) {
        if (finish.ok) {
          setStatus('Signed in. Redirecting...');
          window.location.assign('/');
          return;
        }
        throw new Error(errMsg(finish.data, 'Passkey sign-in failed'));
      }).catch(function (err) {
        setStatus(err && err.message ? err.message : 'Passkey sign-in failed');
        btn.disabled = false;
      });
    });
  }

  function setupKeyPolicyBox() {
    var form = document.getElementById('create-key-form');
    if (!form || document.getElementById('key-policy-box')) return;
    var box = el('details', { id: 'key-policy-box', class: 'key-policy-box' });
    var summary = el('summary', null, 'Scopes, model & network limits (optional)');
    box.appendChild(summary);
    var inner = el('div', { class: 'key-policy-grid' });
    var limitLabel = el('label', { class: 'key-policy-check' });
    var limitCb = el('input', { type: 'checkbox', id: 'key-limit-scopes' });
    limitLabel.appendChild(limitCb);
    limitLabel.appendChild(document.createTextNode(' Restrict permissions'));
    inner.appendChild(limitLabel);

    var scopesWrap = el('div', { class: 'key-scopes-list' });
    VALID_SCOPES.forEach(function (scope) {
      var lbl = el('label', { class: 'key-scope-item' });
      var attrs = {
        type: 'checkbox',
        class: 'key-scope-cb',
        'data-scope': scope
      };
      if (scope === 'models:read' || scope === 'chat:write') attrs.checked = 'checked';
      var cb = el('input', attrs);
      if (scope === 'models:read' || scope === 'chat:write') cb.checked = true;
      lbl.appendChild(cb);
      lbl.appendChild(document.createTextNode(' ' + scope));
      scopesWrap.appendChild(lbl);
    });
    inner.appendChild(scopesWrap);

    inner.appendChild(el('input', {
      id: 'key-allowed-models-input',
      type: 'text',
      placeholder: 'Allowed models (comma separated, blank = all)'
    }));
    inner.appendChild(el('input', {
      id: 'key-allowed-cidrs-input',
      type: 'text',
      placeholder: 'Allowed IPs/CIDRs (comma separated, blank = any)'
    }));
    var wsSelect = el('select', { id: 'key-workspace-select' });
    var personalOpt = el('option', { value: '' }, 'Personal (my account)');
    wsSelect.appendChild(personalOpt);
    inner.appendChild(wsSelect);
    box.appendChild(inner);
    form.insertAdjacentElement('afterend', box);

    function populateWorkspaces() {
      getJSON('/ui-api/workspaces').then(function (res) {
        if (!res.ok || !res.data || !Array.isArray(res.data.workspaces)) return;
        var current = wsSelect.value;
        while (wsSelect.children.length > 1) wsSelect.removeChild(wsSelect.lastChild);
        res.data.workspaces.forEach(function (w) {
          if (!w || !w.id) return;
          wsSelect.appendChild(el('option', { value: String(w.id) }, String(w.name || w.id)));
        });
        wsSelect.value = current;
      }).catch(function () {});
    }
    box.addEventListener('toggle', function () {
      if (box.open) populateWorkspaces();
    });
    var keysBtn = document.getElementById('api-keys-btn');
    if (keysBtn) keysBtn.addEventListener('click', populateWorkspaces);
  }

  function wrapFetchOnce() {
    if (window.__cbSecurityFetchWrapped) return;
    window.__cbSecurityFetchWrapped = true;
    var originalFetch = window.fetch.bind(window);
    window.fetch = function (input, init) {
      var urlStr = typeof input === 'string' ? input : (input && input.url) || '';
      var method = String((init && init.method) || (input && input.method) || 'GET').toUpperCase();
      if (method === 'POST' && urlStr.split('?')[0].endsWith('/ui-api/keys')) {
        var box = document.getElementById('key-policy-box');
        if (box) {
          var bodyObj = {};
          try {
            bodyObj = init && init.body ? JSON.parse(init.body) : {};
          } catch (_e) {
            bodyObj = {};
          }
          var checkedScopes = [];
          var cbs = box.querySelectorAll('.key-scope-cb');
          for (var i = 0; i < cbs.length; i += 1) {
            if (cbs[i].checked) checkedScopes.push(cbs[i].getAttribute('data-scope'));
          }
          var limitCb = document.getElementById('key-limit-scopes');
          var modelsEl = document.getElementById('key-allowed-models-input');
          var cidrsEl = document.getElementById('key-allowed-cidrs-input');
          var wsSel = document.getElementById('key-workspace-select');
          var merged = mergeKeyPolicyFromDom(bodyObj, {
            limitScopes: Boolean(limitCb && limitCb.checked),
            scopes: checkedScopes,
            allowedModels: modelsEl ? modelsEl.value : '',
            allowedCidrs: cidrsEl ? cidrsEl.value : '',
            workspaceId: wsSel ? wsSel.value : ''
          });
          if (merged.__error) {
            return Promise.resolve(new Response(JSON.stringify({
              error: { message: merged.__error },
              message: merged.__error
            }), { status: 400, headers: { 'Content-Type': 'application/json' } }));
          }
          var nextInit = {};
          if (init) {
            for (var k in init) {
              if (Object.prototype.hasOwnProperty.call(init, k)) nextInit[k] = init[k];
            }
          }
          nextInit.body = JSON.stringify(merged);
          return originalFetch(input, nextInit);
        }
      }
      return originalFetch.apply(this, arguments);
    };
  }

  function setupSecurityDialog() {
    if (document.getElementById('passkeys-teams-btn')) return;
    var tools = document.querySelector('.sidebar-tools') || document.getElementById('sidebar');
    if (!tools && !document.getElementById('api-keys-btn')) return;
    var openBtn = el('button', {
      id: 'passkeys-teams-btn',
      type: 'button',
      class: 'secondary-btn'
    }, 'Passkeys & teams');
    if (tools) tools.appendChild(openBtn);
    else return;

    var dialog = el('dialog', {
      id: 'passkeys-teams-dialog',
      class: 'modal-card passkeys-teams-dialog'
    });
    var head = el('div', { class: 'modal-head' });
    head.appendChild(el('h2', null, 'Passkeys & teams'));
    var closeBtn = el('button', { type: 'button', class: 'icon-btn', 'aria-label': 'Close' }, 'x');
    head.appendChild(closeBtn);

    var body = el('div', { class: 'modal-body security-dialog-body' });
    var tabs = el('div', { class: 'security-tabs' });
    var passkeysTabBtn = el('button', { type: 'button', class: 'secondary-btn active' }, 'Passkeys');
    var teamsTabBtn = el('button', { type: 'button', class: 'secondary-btn' }, 'Workspaces & teams');
    tabs.appendChild(passkeysTabBtn);
    tabs.appendChild(teamsTabBtn);
    body.appendChild(tabs);

    var statusP = el('p', { class: 'security-status modal-status', role: 'status' }, '');
    body.appendChild(statusP);

    var passkeysPanel = el('div', { class: 'security-panel', id: 'passkeys-panel' });
    var regRow = el('div', { class: 'security-form-row' });
    var labelInput = el('input', {
      id: 'passkey-new-label',
      type: 'text',
      maxlength: '80',
      placeholder: 'Device label (e.g. MacBook Touch ID)'
    });
    var regBtn = el('button', { type: 'button', class: 'secondary-btn' }, 'Register passkey');
    regRow.appendChild(labelInput);
    regRow.appendChild(regBtn);
    passkeysPanel.appendChild(regRow);
    var passkeyList = el('div', { class: 'security-list', id: 'passkeys-list' });
    passkeysPanel.appendChild(passkeyList);

    var teamsPanel = el('div', { class: 'security-panel hidden', id: 'teams-panel' });
    var newWsRow = el('div', { class: 'security-form-row' });
    var wsNameInput = el('input', { type: 'text', maxlength: '80', placeholder: 'New workspace name' });
    var wsCreateBtn = el('button', { type: 'button', class: 'secondary-btn' }, 'New workspace');
    newWsRow.appendChild(wsNameInput);
    newWsRow.appendChild(wsCreateBtn);
    teamsPanel.appendChild(newWsRow);
    var wsList = el('div', { class: 'security-list', id: 'workspaces-list' });
    var wsDetail = el('div', { class: 'ws-detail', id: 'workspace-detail' });
    teamsPanel.appendChild(wsList);
    teamsPanel.appendChild(wsDetail);

    body.appendChild(passkeysPanel);
    body.appendChild(teamsPanel);
    dialog.appendChild(head);
    dialog.appendChild(body);
    document.body.appendChild(dialog);

    function setStatus(msg) {
      statusP.textContent = msg || '';
    }

    closeBtn.addEventListener('click', function () {
      if (typeof dialog.close === 'function') dialog.close();
    });
    passkeysTabBtn.addEventListener('click', function () {
      passkeysPanel.classList.remove('hidden');
      teamsPanel.classList.add('hidden');
      passkeysTabBtn.classList.add('active');
      teamsTabBtn.classList.remove('active');
    });
    teamsTabBtn.addEventListener('click', function () {
      teamsPanel.classList.remove('hidden');
      passkeysPanel.classList.add('hidden');
      teamsTabBtn.classList.add('active');
      passkeysTabBtn.classList.remove('active');
      loadWorkspaces();
    });

    function loadPasskeys() {
      return getJSON('/ui-api/passkeys').then(function (res) {
        while (passkeyList.firstChild) passkeyList.removeChild(passkeyList.firstChild);
        if (!res.ok) {
          setStatus(errMsg(res.data, 'Could not load passkeys'));
          return;
        }
        var items = Array.isArray(res.data.passkeys) ? res.data.passkeys : [];
        if (items.length === 0) {
          passkeyList.appendChild(el('p', { class: 'modal-sub' }, 'No passkeys registered yet.'));
          return;
        }
        items.forEach(function (p) {
          var row = el('div', { class: 'security-row passkey-row' });
          var info = el('div', { class: 'security-row-info' });
          info.appendChild(el('div', { class: 'security-row-title' }, p.label || 'Passkey'));
          var created = p.createdAt ? new Date(p.createdAt).toLocaleString() : '';
          var used = p.lastUsedAt ? new Date(p.lastUsedAt).toLocaleString() : 'Never';
          info.appendChild(el('div', { class: 'modal-sub' }, 'Created: ' + created + ' | Last used: ' + used));
          var rm = el('button', { type: 'button', class: 'secondary-btn' }, 'Remove');
          rm.addEventListener('click', function () {
            if (!window.confirm('Remove this passkey?')) return;
            delJSON('/ui-api/passkeys/' + encodeURIComponent(p.credId)).then(function (r) {
              if (!r.ok) setStatus(errMsg(r.data, 'Failed to remove passkey'));
              else loadPasskeys();
            }).catch(function () { setStatus('Could not remove passkey'); });
          });
          row.appendChild(info);
          row.appendChild(rm);
          passkeyList.appendChild(row);
        });
      }).catch(function () { setStatus('Could not reach server'); });
    }

    regBtn.addEventListener('click', function () {
      if (!canUseWebAuthn()) {
        setStatus('Passkeys require HTTPS or localhost');
        return;
      }
      var label = labelInput.value.trim() || 'Passkey';
      regBtn.disabled = true;
      setStatus('Waiting for authenticator...');
      postJSON('/login/passkey/register/start', { label: label }).then(function (start) {
        if (!start.ok) throw new Error(errMsg(start.data, 'Could not start passkey registration'));
        var pk = start.data.options && (start.data.options.publicKey || start.data.options);
        return navigator.credentials.create({ publicKey: prepareCreationOptions(pk) }).then(function (cred) {
          if (!cred) throw new Error('Passkey registration was cancelled');
          return postJSON('/login/passkey/register/finish', {
            flowId: start.data.flowId,
            credential: credentialToJSON(cred),
            label: label
          });
        });
      }).then(function (finish) {
        regBtn.disabled = false;
        if (!finish.ok) {
          setStatus(errMsg(finish.data, 'Passkey registration failed'));
          return;
        }
        labelInput.value = '';
        setStatus('Passkey registered.');
        loadPasskeys();
      }).catch(function (err) {
        regBtn.disabled = false;
        setStatus(err && err.message ? err.message : 'Passkey registration failed');
      });
    });

    function loadWorkspaceDetail(id) {
      return getJSON('/ui-api/workspaces/' + encodeURIComponent(id)).then(function (res) {
        while (wsDetail.firstChild) wsDetail.removeChild(wsDetail.firstChild);
        if (!res.ok || !res.data || !res.data.workspace) {
          setStatus(errMsg(res.data, 'Could not load workspace'));
          return;
        }
        var ws = res.data.workspace;
        var members = Array.isArray(res.data.members) ? res.data.members : [];
        var keys = Array.isArray(res.data.keys) ? res.data.keys : [];
        wsDetail.appendChild(el('h3', null, ws.name + ' (' + keys.length + ' keys)'));
        var mList = el('div', { class: 'security-list ws-members-list' });
        members.forEach(function (m) {
          var row = el('div', { class: 'security-row ws-member-row' });
          row.appendChild(el('span', { class: 'role-badge' }, m.role || 'member'));
          row.appendChild(el('span', { class: 'ws-member-id' }, m.userId || ''));
          if (m.role !== 'owner') {
            var rm = el('button', { type: 'button', class: 'secondary-btn' }, 'Remove');
            rm.addEventListener('click', function () {
              delJSON('/ui-api/workspaces/' + encodeURIComponent(id) + '/members/' + encodeURIComponent(m.userId))
                .then(function (r) {
                  if (!r.ok) setStatus(errMsg(r.data, 'Could not remove member'));
                  else loadWorkspaceDetail(id);
                }).catch(function () { setStatus('Could not remove member'); });
            });
            row.appendChild(rm);
          }
          mList.appendChild(row);
        });
        wsDetail.appendChild(mList);

        var addRow = el('div', { class: 'security-form-row ws-add-member-row' });
        var userInput = el('input', { type: 'text', placeholder: 'User ID to add' });
        var roleSel = el('select', {});
        roleSel.appendChild(el('option', { value: 'member' }, 'member'));
        roleSel.appendChild(el('option', { value: 'admin' }, 'admin'));
        var addBtn = el('button', { type: 'button', class: 'secondary-btn' }, 'Add member');
        addBtn.addEventListener('click', function () {
          var uid = userInput.value.trim();
          if (!uid) { setStatus('Enter a user ID'); return; }
          postJSON('/ui-api/workspaces/' + encodeURIComponent(id) + '/members', {
            userId: uid,
            role: roleSel.value
          }).then(function (r) {
            if (!r.ok) setStatus(errMsg(r.data, 'Could not add member'));
            else {
              setStatus('Member added.');
              loadWorkspaceDetail(id);
            }
          }).catch(function () { setStatus('Could not add member'); });
        });
        addRow.appendChild(userInput);
        addRow.appendChild(roleSel);
        addRow.appendChild(addBtn);
        wsDetail.appendChild(addRow);

        if (ws.ownerUserId) {
          var delWsBtn = el('button', { type: 'button', class: 'secondary-btn danger-btn' }, 'Delete workspace');
          delWsBtn.addEventListener('click', function () {
            if (!window.confirm('Delete this workspace? Bound keys stay active but lose workspace binding.')) return;
            delJSON('/ui-api/workspaces/' + encodeURIComponent(id)).then(function (r) {
              if (!r.ok) {
                setStatus(errMsg(r.data, 'Could not delete workspace'));
                return;
              }
              while (wsDetail.firstChild) wsDetail.removeChild(wsDetail.firstChild);
              loadWorkspaces();
            }).catch(function () { setStatus('Could not delete workspace'); });
          });
          wsDetail.appendChild(delWsBtn);
        }
      }).catch(function () { setStatus('Could not load workspace'); });
    }

    function loadWorkspaces() {
      return getJSON('/ui-api/workspaces').then(function (res) {
        while (wsList.firstChild) wsList.removeChild(wsList.firstChild);
        if (!res.ok) {
          setStatus(errMsg(res.data, 'Could not load workspaces'));
          return;
        }
        var items = Array.isArray(res.data.workspaces) ? res.data.workspaces : [];
        if (items.length === 0) {
          wsList.appendChild(el('p', { class: 'modal-sub' }, 'No workspaces yet.'));
          return;
        }
        items.forEach(function (w) {
          var row = el('div', { class: 'security-row ws-row' });
          var open = el('button', { type: 'button', class: 'secondary-btn ws-open-btn' }, w.name || w.id);
          open.addEventListener('click', function () { loadWorkspaceDetail(w.id); });
          row.appendChild(open);
          row.appendChild(el('span', { class: 'modal-sub' }, 'Owner: ' + (w.ownerUserId || '')));
          wsList.appendChild(row);
        });
      }).catch(function () { setStatus('Could not load workspaces'); });
    }

    wsCreateBtn.addEventListener('click', function () {
      var name = wsNameInput.value.trim();
      if (!name) { setStatus('Enter a workspace name'); return; }
      postJSON('/ui-api/workspaces', { name: name }).then(function (r) {
        if (!r.ok) setStatus(errMsg(r.data, 'Could not create workspace'));
        else {
          wsNameInput.value = '';
          loadWorkspaces();
        }
      }).catch(function () { setStatus('Could not create workspace'); });
    });

    openBtn.addEventListener('click', function () {
      if (typeof dialog.showModal === 'function' && !dialog.open) dialog.showModal();
      loadPasskeys();
      loadWorkspaces();
    });
  }

  function initSecurityUi() {
    if (window.__cbSecurityUiInit) return;
    window.__cbSecurityUiInit = true;
    initLoginButton();
    setupKeyPolicyBox();
    wrapFetchOnce();
    setupSecurityDialog();
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', initSecurityUi);
  } else {
    initSecurityUi();
  }
})();
