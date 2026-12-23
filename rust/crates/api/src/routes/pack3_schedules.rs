//! Pack 3 scheduled prompts: cron/interval schedules, CRUD, runner, and SSE events.
//!
//! Cron schedules run in UTC (5-field expressions). Interval schedules run every
//! `intervalMinutes` from the previous computation timestamp.

use std::collections::HashSet;
use std::panic::AssertUnwindSafe;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use axum::{
    Json,
    extract::{Extension, Path, State, rejection::JsonRejection},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use chrono::{Datelike, Timelike};
use cowabunga_db::StorageError;
use cowabunga_db::storage::{WebuiChatWrite, WebuiKvRow};
use futures::FutureExt;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::auth::AuthUser;
use crate::error::{error_response, invalid_request_error, not_found_error};
use crate::routes::pack3_prefs::valid_kv_id;
use crate::state::AppState;
use crate::types::chat::ChatCompletionRequest;

const KIND: &str = "schedule";
const MAX_SCHEDULES_PER_USER: usize = 50;
const CRON_SCAN_LIMIT: usize = 525_600;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CronSpec {
    pub minutes: Vec<u32>,
    pub hours: Vec<u32>,
    pub days_of_month: Vec<u32>,
    pub months: Vec<u32>,
    pub days_of_week: Vec<u32>,
    pub dom_star: bool,
    pub dow_star: bool,
}

fn parse_number(token: &str, min: u32, max: u32, is_dow: bool, names: bool) -> Option<u32> {
    let raw = token.trim();
    let val: u32 = if !raw.is_empty() && raw.bytes().all(|b| b.is_ascii_digit()) {
        raw.parse().ok()?
    } else if names {
        let upper = raw.to_ascii_uppercase();
        let mapped = match upper.as_str() {
            "JAN" if !is_dow => 1,
            "FEB" if !is_dow => 2,
            "MAR" if !is_dow => 3,
            "APR" if !is_dow => 4,
            "MAY" if !is_dow => 5,
            "JUN" if !is_dow => 6,
            "JUL" if !is_dow => 7,
            "AUG" if !is_dow => 8,
            "SEP" if !is_dow => 9,
            "OCT" if !is_dow => 10,
            "NOV" if !is_dow => 11,
            "DEC" if !is_dow => 12,
            "SUN" if is_dow => 0,
            "MON" if is_dow => 1,
            "TUE" if is_dow => 2,
            "WED" if is_dow => 3,
            "THU" if is_dow => 4,
            "FRI" if is_dow => 5,
            "SAT" if is_dow => 6,
            _ => return None,
        };
        mapped
    } else {
        return None;
    };
    let val = if is_dow && val == 7 { 0 } else { val };
    if val >= min && val <= max {
        Some(val)
    } else {
        None
    }
}

fn parse_cron_field(
    field: &str,
    min: u32,
    max: u32,
    is_dow: bool,
    names: bool,
) -> Option<Vec<u32>> {
    if field.is_empty() {
        return None;
    }
    let mut set: HashSet<u32> = HashSet::new();
    for part in field.split(',') {
        if part.is_empty() {
            return None;
        }
        let (range_part, step) = match part.split_once('/') {
            Some((r, s)) => {
                if s.is_empty() || !s.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                let n: u32 = s.parse().ok()?;
                if n == 0 {
                    return None;
                }
                (r, n)
            }
            None => (part, 1),
        };

        let (start_raw, end_raw) = match range_part.split_once('-') {
            Some((a, b)) => (a, Some(b)),
            None => (range_part, None),
        };

        if range_part == "*" {
            for v in (min..=max).step_by(step as usize) {
                set.insert(v);
            }
            continue;
        }

        let start = parse_number(start_raw, min, if is_dow { 7 } else { max }, is_dow, names)?;
        let end = match end_raw {
            Some(b) => parse_number(b, min, if is_dow { 7 } else { max }, is_dow, names)?,
            None => {
                if part.contains('/') {
                    if is_dow { 7 } else { max }
                } else {
                    start
                }
            }
        };
        if start > end {
            return None;
        }
        for raw_v in (start..=end).step_by(step as usize) {
            let v = if is_dow && raw_v == 7 { 0 } else { raw_v };
            if v >= min && v <= max {
                set.insert(v);
            }
        }
    }
    if set.is_empty() {
        return None;
    }
    let mut out: Vec<u32> = set.into_iter().collect();
    out.sort_unstable();
    Some(out)
}

pub fn parse_cron(expr: &str) -> Option<CronSpec> {
    let fields: Vec<&str> = expr.split_whitespace().collect();
    if fields.len() != 5 {
        return None;
    }
    let minutes = parse_cron_field(fields[0], 0, 59, false, false)?;
    let hours = parse_cron_field(fields[1], 0, 23, false, false)?;
    let days_of_month = parse_cron_field(fields[2], 1, 31, false, false)?;
    let months = parse_cron_field(fields[3], 1, 12, false, true)?;
    let days_of_week = parse_cron_field(fields[4], 0, 6, true, true)?;
    Some(CronSpec {
        minutes,
        hours,
        days_of_month,
        months,
        days_of_week,
        dom_star: fields[2].starts_with('*'),
        dow_star: fields[4].starts_with('*'),
    })
}

pub fn next_cron_after_ms(expr: &str, after_ms: i64) -> Option<i64> {
    let spec = parse_cron(expr)?;
    let start_ms = (after_ms + 60_000).div_euclid(60_000) * 60_000;
    for step in 0..CRON_SCAN_LIMIT {
        let ts_ms = start_ms.checked_add((step as i64).checked_mul(60_000)?)?;
        let dt = chrono::DateTime::from_timestamp_millis(ts_ms)?;
        if !spec.minutes.contains(&dt.minute())
            || !spec.hours.contains(&dt.hour())
            || !spec.months.contains(&dt.month())
        {
            continue;
        }
        let dom_match = spec.days_of_month.contains(&dt.day());
        let dow_match = spec
            .days_of_week
            .contains(&dt.weekday().num_days_from_sunday());
        let day_ok = if !spec.dom_star && !spec.dow_star {
            dom_match || dow_match
        } else {
            dom_match && dow_match
        };
        if day_ok {
            return Some(ts_ms);
        }
    }
    None
}

pub fn compute_next_run_ms(payload: &Value, from_ms: i64) -> Option<i64> {
    let schedule_type = payload.get("scheduleType").and_then(Value::as_str);
    if schedule_type == Some("interval")
        || (schedule_type.is_none() && payload.get("cron").is_none())
    {
        let minutes = payload.get("intervalMinutes")?.as_i64()?;
        if !(1..=10_080).contains(&minutes) {
            return None;
        }
        return Some(from_ms.saturating_add(minutes.saturating_mul(60_000)));
    }
    let cron = payload.get("cron")?.as_str()?;
    next_cron_after_ms(cron, from_ms)
}

fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    s.chars().take(max_chars).collect()
}

