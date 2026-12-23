//! Root Leptos component for the CowabungaAI chat WebUI.

use leptos::prelude::*;

#[component]
pub fn App(default_model: String, context_window: usize) -> impl IntoView {
    let model_default_attr = default_model.clone();
    let model_option_val = default_model.clone();
    view! {
        <div class="app-layout" data-context-window=context_window.to_string()>
            <aside id="sidebar" class="sidebar" aria-label="Saved conversations">
                <div class="sidebar-head">
                    <h2>"Chats"</h2>
                    <button id="close-sidebar" type="button" class="icon-btn" aria-label="Close sidebar">"Close"</button>
                </div>
                <ul id="thread-list" class="thread-list"></ul>
                <div class="sidebar-foot">
                    <button id="logout-btn" type="button" class="secondary-btn">"Sign out"</button>
                </div>
            </aside>
            <div class="shell">
                <header class="topbar">
                    <div class="brand">
                        <button id="toggle-sidebar" type="button" class="icon-btn" aria-label="Show conversations">"Chats"</button>
                        <div>
                            <h1>"CowabungaAI"</h1>
                            <p class="sub">"Local conversation history"</p>
                        </div>
                    </div>
                    <div class="controls">
                        <label r#for="model">"Model"</label>
                        <select id="model" data-default-model=model_default_attr>
                            <option value=model_option_val>{default_model}</option>
                        </select>
                        <button id="new-chat" type="button">"New chat"</button>
                    </div>
                </header>
                <div id="model-status" class="model-status hidden" role="status"></div>
                <div class="chat-area">
                    <main id="messages" class="messages" role="log" aria-live="polite" data-context-window=context_window.to_string()>
                        <div class="empty" id="empty-state">
                            <h2>"Chat with your local model"</h2>
                            <p>"Streaming responses, reasoning view, and local conversation history."</p>
                        </div>
                    </main>
                    <button id="jump-bottom" type="button" class="jump-bottom hidden">"Jump to latest"</button>
                </div>
                <footer class="composer-wrap">
                    <div id="run-status" class="run-status" aria-hidden="true"></div>
                    <form id="composer" class="composer" aria-busy="false" novalidate>
                        <details class="params">
                            <summary>"System prompt and settings"</summary>
                            <div class="params-grid">
                                <label class="field-wide">
                                    <span>"System prompt"</span>
                                    <textarea id="system-prompt" rows="2" placeholder="Optional system instructions"></textarea>
                                </label>
                                <label>
                                    <span>"Max tokens"</span>
                                    <input id="max-tokens" type="number" min="1" max="32768" value="4096"/>
                                </label>
                                <label>
                                    <span>"Temperature"</span>
                                    <input id="temperature" type="number" min="0" max="2" step="any" placeholder="Default"/>
                                </label>
                                <label>
                                    <span>"Top P"</span>
                                    <input id="top-p" type="number" min="0.01" max="1" step="any" placeholder="Default"/>
                                </label>
                                <label>
                                    <span>"Reasoning effort"</span>
                                    <select id="reasoning-effort">
                                        <option value="">"Default"</option>
                                        <option value="low">"low"</option>
                                        <option value="high">"high"</option>
                                        <option value="xhigh">"xhigh"</option>
                                        <option value="off">"off"</option>
                                    </select>
                                </label>
                            </div>
                        </details>
                        <div id="params-error" class="params-error hidden" role="alert"></div>
                        <div class="composer-row">
                            <div class="composer-input">
                                <label r#for="prompt" class="composer-label">"Message"</label>
                                <textarea id="prompt" rows="2" placeholder="Send a message..." aria-label="Message to model" autocomplete="off"></textarea>
                            </div>
                            <div class="composer-actions">
                                <button id="send" type="submit">"Send"</button>
                                <button id="stop" type="button" disabled>"Stop"</button>
                            </div>
                        </div>
                    </form>
                    <div class="composer-meta">
                        <p class="hint">"Enter to send, Shift+Enter for a new line. Drafting stays enabled while generating."</p>
                        <div class="turn-actions-bar">
                            <button id="regenerate" type="button" class="secondary-btn">"Regenerate last turn"</button>
                            <button id="delete-last" type="button" class="secondary-btn">"Delete last turn"</button>
                        </div>
                    </div>
                    <div id="status-live" role="status" aria-live="polite" class="sr-only"></div>
                </footer>
                <script src="/app.js" type="module"></script>
            </div>
        </div>
    }
}
