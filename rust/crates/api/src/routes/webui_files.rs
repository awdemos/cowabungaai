//! WebUI document upload and local BM25 RAG retrieval endpoints.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use cowabunga_db::storage::WebuiDocRow;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::routes::webui_chats::valid_pack2_id;
use crate::state::AppState;

const MAX_DOC_NAME_CHARS: usize = 120;
const MAX_DOC_CONTENT_CHARS: usize = 200_000;
const MAX_QUERY_CHARS: usize = 4000;
const MAX_RAG_DOC_IDS: usize = 50;
const DEFAULT_CHUNK_CHARS: usize = 1000;
const DEFAULT_CHUNK_OVERLAP: usize = 150;

/// Split text on UTF-8 character boundaries into overlapping chunks.
pub fn chunk_text(text: &str, chunk_chars: usize, overlap: usize) -> Vec<String> {
    if chunk_chars == 0 {
        return Vec::new();
    }
    let chars: Vec<char> = text.chars().collect();
    let n = chars.len();
    if n == 0 {
        return Vec::new();
    }
    let overlap = overlap.min(chunk_chars.saturating_sub(1));
    let mut chunks = Vec::new();
    let mut start = 0usize;
    while start < n {
        let hard_end = (start + chunk_chars).min(n);
        let mut end = hard_end;
        if hard_end < n {
            let window_start = hard_end.saturating_sub(200).max(start);
            let mut boundary = None;
            for i in (window_start..hard_end).rev() {
                if chars[i] == '\n' {
                    boundary = Some(i + 1);
                    break;
                }
            }
            if boundary.is_none() {
                for i in (window_start..hard_end).rev() {
                    if chars[i].is_whitespace() {
                        boundary = Some(i + 1);
                        break;
                    }
                }
            }
            if let Some(b) = boundary {
                end = b;
            }
        }
        let piece: String = chars[start..end].iter().collect();
        if !piece.trim().is_empty() {
            chunks.push(piece);
        }
        if end >= n {
            break;
        }
        start = end.saturating_sub(overlap).max(start + 1).min(n);
    }
    chunks
}

fn tokenize(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty() && !is_stopword(t))
        .collect()
}

fn is_stopword(token: &str) -> bool {
    matches!(
        token,
        "a" | "an"
            | "the"
            | "and"
            | "or"
            | "of"
            | "to"
            | "in"
            | "is"
            | "it"
            | "that"
            | "this"
            | "for"
            | "on"
            | "with"
            | "are"
            | "was"
            | "as"
            | "by"
            | "be"
            | "at"
            | "from"
            | "not"
            | "but"
    )
}

struct ScoredChunk {
    doc_id: String,
    doc_name: String,
    chunk_index: usize,
    text: String,
    score: f64,
}

/// Pure-Rust BM25 (k1 = 1.5, b = 0.75) over owned candidate documents' chunks.
fn bm25_rank(docs: &[WebuiDocRow], query: &str, top_k: usize) -> Vec<ScoredChunk> {
    let mut corpus: Vec<(String, String, usize, String, Vec<String>)> = Vec::new();
    for doc in docs {
        let Ok(chunks) = serde_json::from_str::<Vec<String>>(&doc.chunks_json) else {
            continue;
        };
        for (idx, chunk) in chunks.into_iter().enumerate() {
            let terms = tokenize(&chunk);
            corpus.push((doc.id.clone(), doc.name.clone(), idx, chunk, terms));
        }
    }
    if corpus.is_empty() {
        return Vec::new();
    }

    let n = corpus.len() as f64;
    let avgdl = corpus.iter().map(|c| c.4.len()).sum::<usize>() as f64 / n;
    let avgdl = if avgdl > 0.0 { avgdl } else { 1.0 };
    let mut df: HashMap<String, usize> = HashMap::new();
    for (_, _, _, _, terms) in &corpus {
        let unique: HashSet<&str> = terms.iter().map(String::as_str).collect();
        for t in unique {
            *df.entry(t.to_string()).or_insert(0) += 1;
        }
    }

    let query_terms: Vec<String> = tokenize(query)
        .into_iter()
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let k1 = 1.5f64;
    let b = 0.75f64;

    let mut scored = Vec::new();
    for (doc_id, doc_name, chunk_index, text, terms) in corpus {
        let mut tfs: HashMap<&str, usize> = HashMap::new();
        for t in &terms {
            *tfs.entry(t.as_str()).or_insert(0) += 1;
        }
        let dl = terms.len() as f64;
        let mut score = 0.0f64;
        for qt in &query_terms {
            let Some(&term_df) = df.get(qt.as_str()) else {
                continue;
            };
            let tf = *tfs.get(qt.as_str()).unwrap_or(&0) as f64;
            if tf == 0.0 {
                continue;
            }
            let idf = (((n - term_df as f64 + 0.5) / (term_df as f64 + 0.5)) + 1.0).ln();
            score += idf * (tf * (k1 + 1.0)) / (tf + k1 * (1.0 - b + b * dl / avgdl));
        }
        if score > 0.0 && score.is_finite() {
            scored.push(ScoredChunk {
                doc_id,
                doc_name,
                chunk_index,
                text,
                score,
            });
        }
    }

    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.chunk_index.cmp(&b.chunk_index))
            .then(a.doc_id.cmp(&b.doc_id))
    });
    scored.truncate(top_k);
    scored
}