fn storage_err_response(err: &StorageError, action: &str) -> Response {
    tracing::warn!(error = %err, action, "schedule storage error");
    match err {
        StorageError::Conflict(msg) => {
            error_response(StatusCode::CONFLICT, "invalid_request_error", msg, None)
        }
        _ => error_response(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "Failed to persist schedule",
            None,
        ),
    }
}

fn allowed_field(key: &str) -> bool {
    matches!(
        key,
        "name"
            | "prompt"
            | "model"
            | "scheduleType"
            | "cron"
            | "intervalMinutes"
            | "enabled"
            | "webhookUrl"
            | "systemPrompt"
    )
}

async fn validate_schedule_object(
    state: &AppState,
    mut obj: Map<String, Value>,
    from_ms: i64,
) -> Result<Value, String> {
    let name = obj
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| {
            let n = s.chars().count();
            (1..=100).contains(&n) && !s.chars().any(char::is_control)
        })
        .ok_or_else(|| "name must be 1..100 characters without control characters".to_string())?
        .to_string();

    let prompt = obj
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| (1..=8000).contains(&s.chars().count()))
        .ok_or_else(|| "prompt must be 1..8000 characters".to_string())?
        .to_string();

    let model = obj
        .get("model")
        .and_then(Value::as_str)
        .map(str::to_string)
        .filter(|m| state.model_registry.get(m).is_some())
        .ok_or_else(|| "model must be a configured model".to_string())?;

    let schedule_type = match obj.get("scheduleType").and_then(Value::as_str) {
        Some("cron") => "cron".to_string(),
        Some("interval") => "interval".to_string(),
        Some(_) => return Err("scheduleType must be \"cron\" or \"interval\"".to_string()),
        None => {
            if obj
                .get("cron")
                .and_then(Value::as_str)
                .map(|s| !s.trim().is_empty())
                .unwrap_or(false)
            {
                "cron".to_string()
            } else {
                "interval".to_string()
            }
        }
    };

    obj.insert("name".to_string(), Value::String(name));
    obj.insert("prompt".to_string(), Value::String(prompt));
    obj.insert("model".to_string(), Value::String(model));
    obj.insert(
        "scheduleType".to_string(),
        Value::String(schedule_type.clone()),
    );

    if schedule_type == "cron" {
        let cron_str = obj
            .get("cron")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| parse_cron(s).is_some())
            .ok_or_else(|| "cron must be a valid 5-field cron expression".to_string())?
            .to_string();
        obj.insert("cron".to_string(), Value::String(cron_str));
        obj.remove("intervalMinutes");
    } else {
        let interval = obj
            .get("intervalMinutes")
            .and_then(Value::as_i64)
            .filter(|n| (1..=10_080).contains(n))
            .ok_or_else(|| "intervalMinutes must be an integer between 1 and 10080".to_string())?;
        obj.insert("intervalMinutes".to_string(), json!(interval));
        obj.remove("cron");
    }

    match obj.get("enabled") {
        None => {
            obj.insert("enabled".to_string(), Value::Bool(true));
        }
        Some(v) if v.is_boolean() => {}
        Some(_) => return Err("enabled must be a boolean".to_string()),
    }

    match obj.get("webhookUrl") {
        None | Some(Value::Null) => {
            obj.remove("webhookUrl");
        }
        Some(v) => {
            let raw = v
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .ok_or_else(|| "webhookUrl must be a non-empty URL string".to_string())?;
            if raw.len() > 2048 {
                return Err("webhookUrl exceeds 2048 characters".to_string());
            }
            crate::ssrf::validate_outbound_url(raw, false)
                .await
                .map_err(|e| format!("webhookUrl rejected: {e}"))?;
            obj.insert("webhookUrl".to_string(), Value::String(raw.to_string()));
        }
    }

    match obj.get("systemPrompt") {
        None | Some(Value::Null) => {
            obj.insert("systemPrompt".to_string(), Value::String(String::new()));
        }
        Some(v) => {
            let s = v
                .as_str()
                .filter(|s| s.chars().count() <= 8000)
                .ok_or_else(|| {
                    "systemPrompt must be a string of at most 8000 characters".to_string()
                })?;
            obj.insert("systemPrompt".to_string(), Value::String(s.to_string()));
        }
    }

    if obj
        .get("createdAt")
        .and_then(Value::as_i64)
        .is_none_or(|n| n <= 0)
    {
        obj.insert("createdAt".to_string(), json!(from_ms));
    }

    let val = Value::Object(obj);
    let next_run = compute_next_run_ms(&val, from_ms)
        .ok_or_else(|| "could not compute nextRunAt".to_string())?;
    let mut final_obj = match val {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    final_obj.insert("nextRunAt".to_string(), json!(next_run));
    Ok(Value::Object(final_obj))
}

