//! WebUI document upload and local BM25 RAG retrieval endpoints.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use cowabunga_db::StorageError;
use cowabunga_db::storage::WebuiDocRow;
use serde_json::{Map, Value, json};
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

pub struct ScoredChunk {
    pub doc_id: String,
    pub doc_name: String,
    pub chunk_index: usize,
    pub text: String,
    pub score: f64,
}

/// Pure-Rust BM25 (k1 = 1.5, b = 0.75) over owned candidate documents' chunks.
pub fn bm25_rank(docs: &[WebuiDocRow], query: &str, top_k: usize) -> Vec<ScoredChunk> {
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

/// Compute embeddings for texts via an OpenAI-compatible embeddings endpoint.
pub async fn embed_texts(
    base_url: &str,
    texts: &[String],
    timeout_dur: Duration,
) -> Option<Vec<Vec<f32>>> {
    if texts.is_empty() {
        return Some(Vec::new());
    }
    let url = format!("{}/v1/embeddings", base_url.trim_end_matches('/'));
    reqwest::Url::parse(&url).ok()?;
    let client = reqwest::Client::builder()
        .timeout(timeout_dur)
        .connect_timeout(timeout_dur.min(Duration::from_secs(3)))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .ok()?;

    let work = async move {
        let resp = client
            .post(&url)
            .json(&json!({ "model": "bge-small-en-v1.5", "input": texts }))
            .send()
            .await
            .ok()?;
        if !resp.status().is_success() {
            return None;
        }
        let val: Value = resp.json().await.ok()?;
        let data = val.get("data")?.as_array()?;
        if data.len() != texts.len() {
            return None;
        }
        let all_have_index = data
            .iter()
            .all(|d| d.get("index").and_then(Value::as_u64).is_some());
        let mut ordered: Vec<(usize, &Value)> = data.iter().enumerate().collect();
        if all_have_index {
            ordered
                .sort_by_key(|(_, d)| d.get("index").and_then(Value::as_u64).unwrap_or(0) as usize);
        }
        let mut out = Vec::with_capacity(texts.len());
        for (_, item) in ordered {
            let arr = item.get("embedding")?.as_array()?;
            if arr.is_empty() {
                return None;
            }
            let mut vec = Vec::with_capacity(arr.len());
            for x in arr {
                let f = x.as_f64()?;
                if !f.is_finite() {
                    return None;
                }
                vec.push(f as f32);
            }
            out.push(vec);
        }
        Some(out)
    };

    tokio::time::timeout(timeout_dur, work).await.ok().flatten()
}

async fn index_doc_embeddings(
    state: &AppState,
    user_id: &str,
    doc_id: &str,
    chunks: &[String],
) -> bool {
    let base = state.pack3.sidecars.embeddings_base.clone();
    let limit = chunks.len().min(250);
    let to_embed = chunks[..limit].to_vec();
    let fut = async move {
        let mut all: Vec<Vec<f32>> = Vec::new();
        for batch in to_embed.chunks(64) {
            let vecs = embed_texts(&base, batch, Duration::from_secs(10)).await?;
            all.extend(vecs);
        }
        Some(all)
    };
    let vectors = match tokio::time::timeout(Duration::from_secs(25), fut).await {
        Ok(Some(v)) if !v.is_empty() => v,
        _ => return false,
    };
    let rounded: Vec<Vec<f64>> = vectors
        .iter()
        .map(|v| {
            v.iter()
                .map(|x| (((*x as f64) * 100_000.0).round() / 100_000.0))
                .collect()
        })
        .collect();
    let Ok(serialized) = serde_json::to_string(&rounded) else {
        return false;
    };
    state
        .storage
        .save_doc_embeddings(user_id, doc_id, &serialized)
        .await
        .is_ok()
}

fn cosine_similarity(a: &[f32], b: &[f32]) -> f64 {
    if a.is_empty() || a.len() != b.len() {
        return 0.0;
    }
    let mut dot = 0.0f64;
    let mut na = 0.0f64;
    let mut nb = 0.0f64;
    for (x, y) in a.iter().zip(b.iter()) {
        let xf = *x as f64;
        let yf = *y as f64;
        dot += xf * yf;
        na += xf * xf;
        nb += yf * yf;
    }
    if na <= 0.0 || nb <= 0.0 {
        return 0.0;
    }
    dot / (na.sqrt() * nb.sqrt())
}

fn round6(v: f64) -> f64 {
    (v * 1_000_000.0).round() / 1_000_000.0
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
        Ok(()) => {
            let embeddings_stored = index_doc_embeddings(&state, &auth.user_id, &id, &chunks).await;
            let mut meta = doc_meta_json(&row);
            meta["embeddings"] = json!(embeddings_stored);
            (StatusCode::CREATED, Json(meta)).into_response()
        }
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

    let collection_ids: Vec<String> = match body.get("collection_ids").filter(|v| !v.is_null()) {
        None => Vec::new(),
        Some(Value::Array(arr)) => {
            if arr.len() > 20 {
                return invalid_request_error("Field 'collection_ids' may contain at most 20 ids");
            }
            let mut out = Vec::with_capacity(arr.len());
            for v in arr {
                match v.as_str() {
                    Some(s) if valid_pack2_id(s) => out.push(s.to_string()),
                    _ => return invalid_request_error("Each 'collection_ids' entry is invalid"),
                }
            }
            out
        }
        _ => return invalid_request_error("Field 'collection_ids' must be an array of strings"),
    };

    let use_embeddings = match body.get("use_embeddings").filter(|v| !v.is_null()) {
        None => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return invalid_request_error("Field 'use_embeddings' must be a boolean"),
    };

    let mut merged_ids: Vec<String> = Vec::new();
    for id in &doc_ids {
        if !merged_ids.contains(id) {
            merged_ids.push(id.clone());
        }
    }
    for cid in &collection_ids {
        if let Ok(Some(row)) = state
            .storage
            .get_webui_kv(&auth.user_id, "collection", cid)
            .await
        {
            if let Ok(val) = serde_json::from_str::<Value>(&row.payload_json) {
                if let Some(arr) = val.get("docIds").and_then(Value::as_array) {
                    for item in arr {
                        if merged_ids.len() >= 100 {
                            break;
                        }
                        if let Some(s) = item.as_str() {
                            if valid_pack2_id(s) && !merged_ids.iter().any(|x| x == s) {
                                merged_ids.push(s.to_string());
                            }
                        }
                    }
                }
            }
        }
    }

    let docs_result = if merged_ids.is_empty() {
        state.storage.list_webui_documents(&auth.user_id).await
    } else {
        state
            .storage
            .get_webui_documents(&auth.user_id, &merged_ids)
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
    let cand_limit = (top_k * 4).min(40);
    let bm25_candidates = bm25_rank(&docs, query, cand_limit);

    if use_embeddings && !docs.is_empty() {
        let candidate_doc_ids: Vec<String> = docs.iter().map(|d| d.id.clone()).collect();
        let stored = state
            .storage
            .get_doc_embeddings(&auth.user_id, &candidate_doc_ids)
            .await
            .unwrap_or_default();
        let stored_count = stored.len();
        if stored_count > 0 {
            let base = &state.pack3.sidecars.embeddings_base;
            let query_input = vec![query.to_string()];
            let qvecs = embed_texts(base, &query_input, Duration::from_millis(2500)).await;
            if let Some(qvecs) = qvecs {
                if let Some(qvec) = qvecs.into_iter().next() {
                    let mut doc_lookup: HashMap<&str, (&str, Vec<String>)> = HashMap::new();
                    for doc in &docs {
                        if let Ok(chunks) = serde_json::from_str::<Vec<String>>(&doc.chunks_json) {
                            doc_lookup.insert(doc.id.as_str(), (doc.name.as_str(), chunks));
                        }
                    }

                    let mut vec_cands: Vec<(String, usize, f64)> = Vec::new();
                    for (doc_id, emb_json) in stored {
                        let Some((_, chunks)) = doc_lookup.get(doc_id.as_str()) else {
                            continue;
                        };
                        let Ok(embs) = serde_json::from_str::<Vec<Vec<f32>>>(&emb_json) else {
                            continue;
                        };
                        for (idx, emb) in embs.iter().take(chunks.len()).take(250).enumerate() {
                            if emb.len() != qvec.len() {
                                continue;
                            }
                            let sim = cosine_similarity(qvec.as_slice(), emb);
                            if sim.is_finite() {
                                vec_cands.push((doc_id.clone(), idx, sim));
                            }
                        }
                    }
                    vec_cands.sort_by(|a, b| {
                        b.2.partial_cmp(&a.2)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then(a.1.cmp(&b.1))
                            .then(a.0.cmp(&b.0))
                    });
                    vec_cands.truncate(cand_limit);

                    struct HybridAcc {
                        doc_id: String,
                        doc_name: String,
                        chunk_index: usize,
                        text: String,
                        score: f64,
                        bm25_score: Option<f64>,
                        vector_score: Option<f64>,
                    }
                    let mut map: HashMap<(String, usize), HybridAcc> = HashMap::new();
                    for (idx, cand) in bm25_candidates.into_iter().enumerate() {
                        let key = (cand.doc_id.clone(), cand.chunk_index);
                        let entry = map.entry(key).or_insert(HybridAcc {
                            doc_id: cand.doc_id.clone(),
                            doc_name: cand.doc_name.clone(),
                            chunk_index: cand.chunk_index,
                            text: cand.text.clone(),
                            score: 0.0,
                            bm25_score: None,
                            vector_score: None,
                        });
                        entry.score += 1.0 / (60.0 + (idx + 1) as f64);
                        entry.bm25_score = Some(cand.score);
                    }
                    for (idx, (doc_id, chunk_idx, vscore)) in vec_cands.into_iter().enumerate() {
                        let key = (doc_id.clone(), chunk_idx);
                        let Some((doc_name, chunks)) = doc_lookup.get(doc_id.as_str()) else {
                            continue;
                        };
                        let Some(text) = chunks.get(chunk_idx) else {
                            continue;
                        };
                        let entry = map.entry(key).or_insert(HybridAcc {
                            doc_id,
                            doc_name: (*doc_name).to_string(),
                            chunk_index: chunk_idx,
                            text: text.clone(),
                            score: 0.0,
                            bm25_score: None,
                            vector_score: None,
                        });
                        entry.score += 1.0 / (60.0 + (idx + 1) as f64);
                        entry.vector_score = Some(vscore);
                    }

                    let mut combined: Vec<HybridAcc> = map.into_values().collect();
                    combined.sort_by(|a, b| {
                        b.score
                            .partial_cmp(&a.score)
                            .unwrap_or(std::cmp::Ordering::Equal)
                            .then(a.chunk_index.cmp(&b.chunk_index))
                            .then(a.doc_id.cmp(&b.doc_id))
                    });
                    combined.truncate(top_k);

                    let results: Vec<Value> = combined
                        .into_iter()
                        .map(|r| {
                            let mut m = Map::new();
                            m.insert("doc_id".to_string(), json!(r.doc_id));
                            m.insert("doc_name".to_string(), json!(r.doc_name));
                            m.insert("chunk_index".to_string(), json!(r.chunk_index));
                            m.insert("text".to_string(), json!(r.text));
                            m.insert("score".to_string(), json!(round6(r.score)));
                            if let Some(b) = r.bm25_score {
                                m.insert("bm25_score".to_string(), json!(round6(b)));
                            }
                            if let Some(v) = r.vector_score {
                                m.insert("vector_score".to_string(), json!(round6(v)));
                            }
                            Value::Object(m)
                        })
                        .collect();

                    return (
                        StatusCode::OK,
                        Json(json!({
                            "results": results,
                            "method": "hybrid",
                            "doc_count": doc_count,
                        })),
                    )
                        .into_response();
                }
            }
        }
    }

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
