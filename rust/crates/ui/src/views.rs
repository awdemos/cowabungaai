// views.rs - CowabungaAI Studio IndexPage markup.
//
// Wrapper/layout classes used here (styled in app.css):
//   topbar, brand, brand-badge, nav-tab, layout, sidebar, view, active,
//   chat-toolbar, chat-controls, params-panel, prompt-bar, messages,
//   welcome, suggestions-grid, suggestion-card, composer-wrap,
//   attach-chips, composer, composer-footer, studio-grid,
//   prompt-list-panel, prompt-editor-panel, api-grid, snippet-tabs,
//   modal, modal-card, modal-head, modal-body, modal-footer, field,
//   key-reveal, zen-exit-btn, toast-container, hidden, app-footer
// Shared contract classes used: btn-primary, btn-secondary, btn-send,
//   btn-stop, mini-btn, icon-btn, input, select, panel, panel-head,
//   btn-row, code-view, result-view, checkbox-row, muted, badge,
//   prompt-select, snip-tab
use leptos::prelude::*;

fn model_options(models: &[String], selected: &str) -> Vec<AnyView> {
    models
        .iter()
        .map(|m| {
            let val = m.clone();
            let is_selected = val == selected;
            let label = val.clone();
            view! { <option value=val selected=is_selected>{label}</option> }.into_any()
        })
        .collect()
}

