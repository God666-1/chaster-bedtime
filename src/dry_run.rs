//! Opt-in history-only evaluation. Proposed actions are data, never API operations.
use std::{
    collections::{HashMap, HashSet},
    time::{Duration, Instant},
};

use axum::http::StatusCode;
use chrono::{NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Chaster,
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
}

impl Action {
    fn valid(&self) -> bool {
        match self {
            Self::AddTime { minutes } => (1..=1440).contains(minutes),
        }
    }
    fn description(&self) -> String {
        match self {
            Self::AddTime { minutes } => format!("would add {minutes} minute(s) of lock time"),
        }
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
            && self
                .repeat
                .as_ref()
                .is_none_or(|r| (1..=1440).contains(&r.interval_minutes) && r.action.valid())
            && (!self.enabled
                || (!self.entities.is_empty() && (self.once.is_some() || self.repeat.is_some())))
    }
}

#[derive(Default)]
struct Run {
    timing: TimingState,
    previous: Option<(Value, Value, Instant, Instant, NaiveDate)>,
}

#[derive(Default)]
pub(crate) struct Evaluator {
    runs: HashMap<(String, String), Run>,
    once: HashSet<(String, NaiveDate)>,
}

// Exclusive creation prevents a second once-per-night attempt after restart.
// Keep the directory on persistent storage and do not remove active claims.
fn claim_once(directory: &std::path::Path, lock: &str, night: NaiveDate) -> std::io::Result<()> {
    let dir = std::fs::File::open(directory)?;
    let file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(directory.join(format!("{night}_{lock}")))?;
    file.sync_all()?;
    dir.sync_all()
}

impl Evaluator {
    pub(crate) async fn evaluate(
        &mut self,
        chaster: &Chaster,
        lock: &str,
        id: &str,
        epoch: Instant,
        directory: &std::path::Path,
    ) -> Option<()> {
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
        if config["punishmentDryRunSession"].as_str() != Some(id) {
            return None;
        }
        let policy: Policy = serde_json::from_value(config["punishmentDryRun"].clone()).ok()?;
        if !policy.enabled || !policy.valid() {
            return None;
        }
        let schedule: Schedule = serde_json::from_value(config["bedtime"].clone()).ok()?;
        let credential = config["homeAssistantSecretEncrypted"].as_str()?;
        let states = chaster.light_states.lock().await;
        let now = Instant::now();
        let night = schedule.night(Utc::now()).ok()??;
        let (on, continuity) = states.aggregate(lock, id, &policy.entities, credential, now)?;
        if !on {
            return None;
        }
        let run = self.runs.entry((lock.into(), id.into())).or_default();
        if run
            .previous
            .as_ref()
            .is_none_or(|(p, s, changed, last, old_night)| {
                p != &config["punishmentDryRun"]
                    || s != &config["bedtime"]
                    || *changed != continuity
                    || now.duration_since(*last) > TICK * 2
                    || *old_night != night
            })
        {
            run.timing = TimingState::default();
        }
        run.previous = Some((
            config["punishmentDryRun"].clone(),
            config["bedtime"].clone(),
            continuity,
            now,
            night,
        ));
        let claim = (lock.to_owned(), night);
        let elapsed = now.duration_since(epoch);
        let due = run.timing.observe(
            elapsed,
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
            self.once.contains(&claim),
        );
        let mut descriptions = Vec::new();
        if due.once {
            self.once.insert(claim);
            let directory = directory.to_owned();
            let lock = lock.to_owned();
            if tokio::task::spawn_blocking(move || claim_once(&directory, &lock, night))
                .await
                .ok()?
                .is_ok()
            {
                descriptions.push(format!(
                    "Once per night: {}.",
                    policy.once.as_ref()?.description()
                ));
            }
        }
        if due.repeat {
            run.timing.claim_repeat(elapsed);
            descriptions.push(format!(
                "Repeat: {}.",
                policy.repeat.as_ref()?.action.description()
            ));
        }
        if !descriptions.is_empty() {
            // Reserve before the request, including ambiguous outcomes. Never retry a claim.
            let url = session_url(chaster, id, &["logs", "custom"]).ok()?;
            let result = chaster
                .client
                .post(url)
                .bearer_auth(developer)
                .json(&json!({
                    "title": "Bedtime punishment dry run",
                    "description": format!("{} No lock action taken.", descriptions.join(" ")),
                    "role": "extension"
                }))
                .send()
                .await;
            if !result.is_ok_and(|r| r.status() == StatusCode::CREATED) {
                eprintln!("bedtime dry run: history write was not confirmed");
            }
        }
        drop(states);
        Some(())
    }
}

pub(crate) async fn run(chaster: Chaster, directory: std::path::PathBuf) {
    let epoch = Instant::now();
    let mut ticks = tokio::time::interval(TICK);
    ticks.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut evaluator = Evaluator::default();
    loop {
        ticks.tick().await;
        let sessions = chaster.light_states.lock().await.sessions(Instant::now());
        evaluator.runs.retain(|key, _| sessions.contains(key));
        for (lock, session) in sessions {
            if evaluator
                .evaluate(&chaster, &lock, &session, epoch, &directory)
                .await
                .is_none()
            {
                evaluator.runs.remove(&(lock, session));
            }
        }
    }
}
