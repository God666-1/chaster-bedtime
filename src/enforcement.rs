//! Live actions for explicitly enabled, session-bound punishment policies.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Chaster,
    claims::{self, Cadence, MAX_ACTION_MINUTES, MAX_REPEAT_MINUTES, MIN_REPEAT_MINUTES},
    configuration::Schedule,
    lights::{safe_id, session_url},
    punishments::{Timing, TimingState},
};

pub(crate) const FRESHNESS: Duration = Duration::from_secs(180);
const TICK: Duration = Duration::from_secs(15);

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Policy {
    enabled: bool,
    entities: Vec<String>,
    grace_minutes: u64,
    once: Option<Action>,
    repeat: Option<Repeat>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Repeat {
    interval_minutes: u64,
    action: Action,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "camelCase", deny_unknown_fields)]
enum Action {
    AddTime { minutes: u64 },
    Freeze {},
    HideTimer {},
}

impl Action {
    fn valid(&self) -> bool {
        match self {
            Self::AddTime { minutes } => (1..=MAX_ACTION_MINUTES).contains(minutes),
            Self::Freeze {} | Self::HideTimer {} => true,
        }
    }

    fn minutes(&self) -> u64 {
        match self {
            Self::AddTime { minutes } => *minutes,
            Self::Freeze {} | Self::HideTimer {} => 0,
        }
    }

    fn body(&self) -> Value {
        let action = match self {
            Self::AddTime { minutes } => json!({"name": "add_time", "params": minutes * 60}),
            Self::Freeze {} => json!({"name": "freeze"}),
            Self::HideTimer {} => json!({"name": "set_display_remaining_time", "params": false}),
        };
        json!({ "action": action })
    }
}

impl Policy {
    pub(crate) fn valid(&self) -> bool {
        self.grace_minutes <= 1440
            && self.entities.len() <= 16
            && self.entities.iter().enumerate().all(|(i, name)| {
                name.len() <= 128
                    && name.strip_prefix("light.").is_some_and(safe_id)
                    && !self.entities[..i].contains(name)
            })
            && self.once.as_ref().is_none_or(Action::valid)
            && self.repeat.as_ref().is_none_or(|r| {
                (MIN_REPEAT_MINUTES..=MAX_REPEAT_MINUTES).contains(&r.interval_minutes)
                    && r.action.valid()
            })
            && (!self.enabled
                || (!self.entities.is_empty() && (self.once.is_some() || self.repeat.is_some())))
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
    previous: Option<(Value, Value, Instant, Instant, NaiveDate)>,
}

#[derive(Default)]
pub(crate) struct Evaluator {
    runs: HashMap<(String, String), Run>,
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
        let key = (lock.to_owned(), id.to_owned());
        // Every failed verification breaks continuity, including for direct test invocations.
        let mut run = self.runs.remove(&key).unwrap_or_default();
        self.evaluate_run(&mut run, chaster, lock, id, epoch, directory)
            .await?;
        self.runs.insert(key, run);
        Some(())
    }

    async fn evaluate_run(
        &self,
        run: &mut Run,
        chaster: &Chaster,
        lock: &str,
        id: &str,
        epoch: Instant,
        directory: &Path,
    ) -> Option<()> {
        let config = verified_config(chaster, lock, id).await?;
        let policy: Policy = serde_json::from_value(config["punishmentPolicy"].clone()).ok()?;
        if !policy.enabled || !policy.valid() {
            return None;
        }
        let schedule: Schedule = serde_json::from_value(config["bedtime"].clone()).ok()?;
        let credential = config["homeAssistantSecretEncrypted"].as_str()?;
        let (now, night, continuity) = {
            let states = chaster.light_states.lock().await;
            let now = Instant::now();
            let night = schedule.night(Utc::now()).ok()??;
            let (on, continuity) = states.aggregate(lock, id, &policy.entities, credential, now)?;
            if !on {
                return None;
            }
            (now, night, continuity)
        };
        if run
            .previous
            .as_ref()
            .is_none_or(|(p, s, changed, last, old_night)| {
                p != &config["punishmentPolicy"]
                    || s != &config["bedtime"]
                    || *changed != continuity
                    || now.duration_since(*last) > TICK * 2
                    || *old_night != night
            })
        {
            run.timing = TimingState::default();
            run.once_claimed = false;
        }
        run.previous = Some((
            config["punishmentPolicy"].clone(),
            config["bedtime"].clone(),
            continuity,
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
        if !due.once && !due.repeat {
            return Some(());
        }
        // Re-verify upstream immediately before committing a due reservation. Never hold
        // the light mutex while awaiting disk I/O or an upstream response in this worker.
        let latest = verified_config(chaster, lock, id).await?;
        if [
            "bedtime",
            "punishmentPolicy",
            "homeAssistantSecretEncrypted",
        ]
        .iter()
        .any(|key| latest[key] != config[key])
        {
            return None;
        }
        let url = session_url(chaster, id, &["action"]).ok()?;
        let developer = chaster.developer_token.as_deref()?;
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
        let attempt = match tokio::task::spawn_blocking(move || {
            claims::claim(&claim_dir, &claim_lock, night, &candidates, Utc::now())
        })
        .await
        {
            Ok(Ok(Some(attempt))) => attempt,
            Ok(Ok(None)) => return Some(()),
            _ => {
                eprintln!("bedtime punishment: could not durably reserve action; not sent");
                return None;
            }
        };
        let action = match attempt.cadence {
            Cadence::Once => {
                run.once_claimed = true;
                policy.once.as_ref()?
            }
            Cadence::Repeat { .. } => &policy.repeat.as_ref()?.action,
        };
        let request = chaster
            .client
            .post(url)
            .bearer_auth(developer)
            .json(&action.body());
        {
            let states = chaster.light_states.lock().await;
            let dispatch_at = Instant::now();
            if dispatch_at.duration_since(now) > TICK
                || schedule.night(Utc::now()).ok()? != Some(night)
                || states.aggregate(lock, id, &policy.entities, credential, dispatch_at)
                    != Some((true, continuity))
            {
                // Keep the reservation even if we skip dispatch; no automatic recovery.
                return None;
            }
            if matches!(attempt.cadence, Cadence::Repeat { .. }) {
                run.timing.claim_repeat(dispatch_at.duration_since(epoch));
            }
        }
        // This is a snapshot, not an atomic check-and-action: a light update, lock
        // status/configuration change, or wake-up may race with dispatch or receipt.
        let result = request.send().await;
        if result.is_ok_and(|response| response.status() == StatusCode::CREATED) {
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
        } else {
            eprintln!("bedtime punishment: action not confirmed; no further action for this night");
        }
        Some(())
    }
}

pub(crate) async fn run(chaster: Chaster, directory: PathBuf) {
    let epoch = Instant::now();
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut evaluator = Evaluator::default();
    loop {
        ticks.tick().await;
        let sessions = chaster.light_states.lock().await.sessions(Instant::now());
        evaluator.runs.retain(|key, _| sessions.contains(key));
        for (lock, session) in sessions {
            evaluator
                .evaluate(&chaster, &lock, &session, epoch, &directory)
                .await;
        }
    }
}
