//! Root Leptos component for the CowabungaAI chat WebUI.

use leptos::prelude::*;

#[component]
pub fn App(default_model: String, default_base_url: String) -> impl IntoView {
    let model_default_attr = default_model.clone();
    view! {
        <div class="shell">
            <header class="topbar">
                <div class="brand">
                    <span class="dot"></span>
                    <div>
                        <h1>"CowabungaAI"</h1>
                        <p class="sub">"Rust WebUI (Leptos)"</p>
                    </div>
                </div>
                <div class="controls">
                    <label>"Model"</label>
                    <select id="model" data-default-model=model_default_attr>
                        <option value=default_model>"ThinkingCap Qwen4"</option>
                    </select>
                    <button id="new-chat" type="button">"New chat"</button>
                </div>
            </header>
            <main id="messages" class="messages" data-api-base=default_base_url>
                <div class="empty" id="empty-state">
                    <h2>"Chat with local Qwen4"</h2>
                    <p>"Connected through the CowabungaAI Rust API. Streaming responses supported."</p>
                </div>
            </main>
            <footer class="composer-wrap">
                <form id="composer" class="composer">
                    <textarea id="prompt" rows="2" placeholder="Send a message to Qwen4..." autocomplete="off"></textarea>
                    <button id="send" type="submit">"Send"</button>
                    <button id="stop" type="button" disabled>"Stop"</button>
                </form>
                <p class="hint">"Enter to send, Shift+Enter for a new line"</p>
            </footer>
            <script src="/app.js" type="module"></script>
        </div>
    }
}
