CREATE TABLE IF NOT EXISTS webui_sessions (
    token_hash TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    api_key TEXT NOT NULL,
    api_key_id TEXT NOT NULL,
    revoke_on_logout INTEGER NOT NULL DEFAULT 0,
    expires_at INTEGER NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_webui_sessions_user ON webui_sessions(user_id);
CREATE INDEX IF NOT EXISTS idx_webui_sessions_expires ON webui_sessions(expires_at);
