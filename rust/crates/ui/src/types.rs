use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    pub temperature: Option<f64>,
    pub top_p: Option<f64>,
    pub max_tokens: Option<i32>,
    pub system_prompt: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StoredMessage {
    pub role: String,
    pub content: String,
    #[serde(default)]
    pub model: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ThreadMeta {
    pub id: String,
    pub title: String,
    pub model: String,
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SaveThreadBody {
    pub meta: ThreadMeta,
    pub messages: Vec<StoredMessage>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PromptPreset {
    pub id: String,
    pub name: String,
    pub content: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub is_builtin: bool,
    #[serde(default)]
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserPrefs {
    pub theme: String,
    pub default_model: String,
    pub temperature: f64,
    pub top_p: f64,
    pub max_tokens: i32,
    pub send_on_enter: bool,
    pub font_size: i32,
    pub compact_mode: bool,
    pub default_prompt_id: String,
    pub show_stats: bool,
    pub markdown_enabled: bool,
    pub default_system_prompt: String,
}

impl Default for UserPrefs {
    fn default() -> Self {
        Self {
            theme: "dark".to_string(),
            default_model: "lfm3".to_string(),
            temperature: 0.2,
            top_p: 1.0,
            max_tokens: 512,
            send_on_enter: true,
            font_size: 15,
            compact_mode: false,
            default_prompt_id: String::new(),
            show_stats: true,
            markdown_enabled: true,
            default_system_prompt: "You are a helpful, concise assistant.".to_string(),
        }
    }
}
