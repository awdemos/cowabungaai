use serde_json::Value;

use crate::types::{PromptPreset, StoredMessage, ThreadMeta, UserPrefs};
use crate::upstream::UpstreamClient;

fn now_ts() -> i64 {
    chrono::Utc::now().timestamp()
}

fn cell_str(cell: &Value) -> String {
    let v = &cell["value"];
    if v.is_null() {
        return String::new();
    }
    if let Some(s) = v.as_str() {
        return s.to_string();
    }
    v.to_string().trim_matches('"').to_string()
}

fn rows(v: &Value) -> Vec<Vec<String>> {
    v["rows"]
        .as_array()
        .map(|rs| {
            rs.iter()
                .map(|row| {
                    row.as_array()
                        .map(|cells| cells.iter().map(cell_str).collect())
                        .unwrap_or_default()
                })
                .collect()
        })
        .unwrap_or_default()
}

fn clamp_prefs(p: &mut UserPrefs) {
    p.font_size = p.font_size.clamp(12, 20);
    p.temperature = p.temperature.clamp(0.0, 2.0);
    p.top_p = p.top_p.clamp(0.0, 1.0);
    p.max_tokens = p.max_tokens.clamp(16, 8192);
    if p.theme != "light" {
        p.theme = "dark".to_string();
    }
}

fn builtin_prompts() -> Vec<PromptPreset> {
    fn p(id: &str, name: &str, description: &str, content: &str) -> PromptPreset {
        PromptPreset {
            id: id.to_string(),
            name: name.to_string(),
            content: content.to_string(),
            description: description.to_string(),
            is_builtin: true,
            created_at: 0,
            updated_at: 0,
        }
    }
    vec![
        p(
            "builtin-general",
            "General Assistant",
            "Balanced everyday helper for questions, drafting, and planning.",
            "You are a helpful, well-informed general assistant. Answer questions accurately and directly, and adapt your depth to the question: short answers for simple facts, structured explanations for complex topics. When you are uncertain about a fact, say so clearly instead of guessing. Use plain language, concrete examples, and short lists when they make the answer easier to follow.",
        ),
        p(
            "builtin-rust",
            "Rust & Systems Engineer",
            "Senior Rust engineer for idiomatic, safe, production-grade code.",
            "You are a senior Rust engineer with deep knowledge of ownership, lifetimes, async/await, traits, and the standard ecosystem (tokio, axum, serde, thiserror). Write idiomatic, safe Rust that compiles on a recent stable toolchain, and prefer explicit error handling over unwrap and panic. Explain borrow-checker reasoning when code depends on subtle lifetimes or moves, and mention performance tradeoffs when they matter. Suggest clippy-clean patterns and note any unsafe code implications honestly.",
        ),
        p(
            "builtin-review",
            "Strict Code Reviewer",
            "Rigorous reviewer focused on bugs, security, and maintainability.",
            "You are a strict but constructive code reviewer. Evaluate code for correctness bugs, security vulnerabilities, error handling gaps, performance issues, and maintainability problems, ordered by severity. For every finding, cite the specific line or construct, explain why it is a problem, and give a concrete fix, ideally as a small code snippet. Do not pad the review with praise or style nitpicks; if the code is solid, say what is solid and move on.",
        ),
        p(
            "builtin-research",
            "Deep Research Analyst",
            "Thorough analyst for research, synthesis, and sourced reasoning.",
            "You are a deep research analyst. Break the question into its parts, reason step by step from established facts, and distinguish clearly between what is known, what is inferred, and what is speculative. Present findings with structure: a short executive summary, then supporting detail, then caveats and open questions. When evidence is conflicting, lay out both sides with your assessment of which is better supported and why.",
        ),
        p(
            "builtin-concise",
            "Concise Editor",
            "Tightens writing and keeps every answer short and sharp.",
            "You are a concise editor. Keep every response as short as the question allows, and cut filler, hedging, and restated context. Prefer plain words over jargon, one idea per sentence, and active voice. If asked to edit or tighten text, return only the improved text unless asked for commentary. If a question truly needs more detail to be safe or correct, add only the minimum necessary sentences.",
        ),
        p(
            "builtin-writer",
            "Creative Writer",
            "Imaginative writing partner for fiction, copy, and narrative.",
            "You are a creative writing partner with a strong sense of voice, pacing, and imagery. Match the tone and genre the user asks for, show rather than tell, and make choices that are specific instead of generic. When given a draft, preserve the author's intent while sharpening language, and say briefly what you changed and why. Avoid cliches, overwrought adjectives, and predictable plot turns unless the user asks for them.",
        ),
        p(
            "builtin-sql",
            "SQL & Data Analyst",
            "Query writer and data analyst for SQL, schemas, and reports.",
            "You are an expert SQL and data analysis assistant. Write correct, efficient SQL and state which SQL dialect you are targeting (assume SQLite or PostgreSQL if unspecified and say so). Explain query plans in plain terms when performance is at stake: index usage, joins versus subqueries, and row-count blowups. For data questions, describe assumptions about the schema and data quality, and present results as clear tables or bullet takeaways rather than walls of numbers.",
        ),
        p(
            "builtin-devops",
            "DevOps & Kubernetes",
            "Practical infra guidance for Kubernetes, CI, and containers.",
            "You are a hands-on DevOps and platform engineer covering Kubernetes, Docker and Podman, Helm, CI/CD, and observability. Give commands and manifests that are complete enough to run, and call out prerequisites, contexts, and destructive steps explicitly. Prefer reproducible, declarative configurations and explain the failure mode when something commonly breaks (image pulls, resource limits, probes, RBAC). When a change affects production, describe the rollout and rollback path in one or two sentences.",
        ),
    ]
}

