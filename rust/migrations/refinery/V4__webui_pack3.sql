ALTER TABLE webui_shares ADD COLUMN live INTEGER NOT NULL DEFAULT 0;
ALTER TABLE webui_shares ADD COLUMN thread_id TEXT;

CREATE TABLE IF NOT EXISTS webui_kv (
    user_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    id TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    payload TEXT NOT NULL,
    PRIMARY KEY (user_id, kind, id)
);
CREATE INDEX IF NOT EXISTS idx_webui_kv_user_kind ON webui_kv(user_id, kind, updated_at);

CREATE TABLE IF NOT EXISTS webui_doc_embeddings (
    user_id TEXT NOT NULL,
    doc_id TEXT NOT NULL,
    embeddings_json TEXT NOT NULL,
    updated_at INTEGER NOT NULL,
    PRIMARY KEY (user_id, doc_id)
);

CREATE TABLE IF NOT EXISTS webui_comments (
    id TEXT PRIMARY KEY,
    share_id TEXT NOT NULL,
    author TEXT NOT NULL,
    body TEXT NOT NULL,
    created_at INTEGER NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_webui_comments_share ON webui_comments(share_id, created_at);

CREATE TABLE IF NOT EXISTS api_usage_daily (
    key_id TEXT NOT NULL,
    owner_user_id TEXT NOT NULL,
    day TEXT NOT NULL,
    requests INTEGER NOT NULL DEFAULT 0,
    prompt_tokens INTEGER NOT NULL DEFAULT 0,
    completion_tokens INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (key_id, day)
);
CREATE INDEX IF NOT EXISTS idx_api_usage_daily_owner ON api_usage_daily(owner_user_id, day);

CREATE TABLE IF NOT EXISTS api_key_quotas (
    key_id TEXT PRIMARY KEY,
    owner_user_id TEXT NOT NULL,
    daily_requests INTEGER NOT NULL DEFAULT 0,
    daily_tokens INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX IF NOT EXISTS idx_api_key_quotas_owner ON api_key_quotas(owner_user_id);
