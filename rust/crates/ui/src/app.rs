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
                <div class="sidebar-search">
                    <input id="thread-search" type="search" placeholder="Search chats (Ctrl+K)" aria-label="Search chats" autocomplete="off"/>
                    <select id="folder-filter" aria-label="Filter chats by folder"><option value="">"All folders"</option></select>
                </div>
                <ul id="thread-list" class="thread-list"></ul>
                <div class="sidebar-foot">
                    <div class="sidebar-tools">
                        <button id="preferences-btn" type="button" class="secondary-btn" aria-haspopup="dialog" aria-controls="preferences-dialog">"Preferences"</button>
                        <button id="api-keys-btn" type="button" class="secondary-btn" aria-haspopup="dialog" aria-controls="api-keys-dialog">"API keys"</button>
                        <button id="prompts-btn" type="button" class="secondary-btn" aria-haspopup="dialog" aria-controls="prompts-dialog">"Prompts"</button>
                        <button id="files-btn" type="button" class="secondary-btn" aria-haspopup="dialog" aria-controls="files-dialog">"Files / RAG"</button>
                        <button id="zen-toggle" type="button" class="secondary-btn sidebar-zen-btn" aria-pressed="false" aria-keyshortcuts="Alt+Z" title="Toggle Zen mode (Alt+Z)">"Zen mode"</button>
                    </div>
                    <button id="logout-btn" type="button" class="secondary-btn">"Sign out"</button>
                </div>
            </aside>
            <div id="sidebar-backdrop" class="sidebar-backdrop"></div>
            <div class="shell">
                <header class="topbar">
                    <div class="brand">
                        <button id="toggle-sidebar" type="button" class="icon-btn" aria-label="Show conversations" aria-controls="sidebar" aria-expanded="true">"☰"</button>
                        <h1>"CowabungaAI"</h1>
                    </div>
                    <div class="controls">
                        <label r#for="model">"Model"</label>
                        <select id="model" data-default-model=model_default_attr>
                            <option value=model_option_val>{default_model}</option>
                        </select>
                        <button id="new-chat" type="button">"New chat"</button>
                        <button id="incognito-toggle" type="button" class="secondary-btn" aria-pressed="false" title="Incognito chat: kept only in memory, never saved or synced">"Incognito"</button>
                        <button id="command-palette-btn" type="button" class="secondary-btn" title="Command palette (Ctrl+K)">"Commands"</button>
                    </div>
                </header>
                <div id="model-status" class="model-status hidden" role="status"></div>
                <div id="branch-bar" class="branch-bar hidden">
                    <span class="branch-label">"Branch"</span>
                    <select id="branch-select" aria-label="Active chat branch"></select>
                    <button id="branch-new-btn" type="button" class="secondary-btn">"New branch"</button>
                    <button id="branch-rename-btn" type="button" class="secondary-btn">"Rename"</button>
                    <button id="branch-delete-btn" type="button" class="secondary-btn">"Delete"</button>
                </div>
                <div class="chat-area">
                    <main id="messages" class="messages" role="log" aria-live="polite" data-context-window=context_window.to_string()>
                        <div class="empty" id="empty-state">
                            <h2>"Chat with your local model"</h2>
                            <p>"Ask a question to start this conversation."</p>
                        </div>
                    </main>
                    <button id="jump-bottom" type="button" class="jump-bottom hidden">"Jump to latest"</button>
                </div>
                <footer class="composer-wrap">
                    <div id="run-status" class="run-status" aria-hidden="true"></div>
                    <form id="composer" class="composer" aria-busy="false" novalidate>
                        <details class="params">
                            <summary>"Chat parameters"</summary>
                            <div id="params-error" class="params-error hidden" role="alert"></div>
                            <div class="param-preset-bar">
                                <label><span>"Preset"</span><select id="param-preset-select"><option value="">"Apply preset..."</option></select></label>
                                <button id="param-preset-save" type="button" class="secondary-btn">"Save preset"</button>
                                <button id="param-preset-delete" type="button" class="secondary-btn">"Delete preset"</button>
                            </div>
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
                                    <span>"Top K"</span>
                                    <input id="top-k" type="number" min="0" max="200" step="1" placeholder="Default"/>
                                </label>
                                <label>
                                    <span>"Frequency penalty"</span>
                                    <input id="freq-penalty" type="number" min="-2" max="2" step="any" placeholder="Default"/>
                                </label>
                                <label>
                                    <span>"Presence penalty"</span>
                                    <input id="pres-penalty" type="number" min="-2" max="2" step="any" placeholder="Default"/>
                                </label>
                                <label>
                                    <span>"Seed"</span>
                                    <input id="seed" type="number" min="0" max="4294967295" step="1" placeholder="Random"/>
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
                                <label class="field-wide">
                                    <span>"Stop sequences"</span>
                                    <textarea id="stop-sequences" rows="2" placeholder="One stop sequence per line (up to 4)" spellcheck="false"></textarea>
                                </label>
                            </div>
                            <div class="params-actions">
                                <span class="params-note">"Saved per chat. New chat defaults come from Preferences."</span>
                                <div class="params-actions-btns">
                                    <button id="reset-chat-params" type="button" class="secondary-btn">"Reset to defaults"</button>
                                    <button id="export-md-btn" type="button" class="secondary-btn">"Export Markdown"</button>
                                    <button id="export-json-btn" type="button" class="secondary-btn">"Export JSON"</button>
                                    <button id="share-chat-btn" type="button" class="secondary-btn">"Share link"</button>
                                </div>
                            </div>
                            <div class="chat-meta-grid">
                                <label><span>"Folder"</span><input id="chat-folder" type="text" maxlength="60" placeholder="No folder"/></label>
                                <label><span>"Tags (comma-separated)"</span><input id="chat-tags" type="text" maxlength="200" placeholder="work, research"/></label>
                                <label class="check-row"><input id="chat-tools-enabled" type="checkbox"/><span>"Enable tools (calculator, time, web search)"</span></label>
                                <label class="check-row"><input id="chat-rag-enabled" type="checkbox"/><span>"Use attached documents (RAG)"</span></label>
                            </div>
                            <div id="share-link-box" class="created-key-box hidden">
                                <p class="created-key-warning">"Public read-only link. Anyone with this URL can view the snapshot until revoked."</p>
                                <div class="created-key-row">
                                    <code id="share-link-value" class="created-key-value"></code>
                                    <button id="copy-share-link-btn" type="button" class="secondary-btn">"Copy link"</button>
                                    <button id="revoke-share-btn" type="button" class="secondary-btn">"Revoke link"</button>
                                </div>
                            </div>
                        </details>
                        <div class="composer-attach-bar">
                            <button id="image-attach-btn" type="button" class="secondary-btn" title="Attach an image for a vision-capable model">"Image"</button>
                            <input id="image-file-input" type="file" accept="image/png,image/jpeg,image/webp,image/gif" multiple class="hidden" tabindex="-1" aria-hidden="true"/>
                            <button id="voice-input-btn" type="button" class="secondary-btn" title="Dictate into composer with browser speech recognition">"Mic"</button>
                            <button id="read-last-btn" type="button" class="secondary-btn" title="Read the last assistant reply aloud">"Read aloud"</button>
                            <button id="web-search-btn" type="button" class="secondary-btn" title="Search the web for this prompt and include results">"Web search"</button>
                            <span id="voice-status" class="voice-status" role="status"></span>
                        </div>
                        <div id="image-preview-strip" class="image-preview-strip hidden"></div>
                        <div class="composer-row">
                            <div class="composer-input">
                                <label r#for="prompt" class="composer-label sr-only">"Message"</label>
                                <textarea id="prompt" rows="2" placeholder="Send a message..." aria-label="Message to model" autocomplete="off"></textarea>
                            </div>
                            <div class="composer-actions">
                                <button id="send" type="submit">"Send"</button>
                                <button id="stop" type="button" disabled>"Stop"</button>
                            </div>
                        </div>
                    </form>
                    <div class="composer-meta">
                        <div class="composer-status-left">
                            <p id="composer-hint" class="hint">"Enter to send, Shift+Enter for newline"</p>
                            <div class="context-meter" title="Estimated prompt tokens against the model context window; output budget also reserved">
                                <div class="context-meter-track"><div id="context-meter-fill" class="context-meter-fill"></div></div>
                                <span id="context-meter-label">"Context: estimating..."</span>
                            </div>
                        </div>
                        <div class="turn-actions-bar">
                            <button id="regenerate" type="button" class="secondary-btn">"Regenerate last turn"</button>
                            <button id="delete-last" type="button" class="secondary-btn">"Delete last turn"</button>
                        </div>
                    </div>
                    <div class="product-copyright">"© 2026 CowauingaAI"</div>
                    <div id="status-live" role="status" aria-live="polite" class="sr-only"></div>
                </footer>
                <button id="zen-exit" type="button" class="zen-exit secondary-btn hidden">"Exit Zen"</button>

                <dialog id="preferences-dialog" class="modal-card" aria-labelledby="preferences-title">
                    <div class="modal-head">
                        <h2 id="preferences-title">"User preferences"</h2>
                        <button id="preferences-close" type="button" class="icon-btn" aria-label="Close preferences">"×"</button>
                    </div>
                    <div class="modal-body">
                        <p class="modal-sub">"Defaults for new chats plus interface options saved on this browser. Existing chats keep their own parameters."</p>
                        <div class="prefs-grid">
                            <label>
                                <span>"Default max tokens"</span>
                                <input id="pref-max-tokens" type="number" min="1" max="32768" placeholder="4096"/>
                            </label>
                            <label>
                                <span>"Default temperature"</span>
                                <input id="pref-temperature" type="number" min="0" max="2" step="any" placeholder="Default"/>
                            </label>
                            <label>
                                <span>"Default top P"</span>
                                <input id="pref-top-p" type="number" min="0.01" max="1" step="any" placeholder="Default"/>
                            </label>
                            <label>
                                <span>"Default top K"</span>
                                <input id="pref-top-k" type="number" min="0" max="200" step="1" placeholder="Default"/>
                            </label>
                            <label>
                                <span>"Default reasoning effort"</span>
                                <select id="pref-reasoning-effort">
                                    <option value="">"Default"</option>
                                    <option value="low">"low"</option>
                                    <option value="high">"high"</option>
                                    <option value="xhigh">"xhigh"</option>
                                    <option value="off">"off"</option>
                                </select>
                            </label>
                            <label>
                                <span>"Theme"</span>
                                <select id="pref-theme">
                                    <option value="dark">"Dark"</option>
                                    <option value="light">"Light"</option>
                                    <option value="contrast">"High contrast"</option>
                                </select>
                            </label>
                            <label>
                                <span>"Font size"</span>
                                <select id="pref-font-size">
                                    <option value="small">"Small"</option>
                                    <option value="medium">"Medium"</option>
                                    <option value="large">"Large"</option>
                                </select>
                            </label>
                        </div>
                        <div class="prefs-checks">
                            <label class="check-row">
                                <input id="pref-enter-to-send" type="checkbox"/>
                                <span>"Enter key sends message (Shift+Enter for newline)"</span>
                            </label>
                            <label class="check-row">
                                <input id="pref-expand-thinking" type="checkbox"/>
                                <span>"Expand Thinking sections by default"</span>
                            </label>
                            <label class="check-row">
                                <input id="pref-compact-density" type="checkbox"/>
                                <span>"Compact message density"</span>
                            </label>
                            <label class="check-row">
                                <input id="pref-zen-mode" type="checkbox"/>
                                <span>"Zen mode (minimal distraction-free chat)"</span>
                            </label>
                            <label class="check-row">
                                <input id="pref-sync-chats" type="checkbox"/>
                                <span>"Sync chats across browsers via this server"</span>
                            </label>
                            <label class="check-row">
                                <input id="pref-tools-enabled" type="checkbox"/>
                                <span>"Enable tools by default for new chats"</span>
                            </label>
                        </div>
                        <div id="preferences-status" class="modal-status" role="status"></div>
                        <button id="sync-chats-btn" type="button" class="secondary-btn sync-now-btn">"Sync chats now"</button>
                        <div class="modal-actions">
                            <button id="preferences-reset" type="button" class="secondary-btn">"Reset defaults"</button>
                            <button id="preferences-save" type="button">"Save preferences"</button>
                        </div>
                    </div>
                </dialog>

                <dialog id="api-keys-dialog" class="modal-card" aria-labelledby="api-keys-title">
                    <div class="modal-head">
                        <h2 id="api-keys-title">"API keys"</h2>
                        <button id="api-keys-close" type="button" class="icon-btn" aria-label="Close API keys">"×"</button>
                    </div>
                    <div class="modal-body">
                        <p class="modal-sub">"Create a key for another app or device. Keys stay active across server restarts and can be revoked below."</p>
                        <form id="create-key-form" class="create-key-row" novalidate>
                            <label class="sr-only" r#for="new-key-name">"New API key name"</label>
                            <input id="new-key-name" type="text" maxlength="64" placeholder="Key name (e.g. hermes-laptop)" autocomplete="off"/>
                            <button id="create-key-btn" type="submit">"Create key"</button>
                        </form>
                        <div id="created-key-box" class="created-key-box hidden">
                            <p class="created-key-warning">"Copy this key now. It is shown only once and is never stored in the browser."</p>
                            <div class="created-key-row">
                                <code id="created-key-value" class="created-key-value"></code>
                                <button id="copy-created-key" type="button" class="secondary-btn">"Copy"</button>
                            </div>
                        </div>
                        <div id="key-action-status" class="modal-status" role="status" aria-live="polite"></div>
                        <div class="key-list-head">
                            <h3>"Account keys"</h3>
                            <button id="refresh-keys-btn" type="button" class="secondary-btn">"Refresh"</button>
                        </div>
                        <ul id="api-key-list" class="api-key-list"></ul>
                    </div>
                </dialog>

                <dialog id="prompts-dialog" class="modal-card" aria-labelledby="prompts-title">
                    <div class="modal-head">
                        <h2 id="prompts-title">"Prompt library"</h2>
                        <button id="prompts-close" type="button" class="icon-btn" aria-label="Close prompt library">"×"</button>
                    </div>
                    <div class="modal-body">
                        <p class="modal-sub">"Reusable prompts. Use {{input}} in a template as placeholder for typed text. Type /name in the composer to invoke. Built-in commands: /branch, /zen, /clear, /search."</p>
                        <form id="prompt-form" class="prompt-form" novalidate>
                            <label class="field-wide"><span>"Name (slash command)"</span><input id="prompt-name-input" type="text" maxlength="40" placeholder="summarize"/></label>
                            <label class="field-wide"><span>"Template"</span><textarea id="prompt-template-input" rows="4" placeholder="Summarize this: {{input}}"></textarea></label>
                            <div class="modal-actions">
                                <button id="prompt-reset-btn" type="button" class="secondary-btn">"Clear form"</button>
                                <button id="prompt-save-btn" type="submit">"Save prompt"</button>
                            </div>
                        </form>
                        <div id="prompts-status" class="modal-status" role="status"></div>
                        <ul id="prompts-list" class="prompt-list"></ul>
                    </div>
                </dialog>

                <dialog id="files-dialog" class="modal-card" aria-labelledby="files-title">
                    <div class="modal-head">
                        <h2 id="files-title">"Documents & RAG"</h2>
                        <button id="files-close" type="button" class="icon-btn" aria-label="Close documents">"×"</button>
                    </div>
                    <div class="modal-body">
                        <p class="modal-sub">"Upload text documents (.txt, .md, .csv, .json, code files). Selected documents can be attached to this chat and retrieved with local BM25 search."</p>
                        <div class="file-upload-row">
                            <input id="file-upload-input" type="file" accept=".txt,.md,.markdown,.csv,.json,.log,.yaml,.yml,.toml,.py,.rs,.js,.ts,.html"/>
                            <button id="file-upload-btn" type="button">"Upload"</button>
                        </div>
                        <div id="files-status" class="modal-status" role="status" aria-live="polite"></div>
                        <ul id="files-list" class="files-list"></ul>
                    </div>
                </dialog>
                <script src="/app.js" type="module"></script>
                <script src="/pack3_logic.js" type="module"></script>
                <script src="/pack3_chat.js" type="module"></script>
                <script src="/pack3_admin.js" type="module"></script>
                <script src="/security_ui.js" type="module"></script>
            </div>
        </div>
    }
}