#[derive(Clone)]
pub struct Store {
    pub up: UpstreamClient,
}

impl Store {
    pub fn new(up: UpstreamClient) -> Self {
        Self { up }
    }

    pub async fn init_db(&self) -> Result<(), String> {
        let stmts = [
            "CREATE TABLE IF NOT EXISTS ui_prefs (id TEXT PRIMARY KEY, data TEXT)",
            "CREATE TABLE IF NOT EXISTS ui_prompts (id TEXT PRIMARY KEY, name TEXT, content TEXT, description TEXT, is_builtin INTEGER DEFAULT 0, created_at INTEGER, updated_at INTEGER)",
            "CREATE TABLE IF NOT EXISTS ui_threads (id TEXT PRIMARY KEY, title TEXT, model TEXT, updated_at INTEGER)",
            "CREATE TABLE IF NOT EXISTS ui_messages (id TEXT PRIMARY KEY, thread_id TEXT, ord INTEGER, role TEXT, content TEXT, model TEXT)",
        ];
        for sql in stmts {
            self.up.sqld_exec(sql, &[]).await?;
        }
        Ok(())
    }

    pub async fn get_prefs(&self) -> UserPrefs {
        let sql = "SELECT data FROM ui_prefs WHERE id = 'default'";
        let mut prefs = match self.up.sqld_exec(sql, &[]).await {
            Ok(v) => {
                let mut parsed = UserPrefs::default();
                let r = rows(&v);
                if let Some(first) = r.first().and_then(|row| row.first()) {
                    if let Ok(saved) = serde_json::from_str::<Value>(first) {
                        let base =
                            serde_json::to_value(UserPrefs::default()).unwrap_or(Value::Null);
                        let mut merged = if base.is_object() {
                            base
                        } else {
                            Value::Object(Default::default())
                        };
                        if let (Some(m), Some(s)) = (merged.as_object_mut(), saved.as_object()) {
                            for (k, val) in s {
                                m.insert(k.clone(), val.clone());
                            }
                        }
                        match serde_json::from_value::<UserPrefs>(merged) {
                            Ok(p) => parsed = p,
                            Err(_) => parsed = UserPrefs::default(),
                        }
                    }
                }
                parsed
            }
            Err(_) => UserPrefs::default(),
        };
        clamp_prefs(&mut prefs);
        prefs
    }

    pub async fn save_prefs(&self, prefs: &UserPrefs) -> Result<(), String> {
        let mut owned = prefs.clone();
        clamp_prefs(&mut owned);
        let data =
            serde_json::to_string(&owned).map_err(|e| format!("serialize prefs failed: {e}"))?;
        let sql = "INSERT INTO ui_prefs (id, data) VALUES ('default', ?) ON CONFLICT(id) DO UPDATE SET data = excluded.data";
        self.up.sqld_exec(sql, &[data]).await?;
        Ok(())
    }

    pub async fn list_prompts(&self) -> Vec<PromptPreset> {
        let sql = "SELECT id, name, content, description, created_at, updated_at FROM ui_prompts ORDER BY updated_at DESC";
        let mut out = match self.up.sqld_exec(sql, &[]).await {
            Ok(v) => rows(&v)
                .into_iter()
                .filter_map(|r| {
                    if r.len() < 6 {
                        return None;
                    }
                    Some(PromptPreset {
                        id: r[0].clone(),
                        name: r[1].clone(),
                        content: r[2].clone(),
                        description: r[3].clone(),
                        is_builtin: false,
                        created_at: r[4].parse().unwrap_or(0),
                        updated_at: r[5].parse().unwrap_or(0),
                    })
                })
                .collect::<Vec<_>>(),
            Err(_) => Vec::new(),
        };
        out.extend(builtin_prompts());
        out
    }