pub async fn list_schedules(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
) -> Response {
    match state.storage.list_webui_kv(&auth.user_id, KIND).await {
        Ok(rows) => {
            let mut items: Vec<Value> = rows
                .into_iter()
                .filter_map(|r| serde_json::from_str::<Value>(&r.payload_json).ok())
                .filter(|v| v.is_object())
                .collect();
            items.sort_by(|a, b| {
                let ta = a.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                let tb = b.get("createdAt").and_then(Value::as_i64).unwrap_or(0);
                tb.cmp(&ta)
            });
            (StatusCode::OK, Json(json!({ "schedules": items }))).into_response()
        }
        Err(err) => storage_err_response(&err, "list_schedules"),
    }
}

pub async fn create_schedule(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    let Some(body_obj) = body.as_object() else {
        return invalid_request_error("Body must be a JSON object");
    };

    let existing = match state.storage.list_webui_kv(&auth.user_id, KIND).await {
        Ok(rows) => rows,
        Err(err) => return storage_err_response(&err, "create_schedule"),
    };
    if existing.len() >= MAX_SCHEDULES_PER_USER {
        return invalid_request_error("Schedule limit of 50 per user exceeded");
    }

    let id = match body_obj.get("id") {
        None | Some(Value::Null) => {
            let hex = Uuid::new_v4().simple().to_string();
            format!("sched-{}", &hex[..16])
        }
        Some(v) => match v.as_str().filter(|s| valid_kv_id(s)) {
            Some(s) => s.to_string(),
            None => return invalid_request_error("Invalid schedule id"),
        },
    };
    if existing.iter().any(|r| r.id == id) {
        return error_response(
            StatusCode::CONFLICT,
            "invalid_request_error",
            "Schedule id already exists",
            None,
        );
    }

    let now = now_ms();
    let mut map = Map::new();
    for (k, v) in body_obj {
        if allowed_field(k) {
            map.insert(k.clone(), v.clone());
        }
    }
    map.insert("id".to_string(), Value::String(id.clone()));
    map.insert("createdAt".to_string(), json!(now));
    map.insert(
        "enabled".to_string(),
        body_obj
            .get("enabled")
            .cloned()
            .unwrap_or(Value::Bool(true)),
    );

    let clean = match validate_schedule_object(&state, map, now).await {
        Ok(v) => v,
        Err(msg) => return invalid_request_error(msg),
    };
    let Ok(serialized) = serde_json::to_string(&clean) else {
        return invalid_request_error("Schedule could not be serialized");
    };
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, KIND, &id, &serialized, now)
        .await
    {
        Ok(()) => (StatusCode::CREATED, Json(json!({ "schedule": clean }))).into_response(),
        Err(err) => storage_err_response(&err, "create_schedule"),
    }
}

