//! Scheduled lock history, independent of Home Assistant.
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::{sync::Mutex, task::JoinSet};

use crate::{
    Chaster,
    configuration::Schedule,
    lights::{safe_id, session_url},
};

const MAX_PAGES: usize = 10;
const PAGE_SIZE: usize = 100;
const CONCURRENCY: usize = 8;
const MAX_ENTRIES: usize = 8192;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const LEAD: TimeDelta = TimeDelta::hours(2);

mod fixed_time {
    use chrono::{DateTime, FixedOffset};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(time: &DateTime<FixedOffset>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&time.to_rfc3339())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<FixedOffset>, D::Error> {
        DateTime::parse_from_rfc3339(&String::deserialize(d)?).map_err(D::Error::custom)
    }
}

mod utc_time {
    use chrono::{DateTime, Utc};
    use serde::{Deserialize, Deserializer, Serializer, de::Error};

    pub fn serialize<S: Serializer>(time: &DateTime<Utc>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&time.to_rfc3339())
    }
    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<DateTime<Utc>, D::Error> {
        DateTime::parse_from_rfc3339(&String::deserialize(d)?)
            .map(|t| t.to_utc())
            .map_err(D::Error::custom)
    }
}

#[derive(Debug, Eq, PartialEq, Serialize, Deserialize)]
struct Times {
    #[serde(with = "fixed_time")]
    bed: DateTime<chrono::FixedOffset>,
    #[serde(with = "fixed_time")]
    wake: DateTime<chrono::FixedOffset>,
    zone: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    times: Option<Times>,
    #[serde(with = "utc_time")]
    expires: DateTime<Utc>,
    // False includes a crash before dispatch, a lost response, or a failed
    // confirmation write. Suppress all further announcements for this date.
    confirmed: bool,
}

fn next_entry(now: DateTime<Utc>, times: Option<Times>, old: Option<&Entry>) -> Option<Entry> {
    let expires = match (old, &times) {
        (None, Some(times)) if times.bed - LEAD <= now && now < times.bed => times.wake.to_utc(),
        (Some(old), times) if old.confirmed && now < old.expires && old.times != *times => {
            let expires = times.as_ref().map_or(old.expires, |t| t.wake.to_utc());
            if now >= expires {
                return None;
            }
            expires
        }
        _ => return None,
    };
    Some(Entry {
        times,
        expires,
        confirmed: false,
    })
}

// The entire small ledger is replaced atomically while a separate inode is
// locked for the worker's lifetime. Never dispatch before syncing the reservation.
struct Ledger {
    directory: PathBuf,
    _lock: File,
    entries: BTreeMap<String, Entry>,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid or full announcement ledger",
    )
}

impl Ledger {
    fn open(directory: PathBuf) -> io::Result<Self> {
        let lock = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join("announcements-v1.lock"))?;
        lock.try_lock().map_err(io::Error::from)?;
        let entries: BTreeMap<String, Entry> =
            match File::open(directory.join("announcements-v1.json")) {
                Ok(file) => {
                    let mut bytes = Vec::new();
                    file.take(MAX_BYTES as u64 + 1).read_to_end(&mut bytes)?;
                    if bytes.len() > MAX_BYTES {
                        return Err(invalid());
                    }
                    serde_json::from_slice(&bytes).map_err(|_| invalid())?
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => BTreeMap::new(),
                Err(error) => return Err(error),
            };
        if entries.len() > MAX_ENTRIES {
            return Err(invalid());
        }
        Ok(Self {
            directory,
            _lock: lock,
            entries,
        })
    }

