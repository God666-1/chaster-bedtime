//! Live actions for explicitly enabled, session-bound punishment policies.
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::{DateTime, NaiveDate, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Chaster,
    claims::{
        self, Cadence, DEFAULT_MAX_TIME_PUNISHMENTS, MAX_MINUTES, MAX_REPEAT_MINUTES,
        MAX_TIME_PUNISHMENTS, MIN_REPEAT_MINUTES,
    },
    configuration::Schedule,
    lights::{session_url, valid_entity_id},
    punishments::{Timing, TimingState},
};

const TICK: Duration = Duration::from_secs(15);

fn default_max_time_punishments() -> u64 {
    DEFAULT_MAX_TIME_PUNISHMENTS
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Policy {
    enabled: bool,
    #[serde(default)]
    entities: Vec<String>,
    grace_minutes: u64,
    // Disregard legacy minute-based cap from older locks and drop it on re-save.
    #[allow(dead_code)]
    #[serde(default, skip_serializing)]
    max_added_minutes_per_night: Option<u64>,
    #[serde(default = "default_max_time_punishments")]
    max_time_punishments: u64,
    once: Option<Action>,
    repeat: Option<Repeat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wakeup: Option<WakeupPolicy>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct WakeupPolicy {
    window_minutes: u64,
    action: Action,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Repeat {
    interval_minutes: u64,
    action: Action,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(untagged)]
enum Action {
    Single(SingleAction),
    Sequence(Sequence),
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum Sequence {
    Sequence { actions: Vec<SingleAction> },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum SingleAction {
    AddTime { minutes: u64 },
    Freeze {},
    HideTimer {},
    CustomLogs { logs: Vec<CustomLog> },
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct CustomLog {
    title: String,
    description: String,
}

fn valid_log_text(text: &str, max: usize) -> bool {
    !text.trim().is_empty()
        && text.encode_utf16().count() <= max
        && !text.chars().any(char::is_control)
        // Chaster renders Markdown links in descriptions. For literal text, also
        // disallow HTML/autolink delimiters rather than sending markup downstream.
        && !text.contains(['[', ']', '<', '>'])
        // Chaster interpolates this placeholder rather than displaying it literally.
        && !text.contains("%USER%")
}

type Write = (&'static [&'static str], Value);

impl Action {
    fn actions(&self) -> &[SingleAction] {
        match self {
            Self::Single(action) => std::slice::from_ref(action),
            Self::Sequence(Sequence::Sequence { actions }) => actions,
        }
    }

    fn valid(&self) -> bool {
        let actions = self.actions();
        if !(1..=3).contains(&actions.len()) || !actions.iter().all(SingleAction::valid) {
            return false;
        }
        let mut log_count = 0;
        for (i, action) in actions.iter().enumerate() {
            if let SingleAction::CustomLogs { logs } = action {
                log_count += logs.len();
            } else if actions[..i]
                .iter()
                .any(|previous| std::mem::discriminant(previous) == std::mem::discriminant(action))
            {
                return false;
            }
        }
        log_count <= 5 && self.minutes() <= MAX_MINUTES
    }

    fn minutes(&self) -> u64 {
        self.actions().iter().map(SingleAction::minutes).sum()
    }

    fn writes(&self) -> impl Iterator<Item = Write> + '_ {
        self.actions().iter().flat_map(SingleAction::writes)
    }
}

impl SingleAction {
    fn valid(&self) -> bool {
        match self {
            Self::AddTime { minutes } => (1..=MAX_MINUTES).contains(minutes),
            Self::Freeze {} | Self::HideTimer {} => true,
            Self::CustomLogs { logs } => {
                (1..=5).contains(&logs.len())
                    && logs.iter().all(|log| {
                        valid_log_text(&log.title, 80) && valid_log_text(&log.description, 200)
                    })
            }
        }
    }

    fn minutes(&self) -> u64 {
        match self {
            Self::AddTime { minutes } => *minutes,
            Self::Freeze {} | Self::HideTimer {} | Self::CustomLogs { .. } => 0,
        }
    }

    fn writes(&self) -> Vec<Write> {
        let action = match self {
            Self::AddTime { minutes } => json!({"name": "add_time", "params": minutes * 60}),
            Self::Freeze {} => json!({"name": "freeze"}),
            Self::HideTimer {} => json!({"name": "set_display_remaining_time", "params": false}),
            Self::CustomLogs { logs } => return logs.iter().map(|log| -> Write {
                (&["logs", "custom"], json!({"title": log.title, "description": log.description, "role": "extension"}))
            }).collect(),
        };
        vec![(&["action"], json!({ "action": action }))]
    }
}

impl Policy {
    pub(crate) fn valid(&self) -> bool {
        self.grace_minutes <= 1440
            && self.max_time_punishments <= MAX_TIME_PUNISHMENTS
            && self.entities.len() <= 16
            && self
                .entities
                .iter()
                .enumerate()
                .all(|(i, name)| valid_entity_id(name) && !self.entities[..i].contains(name))
            && self.once.as_ref().is_none_or(Action::valid)
            && self.repeat.as_ref().is_none_or(|r| {
                (MIN_REPEAT_MINUTES..=MAX_REPEAT_MINUTES).contains(&r.interval_minutes)
                    && r.action.valid()
            })
            && self.wakeup.as_ref().is_none_or(|w| {
                w.window_minutes > self.grace_minutes
                    && w.window_minutes <= 1440
                    && w.action.valid()
            })
            && (!self.enabled
                || self.once.is_some()
                || self.repeat.is_some()
                || self.wakeup.is_some())
    }
}

async fn verified_config(chaster: &Chaster, lock: &str, id: &str) -> Option<Value> {
    let developer = chaster.developer_token.as_deref()?;
    let slug = chaster.extension_slug.as_deref()?;
    let response = chaster
        .client
        .get(session_url(chaster, id, &[]).ok()?)
        .bearer_auth(developer)
        .send()
        .await
        .ok()?;
    if response.status() != StatusCode::OK {
        return None;
    }
    let envelope: Value = response.json().await.ok()?;
    let session = &envelope["session"];
    if session["sessionId"].as_str() != Some(id)
        || session["slug"].as_str() != Some(slug)
        || session.pointer("/lock/_id").and_then(Value::as_str) != Some(lock)
        || session.pointer("/lock/status").and_then(Value::as_str) != Some("locked")
    {
        return None;
    }
    let config = &session["config"];
    (config["punishmentPolicySession"].as_str() == Some(id)).then(|| config.clone())
}

#[derive(Default)]
struct Run {
    timing: TimingState,
    once_claimed: bool,
    violation_logged: bool,
    previous: Option<(Value, Value, Instant, NaiveDate)>,
}

type WakeupKey = (String, String, NaiveDate);
type WakeupObservation = (DateTime<Utc>, Value, Value);

#[derive(Default)]
pub(crate) struct Evaluator {
    runs: HashMap<(String, String), Run>,
    wakeup_watch: HashMap<WakeupKey, WakeupObservation>,
}

impl Evaluator {
    pub(crate) async fn evaluate(
        &mut self,
        chaster: &Chaster,
        lock: &str,
        id: &str,
        epoch: Instant,
        directory: &Path,
    ) -> Option<()> {
        self.evaluate_at(chaster, lock, id, epoch, directory, Utc::now())
            .await
    }

    pub(crate) async fn evaluate_at(
        &mut self,
        chaster: &Chaster,
        lock: &str,
        id: &str,
        epoch: Instant,
        directory: &Path,
        now_utc: DateTime<Utc>,
    ) -> Option<()> {
        let Some(config) = verified_config(chaster, lock, id).await else {
            if crate::logging::debug_enabled() {
                eprintln!(
                    "punishments: session verification failed or policy not bound to session"
                );
            }
            self.runs.remove(&(lock.to_owned(), id.to_owned()));
            return None;
        };
        let key = (lock.to_owned(), id.to_owned());
        // Every failed verification breaks continuity, including for direct test invocations.
        let mut run = self.runs.remove(&key).unwrap_or_default();
        let bedtime_ok = self
            .evaluate_run(
                &mut run, &config, chaster, lock, id, epoch, directory, now_utc,
            )
            .await;
        if bedtime_ok.is_some() {
            self.runs.insert(key, run);
        }
        let wakeup_ok = self
            .evaluate_wakeup(&config, chaster, lock, id, directory, now_utc)
            .await;
        bedtime_ok.or(wakeup_ok)
    }

    #[allow(clippy::too_many_arguments)]
    async fn evaluate_run(
        &self,
        run: &mut Run,
        config: &Value,
        chaster: &Chaster,
        lock: &str,
        id: &str,
        epoch: Instant,
        directory: &Path,
        now_utc: DateTime<Utc>,
    ) -> Option<()> {
        let Some(policy) = serde_json::from_value::<Policy>(config["punishmentPolicy"].clone())
            .ok()
            .filter(|policy| policy.enabled && policy.valid())
        else {
            if crate::logging::debug_enabled() {
                eprintln!("punishments: policy missing, disabled, or invalid");
            }
            return None;
        };
        let Some(schedule) = serde_json::from_value::<Schedule>(config["bedtime"].clone()).ok()
        else {
            if crate::logging::debug_enabled() {
                eprintln!("punishments: schedule missing or invalid");
            }
            return None;
        };
        let key = chaster.master_key.as_ref()?;
        let Some(credential) = config["homeAssistantSecretEncrypted"]
            .as_str()
            .and_then(|ct| crate::crypto::secret_fingerprint(key, id, ct))
        else {
            if crate::logging::debug_enabled() {
                eprintln!("punishments: missing or invalid encrypted credential on session");
            }
            return None;
        };
        let (now, night, continuity) = {
            let states = chaster.light_states.lock().await;
            let now = Instant::now();
            let Some(night) = schedule.night(now_utc).ok().flatten() else {
                if crate::logging::debug_enabled() {
                    eprintln!(
                        "punishments: outside nighttime or schedule incomplete/DST-ambiguous"
                    );
                }
                return None;
            };
            let Some((on, continuity)) =
                states.aggregate(lock, id, &policy.entities, credential, now)
            else {
                if crate::logging::debug_enabled() {
                    eprintln!("punishments: no valid light observations for session");
                }
                return None;
            };
            if !on {
                if crate::logging::debug_enabled() {
                    eprintln!("punishments: all tracked lights are off");
                }
                return None;
            }
            (now, night, continuity)
        };
        if run.previous.as_ref().is_none_or(|(p, s, last, old_night)| {
            p != &config["punishmentPolicy"]
                    || s != &config["bedtime"]
                    // Reset only if every currently-on light turned on after the previous check.
                    || continuity > *last
                    || now.duration_since(*last) > TICK * 2
                    || *old_night != night
        }) {
            run.timing = TimingState::default();
            run.once_claimed = false;
            run.violation_logged = false;
        }
        run.previous = Some((
            config["punishmentPolicy"].clone(),
            config["bedtime"].clone(),
            now,
            night,
        ));
        let due = run.timing.observe(
            now.duration_since(epoch),
            Some(night),
            true,
            Timing {
                grace: Duration::from_secs(policy.grace_minutes * 60),
                once_per_night: policy.once.is_some(),
                repeat_every: policy
                    .repeat
                    .as_ref()
                    .map(|r| Duration::from_secs(r.interval_minutes * 60)),
            },
            run.once_claimed, // Cache only an already-durable reservation.
        );
        let need_violation_log = due.grace_elapsed && !run.violation_logged;
        if !need_violation_log && !due.once && !due.repeat {
            if crate::logging::debug_enabled() {
                eprintln!(
                    "punishments: light on during night={night}; waiting for grace/interval (grace_minutes={})",
                    policy.grace_minutes
                );
            }
            return Some(());
        }
        // Re-verify upstream immediately before committing a due log or reservation. Never hold
        // the light mutex while awaiting disk I/O or an upstream response in this worker.
        let unchanged = |latest: &Value| {
            !["bedtime", "punishmentPolicy"]
                .iter()
                .any(|key| latest[key] != config[key])
                && latest["homeAssistantSecretEncrypted"]
                    .as_str()
                    .and_then(|ct| crate::crypto::secret_fingerprint(key, id, ct))
                    == Some(credential)
        };
        if !unchanged(&verified_config(chaster, lock, id).await?) {
            return None;
        }
        let developer = chaster.developer_token.as_deref()?;
        let attempt = if due.once || due.repeat {
            let mut candidates = Vec::with_capacity(2);
            if due.once {
                candidates.push((Cadence::Once, policy.once.as_ref()?.minutes()));
            }
            if due.repeat {
                let repeat = policy.repeat.as_ref()?;
                candidates.push((
                    Cadence::Repeat {
                        interval_minutes: repeat.interval_minutes,
                    },
                    repeat.action.minutes(),
                ));
            }
            let claim_dir = directory.to_owned();
            let claim_lock = lock.to_owned();
            let max_time_punishments = policy.max_time_punishments;
            match tokio::task::spawn_blocking(move || {
                claims::claim(
                    &claim_dir,
                    &claim_lock,
                    night,
                    &candidates,
                    max_time_punishments,
                    now_utc,
                )
            })
            .await
            {
                Ok(Ok(Some(attempt))) => Some(attempt),
                Ok(Ok(None)) => {
                    if crate::logging::debug_enabled() {
                        eprintln!("punishments: due action skipped by claim budget or spacing");
                    }
                    None
                }
                _ => {
                    eprintln!("bedtime punishment: could not durably reserve action; not sent");
                    return None;
                }
            }
        } else {
            None
        };
        if need_violation_log {
            let claim_dir = directory.to_owned();
            let claim_lock = lock.to_owned();
            let should_log = match tokio::task::spawn_blocking(move || {
                claims::claim_violation(&claim_dir, &claim_lock, night)
            })
            .await
            {
                Ok(Ok(should_log)) => should_log,
                _ => {
                    eprintln!(
                        "bedtime punishment: could not durably reserve violation log; not sent"
                    );
                    return None;
                }
            };
            run.violation_logged = true;
            if should_log {
                let states = chaster.light_states.lock().await;
                let dispatch_at = Instant::now();
                if dispatch_at.duration_since(now) > TICK
                    || schedule.night(now_utc).ok()? != Some(night)
                    || !matches!(
                        states.aggregate(lock, id, &policy.entities, credential, dispatch_at),
                        Some((true, recheck_since)) if recheck_since <= now
                    )
                {
                    if crate::logging::debug_enabled() {
                        eprintln!("punishments: violation log skipped after recheck");
                    }
                    return None;
                }
                drop(states);
                let url = session_url(chaster, id, &["logs", "custom"]).ok()?;
                let result = chaster
                    .client
                    .post(url)
                    .bearer_auth(developer)
                    .json(&json!({
                        "title": "bedtime violated",
                        "description": "Light stayed on past bedtime grace period.",
                        "role": "extension"
                    }))
                    .send()
                    .await;
                match result {
                    Ok(response) if response.status() == StatusCode::CREATED => {
                        if crate::logging::debug_enabled() {
                            eprintln!("punishments: logged bedtime violated (201)");
                        }
                    }
                    Ok(response) => {
                        eprintln!(
                            "bedtime punishment: violation log not confirmed (HTTP {})",
                            response.status()
                        );
                    }
                    Err(_) => {
                        eprintln!("bedtime punishment: violation log request failed");
                    }
                }
            }
        }
        let Some(attempt) = attempt else {
            return Some(());
        };
        let action = match attempt.cadence {
            Cadence::Once => {
                run.once_claimed = true;
                policy.once.as_ref()?
            }
            Cadence::Repeat { .. } => &policy.repeat.as_ref()?.action,
            Cadence::Wakeup => return None,
        };
        for (index, (path, body)) in action.writes().enumerate() {
            let url = session_url(chaster, id, path).ok()?;
            if index != 0 && !unchanged(&verified_config(chaster, lock, id).await?) {
                return None;
            }
            let states = chaster.light_states.lock().await;
            let dispatch_at = Instant::now();
            if dispatch_at.duration_since(now) > TICK
                || schedule.night(now_utc).ok()? != Some(night)
                || !matches!(
                    states.aggregate(lock, id, &policy.entities, credential, dispatch_at),
                    Some((true, recheck_since)) if recheck_since <= now
                )
            {
                if crate::logging::debug_enabled() {
                    eprintln!("punishments: dispatch skipped after recheck");
                }
                // Keep the reservation even if we skip dispatch; no automatic recovery.
                return None;
            }
            if index == 0 && matches!(attempt.cadence, Cadence::Repeat { .. }) {
                run.timing.claim_repeat(dispatch_at.duration_since(epoch));
            }
            drop(states);
            // A state change may race with dispatch. Only confirm the durable
            // reservation after every write returns the expected receipt.
            let result = chaster
                .client
                .post(url)
                .bearer_auth(developer)
                .json(&body)
                .send()
                .await;
            match result {
                Ok(response) if response.status() == StatusCode::CREATED => {
                    if crate::logging::debug_enabled() {
                        eprintln!("punishments: write {} confirmed (201)", index + 1);
                    }
                }
                Ok(response) => {
                    eprintln!(
                        "bedtime punishment: action not confirmed (HTTP {}); no further action for this night",
                        response.status()
                    );
                    return Some(());
                }
                Err(_) => {
                    eprintln!(
                        "bedtime punishment: action request failed; no further action for this night"
                    );
                    return Some(());
                }
            }
        }
        {
            let directory = directory.to_owned();
            let lock = lock.to_owned();
            let confirmed_at = Utc::now();
            if !matches!(
                tokio::task::spawn_blocking(move || claims::confirm(
                    &directory,
                    &lock,
                    attempt,
                    confirmed_at
                ))
                .await,
                Ok(Ok(()))
            ) {
                eprintln!(
                    "bedtime punishment: Chaster confirmed the action but its receipt could not be recorded"
                );
            }
        }
        Some(())
    }

    async fn evaluate_wakeup(
        &mut self,
        config: &Value,
        chaster: &Chaster,
        lock: &str,
        id: &str,
        directory: &Path,
        now_utc: DateTime<Utc>,
    ) -> Option<()> {
        let policy: Policy = serde_json::from_value(config["punishmentPolicy"].clone())
            .ok()
            .filter(|policy: &Policy| policy.enabled && policy.valid())?;
        let wakeup = policy.wakeup.as_ref()?;
        let schedule: Schedule = serde_json::from_value(config["bedtime"].clone()).ok()?;
        let tz: chrono_tz::Tz = schedule.announcement_timezone()?;
        let key = chaster.master_key.as_ref()?;
        let credential = config["homeAssistantSecretEncrypted"]
            .as_str()
            .and_then(|ct| crate::crypto::secret_fingerprint(key, id, ct))?;
        let today = now_utc.with_timezone(&tz).date_naive();
        let cutoff = today - TimeDelta::days(3);
        self.wakeup_watch
            .retain(|(l, s, d), _| !(l == lock && s == id && *d < cutoff));
        let developer = chaster.developer_token.as_deref()?;
        let required = Duration::from_secs(policy.grace_minutes * 60);

        for offset in [-2i64, -1, 0] {
            let day = today + TimeDelta::days(offset);
            let Ok(Some((wake_utc, window_end))) =
                schedule.wakeup_window(day, wakeup.window_minutes)
            else {
                continue;
            };
            let watch_key = (lock.to_owned(), id.to_owned(), day);
            if now_utc < wake_utc {
                let replace =
                    self.wakeup_watch
                        .get(&watch_key)
                        .is_none_or(|(_, old_bed, old_pol)| {
                            old_bed != &config["bedtime"] || old_pol != &config["punishmentPolicy"]
                        });
                if replace {
                    self.wakeup_watch.insert(
                        watch_key,
                        (
                            now_utc,
                            config["bedtime"].clone(),
                            config["punishmentPolicy"].clone(),
                        ),
                    );
                }
                continue;
            }
            let dir_check = directory.to_owned();
            let lock_check = lock.to_owned();
            if tokio::task::spawn_blocking(move || {
                claims::is_wakeup_ok(&dir_check, &lock_check, day)
            })
            .await
            .is_ok_and(|ok| ok)
            {
                continue;
            }
            let satisfied = {
                let states = chaster.light_states.lock().await;
                states.satisfied_in_window(
                    lock,
                    id,
                    &policy.entities,
                    credential,
                    wake_utc,
                    window_end,
                    required,
                    now_utc,
                    Instant::now(),
                )
            };
            if satisfied {
                let dir_ok = directory.to_owned();
                let lock_ok = lock.to_owned();
                if matches!(
                    tokio::task::spawn_blocking(move || claims::claim_wakeup_ok(
                        &dir_ok, &lock_ok, day
                    ))
                    .await,
                    Ok(Ok(()))
                ) && crate::logging::debug_enabled()
                {
                    eprintln!("wakeup: light requirement satisfied for night={day}");
                }
                continue;
            }
            if now_utc < window_end {
                let replace =
                    self.wakeup_watch
                        .get(&watch_key)
                        .is_none_or(|(_, old_bed, old_pol)| {
                            old_bed != &config["bedtime"] || old_pol != &config["punishmentPolicy"]
                        });
                if replace {
                    self.wakeup_watch.insert(
                        watch_key,
                        (
                            now_utc,
                            config["bedtime"].clone(),
                            config["punishmentPolicy"].clone(),
                        ),
                    );
                }
                if crate::logging::debug_enabled() {
                    eprintln!("wakeup: waiting in window for night={day}");
                }
                continue;
            }
            if now_utc >= window_end + TimeDelta::minutes(15) {
                continue;
            }
            let watched_from_start =
                self.wakeup_watch
                    .get(&watch_key)
                    .is_some_and(|(since, old_bed, old_pol)| {
                        *since <= wake_utc
                            && old_bed == &config["bedtime"]
                            && old_pol == &config["punishmentPolicy"]
                    });
            if !watched_from_start {
                if crate::logging::debug_enabled() {
                    eprintln!(
                        "wakeup: skipping night={day} because window was not watched from start"
                    );
                }
                continue;
            }
            let Some(latest) = verified_config(chaster, lock, id).await else {
                continue;
            };
            if ["bedtime", "punishmentPolicy"]
                .iter()
                .any(|k| latest[k] != config[k])
                || latest["homeAssistantSecretEncrypted"]
                    .as_str()
                    .and_then(|ct| crate::crypto::secret_fingerprint(key, id, ct))
                    != Some(credential)
            {
                continue;
            }
            let dir_miss = directory.to_owned();
            let lock_miss = lock.to_owned();
            let should_log = match tokio::task::spawn_blocking(move || {
                claims::claim_wakeup_missed(&dir_miss, &lock_miss, day)
            })
            .await
            {
                Ok(Ok(should_log)) => should_log,
                _ => {
                    eprintln!("wakeup: could not durably reserve missed log; not sent");
                    continue;
                }
            };
            if should_log {
                let url = session_url(chaster, id, &["logs", "custom"]).ok()?;
                let result = chaster
                    .client
                    .post(url)
                    .bearer_auth(developer)
                    .json(&json!({
                        "title": "wakeup missed",
                        "description": "No light stayed on long enough during the wake-up window.",
                        "role": "extension"
                    }))
                    .send()
                    .await;
                match result {
                    Ok(response) if response.status() == StatusCode::CREATED => {
                        if crate::logging::debug_enabled() {
                            eprintln!("wakeup: logged wakeup missed (201)");
                        }
                    }
                    Ok(response) => {
                        eprintln!(
                            "wakeup: missed log not confirmed (HTTP {})",
                            response.status()
                        );
                    }
                    Err(_) => {
                        eprintln!("wakeup: missed log request failed");
                    }
                }
            }
            let dir_claim = directory.to_owned();
            let lock_claim = lock.to_owned();
            let max_time_punishments = policy.max_time_punishments;
            let cost = wakeup.action.minutes();
            let attempt = match tokio::task::spawn_blocking(move || {
                claims::claim(
                    &dir_claim,
                    &lock_claim,
                    day,
                    &[(Cadence::Wakeup, cost)],
                    max_time_punishments,
                    now_utc,
                )
            })
            .await
            {
                Ok(Ok(Some(attempt))) => attempt,
                Ok(Ok(None)) => {
                    eprintln!(
                        "wakeup: action skipped (nightly maxTimePunishments={max_time_punishments} reached or already claimed)"
                    );
                    continue;
                }
                _ => {
                    eprintln!("wakeup: could not durably reserve action; not sent");
                    continue;
                }
            };
            let mut all_ok = true;
            for (index, (path, body)) in wakeup.action.writes().enumerate() {
                if index != 0 {
                    let Some(latest) = verified_config(chaster, lock, id).await else {
                        all_ok = false;
                        break;
                    };
                    if ["bedtime", "punishmentPolicy"]
                        .iter()
                        .any(|k| latest[k] != config[k])
                    {
                        all_ok = false;
                        break;
                    }
                }
                let url = session_url(chaster, id, path).ok()?;
                let result = chaster
                    .client
                    .post(url)
                    .bearer_auth(developer)
                    .json(&body)
                    .send()
                    .await;
                match result {
                    Ok(response) if response.status() == StatusCode::CREATED => {
                        if crate::logging::debug_enabled() {
                            eprintln!("wakeup: write {} confirmed (201)", index + 1);
                        }
                    }
                    Ok(response) => {
                        eprintln!(
                            "wakeup: action not confirmed (HTTP {}); stopping sequence",
                            response.status()
                        );
                        all_ok = false;
                        break;
                    }
                    Err(_) => {
                        eprintln!("wakeup: action request failed; stopping sequence");
                        all_ok = false;
                        break;
                    }
                }
            }
            if all_ok {
                let dir_confirm = directory.to_owned();
                let lock_confirm = lock.to_owned();
                let _ = tokio::task::spawn_blocking(move || {
                    claims::confirm(&dir_confirm, &lock_confirm, attempt, Utc::now())
                })
                .await;
            }
        }
        Some(())
    }
}

pub(crate) async fn run(chaster: Chaster, directory: PathBuf) {
    let epoch = Instant::now();
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut evaluator = Evaluator::default();
    let mut discovered: HashSet<(String, String)> = HashSet::new();
    let mut tick_count: u64 = 0;
    loop {
        ticks.tick().await;
        if tick_count.is_multiple_of(4)
            && let (Some(slug), Some(token)) = (
                chaster.extension_slug.as_deref(),
                chaster.developer_token.as_deref(),
            )
            && let Some(candidates) =
                crate::announcements::active_sessions(&chaster, slug, token).await
        {
            discovered = candidates
                .into_iter()
                .map(|c| (c.lock.id, c.session_id))
                .collect();
        }
        let light_sessions = chaster.light_states.lock().await.sessions(Instant::now());
        let mut sessions = light_sessions.clone();
        if tick_count.is_multiple_of(2) {
            sessions.extend(discovered.iter().cloned());
        }
        evaluator.runs.retain(|key, _| light_sessions.contains(key));
        evaluator.wakeup_watch.retain(|(l, s, _), _| {
            discovered.contains(&(l.clone(), s.clone()))
                || light_sessions.contains(&(l.clone(), s.clone()))
        });
        for (lock, session) in sessions {
            evaluator
                .evaluate(&chaster, &lock, &session, epoch, &directory)
                .await;
        }
        tick_count = tick_count.wrapping_add(1);
    }
}
