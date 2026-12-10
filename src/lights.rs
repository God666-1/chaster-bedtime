use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use chrono::{DateTime, TimeDelta, Utc};
use serde::Deserialize;
use serde_json::{Value, json};
use subtle::ConstantTimeEq;

use crate::{
    Chaster,
    configuration::{Schedule, valid_secret},
};

const MAX_PAGES: usize = 10;
const MAX_STATES: usize = 4096;
const MAX_SPANS_PER_SESSION: usize = 32;
const STATE_TTL: Duration = Duration::from_secs(24 * 60 * 60);

#[derive(Clone, Copy, PartialEq)]
enum Observed {
    Off,
    On,
    Unknown,
}

type LightKey = (String, String, String);
// Observed state, last observation, last state change, wall-clock change, and secret fingerprint.
type LightObservation = (Observed, Instant, Instant, DateTime<Utc>, [u8; 32]);

type SessionSecretKey = (String, String, [u8; 32]);
type WallSpan = (DateTime<Utc>, DateTime<Utc>);

#[derive(Default)]
pub(crate) struct LightStates {
    observations: HashMap<LightKey, LightObservation>,
    // Completed continuous "at least one light on" spans for wake-up window evaluation.
    completed_spans: HashMap<SessionSecretKey, Vec<WallSpan>>,
}

impl LightStates {
    #[cfg(test)]
    pub(crate) fn expire(&mut self) {
        let expired = Instant::now() - STATE_TTL;
        for (_, seen, _, _, _) in self.observations.values_mut() {
            *seen = expired;
        }
    }

    #[cfg(test)]
    pub(crate) fn record_test_observation(
        &mut self,
        lock: &str,
        session: &str,
        entity: &str,
        credential: [u8; 32],
        wall_since: DateTime<Utc>,
    ) {
        let now = Instant::now();
        self.observations.insert(
            (lock.into(), session.into(), entity.into()),
            (Observed::On, now, now, wall_since, credential),
        );
    }

    #[cfg(test)]
    pub(crate) fn push_span(
        &mut self,
        lock: &str,
        session: &str,
        credential: [u8; 32],
        start: DateTime<Utc>,
        end: DateTime<Utc>,
    ) {
        self.completed_spans
            .entry((lock.into(), session.into(), credential))
            .or_default()
            .push((start, end));
    }

    pub(crate) fn sessions(&self, now: Instant) -> HashSet<(String, String)> {
        self.observations
            .iter()
            .filter(|(_, (state, seen, _, _, _))| {
                *state == Observed::On && now.saturating_duration_since(*seen) < STATE_TTL
            })
            .map(|((lock, session, _), _)| (lock.clone(), session.clone()))
            .collect()
    }