#[component]
pub fn IndexPage(
    models: Vec<String>,
    default_model: String,
    gpu_info: String,
    api_base_public: String,
) -> impl IntoView {
    let model_select_opts = model_options(&models, &default_model);
    let snippet_model_opts = model_options(&models, &default_model);
    let pref_model_opts = model_options(&models, &default_model);
    let snippet_url = format!("{}/openai/v1", api_base_public.trim_end_matches('/'));

    view! {
        <div id="app" class="app">

            // Topbar
            <header id="topbar" class="topbar">
                <button id="btn-toggle-sidebar" type="button" class="icon-btn" title="Toggle sidebar" aria-label="Toggle sidebar"><svg width="16" height="16" viewBox="0 0 16 16" fill="none" stroke="currentColor" stroke-width="1.7" stroke-linecap="round"><path d="M2 4h12M2 8h12M2 12h12"/></svg></button>
                <a class="brand" href="/">"CowabungaAI"</a>
                <span class="brand-badge">"Studio"</span>
                <nav class="nav-tabs">
                    <button id="nav-chat" type="button" class="nav-tab active" data-view="chat">"Chat"</button>
                    <button id="nav-prompts" type="button" class="nav-tab" data-view="prompts">"Prompts"</button>
                    <button id="nav-api" type="button" class="nav-tab" data-view="api">"API & Keys"</button>
                </nav>
                <div class="topbar-right">
                    <button id="btn-zen" type="button" class="btn-secondary">"Zen"</button>
                    <button id="btn-prefs" type="button" class="btn-secondary">"Settings"</button>
                </div>
            </header>

            // Layout
            <div id="layout" class="layout">

                // Sidebar
                <aside id="sidebar" class="sidebar">
                    <button id="btn-new-chat" type="button" class="btn-primary">"+ New Chat"</button>
                    <input id="search-chats" class="input" type="search" placeholder="Search chats" />
                    <div id="thread-list" class="thread-list"></div>
                    <div class="sidebar-footer">
                        <div id="gpu-status-pill" class="gpu-status-pill muted">{gpu_info}</div>
                    </div>
                </aside>

                // Chat view
                <section id="view-chat" class="view active">
                    <div class="chat-toolbar">
                        <div id="chat-title-display" class="chat-title">"New Chat"</div>
                        <div class="chat-controls">
                            <select id="model-select" class="select">{model_select_opts}</select>
                            <select id="prompt-select" class="prompt-select">
                                <option value="__default">"Default prompt"</option>
                                <option value="">"No system prompt"</option>
                            </select>
                            <button id="btn-params" type="button" class="mini-btn">"Params"</button>
                            <button id="btn-export-md" type="button" class="mini-btn">"Export"</button>
                            <button id="btn-clear-chat" type="button" class="mini-btn">"Clear"</button>
                        </div>
                    </div>

                    <div id="params-panel" class="params-panel hidden">
                        <div class="field">
                            <label for="param-temp">"Temperature"</label>
                            <input id="param-temp" class="range" type="range" min="0" max="2" step="0.05" value="0.2" />
                            <span id="param-temp-val" class="muted">"0.2"</span>
                        </div>
                        <div class="field">
                            <label for="param-topp">"Top P"</label>
                            <input id="param-topp" class="range" type="range" min="0" max="1" step="0.05" value="1" />
                            <span id="param-topp-val" class="muted">"1"</span>
                        </div>
                        <div class="field">
                            <label for="param-max-tokens">"Max tokens"</label>
                            <input id="param-max-tokens" class="input" type="number" min="16" max="8192" value="512" />
                        </div>
                        <div id="token-meter" class="muted">"Est. tokens: 0"</div>
                    </div>

                    <div id="active-prompt-bar" class="prompt-bar hidden">
                        <span id="active-prompt-text" class="prompt-bar-text"></span>
                        <button id="btn-edit-active-prompt" type="button" class="mini-btn">"Edit"</button>
                        <button id="btn-detach-prompt" type="button" class="mini-btn">"Detach"</button>
                    </div>

                    <div id="messages" class="messages"></div>

                    <div id="welcome" class="welcome">
                        <h2>"How can I help you today?"</h2>
                        <p class="muted">"Pick a starter prompt below, or type your own in the composer."</p>
                        <div class="suggestions-grid">
                            <button type="button" class="suggestion-card" data-prompt="Write a Rust function with unit tests that parses a CSV line into a struct.">
                                <strong>"Code"</strong>
                                <span>"Write a Rust function with unit tests that parses a CSV line into a struct."</span>
                            </button>
                            <button type="button" class="suggestion-card" data-prompt="Explain async/await in Rust simply, with a small example.">
                                <strong>"Learn"</strong>
                                <span>"Explain async/await in Rust simply, with a small example."</span>
                            </button>
                            <button type="button" class="suggestion-card" data-prompt="Review this SQL query for performance: SELECT * FROM orders WHERE created_at > '2026-01-01' ORDER BY customer_id;">
                                <strong>"Review"</strong>
                                <span>"Review this SQL query for performance: SELECT * FROM orders WHERE created_at > '2026-01-01' ORDER BY customer_id;"</span>
                            </button>
                            <button type="button" class="suggestion-card" data-prompt="Draft a concise project status update for this week covering progress, blockers, and next steps.">
                                <strong>"Write"</strong>
                                <span>"Draft a concise project status update for this week covering progress, blockers, and next steps."</span>
                            </button>
                        </div>
                    </div>

                    <div class="composer-wrap">
                        <div id="attach-chips" class="attach-chips"></div>
                        <div class="composer">
                            <textarea id="prompt-input" rows="1" placeholder="Message LFM3..."></textarea>
                            <input id="file-input" type="file" class="hidden" multiple=true accept=".txt,.md,.json,.csv,.rs,.py,.js,.ts,.yaml,.yml,.toml,.sql,.sh,.html,.css,.log" />
                            <button id="btn-attach" type="button" class="icon-btn">"Attach"</button>
                            <button id="btn-tts-stop" type="button" class="icon-btn hidden">"Stop voice"</button>
                            <button id="btn-send" type="button" class="btn-send">"Send"</button>
                            <button id="btn-stop" type="button" class="btn-stop hidden">"Stop"</button>
                        </div>
                        <div class="composer-footer">
                            <span id="composer-hint" class="muted"></span>
                            <span class="muted">"Enter to send - Ctrl+B sidebar - Ctrl+Shift+Z Zen"</span>
                        </div>
                    </div>
                </section>

                // Prompt Studio view
                <section id="view-prompts" class="view hidden">
                    <div class="studio-grid">
                        <div class="prompt-list-panel panel">
                            <h2>"System Prompts"</h2>
                            <div class="btn-row">
                                <button id="btn-new-prompt" type="button" class="btn-primary">"+ New Prompt"</button>
                            </div>
                            <input id="search-prompts" class="input" type="search" placeholder="Filter prompts" />
                            <div id="prompt-list" class="prompt-list"></div>
                        </div>
                        <div class="prompt-editor-panel panel">
                            <div class="field">
                                <label for="prompt-edit-name">"Name"</label>
                                <input id="prompt-edit-name" class="input" type="text" placeholder="Prompt name" />
                            </div>
                            <div class="field">
                                <label for="prompt-edit-desc">"Description"</label>
                                <input id="prompt-edit-desc" class="input" type="text" placeholder="Description" />
                            </div>
                            <div class="field">
                                <label for="prompt-edit-content">"Content"</label>
                                <textarea id="prompt-edit-content" rows="14" placeholder="You are an expert..."></textarea>
                            </div>
                            <div class="field checkbox-row">
                                <input type="checkbox" id="prompt-edit-default" />
                                <label for="prompt-edit-default">"Use as default system prompt"</label>
                            </div>
                            <div class="btn-row">
                                <button id="btn-save-prompt" type="button" class="btn-primary">"Save Prompt"</button>
                                <button id="btn-apply-prompt" type="button" class="btn-secondary">"Save & Use in Chat"</button>
                                <button id="btn-insert-variable" type="button" class="btn-secondary">"Insert {{input}}"</button>
                            </div>
                            <div id="prompt-status" class="muted"></div>
                        </div>
                    </div>
                </section>

                // API & Keys view
                <section id="view-api" class="view hidden">
                    <div class="api-grid">
                        <div class="panel">
                            <div class="panel-head"><h2>"Generate API Key"</h2></div>
                            <div class="field">
                                <label for="key-name">"Key name"</label>
                                <input id="key-name" class="input" type="text" placeholder="Key name" />
                            </div>
                            <div class="field">
                                <label for="key-expiry">"Expires"</label>
                                <select id="key-expiry" class="select">
                                    <option value="1">"1 day"</option>
                                    <option value="7">"7 days"</option>
                                    <option value="30" selected=true>"30 days"</option>
                                    <option value="90">"90 days"</option>
                                </select>
                            </div>
                            <div class="btn-row">
                                <button id="btn-create-key" type="button" class="btn-primary">"Generate Key"</button>
                            </div>
                            <div id="key-reveal" class="key-reveal hidden">
                                <p class="warn">"Copy this key now. It will not be shown again."</p>
                                <code id="key-plaintext" class="mono"></code>
                                <div class="btn-row">
                                    <button id="btn-copy-key" type="button" class="btn-secondary mini-btn">"Copy"</button>
                                    <button id="btn-use-key-snippets" type="button" class="btn-secondary mini-btn">"Load in snippets"</button>
                                    <button id="btn-test-new-key" type="button" class="btn-secondary mini-btn">"Test key"</button>
                                </div>
                            </div>
                            <h3>"Existing Keys"</h3>
                            <div id="keys-list" class="keys-list"></div>
                        </div>
                        <div class="panel">
                            <div class="panel-head"><h2>"Client Code Generator"</h2></div>
                            <div class="field">
                                <label for="snippet-url">"Base URL"</label>
                                <input id="snippet-url" class="input mono" type="text" value=snippet_url />
                            </div>
                            <div class="field">
                                <label for="snippet-key">"API key"</label>
                                <input id="snippet-key" class="input mono" type="password" placeholder="Paste full lfai_... key" />
                            </div>
                            <div class="field">
                                <label for="snippet-model">"Model"</label>
                                <select id="snippet-model" class="select">{snippet_model_opts}</select>
                            </div>
                            <div class="field">
                                <label for="snippet-prompt">"Prompt"</label>
                                <input id="snippet-prompt" class="input" type="text" value="Hello from CowabungaAI!" />
                            </div>
                            <div class="snippet-tabs">
                                <button type="button" class="snip-tab active" data-lang="python">"Python"</button>
                                <button type="button" class="snip-tab" data-lang="curl">"cURL"</button>
                                <button type="button" class="snip-tab" data-lang="javascript">"JavaScript"</button>
                                <button type="button" class="snip-tab" data-lang="langchain">"LangChain"</button>
                            </div>
                            <pre class="code-view"><code id="snippet-code"></code></pre>
                            <div class="btn-row">
                                <button id="btn-copy-snippet" type="button" class="btn-secondary">"Copy code"</button>
                                <button id="btn-run-snippet" type="button" class="btn-primary">"Run Live Test"</button>
                            </div>
                            <pre id="snippet-result" class="code-view result-view hidden"></pre>
                        </div>
                    </div>
                </section>
            </div>

            // Preferences modal
            <div id="prefs-modal" class="modal hidden">
                <div class="modal-card">
                    <div class="modal-head">
                        <h2>"User Preferences"</h2>
                        <button id="btn-close-prefs" type="button" class="icon-btn">"x"</button>
                    </div>
                    <div class="modal-body">
                        <div class="field">
                            <label for="pref-theme">"Theme"</label>
                            <select id="pref-theme" class="select">
                                <option value="dark" selected=true>"Dark"</option>
                                <option value="light">"Light"</option>
                            </select>
                        </div>
                        <div class="field">
                            <label for="pref-default-model">"Default model"</label>
                            <select id="pref-default-model" class="select">{pref_model_opts}</select>
                        </div>
                        <div class="field">
                            <label for="pref-temperature">"Temperature"</label>
                            <input id="pref-temperature" class="range" type="range" min="0" max="2" step="0.05" value="0.2" />
                            <span id="pref-temperature-val" class="muted">"0.2"</span>
                        </div>
                        <div class="field">
                            <label for="pref-top-p">"Top P"</label>
                            <input id="pref-top-p" class="range" type="range" min="0" max="1" step="0.05" value="1" />
                            <span id="pref-top-p-val" class="muted">"1"</span>
                        </div>
                        <div class="field">
                            <label for="pref-max-tokens">"Max tokens"</label>
                            <input id="pref-max-tokens" class="input" type="number" min="16" max="8192" value="512" />
                        </div>
                        <div class="field">
                            <label for="pref-font-size">"Font size"</label>
                            <input id="pref-font-size" class="range" type="range" min="12" max="20" step="1" value="15" />
                            <span id="pref-font-size-val" class="muted">"15"</span>
                        </div>
                        <div class="field checkbox-row">
                            <input type="checkbox" id="pref-send-on-enter" checked=true />
                            <label for="pref-send-on-enter">"Send on Enter"</label>
                        </div>
                        <div class="field checkbox-row">
                            <input type="checkbox" id="pref-compact" />
                            <label for="pref-compact">"Compact mode"</label>
                        </div>
                        <div class="field checkbox-row">
                            <input type="checkbox" id="pref-show-stats" checked=true />
                            <label for="pref-show-stats">"Show token stats"</label>
                        </div>
                        <div class="field checkbox-row">
                            <input type="checkbox" id="pref-markdown" checked=true />
                            <label for="pref-markdown">"Render markdown"</label>
                        </div>
                        <div class="field">
                            <label for="pref-default-prompt">"Default prompt"</label>
                            <select id="pref-default-prompt" class="select">
                                <option value="">"None"</option>
                            </select>
                        </div>
                        <div class="field">
                            <label for="pref-default-system">"Default system prompt"</label>
                            <textarea id="pref-default-system" rows="3"></textarea>
                        </div>
                    </div>
                    <div class="modal-footer">
                        <button id="btn-save-prefs" type="button" class="btn-primary">"Save Preferences"</button>
                        <button id="btn-reset-prefs" type="button" class="btn-secondary">"Reset Defaults"</button>
                        <button id="btn-refresh-gpu" type="button" class="btn-secondary">"Refresh GPU"</button>
                        <span id="prefs-status" class="muted"></span>
                        <div id="pref-gpu-info" class="muted"></div>
                    </div>
                </div>
            </div>

            <div id="toast-container" class="toast-container"></div>
            <button id="btn-exit-zen" type="button" class="zen-exit-btn hidden">"Exit Zen (Esc)"</button>

            // Copyright footer
            <footer id="copyright-footer" class="app-footer">
                <span>"© 2026 CowabungaAI. All rights reserved."</span>
            </footer>
        </div>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn footer_renders_copyright_notice() {
        let html = view! {
            <IndexPage
                models=vec!["lfm3".to_string()]
                default_model="lfm3".to_string()
                gpu_info="GPU ok".to_string()
                api_base_public="http://127.0.0.1:18080".to_string()
            />
        }
        .to_html();
        assert!(
            html.contains("id=\"copyright-footer\""),
            "footer missing: {html}"
        );
        assert!(
            html.contains("© 2026 CowabungaAI. All rights reserved."),
            "copyright notice missing: {html}"
        );
    }
}