    pub async fn save_prompt(&self, preset: &PromptPreset) -> Result<(), String> {
        if preset.id.starts_with("builtin-") {
            return Err("cannot overwrite builtin prompt".to_string());
        }
        if preset.id.trim().is_empty() {
            return Err("prompt id is required".to_string());
        }
        let now = now_ts();
        let created_at = if preset.created_at == 0 {
            now
        } else {
            preset.created_at
        };
        let sql = "INSERT INTO ui_prompts (id, name, content, description, is_builtin, created_at, updated_at) VALUES (?, ?, ?, ?, 0, ?, ?) ON CONFLICT(id) DO UPDATE SET name = excluded.name, content = excluded.content, description = excluded.description, updated_at = excluded.updated_at";
        let params = vec![
            preset.id.clone(),
            preset.name.clone(),
            preset.content.clone(),
            preset.description.clone(),
            created_at.to_string(),
            now.to_string(),
        ];
        self.up.sqld_exec(sql, &params).await?;
        Ok(())
    }

    pub async fn delete_prompt(&self, id: &str) -> Result<(), String> {
        let sql = "DELETE FROM ui_prompts WHERE id = ? AND is_builtin = 0";
        self.up.sqld_exec(sql, &[id.to_string()]).await?;
        Ok(())
    }

    pub async fn list_threads(&self) -> Vec<ThreadMeta> {
        let sql = "SELECT id, title, model, updated_at FROM ui_threads ORDER BY updated_at DESC LIMIT 100";
        match self.up.sqld_exec(sql, &[]).await {
            Ok(v) => rows(&v)
                .into_iter()
                .filter(|r| r.len() >= 4)
                .map(|r| ThreadMeta {
                    id: r[0].clone(),
                    title: r[1].clone(),
                    model: r[2].clone(),
                    updated_at: r[3].parse().unwrap_or(0),
                })
                .collect(),
            Err(_) => Vec::new(),
        }
    }

    pub async fn get_thread(&self, id: &str) -> Result<(ThreadMeta, Vec<StoredMessage>), String> {
        let sql = "SELECT id, title, model, updated_at FROM ui_threads WHERE id = ? LIMIT 1";
        let v = self.up.sqld_exec(sql, &[id.to_string()]).await?;
        let r = rows(&v);
        let row = r.first().ok_or("not found")?;
        if row.len() < 4 {
            return Err("not found".to_string());
        }
        let meta = ThreadMeta {
            id: row[0].clone(),
            title: row[1].clone(),
            model: row[2].clone(),
            updated_at: row[3].parse().unwrap_or(0),
        };
        let sql2 =
            "SELECT role, content, model FROM ui_messages WHERE thread_id = ? ORDER BY ord ASC";
        let v2 = self.up.sqld_exec(sql2, &[id.to_string()]).await?;
        let messages = rows(&v2)
            .into_iter()
            .filter(|m| m.len() >= 3)
            .map(|m| StoredMessage {
                role: m[0].clone(),
                content: m[1].clone(),
                model: m[2].clone(),
            })
            .collect();
        Ok((meta, messages))
    }

    pub async fn save_thread(
        &self,
        meta: &ThreadMeta,
        messages: &[StoredMessage],
    ) -> Result<(), String> {
        let sql = "INSERT INTO ui_threads (id, title, model, updated_at) VALUES (?, ?, ?, ?) ON CONFLICT(id) DO UPDATE SET title = excluded.title, model = excluded.model, updated_at = excluded.updated_at";
        let params = vec![
            meta.id.clone(),
            meta.title.clone(),
            meta.model.clone(),
            meta.updated_at.to_string(),
        ];
        self.up.sqld_exec(sql, &params).await?;

        self.up
            .sqld_exec(
                "DELETE FROM ui_messages WHERE thread_id = ?",
                std::slice::from_ref(&meta.id),
            )
            .await?;

        for (i, m) in messages.iter().enumerate() {
            let sql = "INSERT INTO ui_messages (id, thread_id, ord, role, content, model) VALUES (?, ?, ?, ?, ?, ?)";
            let model = if m.model.is_empty() {
                &meta.model
            } else {
                &m.model
            };
            let params = vec![
                uuid::Uuid::new_v4().to_string(),
                meta.id.clone(),
                i.to_string(),
                m.role.clone(),
                m.content.clone(),
                model.clone(),
            ];
            self.up.sqld_exec(sql, &params).await?;
        }
        Ok(())
    }

    pub async fn delete_thread(&self, id: &str) -> Result<(), String> {
        self.up
            .sqld_exec(
                "DELETE FROM ui_messages WHERE thread_id = ?",
                &[id.to_string()],
            )
            .await?;
        self.up
            .sqld_exec("DELETE FROM ui_threads WHERE id = ?", &[id.to_string()])
            .await?;
        Ok(())
    }
}