    pub(crate) fn aggregate(
        &self,
        lock: &str,
        session: &str,
        entities: &[String],
        credential: [u8; 32],
        now: Instant,
    ) -> Option<(bool, Instant)> {
        if entities.is_empty() {
            let mut on = false;
            let mut earliest_on = None;
            let mut latest_off = None;
            for ((entry_lock, entry_session, _), (state, seen, since, _, encrypted)) in
                &self.observations
            {
                if entry_lock != lock
                    || entry_session != session
                    || *encrypted != credential
                    || now.saturating_duration_since(*seen) >= STATE_TTL
                {
                    continue;
                }
                match state {
                    Observed::On => {
                        on = true;
                        earliest_on =
                            Some(earliest_on.map_or(*since, |old: Instant| old.min(*since)));
                    }
                    Observed::Off => {
                        latest_off =
                            Some(latest_off.map_or(*since, |old: Instant| old.max(*since)));
                    }
                    Observed::Unknown => continue,
                }
            }
            return if on {
                earliest_on.map(|since| (true, since))
            } else {
                latest_off.map(|since| (false, since))
            };
        }
        let mut on = false;
        let mut earliest_on = None;
        let mut latest_off = None;
        for entity in entities {
            let (state, seen, since, _, encrypted) =
                self.observations
                    .get(&(lock.into(), session.into(), entity.clone()))?;
            if *state == Observed::Unknown
                || *encrypted != credential
                || now.saturating_duration_since(*seen) >= STATE_TTL
            {
                return None;
            }
            if *state == Observed::On {
                on = true;
                earliest_on = Some(earliest_on.map_or(*since, |old: Instant| old.min(*since)));
            } else {
                latest_off = Some(latest_off.map_or(*since, |old: Instant| old.max(*since)));
            }
        }
        if on {
            earliest_on.map(|since| (true, since))
        } else {
            latest_off.map(|since| (false, since))
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn satisfied_in_window(
        &self,
        lock: &str,
        session: &str,
        entities: &[String],
        credential: [u8; 32],
        window_start: DateTime<Utc>,
        window_end: DateTime<Utc>,
        required: Duration,
        now_utc: DateTime<Utc>,
        now_mono: Instant,
    ) -> bool {
        let mut intervals: Vec<WallSpan> = Vec::new();
        let mut push_clamped = |start: DateTime<Utc>, end: DateTime<Utc>| {
            let s = start.max(window_start);
            let e = end.min(window_end);
            if e > s {
                intervals.push((s, e));
            }
        };
        if let Some(spans) = self
            .completed_spans
            .get(&(lock.into(), session.into(), credential))
        {
            for &(start, end) in spans {
                push_clamped(start, end);
            }
        }
        if let Some(active_start) = self
            .observations
            .iter()
            .filter(|((l, s, entity), (state, seen, _, _, encrypted))| {
                l == lock
                    && s == session
                    && *encrypted == credential
                    && *state == Observed::On
                    && now_mono.saturating_duration_since(*seen) < STATE_TTL
                    && (entities.is_empty() || entities.contains(entity))
            })
            .map(|(_, (_, _, _, wall_since, _))| *wall_since)
            .min()
        {
            push_clamped(active_start, now_utc);
        }
        if intervals.is_empty() {
            return false;
        }
        intervals.sort_unstable_by_key(|&(start, _)| start);
        let mut total = TimeDelta::zero();
        let mut current = intervals[0];
        for (start, end) in intervals.into_iter().skip(1) {
            if start <= current.1 {
                current.1 = current.1.max(end);
            } else {
                total += current.1 - current.0;
                current = (start, end);
            }
        }
        total += current.1 - current.0;
        let required_delta = TimeDelta::from_std(required).unwrap_or(TimeDelta::MAX);
        if required.is_zero() {
            total > TimeDelta::zero()
        } else {
            total >= required_delta
        }
    }

    pub(crate) fn last_light_change(
        &self,
        lock: &str,
        session: &str,
        credential: [u8; 32],
        now_mono: Instant,
    ) -> Option<DateTime<Utc>> {
        self.observations
            .iter()
            .filter(|((l, s, _), (state, seen, _, _, encrypted))| {
                l == lock
                    && s == session
                    && *encrypted == credential
                    && matches!(state, Observed::On | Observed::Off)
                    && now_mono.saturating_duration_since(*seen) < STATE_TTL
            })
            .map(|(_, (_, _, _, wall_since, _))| *wall_since)
            .max()
    }

    fn earliest_wall_on(
        &self,
        lock: &str,
        session: &str,
        credential: [u8; 32],
        now: Instant,
    ) -> Option<DateTime<Utc>> {
        self.observations
            .iter()
            .filter(|((l, s, _), (state, seen, _, _, encrypted))| {
                l == lock
                    && s == session
                    && *encrypted == credential
                    && *state == Observed::On
                    && now.saturating_duration_since(*seen) < STATE_TTL
            })
            .map(|(_, (_, _, _, wall_since, _))| *wall_since)
            .min()
    }
}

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
    #[serde(alias = "unavailable")]
    Unknown,
}

pub(crate) fn safe_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 128
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub(crate) fn valid_entity_id(s: &str) -> bool {
    (s.len() <= 128 && s.strip_prefix("light.").is_some_and(safe_id)) || valid_secret(s)
}

pub(crate) fn session_url(
    chaster: &Chaster,
    id: &str,
    suffix: &[&str],
) -> Result<reqwest::Url, StatusCode> {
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
            if crate::logging::debug_enabled() {
                eprintln!(
                    "lights: Chaster session search failed ({})",
                    response.status()
                );
            }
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
            if crate::logging::debug_enabled() {
                eprintln!("lights: lock not found in active sessions");
            }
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

async fn authenticated_session(
    chaster: &Chaster,
    id: &str,
    slug: &str,
    developer: &str,
    event: &Event,
) -> Result<Value, StatusCode> {
    let response = chaster
        .client
        .get(session_url(chaster, id, &[])?)
        .bearer_auth(developer)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    if response.status() != StatusCode::OK {
        if crate::logging::debug_enabled() {
            eprintln!(
                "lights: Chaster session lookup failed ({})",
                response.status()
            );
        }
        return Err(StatusCode::BAD_GATEWAY);
    }
    let response: Value = response.json().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
    let session = &response["session"];
    if session["sessionId"].as_str() != Some(id)
        || session["slug"].as_str() != Some(slug)
        || session.pointer("/lock/_id").and_then(Value::as_str) != Some(&event.lock_id)
        || session.pointer("/lock/status").and_then(Value::as_str) != Some("locked")
    {
        if crate::logging::debug_enabled() {
            eprintln!("lights: session verification mismatch or lock not locked");
        }
        return Err(StatusCode::UNAUTHORIZED);
    }
    let key = chaster
        .master_key
        .as_ref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let ciphertext = session
        .pointer("/config/homeAssistantSecretEncrypted")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            if crate::logging::debug_enabled() {
                eprintln!("lights: no Home Assistant secret configured on lock");
            }
            StatusCode::UNAUTHORIZED
        })?;
    let expected = crate::crypto::decrypt(key, id, ciphertext)
        .filter(|s| valid_secret(s))
        .ok_or_else(|| {
            if crate::logging::debug_enabled() {
                eprintln!("lights: stored secret could not be decrypted for this session");
            }
            StatusCode::UNAUTHORIZED
        })?;
    if !bool::from(expected.as_bytes().ct_eq(event.secret.as_bytes())) {
        if crate::logging::debug_enabled() {
            eprintln!("lights: provided secret did not match lock configuration");
        }
        return Err(StatusCode::UNAUTHORIZED);
    }
    Ok(session.clone())
}

