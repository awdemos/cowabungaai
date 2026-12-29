// CowabungaAI Studio frontend. Vanilla JS, no modules, served as /static/app.js.
(function () {
  'use strict';

  var DEFAULT_PREFS = {
    theme: 'dark',
    default_model: 'lfm3',
    temperature: 0.2,
    top_p: 1.0,
    max_tokens: 512,
    send_on_enter: true,
    font_size: 15,
    compact_mode: false,
    default_prompt_id: '',
    show_stats: true,
    markdown_enabled: true,
    default_system_prompt: 'You are a helpful, concise assistant.'
  };

  function loadFeedback() {
    try {
      var raw = localStorage.getItem('cowabunga_feedback') || '{}';
      var obj = JSON.parse(raw);
      return (obj && typeof obj === 'object') ? obj : {};
    } catch (e) {
      return {};
    }
  }

  var state = {
    models: [],
    defaultModel: 'lfm3',
    prefs: Object.assign({}, DEFAULT_PREFS),
    prompts: [],
    threads: [],
    activeThreadId: null,
    threadTitle: 'New Chat',
    messages: [],
    attachments: [],
    abortController: null,
    streaming: false,
    editingPromptId: null,
    selectedPromptCardId: null,
    newKey: '',
    snippetLang: 'python',
    zen: false,
    sidebarCollapsed: false,
    feedback: loadFeedback(),
    threadCache: {}
  };

  // ---------- small helpers ----------

  function el(id) {
    return document.getElementById(id);
  }

  function uuid() {
    if (window.crypto && typeof window.crypto.randomUUID === 'function') {
      return window.crypto.randomUUID();
    }
    var buf = new Uint8Array(16);
    if (window.crypto && window.crypto.getRandomValues) {
      window.crypto.getRandomValues(buf);
    } else {
      for (var i = 0; i < 16; i++) buf[i] = Math.floor(Math.random() * 256);
    }
    buf[6] = (buf[6] & 0x0f) | 0x40;
    buf[8] = (buf[8] & 0x3f) | 0x80;
    var hex = [];
    for (var j = 0; j < 16; j++) hex.push((buf[j] + 0x100).toString(16).slice(1));
    return hex.slice(0, 4).join('') + '-' + hex.slice(4, 6).join('') + '-' +
      hex.slice(6, 8).join('') + '-' + hex.slice(8, 10).join('') + '-' + hex.slice(10, 16).join('');
  }

  async function api(url, opts) {
    opts = opts || {};
    var init = { method: opts.method || 'GET' };
    if (opts.body !== undefined && opts.body !== null) {
      if (init.method === 'GET') init.method = 'POST';
      init.headers = Object.assign({ 'Content-Type': 'application/json' }, opts.headers || {});
      init.body = (typeof opts.body === 'string') ? opts.body : JSON.stringify(opts.body);
    } else if (opts.headers) {
      init.headers = opts.headers;
    }
    var res;
    try {
      res = await fetch(url, init);
    } catch (netErr) {
      throw new Error('Network error: ' + (netErr && netErr.message ? netErr.message : netErr));
    }
    if (res.status === 204) return null;
    var text = '';
    try { text = await res.text(); } catch (e) { text = ''; }
    var j = null;
    if (text) {
      try { j = JSON.parse(text); } catch (e) { j = null; }
    }
    if (!res.ok) {
      var detail = null;
      if (j && typeof j === 'object') {
        detail = j.detail || j.message || (j.error && (j.error.message || String(j.error))) || null;
      }
      var msg = (typeof detail === 'string' && detail) ? detail
        : (res.statusText || ('HTTP ' + res.status));
      throw new Error(msg);
    }
    return j;
  }

  function toast(msg) {
    var host = el('toast-container');
    if (!host) return;
    var div = document.createElement('div');
    div.className = 'toast';
    div.textContent = String(msg);
    host.appendChild(div);
    setTimeout(function () {
      if (div.parentNode) div.parentNode.removeChild(div);
    }, 3200);
  }

  function copyText(t) {
    var text = String(t == null ? '' : t);
    if (navigator.clipboard && navigator.clipboard.writeText) {
      navigator.clipboard.writeText(text).catch(function () {
        copyTextFallback(text);
      });
      return;
    }
    copyTextFallback(text);
  }

  function copyTextFallback(text) {
    try {
      var ta = document.createElement('textarea');
      ta.value = text;
      ta.style.position = 'fixed';
      ta.style.opacity = '0';
      document.body.appendChild(ta);
      ta.select();
      document.execCommand('copy');
      document.body.removeChild(ta);
    } catch (e) {
      toast('Copy failed');
    }
  }

  function escapeHtml(s) {
    return String(s == null ? '' : s)
      .replace(/&/g, '&amp;')
      .replace(/</g, '&lt;')
      .replace(/>/g, '&gt;')
      .replace(/"/g, '&quot;');
  }

  function quickMd(src) {
    var s = escapeHtml(src);
    s = s.replace(/```(\w*)\r?\n?([\s\S]*?)```/g, function (m, lang, code) {
      var langLabel = lang || 'code';
      return '<div class="code-block"><div class="code-head"><span class="code-lang">' +
        langLabel + '</span><button type="button" class="copy-code-btn">Copy</button></div><pre><code>' +
        code + '</code></pre></div>';
    });
    s = s.replace(/`([^`\n]+)`/g, '<code>$1</code>');
    s = s.replace(/\*\*([^*\n]+)\*\*/g, '<strong>$1</strong>');
    s = s.replace(/\*([^*\n]+)\*/g, '<em>$1</em>');
    s = s.replace(/^### (.*)$/gm, '<h3>$1</h3>');
    s = s.replace(/^## (.*)$/gm, '<h2>$1</h2>');
    s = s.replace(/^# (.*)$/gm, '<h1>$1</h1>');
    s = s.replace(/\n/g, '<br>');
    return s;
  }

  async function serverMd(text) {
    try {
      var j = await api('/ui/markdown', { body: { text: String(text == null ? '' : text) } });
      if (j && typeof j.html === 'string') return j.html;
    } catch (e) {
      // fall through to client-side renderer
    }
    return quickMd(text);
  }

  function stripThink(text) {
    var s = String(text == null ? '' : text);
    s = s.replace(/<think>[\s\S]*?<\/think>/gi, '');
    s = s.replace(/^\s*<\/think>/i, '');
    return s.trim();
  }

  async function renderAssistantMd(raw) {
    var text = String(raw == null ? '' : raw);
    var thinks = [];
    var re = /<think>([\s\S]*?)(<\/think>|$)/gi;
    var match;
    var cleaned = text.replace(re, function (all, inner, closed) {
      thinks.push(String(inner || '').trim());
      return '';
    });
    if (cleaned.indexOf('<think>') !== -1) {
      cleaned = cleaned.split('<think>').join('');
    }
    var answer = cleaned.trim();
    var html = answer ? await serverMd(answer) : '';
    if (thinks.length) {
      var openAttr = answer ? '' : ' open';
      var blocksHtml = thinks.map(function (t) {
        return '<div class="think-body">' + escapeHtml(t) + '</div>';
      }).join('');
      html = '<details class="think-block"' + openAttr + '><summary>Thinking</summary>' + blocksHtml + '</details>' + html;
    }
    return html || '<span class="muted">(no text output)</span>';
  }

  function saveFeedback() {
    try {
      localStorage.setItem('cowabunga_feedback', JSON.stringify(state.feedback));
    } catch (e) { /* storage full or unavailable */ }
  }

  function feedbackKey(idx) {
    return (state.activeThreadId || 'tmp') + ':' + idx;
  }

  function hasOption(sel, value) {
    if (!sel) return false;
    for (var i = 0; i < sel.options.length; i++) {
      if (sel.options[i].value === value) return true;
    }
    return false;
  }

  function setVal(id, v) {
    var node = el(id);
    if (!node) return;
    if (node.tagName === 'INPUT' || node.tagName === 'TEXTAREA' || node.tagName === 'SELECT') {
      node.value = v == null ? '' : String(v);
    } else {
      node.textContent = v == null ? '' : String(v);
    }
  }

  function getVal(id, fallback) {
    var node = el(id);
    if (!node) return fallback;
    return node.value;
  }

  function setChecked(id, v) {
    var node = el(id);
    if (node) node.checked = !!v;
  }

  function isChecked(id) {
    var node = el(id);
    return node ? !!node.checked : false;
  }

  function setRange(inputId, valId, v) {
    var input = el(inputId);
    var span = el(valId);
    if (input && v != null && !isNaN(Number(v))) input.value = String(v);
    if (span) span.textContent = String(input ? input.value : (v != null ? v : ''));
  }

  // ---------- view switching ----------

  function switchView(name) {
    ['chat', 'prompts', 'api'].forEach(function (v) {
      var nav = el('nav-' + v);
      var view = el('view-' + v);
      if (nav) nav.classList.toggle('active', v === name);
      if (view) {
        view.classList.toggle('hidden', v !== name);
        view.classList.toggle('active', v === name);
      }
    });
    var sidebar = el('sidebar');
    if (sidebar) {
      if (name === 'chat') {
        sidebar.classList.toggle('hidden', state.sidebarCollapsed);
      } else {
        sidebar.classList.add('hidden');
      }
    }
    if (name === 'prompts') loadPrompts();
    if (name === 'api') {
      loadKeys();
      renderSnippet();
    }
  }

  // ---------- threads ----------

  function renderThreadList() {
    var list = el('thread-list');
    if (!list) return;
    var search = el('search-chats');
    var q = (search && search.value ? search.value : '').trim().toLowerCase();
    list.innerHTML = '';
    state.threads.forEach(function (t) {
      var titleText = t.title || 'Untitled chat';
      if (q && titleText.toLowerCase().indexOf(q) === -1) return;
      var item = document.createElement('div');
      item.className = 'thread-item' + (t.id === state.activeThreadId ? ' active' : '');
      item.dataset.threadId = t.id;

      var title = document.createElement('span');
      title.className = 'thread-title';
      title.textContent = titleText;

      var actions = document.createElement('div');
      actions.className = 'thread-actions';
      var ren = document.createElement('button');
      ren.type = 'button';
      ren.className = 'mini-btn thread-rename-btn';
      ren.textContent = 'Rename';
      var del = document.createElement('button');
      del.type = 'button';
      del.className = 'mini-btn danger thread-delete-btn';
      del.textContent = 'Del';
      actions.appendChild(ren);
      actions.appendChild(del);

      item.appendChild(title);
      item.appendChild(actions);
      list.appendChild(item);
    });
  }

  async function reloadThreads() {
    try {
      var j = await api('/ui/threads');
      state.threads = Array.isArray(j) ? j : [];
    } catch (e) {
      state.threads = [];
    }
    renderThreadList();
  }

  async function openThread(id) {
    if (!id) return;
    try {
      var data = await api('/ui/threads/' + encodeURIComponent(id));
      state.activeThreadId = id;
      var meta = (data && data.meta) || {};
      state.threadTitle = meta.title || 'Untitled chat';
      var msgs = (data && data.messages) || [];
      state.threadCache[id] = { meta: meta, messages: msgs.slice() };
      setVal('chat-title-display', state.threadTitle);
      state.messages = msgs.map(function (m) {
        return { role: m.role, content: m.content, model: m.model || '', tokens: 0, ms: 0 };
      });
      var sel = el('model-select');
      if (sel && meta.model && hasOption(sel, meta.model)) sel.value = meta.model;
      state.attachments = [];
      renderAttachChips();
      var input = el('prompt-input');
      if (input) { input.value = ''; input.style.height = 'auto'; }
      renderThreadList();
      await renderMessages();
      updateTokenMeter();
    } catch (e) {
      toast('Could not open chat: ' + e.message);
    }
  }

  async function saveCurrentThread() {
    if (state.messages.length === 0) return;
    if (!state.activeThreadId) state.activeThreadId = uuid();
    if (state.threadTitle === 'New Chat') {
      var firstUser = null;
      for (var i = 0; i < state.messages.length; i++) {
        if (state.messages[i].role === 'user') { firstUser = state.messages[i]; break; }
      }
      var derived = firstUser ? String(firstUser.content || '').trim().slice(0, 56) : '';
      state.threadTitle = derived || 'Untitled chat';
      setVal('chat-title-display', state.threadTitle);
    }
    var modelId = getVal('model-select', state.defaultModel);
    var body = {
      meta: {
        id: state.activeThreadId,
        title: state.threadTitle,
        model: modelId,
        updated_at: Math.floor(Date.now() / 1000)
      },
      messages: state.messages.map(function (m) {
        return { role: m.role, content: m.content, model: m.model || modelId };
      })
    };
    state.threadCache[state.activeThreadId] = { meta: body.meta, messages: body.messages.slice() };
    try {
      await api('/ui/threads', { body: body });
      await reloadThreads();
      renderThreadList();
      maybeAutoTitle(body.meta.id);
    } catch (e) {
      toast('Chat autosave failed: ' + e.message);
    }
  }

  function maybeAutoTitle(threadId) {
    if (!threadId || !state.messages || !state.messages.length) return;
    var userCount = 0;
    var firstUser = '';
    for (var i = 0; i < state.messages.length; i++) {
      if (state.messages[i].role === 'user') {
        userCount++;
        if (!firstUser) firstUser = String(state.messages[i].content || '').trim();
      }
    }
    if (userCount !== 1) return;
    var derived = firstUser.slice(0, 56);
    var currentTitle = state.threadTitle || 'New Chat';
    var looksAuto = currentTitle === 'New Chat' || currentTitle === 'Untitled chat' ||
      currentTitle === derived || (currentTitle.length >= 50 && derived.indexOf(currentTitle) === 0);
    if (!looksAuto) return;
    state.autoTitlePending = state.autoTitlePending || {};
    if (state.autoTitlePending[threadId]) return;
    state.autoTitlePending[threadId] = true;

    api('/ui/threads/' + encodeURIComponent(threadId) + '/autotitle', { method: 'POST', body: {} })
      .then(async function (j) {
        if (j && j.title && state.threadCache[threadId]) {
          state.threadCache[threadId].meta.title = j.title;
        }
        if (state.activeThreadId === threadId && j && j.title) {
          var stillAuto = state.threadTitle === currentTitle || state.threadTitle === 'New Chat' ||
            state.threadTitle === derived;
          if (stillAuto) {
            state.threadTitle = j.title;
            setVal('chat-title-display', j.title);
          }
        }
        await reloadThreads();
        renderThreadList();
      })
      .catch(function () { /* keep fallback title silently */ })
      .finally(function () {
        if (state.autoTitlePending) delete state.autoTitlePending[threadId];
      });
  }

  async function deleteThread(id, ev) {
    if (ev) ev.stopPropagation();
    if (!window.confirm('Delete this chat?')) return;
    try {
      await api('/ui/threads/' + encodeURIComponent(id), { method: 'DELETE' });
      if (id === state.activeThreadId) {
        startNewChat();
      }
      delete state.threadCache[id];
      await reloadThreads();
      toast('Chat deleted');
    } catch (e) {
      toast('Delete failed: ' + e.message);
    }
  }

  async function renameThread(id, ev) {
    if (ev) ev.stopPropagation();
    var t = null;
    for (var i = 0; i < state.threads.length; i++) {
      if (state.threads[i].id === id) { t = state.threads[i]; break; }
    }
    var current = t ? (t.title || '') : '';
    var title = window.prompt('Rename chat', current);
    if (title === null) return;
    var trimmed = title.trim();
    if (!trimmed) return;
    try {
      var messages = [];
      var cached = state.threadCache[id];
      if (cached && cached.messages) {
        messages = cached.messages.map(function (m) {
          return { role: m.role, content: m.content, model: m.model || '' };
        });
      } else {
        var data = await api('/ui/threads/' + encodeURIComponent(id));
        messages = ((data && data.messages) || []).map(function (m) {
          return { role: m.role, content: m.content, model: m.model || '' };
        });
      }
      await api('/ui/threads', {
        body: {
          meta: {
            id: id,
            title: trimmed,
            model: t ? (t.model || '') : '',
            updated_at: Math.floor(Date.now() / 1000)
          },
          messages: messages
        }
      });
      if (t) t.title = trimmed;
      if (id === state.activeThreadId) {
        state.threadTitle = trimmed;
        setVal('chat-title-display', trimmed);
      }
      renderThreadList();
    } catch (e) {
      toast('Rename failed: ' + e.message);
    }
  }

  function startNewChat() {
    if (state.abortController) {
      try { state.abortController.abort(); } catch (e) { /* already aborted */ }
    }
    state.activeThreadId = null;
    state.threadTitle = 'New Chat';
    state.messages = [];
    state.attachments = [];
    var input = el('prompt-input');
    if (input) { input.value = ''; input.style.height = 'auto'; }
    setVal('chat-title-display', 'New Chat');
    renderAttachChips();
    renderMessages();
    renderThreadList();
    updateTokenMeter();
    if (input) input.focus();
  }

  // ---------- messages rendering ----------

  function streamRoot() {
    var host = el('messages');
    if (!host) return null;
    var root = el('msg-stream-root');
    if (!root) {
      root = document.createElement('div');
      root.id = 'msg-stream-root';
      host.appendChild(root);
    }
    return root;
  }

  function actBtn(cls, label, danger) {
    var b = document.createElement('button');
    b.type = 'button';
    b.className = 'mini-btn' + (danger ? ' danger' : '') + ' ' + cls;
    b.textContent = label;
    return b;
  }

  function buildMessageNode(m, idx, html) {
    var wrap = document.createElement('div');
    var roleCls = m.role === 'user' ? 'role-user' : (m.role === 'error' ? 'role-error' : 'role-assistant');
    wrap.className = 'message ' + roleCls;
    wrap.dataset.idx = String(idx);

    var avatar = document.createElement('div');
    avatar.className = 'avatar';
    avatar.textContent = m.role === 'user' ? 'You' : (m.role === 'error' ? 'Err' : 'AI');

    var body = document.createElement('div');
    body.className = 'msg-body';

    var content = document.createElement('div');
    if (m.role === 'user') {
      content.className = 'msg-content';
      content.style.whiteSpace = 'pre-wrap';
      content.textContent = m.content;
    } else {
      content.className = 'msg-content markdown';
      content.innerHTML = html || escapeHtml(m.content);
    }

    body.appendChild(content);

    if (state.prefs.show_stats && (m.model || m.tokens || m.ms)) {
      var meta = document.createElement('div');
      meta.className = 'msg-meta muted';
      var parts = [];
      if (m.model) parts.push(m.model);
      if (m.tokens) parts.push(m.tokens + ' tokens');
      if (m.ms) parts.push((m.ms / 1000).toFixed(1) + 's');
      meta.textContent = parts.join(' | ');
      body.appendChild(meta);
    }

    var actions = document.createElement('div');
    actions.className = 'msg-actions';
    actions.appendChild(actBtn('act-copy', 'Copy'));
    if (m.role === 'user') {
      actions.appendChild(actBtn('act-edit', 'Edit'));
    }
    if (m.role === 'assistant') {
      actions.appendChild(actBtn('act-speak', 'Speak'));
      actions.appendChild(actBtn('act-regen', 'Retry'));
      var fb = state.feedback[feedbackKey(idx)];
      var like = actBtn('act-like', 'Like');
      var dislike = actBtn('act-dislike', 'Dislike');
      if (fb === 'up') like.classList.add('active');
      if (fb === 'down') dislike.classList.add('active');
      actions.appendChild(like);
      actions.appendChild(dislike);
    }
    actions.appendChild(actBtn('act-delete', 'Delete', true));
    body.appendChild(actions);

    wrap.appendChild(avatar);
    wrap.appendChild(body);
    return wrap;
  }

  async function renderMessages() {
    var root = streamRoot();
    var welcome = el('welcome');
    if (state.messages.length === 0) {
      if (root) root.innerHTML = '';
      if (welcome) welcome.classList.remove('hidden');
      updateTokenMeter();
      return;
    }
    if (welcome) welcome.classList.add('hidden');
    if (!root) return;
    var htmls = await Promise.all(state.messages.map(function (m) {
      if (m.role === 'user') return Promise.resolve('');
      return renderAssistantMd(m.content);
    }));
    root.innerHTML = '';
    state.messages.forEach(function (m, idx) {
      root.appendChild(buildMessageNode(m, idx, htmls[idx]));
    });
    updateTokenMeter();
  }

  function findLastContentEl() {
    var root = streamRoot();
    if (!root) return null;
    var nodes = root.querySelectorAll('.message');
    if (!nodes.length) return null;
    return nodes[nodes.length - 1].querySelector('.msg-content');
  }

  function autoScroll() {
    var host = el('messages');
    if (host) host.scrollTop = host.scrollHeight;
  }

  // ---------- prompt resolution and chat request ----------

  function resolveSystemPrompt(lastUserText) {
    if (lastUserText === undefined) {
      lastUserText = '';
      for (var i = state.messages.length - 1; i >= 0; i--) {
        if (state.messages[i].role === 'user') {
          lastUserText = state.messages[i].content;
          break;
        }
      }
    }
    var sel = el('prompt-select');
    var v = sel ? sel.value : '__default';
    var out = null;
    if (v === '') {
      out = null;
    } else if (v === '__default') {
      out = state.prefs.default_system_prompt || null;
    } else {
      var found = null;
      for (var k = 0; k < state.prompts.length; k++) {
        if (state.prompts[k].id === v) { found = state.prompts[k]; break; }
      }
      out = found ? found.content : (state.prefs.default_system_prompt || null);
    }
    if (typeof out === 'string' && out.indexOf('{{input}}') !== -1) {
      out = out.split('{{input}}').join(lastUserText || '');
    }
    return out;
  }

  function buildChatRequestPayload(msgs) {
    var sysPrompt = resolveSystemPrompt();
    var temp = parseFloat(getVal('param-temp', '0.2'));
    var topp = parseFloat(getVal('param-topp', '1'));
    var maxTok = parseInt(getVal('param-max-tokens', '512'), 10) || 512;
    return {
      model: getVal('model-select', state.defaultModel),
      messages: msgs.map(function (m) {
        return { role: m.role, content: m.role === 'assistant' ? stripThink(m.content) : m.content };
      }),
      temperature: isNaN(temp) ? 0.2 : temp,
      top_p: isNaN(topp) ? 1.0 : topp,
      max_tokens: maxTok,
      system_prompt: sysPrompt
    };
  }

  // ---------- sending and streaming ----------

  async function sendMessage() {
    if (state.streaming) {
      toast('Still generating');
      return;
    }
    var input = el('prompt-input');
    var text = input ? input.value.trim() : '';
    if (!text && state.attachments.length === 0) return;
    var full = text;
    state.attachments.forEach(function (a) {
      full += '\n\nAttachment: ' + a.name + '\n```\n' + a.text + '\n```';
    });
    state.messages.push({ role: 'user', content: full, model: '' });
    if (input) { input.value = ''; input.style.height = 'auto'; }
    state.attachments = [];
    renderAttachChips();
    updateTokenMeter();
    await renderMessages();
    generateAssistantReply();
  }

  async function generateAssistantReply() {
    if (state.streaming) return;
    var modelId = getVal('model-select', state.defaultModel);
    state.messages.push({ role: 'assistant', content: '', model: modelId, tokens: 0, ms: 0 });
    state.streaming = true;
    var ctrl = new AbortController();
    state.abortController = ctrl;
    var sendBtn = el('btn-send');
    var stopBtn = el('btn-stop');
    if (sendBtn) sendBtn.classList.add('hidden');
    if (stopBtn) stopBtn.classList.remove('hidden');

    await renderMessages();
    var contentEl = findLastContentEl();
    if (contentEl) {
      contentEl.classList.add('streaming-text');
      contentEl.style.whiteSpace = 'pre-wrap';
      contentEl.textContent = '';
    }

    var payload = buildChatRequestPayload(state.messages.slice(0, -1));
    var acc = '';
    var usage = 0;
    var t0 = performance.now();
    try {
      var res = await fetch('/ui/chat/stream', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json' },
        body: JSON.stringify(payload),
        signal: ctrl.signal
      });
      if (!res.ok) {
        var msg = 'HTTP ' + res.status;
        try {
          var errText = await res.text();
          try {
            var ej = JSON.parse(errText);
            msg = ej.detail || ej.message || (ej.error && (ej.error.message || JSON.stringify(ej.error))) || msg;
          } catch (e2) {
            if (errText) msg = errText.slice(0, 300);
          }
        } catch (e3) { /* body unreadable */ }
        throw new Error(msg);
      }
      var reader = res.body.getReader();
      var decoder = new TextDecoder();
      var buf = '';
      var done = false;
      while (!done) {
        var r = await reader.read();
        if (r.done) break;
        buf += decoder.decode(r.value, { stream: true });
        var sep;
        while ((sep = buf.indexOf('\n\n')) !== -1) {
          var rawEvent = buf.slice(0, sep);
          buf = buf.slice(sep + 2);
          var lines = rawEvent.split('\n');
          for (var li = 0; li < lines.length; li++) {
            var line = lines[li];
            if (line.indexOf('data:') !== 0) continue;
            var dataStr = line.slice(5).trim();
            if (dataStr === '[DONE]') { done = true; break; }
            try {
              var chunk = JSON.parse(dataStr);
              var delta = chunk.choices && chunk.choices[0] &&
                chunk.choices[0].delta && chunk.choices[0].delta.content;
              if (typeof delta === 'string' && delta) {
                acc += delta;
                if (contentEl) {
                  contentEl.textContent = acc;
                  autoScroll();
                }
              }
              if (chunk.usage) {
                usage = chunk.usage.total_tokens || chunk.usage.completion_tokens || usage;
              }
            } catch (e4) { /* skip malformed chunk */ }
          }
        }
      }
      var ms = Math.round(performance.now() - t0);
      var last = state.messages[state.messages.length - 1];
      if (last && last.role === 'assistant') {
        last.content = acc;
        last.ms = ms;
        last.tokens = usage || 0;
      }
      await renderMessages();
      autoScroll();
      saveCurrentThread();
    } catch (err) {
      var msErr = Math.round(performance.now() - t0);
      if (err && err.name === 'AbortError') {
        var lastA = state.messages[state.messages.length - 1];
        if (lastA && lastA.role === 'assistant') {
          if (acc) {
            lastA.content = acc;
            lastA.ms = msErr;
          } else {
            state.messages.pop();
          }
        }
        toast('Generation stopped');
        await renderMessages();
        saveCurrentThread();
      } else {
        var lastE = state.messages[state.messages.length - 1];
        if (lastE && lastE.role === 'assistant') {
          lastE.role = 'error';
          lastE.content = String((err && err.message) || err);
        }
        await renderMessages();
        toast('Generation failed: ' + String((err && err.message) || err));
      }
    } finally {
      state.streaming = false;
      state.abortController = null;
      if (sendBtn) sendBtn.classList.remove('hidden');
      if (stopBtn) stopBtn.classList.add('hidden');
    }
  }

  // ---------- message actions ----------

  function speakMessage(text) {
    if (!window.speechSynthesis) {
      toast('Speech synthesis not available');
      return;
    }
    window.speechSynthesis.cancel();
    var u = new SpeechSynthesisUtterance(String(text || ''));
    var stopBtn = el('btn-tts-stop');
    u.onend = function () {
      if (stopBtn) stopBtn.classList.add('hidden');
    };
    window.speechSynthesis.speak(u);
    if (stopBtn) stopBtn.classList.remove('hidden');
  }

  function openInlineEdit(msgEl, idx) {
    if (!msgEl || msgEl.querySelector('.edit-box')) return;
    var body = msgEl.querySelector('.msg-body');
    if (!body) return;
    var box = document.createElement('div');
    box.className = 'edit-box';
    var ta = document.createElement('textarea');
    ta.className = 'edit-textarea';
    ta.value = state.messages[idx].content || '';
    ta.rows = 4;
    var row = document.createElement('div');
    row.className = 'btn-row';
    var save = document.createElement('button');
    save.type = 'button';
    save.className = 'btn-primary mini-btn edit-save-btn';
    save.textContent = 'Save & Resend';
    var cancel = document.createElement('button');
    cancel.type = 'button';
    cancel.className = 'btn-secondary mini-btn edit-cancel-btn';
    cancel.textContent = 'Cancel';
    cancel.addEventListener('click', function (ev) {
      ev.stopPropagation();
      if (box.parentNode) box.parentNode.removeChild(box);
    });
    save.addEventListener('click', async function (ev) {
      ev.stopPropagation();
      if (state.streaming) { toast('Still generating'); return; }
      var newText = ta.value;
      state.messages[idx].content = newText;
      state.messages = state.messages.slice(0, idx + 1);
      await renderMessages();
      generateAssistantReply();
    });
    row.appendChild(save);
    row.appendChild(cancel);
    box.appendChild(ta);
    box.appendChild(row);
    body.appendChild(box);
    ta.focus();
  }

  function bindMessageActions() {
    var host = el('messages');
    if (!host) return;
    host.addEventListener('click', function (ev) {
      var t = ev.target;
      if (t.closest && t.closest('.copy-code-btn')) {
        var block = t.closest('.code-block');
        var code = (block && block.querySelector('pre code')) || (block && block.querySelector('pre'));
        if (code) {
          copyText(code.textContent);
          toast('Code copied');
        }
        return;
      }
      var msgEl = t.closest ? t.closest('.message') : null;
      if (!msgEl) return;
      var idx = parseInt(msgEl.dataset.idx, 10);
      if (isNaN(idx) || idx < 0 || idx >= state.messages.length) return;
      var m = state.messages[idx];

      if (t.closest('.act-copy')) {
        copyText(m.role === 'assistant' ? stripThink(m.content) : m.content);
        toast('Copied');
      } else if (t.closest('.act-speak')) {
        speakMessage(m.role === 'assistant' ? stripThink(m.content) : m.content);
      } else if (t.closest('.act-like') || t.closest('.act-dislike')) {
        var isLike = !!t.closest('.act-like');
        var val = isLike ? 'up' : 'down';
        var key = feedbackKey(idx);
        if (state.feedback[key] === val) delete state.feedback[key];
        else state.feedback[key] = val;
        saveFeedback();
        var actions = msgEl.querySelector('.msg-actions');
        if (actions) {
          var likeBtn = actions.querySelector('.act-like');
          var dislikeBtn = actions.querySelector('.act-dislike');
          if (likeBtn) likeBtn.classList.toggle('active', state.feedback[key] === 'up');
          if (dislikeBtn) dislikeBtn.classList.toggle('active', state.feedback[key] === 'down');
        }
      } else if (t.closest('.act-delete')) {
        state.messages.splice(idx, 1);
        renderMessages();
        saveCurrentThread();
      } else if (t.closest('.act-regen')) {
        if (state.streaming) { toast('Still generating'); return; }
        state.messages = state.messages.slice(0, idx);
        renderMessages();
        generateAssistantReply();
      } else if (t.closest('.act-edit')) {
        if (state.streaming) { toast('Still generating'); return; }
        openInlineEdit(msgEl, idx);
      }
    });
  }

  // ---------- attachments ----------

  function renderAttachChips() {
    var host = el('attach-chips');
    if (!host) return;
    host.innerHTML = '';
    state.attachments.forEach(function (a, i) {
      var chip = document.createElement('span');
      chip.className = 'chip';
      var label = document.createElement('span');
      label.textContent = a.name + ' ';
      var x = document.createElement('button');
      x.type = 'button';
      x.className = 'chip-remove';
      x.dataset.i = String(i);
      x.textContent = 'x';
      chip.appendChild(label);
      chip.appendChild(x);
      host.appendChild(chip);
    });
  }

  async function handleFilePick(files) {
    var list = files ? Array.prototype.slice.call(files) : [];
    for (var i = 0; i < list.length; i++) {
      var f = list[i];
      try {
        var text = await f.text();
        if (text.length > 20000) {
          text = text.slice(0, 20000) + '\n[truncated: file exceeded 20000 characters]';
        }
        state.attachments.push({ name: f.name, text: text });
      } catch (e) {
        toast('Could not read ' + f.name);
      }
    }
    renderAttachChips();
    updateTokenMeter();
  }

  // ---------- token meter and composer ----------

  function updateTokenMeter() {
    var meter = el('token-meter');
    if (!meter) return;
    var len = 0;
    state.messages.forEach(function (m) { len += (m.content || '').length; });
    var input = el('prompt-input');
    if (input) len += input.value.length;
    state.attachments.forEach(function (a) { len += (a.text || '').length; });
    meter.textContent = 'Est. tokens: ' + Math.round(len / 4);
  }

  function updateComposerHint() {
    var hint = el('composer-hint');
    if (!hint) return;
    hint.textContent = state.prefs.send_on_enter
      ? 'Enter to send'
      : 'Ctrl+Enter to send';
  }

  function autoResizeInput() {
    var input = el('prompt-input');
    if (!input) return;
    input.style.height = 'auto';
    input.style.height = Math.min(input.scrollHeight, 200) + 'px';
  }

  // ---------- Zen mode and sidebar ----------

  function setZen(on) {
    state.zen = !!on;
    document.body.classList.toggle('zen', state.zen);
    var exit = el('btn-exit-zen');
    if (exit) exit.classList.toggle('hidden', !state.zen);
  }

  function toggleSidebar() {
    state.sidebarCollapsed = !state.sidebarCollapsed;
    var sidebar = el('sidebar');
    if (sidebar) sidebar.classList.toggle('collapsed', state.sidebarCollapsed);
    document.body.classList.toggle('sidebar-collapsed', state.sidebarCollapsed);
  }

  // ---------- preferences ----------

  function fillPrefsForm(p) {
    setVal('pref-theme', p.theme || 'dark');
    var dm = el('pref-default-model');
    if (dm && hasOption(dm, p.default_model)) dm.value = p.default_model;
    setRange('pref-temperature', 'pref-temperature-val', p.temperature);
    setRange('pref-top-p', 'pref-top-p-val', p.top_p);
    setVal('pref-max-tokens', p.max_tokens != null ? p.max_tokens : 512);
    setRange('pref-font-size', 'pref-font-size-val', p.font_size);
    setChecked('pref-send-on-enter', p.send_on_enter !== false);
    setChecked('pref-compact', !!p.compact_mode);
    setChecked('pref-show-stats', p.show_stats !== false);
    setChecked('pref-markdown', p.markdown_enabled !== false);
    var dp = el('pref-default-prompt');
    if (dp) {
      var want = p.default_prompt_id || '';
      if (want === '' || hasOption(dp, want)) dp.value = want;
      else dp.value = '';
    }
    setVal('pref-default-system', p.default_system_prompt || '');
  }

  function readPrefsForm() {
    var temp = parseFloat(getVal('pref-temperature', '0.2'));
    var topp = parseFloat(getVal('pref-top-p', '1'));
    var maxTok = parseInt(getVal('pref-max-tokens', '512'), 10);
    var font = parseInt(getVal('pref-font-size', '15'), 10);
    return {
      theme: getVal('pref-theme', 'dark'),
      default_model: getVal('pref-default-model', 'lfm3'),
      temperature: isNaN(temp) ? 0.2 : temp,
      top_p: isNaN(topp) ? 1.0 : topp,
      max_tokens: isNaN(maxTok) ? 512 : maxTok,
      send_on_enter: isChecked('pref-send-on-enter'),
      compact_mode: isChecked('pref-compact'),
      show_stats: isChecked('pref-show-stats'),
      markdown_enabled: isChecked('pref-markdown'),
      font_size: isNaN(font) ? 15 : font,
      default_prompt_id: getVal('pref-default-prompt', ''),
      default_system_prompt: getVal('pref-default-system', DEFAULT_PREFS.default_system_prompt)
    };
  }

  function applyPrefs(p, saveToServer) {
    state.prefs = p;
    var rootEl = document.documentElement;
    rootEl.setAttribute('data-theme', p.theme || 'dark');
    rootEl.style.setProperty('--chat-font-size', (p.font_size || 15) + 'px');
    document.body.classList.toggle('compact', !!p.compact_mode);
    setRange('param-temp', 'param-temp-val', p.temperature);
    setRange('param-topp', 'param-topp-val', p.top_p);
    setVal('param-max-tokens', p.max_tokens != null ? p.max_tokens : 512);
    var ms = el('model-select');
    if (ms && hasOption(ms, p.default_model)) ms.value = p.default_model;
    var ps = el('prompt-select');
    if (ps) {
      var want = p.default_prompt_id || '__default';
      if (want === '__default' || want === '' || hasOption(ps, want)) ps.value = want;
    }
    fillPrefsForm(p);
    updateActivePromptBar();
    updateComposerHint();
    if (saveToServer) {
      api('/ui/prefs', { method: 'PUT', body: p }).catch(function (e) {
        toast('Prefs save failed: ' + e.message);
      });
    }
  }

  function openPrefsModal() {
    var modal = el('prefs-modal');
    if (!modal) return;
    fillPrefsForm(state.prefs);
    var st = el('prefs-status');
    if (st) st.textContent = '';
    modal.classList.remove('hidden');
  }

  function closePrefsModal() {
    var modal = el('prefs-modal');
    if (modal) modal.classList.add('hidden');
  }

  async function refreshGpu() {
    try {
      var j = await api('/ui/gpu');
      var gpuText = (j && j.gpu) ? j.gpu : 'GPU status unavailable';
      var pill = el('gpu-status-pill');
      if (pill) pill.textContent = gpuText;
      var info = el('pref-gpu-info');
      if (info) info.textContent = gpuText;
    } catch (e) {
      toast('GPU refresh failed: ' + e.message);
    }
  }

  // ---------- active prompt bar ----------

  function updateActivePromptBar() {
    var bar = el('active-prompt-bar');
    var txt = el('active-prompt-text');
    var sel = el('prompt-select');
    if (!bar || !txt || !sel) return;
    var v = sel.value;
    if (v === '') {
      bar.classList.add('hidden');
      return;
    }
    var label;
    if (v === '__default') {
      label = 'Default: ' + (state.prefs.default_system_prompt || '(none)');
    } else {
      var found = null;
      for (var i = 0; i < state.prompts.length; i++) {
        if (state.prompts[i].id === v) { found = state.prompts[i]; break; }
      }
      label = found
        ? (found.name + ': ' + (found.description || found.content))
        : ('Default: ' + (state.prefs.default_system_prompt || ''));
    }
    if (label.length > 110) label = label.slice(0, 110) + '...';
    txt.textContent = label;
    bar.classList.remove('hidden');
  }

  // ---------- prompt studio ----------

  function populatePromptOptions() {
    var sel = el('prompt-select');
    if (sel) {
      var cur = sel.value;
      sel.innerHTML = '';
      var o1 = document.createElement('option');
      o1.value = '__default';
      o1.textContent = 'Default prompt';
      sel.appendChild(o1);
      var o2 = document.createElement('option');
      o2.value = '';
      o2.textContent = 'No system prompt';
      sel.appendChild(o2);
      state.prompts.forEach(function (p) {
        var o = document.createElement('option');
        o.value = p.id;
        o.textContent = p.name;
        sel.appendChild(o);
      });
      if (cur && (cur === '__default' || cur === '' || hasOption(sel, cur))) {
        sel.value = cur;
      } else {
        sel.value = state.prefs.default_prompt_id || '__default';
      }
    }
    var dp = el('pref-default-prompt');
    if (dp) {
      var curDp = dp.value;
      dp.innerHTML = '';
      var none = document.createElement('option');
      none.value = '';
      none.textContent = 'None';
      dp.appendChild(none);
      state.prompts.forEach(function (p) {
        var o = document.createElement('option');
        o.value = p.id;
        o.textContent = p.name;
        dp.appendChild(o);
      });
      if (curDp && hasOption(dp, curDp)) dp.value = curDp;
      else if (state.prefs.default_prompt_id && hasOption(dp, state.prefs.default_prompt_id)) {
        dp.value = state.prefs.default_prompt_id;
      }
    }
  }

  async function loadPrompts() {
    try {
      var j = await api('/ui/prompts');
      state.prompts = Array.isArray(j) ? j : [];
    } catch (e) {
      state.prompts = [];
    }
    populatePromptOptions();
    renderPromptList();
    updateActivePromptBar();
  }

  function renderPromptList() {
    var list = el('prompt-list');
    if (!list) return;
    var search = el('search-prompts');
    var q = (search && search.value ? search.value : '').trim().toLowerCase();
    list.innerHTML = '';
    state.prompts.forEach(function (p) {
      var nameText = p.name || 'Untitled';
      if (q && nameText.toLowerCase().indexOf(q) === -1 &&
        String(p.description || '').toLowerCase().indexOf(q) === -1) return;
      var card = document.createElement('div');
      card.className = 'prompt-card' + (p.id === state.selectedPromptCardId ? ' active' : '');
      card.dataset.promptId = p.id;

      var head = document.createElement('div');
      head.className = 'prompt-card-head';
      var nameEl = document.createElement('strong');
      nameEl.className = 'prompt-card-name';
      nameEl.textContent = nameText;
      var badge = document.createElement('span');
      badge.className = 'badge';
      badge.textContent = p.is_builtin ? 'builtin' : 'custom';
      head.appendChild(nameEl);
      head.appendChild(badge);

      var desc = document.createElement('p');
      desc.className = 'prompt-card-desc muted';
      desc.textContent = p.description || '';

      var actions = document.createElement('div');
      actions.className = 'prompt-card-actions';
      var use = document.createElement('button');
      use.type = 'button';
      use.className = 'btn-secondary mini-btn prompt-use-btn';
      use.textContent = 'Use';
      var dup = document.createElement('button');
      dup.type = 'button';
      dup.className = 'btn-secondary mini-btn prompt-dup-btn';
      dup.textContent = 'Duplicate';
      actions.appendChild(use);
      actions.appendChild(dup);
      if (!p.is_builtin) {
        var del = document.createElement('button');
        del.type = 'button';
        del.className = 'mini-btn danger prompt-del-btn';
        del.textContent = 'Delete';
        actions.appendChild(del);
      }

      card.appendChild(head);
      card.appendChild(desc);
      card.appendChild(actions);
      list.appendChild(card);
    });
  }

  function loadPromptIntoEditor(p) {
    state.selectedPromptCardId = p.id;
    if (p.is_builtin) {
      state.editingPromptId = uuid();
      setVal('prompt-edit-name', (p.name || 'Prompt') + ' (Custom)');
    } else {
      state.editingPromptId = p.id;
      setVal('prompt-edit-name', p.name || '');
    }
    setVal('prompt-edit-desc', p.description || '');
    setVal('prompt-edit-content', p.content || '');
    setChecked('prompt-edit-default', state.prefs.default_prompt_id === p.id);
    var st = el('prompt-status');
    if (st) {
      st.textContent = p.is_builtin ? 'Editing a copy of a built-in prompt' : 'Editing saved prompt';
    }
    renderPromptList();
  }

  async function savePromptFromEditor() {
    var nameEl = el('prompt-edit-name');
    var descEl = el('prompt-edit-desc');
    var contentEl = el('prompt-edit-content');
    var defEl = el('prompt-edit-default');
    if (!nameEl || !contentEl) return null;
    var name = nameEl.value.trim();
    var content = contentEl.value.trim();
    if (!name) {
      toast('Prompt name is required');
      return null;
    }
    if (!content) {
      toast('Prompt content is required');
      return null;
    }
    var existing = null;
    for (var i = 0; i < state.prompts.length; i++) {
      if (state.prompts[i].id === state.editingPromptId) { existing = state.prompts[i]; break; }
    }
    var preset = {
      id: state.editingPromptId || uuid(),
      name: name,
      content: content,
      description: descEl ? descEl.value.trim() : '',
      is_builtin: false,
      created_at: existing ? (existing.created_at || 0) : 0,
      updated_at: 0
    };
    try {
      await api('/ui/prompts', { body: preset });
    } catch (e) {
      toast('Save failed: ' + e.message);
      return null;
    }
    state.editingPromptId = preset.id;
    if (defEl && defEl.checked) {
      state.prefs.default_prompt_id = preset.id;
      api('/ui/prefs', { method: 'PUT', body: state.prefs }).catch(function () { /* soft */ });
    }
    await loadPrompts();
    var st = el('prompt-status');
    if (st) st.textContent = 'Saved at ' + new Date().toLocaleTimeString();
    return preset;
  }

  async function duplicatePrompt(p, ev) {
    if (ev) ev.stopPropagation();
    var copy = {
      id: uuid(),
      name: (p.name || 'Prompt') + ' Copy',
      content: p.content || '',
      description: p.description || '',
      is_builtin: false,
      created_at: 0,
      updated_at: 0
    };
    try {
      await api('/ui/prompts', { body: copy });
      await loadPrompts();
      var np = null;
      for (var i = 0; i < state.prompts.length; i++) {
        if (state.prompts[i].id === copy.id) { np = state.prompts[i]; break; }
      }
      if (np) loadPromptIntoEditor(np);
      toast('Prompt duplicated');
    } catch (e) {
      toast('Duplicate failed: ' + e.message);
    }
  }

  async function deletePrompt(p, ev) {
    if (ev) ev.stopPropagation();
    if (!window.confirm('Delete this prompt?')) return;
    try {
      await api('/ui/prompts/' + encodeURIComponent(p.id), { method: 'DELETE' });
      var sel = el('prompt-select');
      if (sel && sel.value === p.id) sel.value = '__default';
      if (state.selectedPromptCardId === p.id) state.selectedPromptCardId = null;
      if (state.editingPromptId === p.id) state.editingPromptId = null;
      await loadPrompts();
      toast('Prompt deleted');
    } catch (e) {
      toast('Delete failed: ' + e.message);
    }
  }

  function bindPromptList() {
    var list = el('prompt-list');
    if (!list) return;
    list.addEventListener('click', function (ev) {
      var card = ev.target.closest ? ev.target.closest('.prompt-card') : null;
      if (!card) return;
      var id = card.dataset.promptId;
      var p = null;
      for (var i = 0; i < state.prompts.length; i++) {
        if (state.prompts[i].id === id) { p = state.prompts[i]; break; }
      }
      if (!p) return;
      if (ev.target.closest('.prompt-del-btn')) { deletePrompt(p, ev); return; }
      if (ev.target.closest('.prompt-dup-btn')) { duplicatePrompt(p, ev); return; }
      if (ev.target.closest('.prompt-use-btn')) {
        var sel = el('prompt-select');
        if (sel) sel.value = p.id;
        updateActivePromptBar();
        switchView('chat');
        toast('System prompt activated');
        return;
      }
      loadPromptIntoEditor(p);
    });
  }

  // ---------- API keys and snippets ----------

  function maskKey(k) {
    var s = String(k == null ? '' : k);
    if (s.length <= 12) return s;
    return s.slice(0, 8) + '****' + s.slice(-4);
  }

  function renderKeys(keys) {
    var host = el('keys-list');
    if (!host) return;
    host.innerHTML = '';
    if (!keys.length) {
      var empty = document.createElement('div');
      empty.className = 'muted';
      empty.textContent = 'No keys yet.';
      host.appendChild(empty);
      return;
    }
    keys.forEach(function (k) {
      var row = document.createElement('div');
      row.className = 'key-row';
      var info = document.createElement('div');
      info.className = 'key-info';
      var nameEl = document.createElement('strong');
      nameEl.textContent = k.name || 'key';
      var keyLine = document.createElement('div');
      keyLine.className = 'muted mono';
      keyLine.textContent = maskKey(k.api_key);
      var expLine = document.createElement('div');
      expLine.className = 'muted';
      var exp = Number(k.expires_at);
      expLine.textContent = (exp > 0)
        ? ('expires ' + new Date(exp * 1000).toLocaleDateString())
        : 'no expiry';
      info.appendChild(nameEl);
      info.appendChild(keyLine);
      info.appendChild(expLine);
      var btn = document.createElement('button');
      btn.type = 'button';
      btn.className = 'mini-btn danger key-revoke-btn';
      btn.dataset.id = String(k.id == null ? '' : k.id);
      btn.textContent = 'Revoke';
      row.appendChild(info);
      row.appendChild(btn);
      host.appendChild(row);
    });
  }

  async function loadKeys() {
    try {
      var j = await api('/ui/keys');
      var list = Array.isArray(j) ? j : ((j && (j.data || j.keys)) || []);
      renderKeys(list);
    } catch (e) {
      renderKeys([]);
      toast('Could not load keys: ' + e.message);
    }
  }

  function shellQuoteSingle(s) {
    return String(s).replace(/'/g, "'\\''");
  }

  function buildSnippet() {
    var url = String(getVal('snippet-url', '')).replace(/\/+$/, '');
    var key = getVal('snippet-key', '') || 'lfai_REPLACE_WITH_YOUR_KEY';
    var model = getVal('snippet-model', '') || 'lfm3';
    var prompt = getVal('snippet-prompt', '') || 'Hello!';
    var lang = state.snippetLang;
    var promptLit = JSON.stringify(prompt);
    if (lang === 'python') {
      return 'from openai import OpenAI\n\n' +
        'client = OpenAI(\n' +
        '    base_url=' + JSON.stringify(url) + ',\n' +
        '    api_key=' + JSON.stringify(key) + ',\n' +
        ')\n\n' +
        'resp = client.chat.completions.create(\n' +
        '    model=' + JSON.stringify(model) + ',\n' +
        '    messages=[{"role": "user", "content": ' + promptLit + '}],\n' +
        '    max_tokens=256,\n' +
        ')\n' +
        'print(resp.choices[0].message.content)\n';
    }
    if (lang === 'curl') {
      var body = JSON.stringify({
        model: model,
        messages: [{ role: 'user', content: prompt }],
        max_tokens: 256
      });
      return 'curl -s -X POST "' + url + '/chat/completions" \\\n' +
        '  -H "Authorization: Bearer ' + key + '" \\\n' +
        '  -H "Content-Type: application/json" \\\n' +
        "  -d '" + shellQuoteSingle(body) + "'\n";
    }
    if (lang === 'javascript') {
      return 'async function chat() {\n' +
        '  const res = await fetch(' + JSON.stringify(url + '/chat/completions') + ', {\n' +
        '    method: "POST",\n' +
        '    headers: {\n' +
        '      "Authorization": "Bearer ' + key + '",\n' +
        '      "Content-Type": "application/json"\n' +
        '    },\n' +
        '    body: JSON.stringify({\n' +
        '      model: ' + JSON.stringify(model) + ',\n' +
        '      messages: [{ role: "user", content: ' + promptLit + '}],\n' +
        '      max_tokens: 256\n' +
        '    })\n' +
        '  });\n' +
        '  const data = await res.json();\n' +
        '  console.log(data.choices[0].message.content);\n' +
        '}\n\n' +
        'chat();\n';
    }
    // langchain
    return '# pip install langchain-openai\n' +
      'from langchain_openai import ChatOpenAI\n\n' +
      'llm = ChatOpenAI(\n' +
      '    model=' + JSON.stringify(model) + ',\n' +
      '    base_url=' + JSON.stringify(url) + ',\n' +
      '    api_key=' + JSON.stringify(key) + ',\n' +
      '    temperature=0.2,\n' +
      ')\n' +
      'print(llm.invoke(' + promptLit + ').content)\n';
  }

  function renderSnippet() {
    var code = el('snippet-code');
    if (code) code.textContent = buildSnippet();
  }

  function showSnippetResult(text) {
    var box = el('snippet-result');
    if (!box) return;
    box.textContent = String(text);
    box.classList.remove('hidden');
  }

  function formatChatResponse(j) {
    if (!j) return '';
    if (typeof j.response === 'string') {
      var inner = j.response;
      try {
        var data = JSON.parse(inner);
        if (data.choices && data.choices[0] && data.choices[0].message) {
          return 'HTTP ' + (j.status || 200) + '\n\n' + data.choices[0].message.content;
        }
        return 'HTTP ' + (j.status || 200) + '\n\n' + JSON.stringify(data, null, 2);
      } catch (e) {
        return 'HTTP ' + (j.status || 200) + '\n\n' + inner;
      }
    }
    return JSON.stringify(j, null, 2);
  }

  async function createKey() {
    var nameEl = el('key-name');
    var expEl = el('key-expiry');
    var name = nameEl ? nameEl.value.trim() : '';
    if (!name) {
      toast('Enter a key name first');
      return;
    }
    var days = expEl ? Number(expEl.value) : 30;
    if (isNaN(days) || days <= 0) days = 30;
    try {
      var j = await api('/ui/keys', { body: { name: name, expires_days: days } });
      state.newKey = (j && j.api_key) || '';
      var reveal = el('key-reveal');
      if (reveal) reveal.classList.remove('hidden');
      var plain = el('key-plaintext');
      if (plain) plain.textContent = state.newKey;
      setVal('snippet-key', state.newKey);
      renderSnippet();
      await loadKeys();
      toast('API key generated');
    } catch (e) {
      toast('Key generation failed: ' + e.message);
    }
  }

  async function revokeKey(id, ev) {
    if (ev) ev.stopPropagation();
    if (!id) return;
    if (!window.confirm('Revoke this API key?')) return;
    try {
      await api('/ui/keys/' + encodeURIComponent(id), { method: 'DELETE' });
      await loadKeys();
      toast('Key revoked');
    } catch (e) {
      toast('Revoke failed: ' + e.message);
    }
  }

  async function testNewKey() {
    var key = state.newKey || getVal('snippet-key', '');
    if (!key) {
      toast('No key to test');
      return;
    }
    try {
      var j = await api('/ui/keys/test', { body: { key: key } });
      showSnippetResult(JSON.stringify(j, null, 2));
      if (j && j.ok) toast('Key test passed');
      else toast('Key test failed: ' + ((j && (j.detail || j.status)) || 'unknown'));
    } catch (e) {
      showSnippetResult('Error: ' + e.message);
      toast('Key test failed');
    }
  }

  async function runSnippetTest() {
    var key = getVal('snippet-key', '');
    var model = getVal('snippet-model', '') || 'lfm3';
    var prompt = getVal('snippet-prompt', '') || 'Hello!';
    if (!key) {
      toast('Paste or generate an API key first');
      return;
    }
    try {
      var j = await api('/ui/keys/test-chat', { body: { key: key, model: model, prompt: prompt } });
      showSnippetResult(formatChatResponse(j));
      if (j && j.ok) toast('Live test passed');
      else toast('Live test failed (HTTP ' + ((j && j.status) || '?') + ')');
    } catch (e) {
      showSnippetResult('Error: ' + e.message);
      toast('Live test failed');
    }
  }

  function bindSnippetTabs() {
    var tabs = document.querySelectorAll('.snip-tab');
    Array.prototype.forEach.call(tabs, function (btn) {
      btn.addEventListener('click', function () {
        state.snippetLang = btn.dataset.lang || 'python';
        Array.prototype.forEach.call(tabs, function (b) {
          b.classList.toggle('active', b === btn);
        });
        renderSnippet();
      });
    });
  }

  // ---------- export ----------

  function exportMarkdown() {
    if (state.messages.length === 0) {
      toast('Nothing to export');
      return;
    }
    var md = '# ' + (state.threadTitle || 'Chat') + '\n\n';
    state.messages.forEach(function (m) {
      var who = m.role === 'user' ? 'User' : (m.role === 'error' ? 'Error' : 'Assistant');
      md += '## ' + who + '\n\n' + (m.content || '') + '\n\n';
    });
    try {
      var blob = new Blob([md], { type: 'text/markdown' });
      var a = document.createElement('a');
      a.href = URL.createObjectURL(blob);
      a.download = String(state.threadTitle || 'chat').replace(/[^\w.-]+/g, '_') + '.md';
      document.body.appendChild(a);
      a.click();
      setTimeout(function () {
        URL.revokeObjectURL(a.href);
        if (a.parentNode) a.parentNode.removeChild(a);
      }, 500);
    } catch (e) {
      toast('Export failed');
    }
  }

  // ---------- event wiring ----------

  function bindEvents() {
    // nav
    ['nav-chat', 'nav-prompts', 'nav-api'].forEach(function (id) {
      var btn = el(id);
      if (!btn) return;
      btn.addEventListener('click', function () {
        switchView(btn.dataset.view || 'chat');
      });
    });

    // sidebar
    var btnToggle = el('btn-toggle-sidebar');
    if (btnToggle) btnToggle.addEventListener('click', toggleSidebar);
    var btnNew = el('btn-new-chat');
    if (btnNew) btnNew.addEventListener('click', function () { startNewChat(); });
    var searchChats = el('search-chats');
    if (searchChats) searchChats.addEventListener('input', renderThreadList);
    bindThreadListProxy();

    // chat toolbar
    var btnParams = el('btn-params');
    if (btnParams) {
      btnParams.addEventListener('click', function () {
        var panel = el('params-panel');
        if (panel) panel.classList.toggle('hidden');
      });
    }
    var btnExport = el('btn-export-md');
    if (btnExport) btnExport.addEventListener('click', exportMarkdown);
    var btnClear = el('btn-clear-chat');
    if (btnClear) btnClear.addEventListener('click', function () {
      startNewChat();
      toast('Started new chat');
    });
    var promptSel = el('prompt-select');
    if (promptSel) promptSel.addEventListener('change', updateActivePromptBar);
    var btnDetach = el('btn-detach-prompt');
    if (btnDetach) btnDetach.addEventListener('click', function () {
      var sel = el('prompt-select');
      if (sel) sel.value = '';
      updateActivePromptBar();
    });
    var btnEditActive = el('btn-edit-active-prompt');
    if (btnEditActive) btnEditActive.addEventListener('click', function () {
      var sel = el('prompt-select');
      var v = sel ? sel.value : '';
      if (!v) return;
      if (v === '__default') {
        openPrefsModal();
        return;
      }
      var p = null;
      for (var i = 0; i < state.prompts.length; i++) {
        if (state.prompts[i].id === v) { p = state.prompts[i]; break; }
      }
      if (p) {
        loadPromptIntoEditor(p);
        switchView('prompts');
      }
    });

    // param sliders
    var pTemp = el('param-temp');
    if (pTemp) pTemp.addEventListener('input', function () {
      var span = el('param-temp-val');
      if (span) span.textContent = pTemp.value;
    });
    var pTopp = el('param-topp');
    if (pTopp) pTopp.addEventListener('input', function () {
      var span = el('param-topp-val');
      if (span) span.textContent = pTopp.value;
    });

    // welcome suggestions
    Array.prototype.forEach.call(document.querySelectorAll('.suggestion-card'), function (card) {
      card.addEventListener('click', function () {
        var input = el('prompt-input');
        if (input) input.value = card.dataset.prompt || '';
        sendMessage();
      });
    });

    // composer
    var input = el('prompt-input');
    if (input) {
      input.addEventListener('input', function () {
        autoResizeInput();
        updateTokenMeter();
      });
      input.addEventListener('keydown', function (e) {
        if (e.key !== 'Enter' || e.shiftKey || e.isComposing) return;
        var sendOnEnter = state.prefs.send_on_enter !== false;
        var explicit = e.ctrlKey || e.metaKey;
        if ((sendOnEnter && !explicit) || explicit) {
          e.preventDefault();
          sendMessage();
        }
      });
    }
    var btnSend = el('btn-send');
    if (btnSend) btnSend.addEventListener('click', sendMessage);
    var btnStop = el('btn-stop');
    if (btnStop) btnStop.addEventListener('click', function () {
      if (state.abortController) state.abortController.abort();
    });
    var btnAttach = el('btn-attach');
    if (btnAttach) btnAttach.addEventListener('click', function () {
      var fi = el('file-input');
      if (fi) fi.click();
    });
    var fileInput = el('file-input');
    if (fileInput) fileInput.addEventListener('change', function () {
      handleFilePick(fileInput.files).then(function () {
        fileInput.value = '';
      });
    });
    var chips = el('attach-chips');
    if (chips) {
      chips.addEventListener('click', function (ev) {
        if (ev.target && ev.target.closest && ev.target.closest('.chip-remove')) {
          var i = parseInt(ev.target.closest('.chip-remove').dataset.i, 10);
          if (!isNaN(i) && i >= 0 && i < state.attachments.length) {
            state.attachments.splice(i, 1);
            renderAttachChips();
            updateTokenMeter();
          }
        }
      });
    }
    var ttsStop = el('btn-tts-stop');
    if (ttsStop) ttsStop.addEventListener('click', function () {
      if (window.speechSynthesis) window.speechSynthesis.cancel();
      ttsStop.classList.add('hidden');
    });

    bindMessageActions();

    // zen
    var btnZen = el('btn-zen');
    if (btnZen) btnZen.addEventListener('click', function () { setZen(true); });
    var btnExitZen = el('btn-exit-zen');
    if (btnExitZen) btnExitZen.addEventListener('click', function () { setZen(false); });

    // prefs modal
    var btnPrefs = el('btn-prefs');
    if (btnPrefs) btnPrefs.addEventListener('click', openPrefsModal);
    var btnClosePrefs = el('btn-close-prefs');
    if (btnClosePrefs) btnClosePrefs.addEventListener('click', closePrefsModal);
    var modal = el('prefs-modal');
    if (modal) {
      modal.addEventListener('click', function (e) {
        if (e.target === modal) closePrefsModal();
      });
    }
    var prefTemp = el('pref-temperature');
    if (prefTemp) prefTemp.addEventListener('input', function () {
      var span = el('pref-temperature-val');
      if (span) span.textContent = prefTemp.value;
    });
    var prefTopp = el('pref-top-p');
    if (prefTopp) prefTopp.addEventListener('input', function () {
      var span = el('pref-top-p-val');
      if (span) span.textContent = prefTopp.value;
    });
    var prefFont = el('pref-font-size');
    if (prefFont) prefFont.addEventListener('input', function () {
      var span = el('pref-font-size-val');
      if (span) span.textContent = prefFont.value;
    });
    var btnSavePrefs = el('btn-save-prefs');
    if (btnSavePrefs) btnSavePrefs.addEventListener('click', function () {
      var p = readPrefsForm();
      applyPrefs(p, true);
      var st = el('prefs-status');
      if (st) st.textContent = 'Saved';
      toast('Preferences saved');
      closePrefsModal();
    });
    var btnResetPrefs = el('btn-reset-prefs');
    if (btnResetPrefs) btnResetPrefs.addEventListener('click', function () {
      var defaults = Object.assign({}, DEFAULT_PREFS);
      defaults.default_model = state.defaultModel || 'lfm3';
      fillPrefsForm(defaults);
      applyPrefs(defaults, true);
      toast('Reset to defaults');
    });
    var btnRefreshGpu = el('btn-refresh-gpu');
    if (btnRefreshGpu) btnRefreshGpu.addEventListener('click', refreshGpu);

    // prompt studio
    var btnNewPrompt = el('btn-new-prompt');
    if (btnNewPrompt) btnNewPrompt.addEventListener('click', function () {
      state.editingPromptId = uuid();
      state.selectedPromptCardId = null;
      setVal('prompt-edit-name', '');
      setVal('prompt-edit-desc', '');
      setVal('prompt-edit-content', '');
      setChecked('prompt-edit-default', false);
      var st = el('prompt-status');
      if (st) st.textContent = 'New unsaved prompt';
      renderPromptList();
      var nameEl = el('prompt-edit-name');
      if (nameEl) nameEl.focus();
    });
    var searchPrompts = el('search-prompts');
    if (searchPrompts) searchPrompts.addEventListener('input', renderPromptList);
    bindPromptList();
    var btnSavePrompt = el('btn-save-prompt');
    if (btnSavePrompt) btnSavePrompt.addEventListener('click', async function () {
      var p = await savePromptFromEditor();
      if (p) toast('Prompt saved');
    });
    var btnApplyPrompt = el('btn-apply-prompt');
    if (btnApplyPrompt) btnApplyPrompt.addEventListener('click', async function () {
      var p = await savePromptFromEditor();
      if (p) {
        var sel = el('prompt-select');
        if (sel) sel.value = p.id;
        updateActivePromptBar();
        switchView('chat');
        toast('Prompt saved and applied to chat');
      }
    });
    var btnInsertVar = el('btn-insert-variable');
    if (btnInsertVar) btnInsertVar.addEventListener('click', function () {
      var ta = el('prompt-edit-content');
      if (!ta) return;
      var start = ta.selectionStart == null ? ta.value.length : ta.selectionStart;
      var end = ta.selectionEnd == null ? start : ta.selectionEnd;
      if (typeof ta.setRangeText === 'function') {
        ta.setRangeText('{{input}}', start, end, 'end');
      } else {
        ta.value = ta.value.slice(0, start) + '{{input}}' + ta.value.slice(end);
        ta.selectionStart = ta.selectionEnd = start + 9;
      }
      ta.focus();
    });

    // api and keys
    var btnCreateKey = el('btn-create-key');
    if (btnCreateKey) btnCreateKey.addEventListener('click', createKey);
    var keysList = el('keys-list');
    if (keysList) {
      keysList.addEventListener('click', function (ev) {
        var btn = ev.target.closest ? ev.target.closest('.key-revoke-btn') : null;
        if (btn) revokeKey(btn.dataset.id, ev);
      });
    }
    var btnCopyKey = el('btn-copy-key');
    if (btnCopyKey) btnCopyKey.addEventListener('click', function () {
      var plain = el('key-plaintext');
      if (plain) copyText(plain.textContent);
      toast('Key copied');
    });
    var btnUseKey = el('btn-use-key-snippets');
    if (btnUseKey) btnUseKey.addEventListener('click', function () {
      setVal('snippet-key', state.newKey || '');
      renderSnippet();
      var code = el('snippet-code');
      if (code && code.scrollIntoView) {
        code.scrollIntoView({ behavior: 'smooth', block: 'center' });
      }
    });
    var btnTestKey = el('btn-test-new-key');
    if (btnTestKey) btnTestKey.addEventListener('click', testNewKey);
    ['snippet-url', 'snippet-key', 'snippet-model', 'snippet-prompt'].forEach(function (id) {
      var node = el(id);
      if (node) node.addEventListener('input', renderSnippet);
    });
    bindSnippetTabs();
    var btnCopySnippet = el('btn-copy-snippet');
    if (btnCopySnippet) btnCopySnippet.addEventListener('click', function () {
      var code = el('snippet-code');
      if (code) {
        copyText(code.textContent);
        toast('Snippet copied');
      }
    });
    var btnRunSnippet = el('btn-run-snippet');
    if (btnRunSnippet) btnRunSnippet.addEventListener('click', runSnippetTest);

    // global keyboard shortcuts
    document.addEventListener('keydown', function (e) {
      var target = e.target;
      var typing = target && (target.tagName === 'TEXTAREA' || target.tagName === 'INPUT' ||
        target.isContentEditable);
      if (e.key === 'Escape') {
        var modalEl = el('prefs-modal');
        if (modalEl && !modalEl.classList.contains('hidden')) {
          closePrefsModal();
        } else if (state.zen) {
          setZen(false);
        } else if (window.innerWidth < 860) {
          var sidebar = el('sidebar');
          if (sidebar) sidebar.classList.add('collapsed');
          document.body.classList.add('sidebar-collapsed');
        }
        return;
      }
      if (e.ctrlKey && e.shiftKey && e.key && e.key.toLowerCase() === 'z') {
        e.preventDefault();
        setZen(!state.zen);
        return;
      }
      if (e.ctrlKey && !e.shiftKey && !e.altKey && e.key && e.key.toLowerCase() === 'b') {
        if (target && target.isContentEditable) return;
        e.preventDefault();
        toggleSidebar();
        return;
      }
      if (e.ctrlKey && !e.shiftKey && !e.altKey && e.key && e.key.toLowerCase() === 'k') {
        e.preventDefault();
        switchView('chat');
        var sc = el('search-chats');
        if (sc) sc.focus();
        return;
      }
      if (e.altKey && !e.ctrlKey && !e.metaKey && !e.shiftKey && e.key && e.key.toLowerCase() === 'n') {
        e.preventDefault();
        startNewChat();
        return;
      }
      if (typing) return;
    });
  }

  function bindThreadListProxy() {
    var list = el('thread-list');
    if (!list) return;
    list.addEventListener('click', function (ev) {
      var item = ev.target.closest ? ev.target.closest('.thread-item') : null;
      if (!item) return;
      var id = item.dataset.threadId;
      if (ev.target.closest('.thread-delete-btn')) {
        deleteThread(id, ev);
        return;
      }
      if (ev.target.closest('.thread-rename-btn')) {
        renameThread(id, ev);
        return;
      }
      openThread(id);
    });
  }

  // ---------- init ----------

  function populateModelOptions() {
    var preferred = (state.prefs && state.prefs.default_model) || state.defaultModel || 'lfm3';
    ['model-select', 'snippet-model', 'pref-default-model'].forEach(function (id) {
      var sel = el(id);
      if (!sel) return;
      sel.innerHTML = '';
      state.models.forEach(function (m) {
        var o = document.createElement('option');
        o.value = m;
        o.textContent = m;
        sel.appendChild(o);
      });
      if (hasOption(sel, preferred)) sel.value = preferred;
    });
  }

  async function init() {
    bindEvents();
    var results = await Promise.allSettled([
      api('/ui/models'),
      api('/ui/prefs'),
      api('/ui/prompts'),
      api('/ui/threads'),
      api('/ui/gpu')
    ]);
    function val(i) {
      return results[i].status === 'fulfilled' ? results[i].value : null;
    }
    var modelsJ = val(0);
    var prefsJ = val(1);
    var promptsJ = val(2);
    var threadsJ = val(3);
    var gpuJ = val(4);

    state.models = (modelsJ && Array.isArray(modelsJ.models) && modelsJ.models.length)
      ? modelsJ.models : ['lfm3'];
    if (modelsJ && modelsJ.default_model) state.defaultModel = modelsJ.default_model;
    populateModelOptions();

    var merged = Object.assign({}, DEFAULT_PREFS);
    if (prefsJ && typeof prefsJ === 'object') {
      Object.keys(DEFAULT_PREFS).forEach(function (k) {
        if (prefsJ[k] !== undefined && prefsJ[k] !== null) merged[k] = prefsJ[k];
      });
    }
    state.prompts = Array.isArray(promptsJ) ? promptsJ : [];
    state.threads = Array.isArray(threadsJ) ? threadsJ : [];

    applyPrefs(merged, false);
    populatePromptOptions();
    updateActivePromptBar();
    renderThreadList();
    renderMessages();
    renderAttachChips();
    renderPromptList();
    renderSnippet();
    updateTokenMeter();
    updateComposerHint();

    var pill = el('gpu-status-pill');
    if (pill) pill.textContent = (gpuJ && gpuJ.gpu) ? gpuJ.gpu : 'GPU status unavailable';
    var gpuInfo = el('pref-gpu-info');
    if (gpuInfo) gpuInfo.textContent = (gpuJ && gpuJ.gpu) ? gpuJ.gpu : 'GPU status unavailable';

    if (results[0].status === 'rejected') toast('Could not load models');
    if (results[3].status === 'rejected') toast('Could not load chat history');
  }

  if (document.readyState === 'loading') {
    document.addEventListener('DOMContentLoaded', function () { init(); });
  } else {
    init();
  }
})();