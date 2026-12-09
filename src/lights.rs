use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::{
    Chaster,
    configuration::{Schedule, valid_secret},
};

const MAX_PAGES: usize = 10;
const MAX_STATES: usize = 4096;
const STATE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Default)]
pub(crate) struct LightStates(HashMap<(String, String, String), (bool, Instant)>);

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Event {
    entity_id: String,
    new_state: LightState,
    lock_id: String,
    secret: String,
}

#[derive(Deserialize, PartialEq)]
#[serde(rename_all = "lowercase")]
enum LightState {
    On,
    Off,
}

fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn session_url(chaster: &Chaster, id: &str, suffix: &[&str]) -> Result<reqwest::Url, StatusCode> {
    if !safe_id(id) {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let mut url = chaster.extension_sessions_url.clone();
    let mut segments = url
        .path_segments_mut()
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    segments.pop_if_empty().push(id);
    for segment in suffix {
        segments.push(segment);
    }
    drop(segments);
    Ok(url)
}

async fn find_session(
    chaster: &Chaster,
    slug: &str,
    lock: &str,
    developer: &str,
) -> Result<String, StatusCode> {
    let mut url = chaster.extension_sessions_url.clone();
    url.path_segments_mut()
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .pop_if_empty()
        .push("search");
    let mut cursor: Option<String> = None;
    let mut seen = HashSet::new();
    for _ in 0..MAX_PAGES {
        let mut body = json!({"extensionSlug": slug, "status":"locked", "limit":100});
        if let Some(cursor) = &cursor {
            body["paginationLastId"] = json!(cursor);
        }
        let response = chaster
            .client
            .post(url.clone())
            .bearer_auth(developer)
            .json(&body)
            .send()
            .await
            .map_err(|_| StatusCode::BAD_GATEWAY)?;
        if response.status() != StatusCode::OK {
            return Err(StatusCode::BAD_GATEWAY);
        }
        let page: Value = response.json().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
        let results = page["results"]
            .as_array()
            .filter(|r| r.len() <= 100)
            .ok_or(StatusCode::BAD_GATEWAY)?;
        for item in results {
            if item.pointer("/lock/_id").and_then(Value::as_str) == Some(lock) {
                let id = item["sessionId"]
                    .as_str()
                    .filter(|id| safe_id(id))
                    .ok_or(StatusCode::BAD_GATEWAY)?;
                return Ok(id.to_owned());
            }
        }
        if !page["hasMore"].as_bool().ok_or(StatusCode::BAD_GATEWAY)? {
            return Err(StatusCode::UNAUTHORIZED);
        }
        let next = results
            .last()
            .and_then(|v| v["paginationId"].as_str())
            .filter(|id| safe_id(id))
            .ok_or(StatusCode::BAD_GATEWAY)?
            .to_owned();
        if !seen.insert(next.clone()) {
            return Err(StatusCode::BAD_GATEWAY);
        }
        cursor = Some(next);
    }
    Err(StatusCode::SERVICE_UNAVAILABLE)
}

pub(crate) async fn event(
    State(chaster): State<Chaster>,
    request: Result<Json<Event>, JsonRejection>,
) -> Result<StatusCode, StatusCode> {
    let Json(event) = request.map_err(|e| e.status())?;
    if !safe_id(&event.lock_id)
        || event.entity_id.len() > 128
        || !event.entity_id.strip_prefix("light.").is_some_and(safe_id)
        || !valid_secret(&event.secret)
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let developer = chaster
        .developer_token
        .as_deref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let slug = chaster
        .extension_slug
        .as_deref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    // Reject concurrent requests instead of creating an unbounded queue while Chaster is slow.
    let mut states = chaster
        .light_states
        .try_lock()
        .map_err(|_| StatusCode::SERVICE_UNAVAILABLE)?;
    let id = find_session(&chaster, slug, &event.lock_id, developer).await?;
    let response = chaster
        .client
        .get(session_url(&chaster, &id, &[])?)
        .bearer_auth(developer)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if response.status() != StatusCode::OK {
        return Err(StatusCode::BAD_GATEWAY);
    }
    let response: Value = response.json().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let session = &response["session"];
    if session["sessionId"].as_str() != Some(id.as_str())
        || session["slug"].as_str() != Some(slug)
        || session.pointer("/lock/_id").and_then(Value::as_str) != Some(&event.lock_id)
        || session.pointer("/lock/status").and_then(Value::as_str) != Some("locked")
    {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let key = chaster
        .master_key
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let ciphertext = session
        .pointer("/config/homeAssistantSecretEncrypted")
        .and_then(Value::as_str)
        .ok_or(StatusCode::UNAUTHORIZED)?;
    let expected = crate::crypto::decrypt(key, ciphertext)
        .filter(|s| valid_secret(s))
        .ok_or(StatusCode::UNAUTHORIZED)?;
    if !bool::from(expected.as_bytes().ct_eq(event.secret.as_bytes())) {
        return Err(StatusCode::UNAUTHORIZED);
    }
    let now = Instant::now();
    states
        .0
        .retain(|_, (_, touched)| now.duration_since(*touched) < STATE_TTL);
    let key = (event.lock_id, id.clone(), event.entity_id);
    if !states.0.contains_key(&key) && states.0.len() >= MAX_STATES {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let on = event.new_state == LightState::On;
    if on && !states.0.get(&key).is_some_and(|(on, _)| *on) {
        let schedule: Schedule = serde_json::from_value(
            session
                .pointer("/config/bedtime")
                .cloned()
                .ok_or(StatusCode::UNPROCESSABLE_ENTITY)?,
        )
        .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        let nighttime = schedule
            .nighttime(chrono::Utc::now())
            .map_err(|_| StatusCode::UNPROCESSABLE_ENTITY)?;
        if nighttime {
            let url = session_url(&chaster, &id, &["logs", "custom"])?;
            // Reserve before awaiting: cancellation during a write is also an uncertain outcome.
            let previous = states.0.insert(key.clone(), (true, now));
            let response = chaster.client.post(url).bearer_auth(developer).json(&json!({"title":"bedtime violated", "description":"Light turned on during nighttime.", "role":"extension"})).send().await;
            match response {
                Ok(response) if response.status() == StatusCode::CREATED => {}
                Ok(response)
                    if response.status().is_client_error()
                        && response.status() != StatusCode::REQUEST_TIMEOUT =>
                {
                    if let Some(previous) = previous {
                        states.0.insert(key, previous);
                    } else {
                        states.0.remove(&key);
                    }
                    return Err(StatusCode::BAD_GATEWAY);
                }
                _ => return Err(StatusCode::BAD_GATEWAY),
            }
        }
    }
    states.0.insert(key, (on, now));
    Ok(StatusCode::NO_CONTENT)
}