pub async fn update_schedule(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
    payload: Result<Json<Value>, JsonRejection>,
) -> Response {
    if !valid_kv_id(&id) {
        return invalid_request_error("Invalid schedule id");
    }
    let Ok(Json(body)) = payload else {
        return invalid_request_error("Body must be a JSON object");
    };
    let Some(body_obj) = body.as_object() else {
        return invalid_request_error("Body must be a JSON object");
    };

    let row = match state.storage.get_webui_kv(&auth.user_id, KIND, &id).await {
        Ok(Some(r)) => r,
        Ok(None) => return not_found_error("Schedule was not found"),
        Err(err) => return storage_err_response(&err, "update_schedule"),
    };
    let existing_val: Value = match serde_json::from_str::<Value>(&row.payload_json) {
        Ok(v) if v.is_object() => v,
        _ => return not_found_error("Schedule was not found"),
    };
    let mut merged: Map<String, Value> = match existing_val {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    for (k, v) in body_obj {
        if allowed_field(k) {
            merged.insert(k.clone(), v.clone());
        }
    }
    merged.insert("id".to_string(), Value::String(id.clone()));

    let now = now_ms();
    let clean = match validate_schedule_object(&state, merged, now).await {
        Ok(v) => v,
        Err(msg) => return invalid_request_error(msg),
    };
    let Ok(serialized) = serde_json::to_string(&clean) else {
        return invalid_request_error("Schedule could not be serialized");
    };
    match state
        .storage
        .upsert_webui_kv(&auth.user_id, KIND, &id, &serialized, now)
        .await
    {
        Ok(()) => (StatusCode::OK, Json(json!({ "schedule": clean }))).into_response(),
        Err(err) => storage_err_response(&err, "update_schedule"),
    }
}

pub async fn delete_schedule(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_kv_id(&id) {
        return invalid_request_error("Invalid schedule id");
    }
    match state
        .storage
        .delete_webui_kv(&auth.user_id, KIND, &id)
        .await
    {
        Ok(deleted) => (
            StatusCode::OK,
            Json(json!({ "id": id, "deleted": deleted })),
        )
            .into_response(),
        Err(err) => storage_err_response(&err, "delete_schedule"),
    }
}

static IN_FLIGHT: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();

fn in_flight() -> &'static Mutex<HashSet<String>> {
    IN_FLIGHT.get_or_init(|| Mutex::new(HashSet::new()))
}