fn doc_meta_json(row: &WebuiDocRow) -> Value {
    json!({
        "id": row.id,
        "name": row.name,
        "size_bytes": row.size_bytes,
        "chunk_count": row.chunk_count,
        "created_at": row.created_at,
    })
}

pub async fn upload_file(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be JSON with 'name' and 'content_text'");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object");
    }
    let Some(raw_name) = body.get("name").and_then(Value::as_str) else {
        return invalid_request_error("Field 'name' must be a string");
    };
    let name = raw_name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_DOC_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return invalid_request_error(
            "Field 'name' must be 1..120 characters without control characters",
        );
    }
    let Some(content_text) = body.get("content_text").and_then(Value::as_str) else {
        return invalid_request_error("Field 'content_text' must be a string");
    };
    let content_chars = content_text.chars().count();
    if content_text.trim().is_empty() || !(1..=MAX_DOC_CONTENT_CHARS).contains(&content_chars) {
        return invalid_request_error(
            "Field 'content_text' must be non-empty and at most 200000 characters",
        );
    }

    let chunks = chunk_text(content_text, DEFAULT_CHUNK_CHARS, DEFAULT_CHUNK_OVERLAP);
    if chunks.is_empty() {
        return invalid_request_error("Document produced no non-empty chunks");
    }
    let Ok(chunks_json) = serde_json::to_string(&chunks) else {
        return invalid_request_error("Failed to serialize document chunks");
    };
    let chunk_count = chunks.len() as i64;
    let id = format!("doc-{}", &Uuid::new_v4().simple().to_string()[..24]);
    let row = WebuiDocRow {
        id: id.clone(),
        user_id: auth.user_id.clone(),
        name: name.to_string(),
        chunks_json,
        chunk_count,
        size_bytes: content_text.len() as i64,
        created_at: chrono::Utc::now().timestamp_millis(),
    };

    match state.storage.insert_webui_document(row.clone()).await {
        Ok(()) => (StatusCode::CREATED, Json(doc_meta_json(&row))).into_response(),
        Err(StorageError::Conflict(msg)) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        Err(err) => {
            tracing::warn!(error = %err, "insert_webui_document storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to store document",
                None,
            )
        }
    }
}

pub async fn list_files(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_webui_documents(&auth.user_id).await {
        Ok(rows) => {
            let data: Vec<Value> = rows.iter().map(doc_meta_json).collect();
            (StatusCode::OK, Json(json!({ "data": data }))).into_response()
        }
        Err(err) => {
            tracing::warn!(error = %err, "list_webui_documents storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to list documents",
                None,
            )
        }
    }
}

pub async fn delete_file(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_pack2_id(&id) {
        return invalid_request_error("Invalid document id");
    }
    match state
        .storage
        .delete_webui_document(&auth.user_id, &id)
        .await
    {
        Ok(true) => (StatusCode::OK, Json(json!({ "id": id, "deleted": true }))).into_response(),
        Ok(false) => not_found_error("Document was not found"),
        Err(err) => {
            tracing::warn!(error = %err, "delete_webui_document storage error");
            error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to delete document",
                None,
            )
        }
    }
}