    fn persist(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.entries).map_err(|_| invalid())?;
        if bytes.len() > MAX_BYTES {
            return Err(invalid());
        }
        let temporary = self.directory.join("announcements-v1.tmp");
        match fs::remove_file(&temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut file = File::create_new(&temporary)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        fs::rename(temporary, self.directory.join("announcements-v1.json"))?;
        File::open(&self.directory)?.sync_all()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Page {
    results: Vec<Candidate>,
    has_more: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Candidate {
    pub(crate) session_id: String,
    pagination_id: String,
    pub(crate) lock: SearchLock,
}

#[derive(Deserialize)]
pub(crate) struct SearchLock {
    #[serde(rename = "_id")]
    pub(crate) id: String,
}

// https://docs.chaster.app/api/extensions-api/sessions#list-running-sessions
pub(crate) async fn active_sessions(
    chaster: &Chaster,
    slug: &str,
    token: &str,
) -> Option<Vec<Candidate>> {
    let url = session_url(chaster, "search", &[]).ok()?;
    let mut cursor = None;
    let mut cursors = HashSet::new();
    let mut seen = HashSet::new();
    let mut sessions = Vec::new();
    for _ in 0..MAX_PAGES {
        let mut body = json!({"extensionSlug": slug, "status": "locked", "limit": PAGE_SIZE});
        if let Some(ref cursor) = cursor {
            body["paginationLastId"] = json!(cursor);
        }
        let page: Page = chaster
            .client
            .post(url.clone())
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .ok()?
            .error_for_status()
            .ok()?
            .json()
            .await
            .ok()?;
        if page.results.len() > PAGE_SIZE {
            return None;
        }
        if page.has_more {
            let next = &page.results.last()?.pagination_id;
            if !safe_id(next) || !cursors.insert(next.clone()) {
                return None;
            }
            cursor = Some(next.clone());
        }
        sessions.extend(page.results.into_iter().filter(|candidate| {
            safe_id(&candidate.lock.id)
                && safe_id(&candidate.session_id)
                && seen.insert(candidate.session_id.clone())
        }));
        if !page.has_more {
            return Some(sessions);
        }
    }
    None // Incomplete search: do not silently starve the tail of the list.
}

fn verified_schedule(response: Value, candidate: &Candidate, slug: &str) -> Option<Schedule> {
    let session = &response["session"];
    if session["sessionId"].as_str() != Some(&candidate.session_id)
        || session["slug"].as_str() != Some(slug)
        || session["lock"]["_id"].as_str() != Some(&candidate.lock.id)
        || session["lock"]["status"].as_str() != Some("locked")
    {
        return None;
    }
    serde_json::from_value(session.pointer("/config/bedtime")?.clone()).ok()
}

async fn process(
    chaster: &Chaster,
    ledger: &Mutex<Ledger>,
    candidate: Candidate,
    slug: &str,
    token: &str,
) -> Option<()> {
    let id = &candidate.session_id;
    let url = session_url(chaster, id, &[]).ok()?;
    let response = chaster
        .client
        .get(url)
        .bearer_auth(token)
        .send()
        .await
        .ok()?
        .error_for_status()
        .ok()?
        .json()
        .await
        .ok()?;
    let Some(schedule) = verified_schedule(response, &candidate, slug) else {
        return Some(());
    };
    let Some(zone) = schedule.announcement_timezone() else {
        return Some(());
    };
    let date = Utc::now().with_timezone(&zone).date_naive();
    let url = session_url(chaster, id, &["logs", "custom"]).ok()?;
    // Early bedtimes can announce the previous evening, and revisions can
    // remain relevant on the wake-up date. Resolve each date independently.
    for day in [date.pred_opt()?, date, date.succ_opt()?] {
        let Ok(night) = schedule.announcement_night(zone, day) else {
            continue;
        };
        let times = night.map(|(bed, wake)| Times {
            bed: bed.fixed_offset(),
            wake: wake.fixed_offset(),
            zone: zone.to_string(),
        });
        let key = format!("{slug}/{id}/{}/{day}", candidate.lock.id);
        let (title, description) = {
            let mut state = ledger.lock().await;
            let old = state.entries.get(&key);
            let Some(entry) = next_entry(Utc::now(), times, old) else {
                continue;
            };
            if old.is_none() && state.entries.len() == MAX_ENTRIES {
                return None;
            }
            let title = if old.is_none() {
                "Bedtime schedule"
            } else {
                "Bedtime schedule updated"
            };
            let description = match &entry.times {
                Some(t) => format!(
                    "Bedtime: {}. Wake-up: {}. Timezone: {}.",
                    t.bed.format("%Y-%m-%d %H:%M (%:z)"),
                    t.wake.format("%Y-%m-%d %H:%M (%:z)"),
                    t.zone
                ),
                None => format!("Bedtime for {day} is disabled."),
            };
            state.entries.insert(key.clone(), entry);
            state.persist().ok()?;
            (title, description)
        };
        let response = chaster
            .client
            .post(url.clone())
            .bearer_auth(token)
            .json(&json!({"title":title,"description":description,"role":"extension"}))
            .send()
            .await;
        if response.is_ok_and(|r| r.status() == reqwest::StatusCode::CREATED) {
            let mut state = ledger.lock().await;
            state.entries.get_mut(&key)?.confirmed = true;
            if state.persist().is_err() {
                state.entries.get_mut(&key)?.confirmed = false;
                return None;
            }
        } else {
            // Even ostensibly rejected posts are not replayed automatically.
            eprintln!(
                "announcements: history write not confirmed; suppressing retries for this night"
            );
        }
    }
    Some(())
}

pub(crate) async fn run(chaster: Chaster, directory: PathBuf) {
    let (Some(slug), Some(token)) = (
        chaster.extension_slug.as_deref(),
        chaster.developer_token.as_deref(),
    ) else {
        return;
    };
    let ledger = match Ledger::open(directory) {
        Ok(ledger) => Arc::new(Mutex::new(ledger)),
        Err(_) => {
            eprintln!("announcements: cannot open or lock persistent ledger; worker disabled");
            return;
        }
    };
    loop {
        let Some(sessions) = active_sessions(&chaster, slug, token).await else {
            eprintln!("announcements: active session search failed or exceeded its page cap");
            tokio::time::sleep(Duration::from_secs(60)).await;
            continue;
        };
        {
            let mut state = ledger.lock().await;
            // Extra margin for cross-midnight announcements and UTC/local date differences.
            let cutoff = (Utc::now().date_naive() - TimeDelta::days(4)).to_string();
            let old_len = state.entries.len();
            state.entries.retain(|key, _| {
                key.rsplit_once('/')
                    .is_some_and(|(_, date)| date >= cutoff.as_str())
            });
            if state.entries.len() != old_len && state.persist().is_err() {
                eprintln!("announcements: failed to compact persistent ledger");
            }
        }
        let mut tasks = JoinSet::new();
        let mut failed = false;
        for candidate in sessions {
            while tasks.len() >= CONCURRENCY {
                failed |= !matches!(tasks.join_next().await, Some(Ok(Some(()))));
            }
            let chaster = chaster.clone();
            let ledger = Arc::clone(&ledger);
            tasks.spawn(async move {
                process(
                    &chaster,
                    &ledger,
                    candidate,
                    chaster.extension_slug.as_deref()?,
                    chaster.developer_token.as_deref()?,
                )
                .await
            });
        }
        while let Some(result) = tasks.join_next().await {
            failed |= !matches!(result, Ok(Some(())));
        }
        if failed {
            eprintln!("announcements: one or more sessions could not be processed");
        }
        tokio::time::sleep(Duration::from_secs(60)).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(value: &str) -> DateTime<Utc> {
        value.parse().unwrap()
    }

    fn times(bed: &str, wake: &str) -> Times {
        Times {
            bed: bed.parse().unwrap(),
            wake: wake.parse().unwrap(),
            zone: "UTC".into(),
        }
    }

    #[test]
    fn initial_window_and_changed_or_disabled_revisions() {
        let original = || times("2026-01-06T00:30:00Z", "2026-01-07T09:00:00Z");
        let changed = || times("2026-01-06T00:30:00Z", "2026-01-07T08:00:00Z");
        let earlier = || times("2026-01-06T00:00:00Z", "2026-01-07T09:00:00Z");
        for (now, due) in [
            ("2026-01-05T22:29:59Z", false),
            ("2026-01-05T22:30:00Z", true),
            ("2026-01-06T00:29:59Z", true),
            ("2026-01-06T00:30:00Z", false),
        ] {
            assert_eq!(next_entry(at(now), Some(original()), None).is_some(), due);
            assert!(next_entry(at(now), None, None).is_none());
        }
        let mut entry = next_entry(at("2026-01-05T22:30:00Z"), Some(original()), None).unwrap();
        let now = at("2026-01-06T02:00:00Z");
        assert!(next_entry(now, Some(changed()), Some(&entry)).is_none()); // uncertain initial
        entry.confirmed = true;
        assert!(next_entry(now, Some(original()), Some(&entry)).is_none());
        assert!(next_entry(now, Some(changed()), Some(&entry)).is_some());
        assert!(next_entry(now, Some(earlier()), Some(&entry)).is_some());
        assert!(next_entry(at("2026-01-07T08:00:00Z"), Some(changed()), Some(&entry)).is_none());
        assert!(next_entry(entry.expires, None, Some(&entry)).is_none());
        let mut disabled = next_entry(now, None, Some(&entry)).unwrap();
        disabled.confirmed = true;
        assert!(next_entry(now, None, Some(&disabled)).is_none());
        assert!(next_entry(now, Some(original()), Some(&disabled)).is_some());
    }

    #[test]
    fn resolves_dst_offsets_and_rejects_gaps_and_folds() {
        let schedule: Schedule = serde_json::from_value(json!({
            "timezone":"Europe/Berlin", "weekdays":vec!["03:30"; 7],
            "wakeups":vec!["03:30"; 7], "overrides":[
                {"date":"2026-03-29","mode":"custom","time":"02:30"},
                {"date":"2026-10-25","mode":"custom","time":"02:30"}
            ]
        }))
        .unwrap();
        let zone = schedule.announcement_timezone().unwrap();
        let night = |date: &str| schedule.announcement_night(zone, date.parse().unwrap());
        for (date, hours) in [("2026-03-28", 23), ("2026-10-24", 25)] {
            let (bed, wake) = night(date).unwrap().unwrap();
            assert_eq!(wake.date_naive(), bed.date_naive().succ_opt().unwrap());
            assert_eq!(wake - bed, TimeDelta::hours(hours));
        }
        assert!(night("2026-03-29").is_err());
        assert!(night("2026-10-25").is_err());
    }

    #[test]
    fn verifies_fresh_session_against_search_identity_and_lock_status() {
        let candidate = Candidate {
            session_id: "session1".into(),
            pagination_id: "page".into(),
            lock: SearchLock { id: "lock1".into() },
        };
        let result = json!({"session":{
            "sessionId":"session1", "slug":"bedtime", "lock":{"_id":"lock1","status":"locked"},
            "config":{"bedtime":{"timezone":"UTC","weekdays":[null,null,null,null,null,null,null],"overrides":[]}}
        }});
        assert!(verified_schedule(result.clone(), &candidate, "bedtime").is_some());
        for pointer in [
            "/session/sessionId",
            "/session/slug",
            "/session/lock/_id",
            "/session/lock/status",
        ] {
            let mut wrong = result.clone();
            *wrong.pointer_mut(pointer).unwrap() = json!("wrong");
            assert!(verified_schedule(wrong, &candidate, "bedtime").is_none());
        }
    }

    #[test]
    fn reservations_and_confirmations_survive_reopening() {
        let temp = std::env::temp_dir().join(format!(
            "bedtime-announcements-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap()
        ));
        fs::create_dir(&temp).unwrap();
        let mut ledger = Ledger::open(temp.clone()).unwrap();
        let now = at("2026-01-05T22:30:00Z");
        let night = || times("2026-01-06T00:30:00Z", "2026-01-07T09:00:00Z");
        let key = "bedtime/session/lock/2026-01-06";
        ledger
            .entries
            .insert(key.into(), next_entry(now, Some(night()), None).unwrap());
        ledger.persist().unwrap();
        assert!(Ledger::open(temp.clone()).is_err());
        drop(ledger);
        let mut reopened = Ledger::open(temp.clone()).unwrap();
        assert!(!reopened.entries[key].confirmed);
        assert!(next_entry(now, None, reopened.entries.get(key)).is_none());
        reopened.entries.get_mut(key).unwrap().confirmed = true;
        reopened.persist().unwrap();
        drop(reopened);
        let reopened = Ledger::open(temp.clone()).unwrap();
        assert!(next_entry(now, Some(night()), reopened.entries.get(key)).is_none());
        assert!(next_entry(now, None, reopened.entries.get(key)).is_some());
        drop(reopened);
        fs::remove_dir_all(temp).unwrap();
    }
}
