//! Root Leptos application component.

use leptos::prelude::*;

const CSS: &str = r#"
body { margin: 0; background: #0d1117; color: #e6edf3; font-family: system-ui, sans-serif; }
.wrap { max-width: 920px; margin: 0 auto; padding: 24px; }
header { display: flex; align-items: center; gap: 12px; margin-bottom: 18px; }
h1 { font-size: 24px; margin: 0; }
.badge { background: #1f6feb; color: white; padding: 3px 10px; border-radius: 12px; font-size: 12px; }
.cards { display: grid; grid-template-columns: repeat(auto-fit, minmax(260px, 1fr)); gap: 12px; margin-bottom: 16px; }
.card, .panel { background: #161b22; border: 1px solid #30363d; border-radius: 10px; padding: 14px; margin-bottom: 12px; }
.card-title { font-size: 12px; text-transform: uppercase; color: #8b949e; margin-bottom: 6px; }
a { color: #58a6ff; text-decoration: none; }
select, textarea { width: 100%; box-sizing: border-box; background: #0d1117; color: #e6edf3; border: 1px solid #30363d; border-radius: 8px; padding: 10px; font-size: 14px; margin-top: 6px; }
button { background: #238636; color: white; border: 0; border-radius: 8px; padding: 10px 16px; font-weight: 600; cursor: pointer; margin-top: 8px; }
button.secondary { background: #30363d; margin-left: 8px; }
button:disabled { opacity: 0.5; }
.log { min-height: 260px; max-height: 440px; overflow-y: auto; border: 1px solid #21262d; border-radius: 8px; padding: 12px; background: #0d1117; }
.msg { padding: 8px 10px; margin-bottom: 8px; border-radius: 8px; white-space: pre-wrap; }
.msg.user { background: #1f2d3d; }
.msg.assistant { background: #16281c; }
.msg.error { background: #3d1618; color: #ff7b72; }
.muted { color: #8b949e; font-size: 13px; }
"#;

const JS: &str = r#"
const history = [];
function el(id){ return document.getElementById(id); }
function addMsg(role, text){
  const d = document.createElement('div');
  d.className = 'msg ' + role;
  d.textContent = role + ': ' + text;
  el('chatLog').appendChild(d);
  el('chatLog').scrollTop = 999999;
}
el('sendBtn').addEventListener('click', function(){
  const prompt = el('prompt').value.trim();
  if(!prompt){ return; }
  const model = el('model').value;
  history.push({role:'user', content:prompt});
  addMsg('user', prompt);
  el('prompt').value = '';
  el('status').textContent = 'Generating...';
  el('sendBtn').disabled = true;
  fetch('/ui/chat', {
    method:'POST',
    headers:{'Content-Type':'application/json'},
    body:JSON.stringify({model:model, messages:history, max_tokens:256, temperature:0.2})
  })
  .then(function(r){ return r.json().then(function(j){ return {ok:r.ok, body:j}; }); })
  .then(function(res){
    el('status').textContent = '';
    el('sendBtn').disabled = false;
    if(res.ok && res.body.choices && res.body.choices.length){
      const txt = res.body.choices[0].message.content;
      history.push({role:'assistant', content:txt});
      addMsg('assistant', txt);
    } else {
      addMsg('error', JSON.stringify(res.body));
    }
  })
  .catch(function(e){
    el('status').textContent = String(e);
    el('sendBtn').disabled = false;
  });
});
el('embBtn').addEventListener('click', function(){
  el('embOut').textContent = 'Embedding on GPU...';
  fetch('/ui/embeddings', {
    method:'POST',
    headers:{'Content-Type':'application/json'},
    body:JSON.stringify({model:'text-embeddings', input: el('prompt').value.trim() || 'CowabungaAI GPU test'})
  })
  .then(function(r){ return r.json(); })
  .then(function(j){
    if(j.data && j.data[0]){
      const v = j.data[0].embedding;
      el('embOut').textContent = 'Vector dims: ' + v.length + ' | first 5: ' + v.slice(0,5).join(', ');
    } else {
      el('embOut').textContent = JSON.stringify(j);
    }
  })
  .catch(function(e){ el('embOut').textContent = String(e); });
});
"#;

#[component]
pub fn App(
    gpu_info: String,
    api_status: String,
    models: Vec<String>,
    default_model: String,
    api_docs_url: String,
) -> impl IntoView {
    let options = models
        .into_iter()
        .map(|m| {
            let selected = m == default_model;
            let val = m.clone();
            let label = m;
            view! { <option value=val selected=selected>{label}</option> }
        })
        .collect::<Vec<_>>();

    view! {
        <style>{CSS}</style>
        <main class="wrap">
            <header>
                <h1>"CowabungaAI"</h1>
                <span class="badge">"Rust Leptos SSR"</span>
            </header>
            <div class="cards">
                <div class="card">
                    <div class="card-title">"Node GPU"</div>
                    <div>{gpu_info}</div>
                </div>
                <div class="card">
                    <div class="card-title">"API connection"</div>
                    <div>{api_status}</div>
                    <div style="margin-top:8px"><a href=api_docs_url target="_blank">"OpenAPI / Swagger docs"</a></div>
                </div>
            </div>
            <section class="panel">
                <label>"Model"</label>
                <select id="model">{options}</select>
                <div>
                    <button class="secondary" id="embBtn">"Embed prompt on GPU"</button>
                    <span class="muted" id="embOut" style="margin-left:12px"></span>
                </div>
            </section>
            <section class="panel">
                <div class="log" id="chatLog">
                    <div class="muted">"Send a message to chat with the GPU model backend."</div>
                </div>
                <textarea id="prompt" rows="3" placeholder="Type your message..."></textarea>
                <button id="sendBtn">"Send"</button>
                <span class="muted" id="status" style="margin-left:12px"></span>
            </section>
        </main>
        <script>{JS}</script>
    }
}