pub async fn rag_query(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object with 'query'");
    };
    if !body.is_object() {
        return invalid_request_error("Body must be a JSON object with 'query'");
    }
    let Some(query) = body.get("query").and_then(Value::as_str).map(str::trim) else {
        return invalid_request_error("Field 'query' must be a non-empty string");
    };
    if query.is_empty() || query.chars().count() > MAX_QUERY_CHARS {
        return invalid_request_error("Field 'query' must be 1..4000 characters");
    }

    let top_k = match body.get("top_k").filter(|v| !v.is_null()) {
        None => 4usize,
        Some(v) => match v.as_i64() {
            Some(n) if (1..=10).contains(&n) => n as usize,
            _ => return invalid_request_error("Field 'top_k' must be an integer between 1 and 10"),
        },
    };

    let doc_ids: Vec<String> = match body.get("doc_ids").filter(|v| !v.is_null()) {
        None => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > MAX_RAG_DOC_IDS {
                return invalid_request_error("Field 'doc_ids' may contain at most 50 ids");
            }
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v.as_str() {
                    Some(s) if valid_pack2_id(s) => out.push(s.to_string()),
                    _ => return invalid_request_error("Each 'doc_ids' entry is invalid"),
                }
            }
            out
        }
        _ => return invalid_request_error("Field 'doc_ids' must be an array of strings"),
    };

    let docs_result = if doc_ids.is_empty() {
        state.storage.list_webui_documents(&auth.user_id).await
    } else {
        state
            .storage
            .get_webui_documents(&auth.user_id, &doc_ids)
            .await
    };
    let docs = match docs_result {
        Ok(d) => d,
        Err(err) => {
            tracing::warn!(error = %err, "rag_query storage error");
            return error_response(
                StatusCode::INTERNAL_SERVER_ERROR,
                "server_error",
                "Failed to query documents",
                None,
            );
        }
    };
    let doc_count = docs.len();
    let ranked = bm25_rank(&docs, query, top_k);
    let results: Vec<Value> = ranked
        .into_iter()
        .map(|r| {
            json!({
                "doc_id": r.doc_id,
                "doc_name": r.doc_name,
                "chunk_index": r.chunk_index,
                "text": r.text,
                "score": r.score,
            })
        })
        .collect();

    (
        StatusCode::OK,
        Json(json!({
            "results": results,
            "method": "bm25",
            "doc_count": doc_count,
        })),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunk_text_unicode_and_overlap_safety() {
        for text in [
            "",
            "short",
            &"a".repeat(5000),
            &"é🚀猫".repeat(1500),
            &"paragraph one words here.\n\n".repeat(300),
            &"word ".repeat(3000),
        ] {
            let chunks = chunk_text(text, 1000, 150);
            assert!(chunks.iter().all(|c| !c.trim().is_empty()));
            if !text.trim().is_empty() {
                assert!(!chunks.is_empty());
            }
            let non_ws: String = text.chars().filter(|c| !c.is_whitespace()).collect();
            let joined_non_ws: String = chunks
                .iter()
                .map(|c| {
                    c.chars()
                        .filter(|ch| !ch.is_whitespace())
                        .collect::<String>()
                })
                .collect::<Vec<_>>()
                .join("");
            if !non_ws.is_empty() {
                // Non-overlap step advances at most chunk_chars, never skipping chars.
                let prefix: String = non_ws.chars().take(40).collect();
                assert!(joined_non_ws.contains(&prefix));
            }
            let chunks_small = chunk_text(text, 50, 10);
            assert!(chunks_small.iter().all(|c| !c.is_empty()));
            let chunks_zero_overlap = chunk_text(text, 64, 0);
            if !text.is_empty() {
                assert_eq!(
                    chunks_zero_overlap.concat().chars().count(),
                    text.chars().count()
                );
            }
            let chunks_big_overlap = chunk_text(text, 10, 50);
            assert!(chunks_big_overlap.iter().all(|c| !c.is_empty()));
        }

        let unicode = "é🚀猫".repeat(40);
        let pieces = chunk_text(&unicode, 7, 2);
        assert!(pieces.len() > 5);
        for p in &pieces {
            assert!(p.chars().count() <= 7);
        }
        let no_gap = chunk_text(&"é".repeat(500), 100, 20);
        for piece in &no_gap {
            assert_eq!(piece.len(), piece.chars().count() * 2);
        }
    }

    #[test]
    fn bm25_scores_relevant_positive_and_filters_zero() {
        let docs = vec![
            WebuiDocRow {
                id: "doc-1".to_string(),
                user_id: "u".to_string(),
                name: "rust.txt".to_string(),
                chunks_json: serde_json::to_string(&[
                    "Rust ownership borrowing lifetime compiler memory safety".to_string(),
                    "Photosynthesis converts sunlight into chemical energy in plants".to_string(),
                ])
                .unwrap(),
                chunk_count: 2,
                size_bytes: 100,
                created_at: 1,
            },
            WebuiDocRow {
                id: "doc-2".to_string(),
                user_id: "u".to_string(),
                name: "cooking.txt".to_string(),
                chunks_json: serde_json::to_string(&[
                    "Bread baking yeast flour oven recipe".to_string()
                ])
                .unwrap(),
                chunk_count: 1,
                size_bytes: 40,
                created_at: 2,
            },
        ];
        let ranked = bm25_rank(&docs, "rust ownership compiler", 4);
        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].doc_id, "doc-1");
        assert_eq!(ranked[0].chunk_index, 0);
        assert!(ranked[0].score > 0.0);

        assert!(bm25_rank(&docs, "zzzznotpresent", 4).is_empty());
        assert_eq!(bm25_rank(&docs, "bread yeast", 4)[0].doc_id, "doc-2");
        assert_eq!(bm25_rank(&docs, "rust", 0).len(), 0);
    }
}
