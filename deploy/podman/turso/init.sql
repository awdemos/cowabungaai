CREATE TABLE IF NOT EXISTS users (
    id TEXT PRIMARY KEY,
    email TEXT UNIQUE NOT NULL,
    encrypted_password TEXT,
    email_confirmed_at TEXT,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP,
    updated_at TEXT DEFAULT CURRENT_TIMESTAMP,
    last_sign_in_at TEXT,
    metadata TEXT DEFAULT '{}',
    is_active INTEGER DEFAULT 1,
    is_admin INTEGER DEFAULT 0
);

CREATE TABLE IF NOT EXISTS api_keys (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    key_hash TEXT DEFAULT '',
    api_key TEXT NOT NULL DEFAULT '',
    name TEXT NOT NULL DEFAULT 'default',
    description TEXT,
    created_at INTEGER DEFAULT 0,
    expires_at INTEGER,
    last_used_at TEXT,
    is_active INTEGER DEFAULT 1,
    checksum TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_api_keys_user ON api_keys(user_id);

CREATE TABLE IF NOT EXISTS conversations (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    title TEXT,
    model TEXT DEFAULT 'lfm3',
    created_at INTEGER DEFAULT 0,
    updated_at INTEGER DEFAULT 0,
    metadata TEXT DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS messages (
    id TEXT PRIMARY KEY,
    conversation_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    tokens INTEGER DEFAULT 0,
    created_at INTEGER DEFAULT 0,
    metadata TEXT DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS files (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    filename TEXT,
    original_filename TEXT,
    mime_type TEXT,
    size INTEGER DEFAULT 0,
    storage_path TEXT,
    checksum TEXT,
    created_at INTEGER DEFAULT 0,
    processed_at TEXT,
    metadata TEXT DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS file_buckets (
    id TEXT PRIMARY KEY,
    user_id TEXT NOT NULL,
    name TEXT,
    created_at INTEGER DEFAULT 0
);

CREATE TABLE IF NOT EXISTS embeddings (
    id TEXT PRIMARY KEY,
    file_id TEXT,
    user_id TEXT NOT NULL,
    content TEXT NOT NULL,
    embedding BLOB,
    embedding_model TEXT DEFAULT 'text-embeddings',
    created_at TEXT DEFAULT CURRENT_TIMESTAMP,
    metadata TEXT DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS vector_content (
    id TEXT PRIMARY KEY,
    vector_store_id TEXT NOT NULL,
    file_id TEXT,
    content TEXT NOT NULL,
    embedding BLOB,
    metadata TEXT DEFAULT '{}',
    user_id TEXT NOT NULL,
    created_at TEXT DEFAULT CURRENT_TIMESTAMP
);
CREATE INDEX IF NOT EXISTS idx_vector_content_store ON vector_content(vector_store_id);

CREATE TABLE IF NOT EXISTS vector_store (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'vector_store',
    bytes INTEGER DEFAULT 0,
    created_at INTEGER DEFAULT 0,
    name TEXT,
    status TEXT DEFAULT 'completed',
    file_counts TEXT DEFAULT '{}',
    metadata TEXT DEFAULT '{}',
    user_id TEXT NOT NULL,
    expires_after TEXT DEFAULT '{}',
    expires_at INTEGER,
    last_active_at INTEGER
);

CREATE TABLE IF NOT EXISTS vector_store_file (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'vector_store.file',
    usage_bytes INTEGER DEFAULT 0,
    created_at INTEGER DEFAULT 0,
    vector_store_id TEXT NOT NULL,
    file_id TEXT,
    status TEXT DEFAULT 'completed',
    last_error TEXT DEFAULT '{}',
    chunking_strategy TEXT DEFAULT '{}'
);

CREATE TABLE IF NOT EXISTS thread_objects (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'thread',
    created_at INTEGER DEFAULT 0,
    metadata TEXT DEFAULT '{}',
    tool_resources TEXT DEFAULT '{}',
    user_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_thread_objects_user ON thread_objects(user_id);

CREATE TABLE IF NOT EXISTS message_objects (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'thread.message',
    created_at INTEGER DEFAULT 0,
    thread_id TEXT NOT NULL,
    role TEXT NOT NULL,
    content TEXT NOT NULL,
    assistant_id TEXT,
    run_id TEXT,
    file_ids TEXT DEFAULT '[]',
    attachments TEXT DEFAULT '[]',
    metadata TEXT DEFAULT '{}',
    user_id TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_message_objects_thread ON message_objects(thread_id);

CREATE TABLE IF NOT EXISTS run_objects (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'thread.run',
    created_at INTEGER DEFAULT 0,
    thread_id TEXT NOT NULL,
    assistant_id TEXT NOT NULL,
    status TEXT DEFAULT 'queued',
    required_action TEXT DEFAULT '{}',
    last_error TEXT DEFAULT '{}',
    expires_at INTEGER,
    started_at INTEGER,
    cancelled_at INTEGER,
    failed_at INTEGER,
    completed_at INTEGER,
    model TEXT,
    instructions TEXT,
    tools TEXT DEFAULT '[]',
    metadata TEXT DEFAULT '{}',
    usage TEXT DEFAULT '{}',
    temperature REAL,
    top_p REAL,
    max_prompt_tokens INTEGER,
    max_completion_tokens INTEGER,
    truncation_strategy TEXT DEFAULT '{}',
    tool_choice TEXT DEFAULT '{}',
    response_format TEXT DEFAULT '{}',
    user_id TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS assistant (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'assistant',
    created_at INTEGER DEFAULT 0,
    name TEXT,
    description TEXT,
    model TEXT NOT NULL,
    instructions TEXT,
    tools TEXT DEFAULT '[]',
    tool_resources TEXT DEFAULT '{}',
    metadata TEXT DEFAULT '{}',
    temperature REAL,
    top_p REAL,
    response_format TEXT DEFAULT '{}',
    user_id TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS assistant_objects (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'assistant',
    created_at INTEGER DEFAULT 0,
    name TEXT,
    description TEXT,
    model TEXT NOT NULL,
    instructions TEXT,
    tools TEXT DEFAULT '[]',
    tool_resources TEXT DEFAULT '{}',
    metadata TEXT DEFAULT '{}',
    temperature REAL,
    top_p REAL,
    response_format TEXT DEFAULT '{}',
    user_id TEXT NOT NULL
);

CREATE TABLE IF NOT EXISTS file_objects (
    id TEXT PRIMARY KEY,
    object TEXT DEFAULT 'file',
    bytes INTEGER DEFAULT 0,
    created_at INTEGER DEFAULT 0,
    filename TEXT NOT NULL,
    purpose TEXT DEFAULT 'assistants',
    status TEXT DEFAULT 'uploaded',
    status_details TEXT,
    metadata TEXT DEFAULT '{}',
    user_id TEXT NOT NULL
);

INSERT OR IGNORE INTO users (id, email, is_admin) VALUES ('andrew', 'andrew@localhost', 1);
INSERT OR IGNORE INTO users (id, email, is_admin) VALUES ('jwt-user', 'jwt-user@localhost', 0);