struct InFlightGuard(String);

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
        set.remove(&self.0);
    }
}

fn try_mark_in_flight(key: &str) -> Option<InFlightGuard> {
    let mut set = in_flight().lock().unwrap_or_else(|e| e.into_inner());
    if set.insert(key.to_string()) {
        Some(InFlightGuard(key.to_string()))
    } else {
        None
    }
}

pub async fn run_schedule_now(
    State(state): State<Arc<AppState>>,
    Extension(auth): Extension<AuthUser>,
    Path(id): Path<String>,
) -> Response {
    if !valid_kv_id(&id) {
        return invalid_request_error("Invalid schedule id");
    }
    match state.storage.get_webui_kv(&auth.user_id, KIND, &id).await {
        Ok(Some(_)) => {}
        Ok(None) => return not_found_error("Schedule was not found"),
        Err(err) => return storage_err_response(&err, "run_schedule_now"),
    }

    let key = format!("{}:{}", auth.user_id, id);
    let Some(guard) = try_mark_in_flight(&key) else {
        return (
            StatusCode::ACCEPTED,
            Json(json!({ "ok": true, "started": false })),
        )
            .into_response();
    };
    let state_for_task = Arc::clone(&state);
    let user_id = auth.user_id.clone();
    let schedule_id = id.clone();
    tokio::spawn(async move {
        let _guard = guard;
        let res = AssertUnwindSafe(execute_schedule(
            state_for_task,
            &user_id,
            &schedule_id,
            true,
        ))
        .catch_unwind()
        .await;
        if res.is_err() {
            tracing::warn!(schedule_id = %schedule_id, "manual schedule run panicked");
        }
    });

    (
        StatusCode::ACCEPTED,
        Json(json!({ "ok": true, "started": true })),
    )
        .into_response()
}

pub fn spawn_scheduler(state: Arc<AppState>) {
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(15));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            ticker.tick().await;
            let res = AssertUnwindSafe(tick_scheduler(&state))
                .catch_unwind()
                .await;
            if res.is_err() {
                tracing::warn!("scheduler tick panicked");
            }
        }
    });
}

