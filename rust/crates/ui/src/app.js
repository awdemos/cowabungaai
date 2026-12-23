const messagesEl = document.getElementById('messages');
const emptyEl = document.getElementById('empty-state');
const modelSelect = document.getElementById('model');
const form = document.getElementById('composer');
const input = document.getElementById('prompt');
const sendBtn = document.getElementById('send');
const stopBtn = document.getElementById('stop');
const newChatBtn = document.getElementById('new-chat');
const defaultModel = modelSelect.getAttribute('data-default-model');

let history = [];
let controller = null;

async function loadModels() {
  try {
    const r = await fetch('/ui-api/models');
    const data = await r.json();
    modelSelect.innerHTML = '';
    const models = Array.isArray(data.data) ? data.data : [];
    const list = models.filter(m => m.id !== 'stub-model');
    for (const m of list) {
      const opt = document.createElement('option');
      opt.value = m.id;
      opt.textContent = m.id;
      if (m.id === defaultModel) opt.selected = true;
      modelSelect.appendChild(opt);
    }
    if (!list.length) {
      const opt = document.createElement('option');
      opt.value = defaultModel;
      opt.textContent = defaultModel;
      modelSelect.appendChild(opt);
    }
  } catch (e) {
    modelSelect.innerHTML = '';
    const opt = document.createElement('option');
    opt.value = defaultModel;
    opt.textContent = defaultModel;
    modelSelect.appendChild(opt);
  }
}

function addBubble(role, text) {
  if (emptyEl) emptyEl.remove();
  const div = document.createElement('div');
  div.className = 'msg ' + role;
  div.textContent = text;
  messagesEl.appendChild(div);
  messagesEl.scrollTop = messagesEl.scrollHeight;
  return div;
}

function setBusy(busy) {
  sendBtn.disabled = busy;
  stopBtn.disabled = !busy;
  input.disabled = busy;
}

stopBtn.addEventListener('click', () => {
  if (controller) controller.abort();
});

newChatBtn.addEventListener('click', () => {
  if (controller) controller.abort();
  history = [];
  messagesEl.innerHTML = '';
  const div = document.createElement('div');
  div.className = 'empty';
  div.id = 'empty-state';
  const h2 = document.createElement('h2');
  h2.textContent = 'New chat';
  const p = document.createElement('p');
  p.textContent = 'Ready for a fresh conversation.';
  div.appendChild(h2);
  div.appendChild(p);
  messagesEl.appendChild(div);
  input.focus();
});

input.addEventListener('keydown', (e) => {
  if (e.key === 'Enter' && !e.shiftKey) {
    e.preventDefault();
    form.requestSubmit();
  }
});

form.addEventListener('submit', async (e) => {
  e.preventDefault();
  const text = input.value.trim();
  if (!text || controller) return;
  input.value = '';
  history.push({ role: 'user', content: text });
  addBubble('user', text);
  const outDiv = addBubble('assistant', '');
  setBusy(true);
  controller = new AbortController();
  let full = '';

  try {
    const r = await fetch('/ui-api/chat', {
      method: 'POST',
      headers: { 'Content-Type': 'application/json' },
      body: JSON.stringify({ model: modelSelect.value, messages: history, stream: true }),
      signal: controller.signal,
    });
    if (!r.ok) {
      const errText = await r.text();
      outDiv.className = 'msg error';
      outDiv.textContent = 'Error ' + r.status + ': ' + errText.slice(0, 300);
      return;
    }
    const reader = r.body.getReader();
    const decoder = new TextDecoder();
    let buf = '';
    while (true) {
      const { value, done } = await reader.read();
      if (done) break;
      buf += decoder.decode(value, { stream: true });
      const lines = buf.split(/\r?\n/);
      buf = lines.pop() || '';
      for (const line of lines) {
        const trimmed = line.trim();
        if (!trimmed.startsWith('data:')) continue;
        const data = trimmed.slice(5).trim();
        if (!data || data === '[DONE]') continue;
        try {
          const chunk = JSON.parse(data);
          const delta = chunk.choices && chunk.choices[0] && chunk.choices[0].delta;
          const piece = delta && typeof delta.content === 'string' ? delta.content : '';
          if (piece) {
            full += piece;
            outDiv.textContent = full;
            messagesEl.scrollTop = messagesEl.scrollHeight;
          }
        } catch (_) {}
      }
    }
    history.push({ role: 'assistant', content: full });
  } catch (err) {
    if (err.name !== 'AbortError') {
      outDiv.className = 'msg error';
      outDiv.textContent = 'Request failed: ' + err.message;
    } else if (full) {
      history.push({ role: 'assistant', content: full });
    }
  } finally {
    controller = null;
    setBusy(false);
    input.focus();
  }
});

loadModels();
input.focus();
