(function () {
  'use strict';
  if (typeof document === 'undefined' || !document.body) return;

  var token = document.body.dataset ? document.body.dataset.shareToken || '' : '';
  if (!token) return;

  var pollTimer = null;
  var stopped = false;
  var pollInFlight = false;
  var lastMessagesSig = null;
  var lastModelText = null;
  var lastCommentsSig = null;

  function safeSourceUrl(raw) {
    if (typeof raw !== 'string' || !raw) return null;
    try {
      var u = new URL(raw);
      if (u.protocol === 'http:' || u.protocol === 'https:') return u.href;
    } catch (err) {}
    return null;
  }

  function el(tag, className, text) {
    var node = document.createElement(tag);
    if (className) node.className = className;
    if (text !== undefined && text !== null) node.textContent = String(text);
    return node;
  }

  function updateModelHeader(model) {
    var header = document.querySelector('.share-header');
    if (!header) return;
    var modelEl = header.querySelector('.share-model');
    var text = model ? 'Model: ' + model : '';
    if (text === lastModelText && modelEl) return;
    lastModelText = text;
    if (!text) {
      if (modelEl) modelEl.textContent = '';
      return;
    }
    if (!modelEl) {
      modelEl = el('p', 'share-model', text);
      header.appendChild(modelEl);
    } else {
      modelEl.textContent = text;
    }
  }

  function renderMessages(messages, model) {
    var sig = JSON.stringify(messages || []);
    updateModelHeader(typeof model === 'string' ? model : '');
    if (sig === lastMessagesSig) return;
    lastMessagesSig = sig;

    var container = document.getElementById('shared-messages');
    if (!container) return;
    while (container.firstChild) container.removeChild(container.firstChild);

    if (!Array.isArray(messages)) return;
    messages.forEach(function (m) {
      if (!m || (m.role !== 'user' && m.role !== 'assistant')) return;
      var label = m.role === 'user' ? 'User' : 'Assistant';
      var row = el('div', 'share-msg ' + m.role);
      row.appendChild(el('div', 'share-role', label));
      if (m.model) {
        row.appendChild(el('div', 'share-msg-model', String(m.model)));
      }
      var content = typeof m.content === 'string' ? m.content : '';
      row.appendChild(el('div', 'share-content share-plain', content));

      if (typeof m.reasoning === 'string' && m.reasoning) {
        var details = el('details', 'thinking');
        details.appendChild(el('summary', '', 'Thinking'));
        details.appendChild(el('div', 'share-content thinking-body share-plain', m.reasoning));
        row.appendChild(details);
      }

      if (Array.isArray(m.sources) && m.sources.length) {
        var sourcesRow = el('div', 'share-sources');
        m.sources.slice(0, 12).forEach(function (s, idx) {
          if (!s) return;
          var href = safeSourceUrl(s.url);
          if (!href) return;
          var a = el('a', 'share-source-link', s.title ? String(s.title) : '[' + (idx + 1) + '] ' + href);
          a.setAttribute('href', href);
          a.setAttribute('target', '_blank');
          a.setAttribute('rel', 'noopener noreferrer');
          sourcesRow.appendChild(a);
        });
        if (sourcesRow.childNodes.length) row.appendChild(sourcesRow);
      }

      container.appendChild(row);
    });
  }

  function formatCommentDate(createdAt) {
    if (typeof createdAt !== 'number' || !isFinite(createdAt)) return '';
    try {
      return new Date(createdAt).toLocaleString();
    } catch (err) {
      return '';
    }
  }

  function renderComments(comments) {
    var list = Array.isArray(comments) ? comments : [];
    var sig = JSON.stringify(list);
    if (sig === lastCommentsSig) return;
    lastCommentsSig = sig;

    var ul = document.getElementById('shared-comments-list');
    if (!ul) return;
    while (ul.firstChild) ul.removeChild(ul.firstChild);

    list.forEach(function (c) {
      if (!c) return;
      var item = el('li', 'share-comment-item');
      var head = el('div', 'share-comment-head');
      head.appendChild(el('span', 'share-comment-author', c.author || 'Guest'));
      head.appendChild(el('span', 'share-comment-date', formatCommentDate(c.created_at)));
      item.appendChild(head);
      item.appendChild(el('p', 'share-comment-body share-plain', c.body || ''));
      ul.appendChild(item);
    });
  }

  function updateLiveBadge(live) {
    var badge = document.getElementById('shared-live-badge');
    if (live && !badge) {
      badge = el('p', 'share-live-badge', 'Live view: updates automatically every 5 seconds.');
      badge.id = 'shared-live-badge';
      var header = document.querySelector('.share-header');
      if (header && header.parentNode) header.parentNode.insertBefore(badge, header.nextSibling);
    } else if (!live && badge) {
      badge.parentNode.removeChild(badge);
    }
  }

  function showRevokedNotice(message) {
    if (document.getElementById('shared-revoked-note')) return;
    var note = el('div', 'share-revoked-note', message);
    note.id = 'shared-revoked-note';
    note.setAttribute('role', 'status');
    var container = document.querySelector('.share-container');
    var header = document.querySelector('.share-header');
    if (container && header) container.insertBefore(note, header.nextSibling);
  }

  function fetchLatest() {
    if (stopped || pollInFlight) return Promise.resolve();
    pollInFlight = true;
    return fetch('/ui-api/public-shares/' + encodeURIComponent(token), {
      headers: { Accept: 'application/json' }
    }).then(function (resp) {
      if (resp.status === 404) {
        stopped = true;
        if (pollTimer !== null) clearInterval(pollTimer);
        pollTimer = null;
        showRevokedNotice('This shared chat is no longer available or has been revoked.');
        return null;
      }
      if (!resp.ok) return null;
      return resp.json().catch(function () { return null; });
    }).then(function (data) {
      if (!data) return;
      renderMessages(data.messages || [], data.model || '');
      renderComments(data.comments || []);
      updateLiveBadge(data.live === true);
    }).catch(function () {}).then(function () {
      pollInFlight = false;
    });
  }

  function pollTick() {
    if (stopped) return;
    if (typeof document.visibilityState === 'string' && document.visibilityState !== 'visible') return;
    if (document.hidden) return;
    fetchLatest();
  }

  var form = document.getElementById('shared-comment-form');
  if (form) {
    form.addEventListener('submit', function (ev) {
      ev.preventDefault();
      var authorInput = document.getElementById('shared-comment-author');
      var bodyInput = document.getElementById('shared-comment-body');
      var submitBtn = document.getElementById('shared-comment-submit');
      var statusEl = document.getElementById('shared-comment-status');
      var author = authorInput && authorInput.value ? authorInput.value.trim() : '';
      var body = bodyInput && bodyInput.value ? bodyInput.value.trim() : '';
      if (!body) {
        if (statusEl) statusEl.textContent = 'Comment cannot be empty';
        return;
      }
      if (body.length > 2000) {
        if (statusEl) statusEl.textContent = 'Comment must be at most 2000 characters';
        return;
      }
      if (submitBtn) submitBtn.disabled = true;
      if (statusEl) statusEl.textContent = 'Posting comment...';

      fetch('/ui-api/public-shares/' + encodeURIComponent(token) + '/comments', {
        method: 'POST',
        headers: { 'Content-Type': 'application/json', Accept: 'application/json' },
        body: JSON.stringify({ author: author || 'Guest', body: body })
      }).then(function (resp) {
        if (resp.ok) {
          if (bodyInput) bodyInput.value = '';
          if (statusEl) statusEl.textContent = 'Comment posted';
          return fetchLatest();
        }
        return resp.json().catch(function () { return null; }).then(function (data) {
          var msg = 'Could not post comment';
          if (data && data.error && typeof data.error.message === 'string' && data.error.message) {
            msg = data.error.message;
          } else if (data && typeof data.error === 'string' && data.error) {
            msg = data.error;
          }
          if (statusEl) statusEl.textContent = msg;
          return null;
        });
      }).catch(function () {
        if (statusEl) statusEl.textContent = 'Could not post comment';
      }).then(function () {
        if (submitBtn) submitBtn.disabled = false;
      });
    });
  }

  lastMessagesSig = JSON.stringify([]);
  pollTimer = setInterval(pollTick, 5000);
  document.addEventListener('visibilitychange', function () {
    if (document.visibilityState === 'visible') pollTick();
  });
  if (typeof window !== 'undefined') {
    window.addEventListener('pagehide', function () {
      if (pollTimer !== null) clearInterval(pollTimer);
      pollTimer = null;
    });
  }
})();