async fn tick_scheduler(state: &Arc<AppState>) {
    let rows: Vec<WebuiKvRow> = match state.storage.list_kv_by_kind_all_users(KIND, 500).await {
        Ok(rows) => rows,
        Err(err) => {
            tracing::warn!(error = %err, "scheduler failed to list schedules");
            return;
        }
    };
    let now = now_ms();
    for row in rows {
        let Ok(payload) = serde_json::from_str::<Value>(&row.payload_json) else {
            continue;
        };
        if payload.get("enabled").and_then(Value::as_bool) != Some(true) {
            continue;
        }
        let next_run = payload
            .get("nextRunAt")
            .and_then(Value::as_i64)
            .unwrap_or(i64::MAX);
        if next_run > now {
            continue;
        }
        let key = format!("{}:{}", row.user_id, row.id);
        let Some(guard) = try_mark_in_flight(&key) else {
            continue;
        };
        let _guard = guard;
        let res = AssertUnwindSafe(execute_schedule(
            Arc::clone(state),
            &row.user_id,
            &row.id,
            false,
        ))
        .catch_unwind()
        .await;
        if res.is_err() {
            tracing::warn!(schedule_id = %row.id, "scheduler tick execution panicked");
        }
    }
}

fn extract_assistant_text(val: &Value) -> Option<String> {
    let choice = val.get("choices").and_then(Value::as_array)?.first();
    let content = choice
        .and_then(|c| c.get("message"))
        .and_then(|m| m.get("content"))
        .or_else(|| {
            choice
                .and_then(|c| c.get("chat_item"))
                .and_then(|ci| ci.get("content"))
        })
        .or_else(|| val.get("chat_item").and_then(|ci| ci.get("content")));
    match content {
        Some(Value::String(s)) if !s.trim().is_empty() => Some(s.clone()),
        Some(Value::Array(parts)) => {
            let joined: String = parts
                .iter()
                .filter_map(|p| p.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("");
            if joined.trim().is_empty() {
                None
            } else {
                Some(joined)
            }
        }
        _ => None,
    }
}

pub async fn execute_schedule(state: Arc<AppState>, user_id: &str, schedule_id: &str, force: bool) {
    let row = match state.storage.get_webui_kv(user_id, KIND, schedule_id).await {
        Ok(Some(r)) => r,
        Ok(None) => {
            tracing::warn!(schedule_id, "schedule row disappeared before execution");
            return;
        }
        Err(err) => {
            tracing::warn!(schedule_id, error = %err, "schedule load failed");
            return;
        }
    };
    let payload: Value = match serde_json::from_str::<Value>(&row.payload_json) {
        Ok(v) if v.is_object() => v,
        _ => return,
    };
    if !force && payload.get("enabled").and_then(Value::as_bool) != Some(true) {
        return;
    }

    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("Schedule")
        .to_string();
    let prompt = payload
        .get("prompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let system_prompt = payload
        .get("systemPrompt")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();

    let run_result: Result<String, String> = async {
        let model_cfg = state
            .model_registry
            .get(&model)
            .ok_or_else(|| format!("model '{model}' is not configured"))?;
        let mut msgs = Vec::new();
        if !system_prompt.trim().is_empty() {
            msgs.push(json!({ "role": "system", "content": system_prompt }));
        }
        msgs.push(json!({ "role": "user", "content": prompt }));
        let req: ChatCompletionRequest = serde_json::from_value(json!({
            "model": model,
            "messages": msgs,
            "stream": false,
            "max_tokens": 2048,
            "temperature": 0.4,
        }))
        .map_err(|e| format!("invalid completion request: {e}"))?;
        req.validate().map_err(|e| e.to_string())?;

        let backend = state.backend_for_model(&model, &model_cfg.backend);
        let auth = AuthUser {
            user_id: user_id.to_string(),
            api_key_id: "schedule-runner".to_string(),
            api_key_name: "schedule".to_string(),
            is_admin: false,
            scopes: vec![],
            allowed_models: vec![],
            allowed_cidrs: vec![],
            workspace_id: None,
            client_ip: "127.0.0.1".to_string(),
        };
        let outcome = tokio::time::timeout(
            Duration::from_secs(120),
            backend.complete_openai(&auth, req),
        )
        .await
        .map_err(|_| "completion timed out after 120s".to_string())?
        .map_err(|e| e.to_string())?;
        extract_assistant_text(&outcome).ok_or_else(|| "model returned empty response".to_string())
    }
    .await;

    let now = now_ms();
    let mut last_thread_id: Option<String> = None;
    let (ok_flag, summary_text, err_message) = match run_result {
        Ok(text) => {
            let hex1 = Uuid::new_v4().simple().to_string();
            let hex2 = Uuid::new_v4().simple().to_string();
            let tid = format!("sched-{}", &hex1[..24]);
            let bid = format!("b-{}", &hex2[..12]);
            let thread_msgs = vec![
                json!({ "role": "user", "content": prompt }),
                json!({ "role": "assistant", "content": text, "model": model, "scheduled": true }),
            ];
            let dt_str = chrono::DateTime::from_timestamp_millis(now)
                .map(|dt| dt.format("%Y-%m-%d %H:%M").to_string())
                .unwrap_or_else(|| "unknown".to_string());
            let title = truncate_chars(&format!("{name} - {dt_str}"), 200);
            let thread_val = json!({
                "id": tid,
                "title": title,
                "model": model,
                "messages": thread_msgs,
                "branches": [{
                    "id": bid,
                    "name": "Main",
                    "createdAt": now,
                    "messages": thread_msgs,
                }],
                "activeBranchId": bid,
                "createdAt": now,
                "updatedAt": now,
                "systemPrompt": system_prompt,
            });
            let payload_json = serde_json::to_string(&thread_val).unwrap_or_default();
            match state
                .storage
                .upsert_webui_chats(
                    user_id,
                    vec![WebuiChatWrite {
                        id: tid.clone(),
                        updated_at: now,
                        payload_json,
                    }],
                )
                .await
            {
                Ok(_) => {
                    last_thread_id = Some(tid);
                    (true, text, None)
                }
                Err(err) => {
                    let msg = format!("failed to save schedule thread: {err}");
                    (false, text, Some(msg))
                }
            }
        }
        Err(err) => (false, String::new(), Some(truncate_chars(&err, 500))),
    };

    let mut updated_obj = match payload {
        Value::Object(m) => m,
        _ => Map::new(),
    };
    updated_obj.insert("lastRunAt".to_string(), json!(now));
    let next_run = compute_next_run_ms(&Value::Object(updated_obj.clone()), now)
        .unwrap_or_else(|| now.saturating_add(3_600_000));
    updated_obj.insert("nextRunAt".to_string(), json!(next_run));
    updated_obj.insert(
        "lastThreadId".to_string(),
        last_thread_id
            .clone()
            .map(Value::String)
            .unwrap_or(Value::Null),
    );
    updated_obj.insert(
        "lastStatus".to_string(),
        Value::String(if ok_flag { "ok" } else { "error" }.to_string()),
    );
    if let Some(err) = &err_message {
        updated_obj.insert("lastError".to_string(), Value::String(err.clone()));
    } else {
        updated_obj.remove("lastError");
    }

    let updated_val = Value::Object(updated_obj);
    if let Ok(serialized) = serde_json::to_string(&updated_val) {
        if let Err(err) = state
            .storage
            .upsert_webui_kv(user_id, KIND, schedule_id, &serialized, row.updated_at)
            .await
        {
            tracing::warn!(schedule_id, error = %err, "failed to update schedule after run");
        }
    }

    state.pack3.emit(
        user_id,
        "schedule_completed",
        json!({
            "scheduleId": schedule_id,
            "name": name,
            "threadId": last_thread_id,
            "ok": ok_flag,
        }),
    );
    state
        .pack3
        .emit(user_id, "chats_changed", json!({ "origin": "schedule" }));

    if let Some(webhook) = updated_val
        .get("webhookUrl")
        .and_then(Value::as_str)
        .map(str::to_string)
    {
        if crate::ssrf::validate_outbound_url(&webhook, false)
            .await
            .is_ok()
        {
            let body = json!({
                "event": "schedule_completed",
                "scheduleId": schedule_id,
                "name": name,
                "threadId": last_thread_id,
                "ok": ok_flag,
                "summary": truncate_chars(&summary_text, 1000),
            });
            if let Ok(client) = reqwest::Client::builder()
                .timeout(Duration::from_secs(8))
                .redirect(reqwest::redirect::Policy::none())
                .build()
            {
                if let Err(err) = client.post(&webhook).json(&body).send().await {
                    tracing::warn!(schedule_id, error = %err, "schedule webhook POST failed");
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cron_parsing_validation_and_fields() {
        assert!(parse_cron("0 9 * * 1-5").is_some());
        assert!(parse_cron("*/15 * * * *").is_some());
        assert!(parse_cron("0 0 1,15 * 0,7").is_some());
        assert!(parse_cron("7 0 * * *").is_some());
        assert_eq!(parse_cron("61 * * * *"), None);
        assert_eq!(parse_cron("* 24 * * *"), None);
        assert_eq!(parse_cron("*/0 * * * *"), None);
        assert_eq!(parse_cron("10-5 * * * *"), None);
        assert_eq!(parse_cron("* * * *"), None);
        assert_eq!(parse_cron("* * * * * *"), None);
        assert_eq!(parse_cron("* * * * 8"), None);
    }

    #[test]
    fn cron_next_matches_known_utc_times() {
        use chrono::TimeZone;
        let tue_9am = chrono::Utc
            .with_ymd_and_hms(2026, 12, 22, 9, 0, 0)
            .unwrap()
            .timestamp_millis();
        let mon_9am = chrono::Utc
            .with_ymd_and_hms(2026, 12, 21, 9, 0, 0)
            .unwrap()
            .timestamp_millis();
        let after = next_cron_after_ms("0 9 * * 1-5", tue_9am).unwrap();
        assert_eq!(
            chrono::DateTime::from_timestamp_millis(after)
                .unwrap()
                .to_rfc3339(),
            "2026-12-23T09:00:00+00:00"
        );
        assert_eq!(next_cron_after_ms("0 9 * * 1-5", mon_9am).unwrap(), tue_9am);

        let step_base = next_cron_after_ms("*/15 * * * *", 0).unwrap();
        assert_eq!(step_base, 15 * 60_000);

        // Sunday expressed as 7 must match weekday 0.
        let sat = chrono::Utc
            .with_ymd_and_hms(2026, 12, 26, 11, 59, 0)
            .unwrap()
            .timestamp_millis();
        let sun = next_cron_after_ms("0 12 * * 7", sat).unwrap();
        assert_eq!(
            chrono::DateTime::from_timestamp_millis(sun)
                .unwrap()
                .to_rfc3339(),
            "2026-12-27T12:00:00+00:00"
        );

        // Vixie OR rule when both DOM and DOW restricted: 13th OR Monday.
        let start = chrono::Utc
            .with_ymd_and_hms(2026, 1, 12, 0, 0, 0)
            .unwrap()
            .timestamp_millis();
        let nxt = next_cron_after_ms("0 0 13 * 1", start).unwrap();
        // 2026-01-13 is Tuesday the 13th.
        assert_eq!(
            chrono::DateTime::from_timestamp_millis(nxt)
                .unwrap()
                .to_rfc3339(),
            "2026-01-13T00:00:00+00:00"
        );
    }

    #[test]
    fn compute_next_run_for_interval_and_cron() {
        let p = json!({"scheduleType": "interval", "intervalMinutes": 5});
        assert_eq!(compute_next_run_ms(&p, 1000), Some(5 * 60_000 + 1000));
        let p2 = json!({"scheduleType": "cron", "cron": "0 * * * *"});
        assert_eq!(compute_next_run_ms(&p2, 1000), Some(3_600_000));
    }
}