pub(crate) async fn event(
    State(chaster): State<Chaster>,
    request: Result<Json<Event>, JsonRejection>,
) -> Result<StatusCode, StatusCode> {
    let Json(event) = request.map_err(|e| {
        if crate::logging::debug_enabled() {
            eprintln!("lights: invalid JSON payload ({})", e.status());
        }
        e.status()
    })?;
    if !safe_id(&event.lock_id)
        || !valid_entity_id(&event.entity_id)
        || !valid_secret(&event.secret)
    {
        if crate::logging::debug_enabled() {
            eprintln!(
                "lights: rejected invalid field (lock={}, entity={}, secret={})",
                safe_id(&event.lock_id),
                valid_entity_id(&event.entity_id),
                valid_secret(&event.secret)
            );
        }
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
    let id = find_session(&chaster, slug, &event.lock_id, developer).await?;
    authenticated_session(&chaster, &id, slug, developer, &event).await?;
    // Only authenticated callers may occupy the serialized section.
    let mut states = chaster.light_states.lock().await;
    // Configuration, lock status, and token may have changed while waiting for serialization.
    let _session = authenticated_session(&chaster, &id, slug, developer, &event).await?;
    let session = &_session;
    let now = Instant::now();
    let now_utc = Utc::now();
    let credential = crate::crypto::plain_fingerprint(&event.secret);
    states
        .observations
        .retain(|_, (_, touched, _, _, _)| now.duration_since(*touched) < STATE_TTL);
    let span_cutoff = now_utc - TimeDelta::seconds(STATE_TTL.as_secs() as i64);
    states.completed_spans.retain(|_, spans| {
        spans.retain(|(_, end)| *end > span_cutoff);
        !spans.is_empty()
    });
    let key = (event.lock_id.clone(), id.clone(), event.entity_id.clone());
    if !states.observations.contains_key(&key) && states.observations.len() >= MAX_STATES {
        return Err(StatusCode::SERVICE_UNAVAILABLE);
    }
    let on = event.new_state == LightState::On;
    if on
        && !states
            .observations
            .get(&key)
            .is_some_and(|(state, _, _, _, _)| *state == Observed::On)
    {
        let schedule: Schedule = serde_json::from_value(
            session.pointer("/config/bedtime").cloned().ok_or_else(|| {
                if crate::logging::debug_enabled() {
                    eprintln!("lights: missing bedtime schedule on lock (422)");
                }
                StatusCode::UNPROCESSABLE_ENTITY
            })?,
        )
        .map_err(|_| {
            if crate::logging::debug_enabled() {
                eprintln!("lights: invalid bedtime schedule structure on lock (422)");
            }
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
        let nighttime = schedule.nighttime(chrono::Utc::now()).map_err(|_| {
            if crate::logging::debug_enabled() {
                eprintln!("lights: incomplete or DST-ambiguous bedtime schedule (422)");
            }
            StatusCode::UNPROCESSABLE_ENTITY
        })?;
        if crate::logging::debug_enabled() {
            eprintln!("lights: evaluated on transition nighttime={nighttime}");
        }
    }
    let observed = match event.new_state {
        LightState::On => Observed::On,
        LightState::Off => Observed::Off,
        LightState::Unknown => Observed::Unknown,
    };
    let state_label = match observed {
        Observed::On => "on",
        Observed::Off => "off",
        Observed::Unknown => "unknown",
    };
    let prior_on_start = states.earliest_wall_on(&event.lock_id, &id, credential, now);
    let prior = states
        .observations
        .get(&key)
        .map(|(state, _, _, _, _)| *state);
    let (since, wall_since) = states
        .observations
        .get(&key)
        .filter(|(state, seen, _, _, encrypted)| {
            *state == observed && *encrypted == credential && now.duration_since(*seen) < STATE_TTL
        })
        .map_or((now, now_utc), |(_, _, since, wall_since, _)| {
            (*since, *wall_since)
        });
    states
        .observations
        .insert(key, (observed, now, since, wall_since, credential));
    if let Some(span_start) = prior_on_start
        && states
            .earliest_wall_on(&event.lock_id, &id, credential, now)
            .is_none()
        && (states.completed_spans.len() < MAX_STATES
            || states.completed_spans.contains_key(&(
                event.lock_id.clone(),
                id.clone(),
                credential,
            )))
    {
        let spans = states
            .completed_spans
            .entry((event.lock_id, id, credential))
            .or_default();
        if spans.len() >= MAX_SPANS_PER_SESSION {
            spans.remove(0);
        }
        spans.push((span_start, now_utc));
    }
    if crate::logging::debug_enabled() {
        eprintln!(
            "lights: recorded state={state_label} changed={}",
            prior != Some(observed)
        );
    }
    Ok(StatusCode::NO_CONTENT)
}
