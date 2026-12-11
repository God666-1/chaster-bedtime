//! Persistent reservations for live lock actions, separate from legacy history files.
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use chrono::{DateTime, Datelike, NaiveDate, Utc};
use serde::{Deserialize, Serialize};

pub(crate) const MAX_MINUTES: u64 = 525_600;
pub(crate) const DEFAULT_MAX_TIME_PUNISHMENTS: u64 = 5;
pub(crate) const MAX_TIME_PUNISHMENTS: u64 = 1000;
pub(crate) const MIN_REPEAT_MINUTES: u64 = 5;
pub(crate) const MAX_REPEAT_MINUTES: u64 = 1440;
const RETENTION_DAYS: i32 = 14;
const MAX_LEDGER_BYTES: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(crate) enum Cadence {
    Once,
    Repeat { interval_minutes: u64 },
    Wakeup,
}

impl Cadence {
    fn spacing_ms(self) -> i64 {
        let minutes = match self {
            Self::Once => MIN_REPEAT_MINUTES,
            Self::Repeat { interval_minutes } => interval_minutes,
            Self::Wakeup => 0,
        };
        minutes as i64 * 60_000
    }

    fn valid(self) -> bool {
        match self {
            Self::Once | Self::Wakeup => true,
            Self::Repeat { interval_minutes } => {
                (MIN_REPEAT_MINUTES..=MAX_REPEAT_MINUTES).contains(&interval_minutes)
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Attempt {
    pub(crate) cadence: Cadence,
    minutes: u64,
    night: i32, // Days from the Common Era, independent of policy timezone.
    at_ms: i64,
    // Absence means the action may have been sent and must never be retried.
    confirmed_at_ms: Option<i64>,
}

struct Ledger {
    _lock: File,
    directory: File,
    path: PathBuf,
    temporary: PathBuf,
    attempts: Vec<Attempt>,
}

fn invalid() -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        "invalid punishment claim ledger",
    )
}

impl Ledger {
    fn open(directory: &Path, lock: &str) -> io::Result<Self> {
        if !crate::lights::safe_id(lock) {
            return Err(invalid());
        }
        let dir = File::open(directory)?;
        if !dir.metadata()?.is_dir() {
            return Err(invalid());
        }
        let base = format!("live-v1_{lock}");
        let guard = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(directory.join(format!("{base}.lock")))?;
        // Lock an inode that is never replaced; the state file is replaced atomically.
        guard.try_lock().map_err(io::Error::from)?;
        let path = directory.join(format!("{base}.json"));
        let attempts: Vec<Attempt> = match File::open(&path) {
            Ok(file) => {
                let mut bytes = Vec::new();
                file.take(MAX_LEDGER_BYTES as u64 + 1)
                    .read_to_end(&mut bytes)?;
                if bytes.len() > MAX_LEDGER_BYTES {
                    return Err(invalid());
                }
                serde_json::from_slice(&bytes).map_err(|_| invalid())?
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
            Err(error) => return Err(error),
        };
        if attempts.iter().any(|attempt| {
            attempt.minutes > MAX_MINUTES
                || !attempt.cadence.valid()
                || attempt.confirmed_at_ms.is_some_and(|at| at < attempt.at_ms)
        }) {
            return Err(invalid());
        }
        Ok(Self {
            _lock: guard,
            directory: dir,
            path,
            temporary: directory.join(format!("{base}.tmp")),
            attempts,
        })
    }

    fn persist(&self) -> io::Result<()> {
        let bytes = serde_json::to_vec(&self.attempts).map_err(|_| invalid())?;
        if bytes.len() > MAX_LEDGER_BYTES {
            return Err(invalid());
        }
        // Stale temporary data never authorized dispatch. Do not touch committed claims.
        match fs::remove_file(&self.temporary) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let mut next = File::create_new(&self.temporary)?;
        next.write_all(&bytes)?;
        next.sync_all()?;
        fs::rename(&self.temporary, &self.path)?;
        self.directory.sync_all()
    }
}

pub(crate) fn claim_wakeup_ok(directory: &Path, lock: &str, night: NaiveDate) -> io::Result<()> {
    if !crate::lights::safe_id(lock) {
        return Err(invalid());
    }
    let dir = File::open(directory)?;
    if !dir.metadata()?.is_dir() {
        return Err(invalid());
    }
    let path = directory.join(format!("wakeup-ok-v1_{night}_{lock}"));
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => {
            file.sync_all()?;
            dir.sync_all()
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(()),
        Err(error) => Err(error),
    }
}

pub(crate) fn is_wakeup_ok(directory: &Path, lock: &str, night: NaiveDate) -> bool {
    crate::lights::safe_id(lock)
        && directory
            .join(format!("wakeup-ok-v1_{night}_{lock}"))
            .exists()
}

pub(crate) fn claim_wakeup_missed(
    directory: &Path,
    lock: &str,
    night: NaiveDate,
) -> io::Result<bool> {
    if !crate::lights::safe_id(lock) {
        return Err(invalid());
    }
    let dir = File::open(directory)?;
    if !dir.metadata()?.is_dir() {
        return Err(invalid());
    }
    let path = directory.join(format!("wakeup-missed-v1_{night}_{lock}"));
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => {
            file.sync_all()?;
            dir.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

pub(crate) fn claim_violation(directory: &Path, lock: &str, night: NaiveDate) -> io::Result<bool> {
    if !crate::lights::safe_id(lock) {
        return Err(invalid());
    }
    let dir = File::open(directory)?;
    if !dir.metadata()?.is_dir() {
        return Err(invalid());
    }
    let path = directory.join(format!("violation-v1_{night}_{lock}"));
    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(file) => {
            file.sync_all()?;
            dir.sync_all()?;
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) => Err(error),
    }
}

/// Reserve just one due action, in caller-provided priority order. The newest reservation
/// controls spacing even if the policy changes cadence, interval, or local bedtime date.
pub(crate) fn claim(
    directory: &Path,
    lock: &str,
    night: NaiveDate,
    candidates: &[(Cadence, u64)],
    max_time_punishments: u64,
    now: DateTime<Utc>,
) -> io::Result<Option<Attempt>> {
    if max_time_punishments > MAX_TIME_PUNISHMENTS {
        return Err(invalid());
    }
    let mut ledger = Ledger::open(directory, lock)?;
    let night = night.num_days_from_ce();
    // Keep recent nights so unbounded repeats do not fill the ledger over long locks.
    let cutoff = night - RETENTION_DAYS;
    if ledger.attempts.len() > 1 {
        let last_index = ledger.attempts.len() - 1;
        let mut index = 0;
        ledger.attempts.retain(|attempt| {
            let keep = index == last_index || attempt.night >= cutoff;
            index += 1;
            keep
        });
    }
    let now_ms = now.timestamp_millis();
    let (mut once, mut wakeup, mut time_punishments) = (false, false, 0u64);
    let (mut unconfirmed_bedtime, mut unconfirmed_wakeup) = (false, false);
    for attempt in ledger.attempts.iter().filter(|a| a.night == night) {
        if attempt.confirmed_at_ms.is_none() {
            match attempt.cadence {
                Cadence::Once | Cadence::Repeat { .. } => unconfirmed_bedtime = true,
                Cadence::Wakeup => unconfirmed_wakeup = true,
            }
        }
        match attempt.cadence {
            Cadence::Once => once = true,
            Cadence::Wakeup => wakeup = true,
            Cadence::Repeat { .. } => {}
        }
        if attempt.minutes > 0 {
            time_punishments = time_punishments.saturating_add(1);
        }
    }
    for &(cadence, cost) in candidates {
        if cost > MAX_MINUTES || !cadence.valid() {
            return Err(invalid());
        }
        let unconfirmed = match cadence {
            Cadence::Once | Cadence::Repeat { .. } => unconfirmed_bedtime,
            Cadence::Wakeup => unconfirmed_wakeup,
        };
        let spent = match cadence {
            Cadence::Once => once,
            Cadence::Wakeup => wakeup,
            Cadence::Repeat { .. } => false,
        };
        let over_budget = cost > 0 && time_punishments >= max_time_punishments;
        if unconfirmed || spent || over_budget {
            continue;
        }
        if !matches!(cadence, Cadence::Wakeup)
            && ledger
                .attempts
                .iter()
                .rev()
                .find(|last| !matches!(last.cadence, Cadence::Wakeup))
                .is_some_and(|last| {
                    now_ms.saturating_sub(last.confirmed_at_ms.unwrap_or(last.at_ms))
                        < last.cadence.spacing_ms().max(cadence.spacing_ms())
                })
        {
            continue;
        }
        let attempt = Attempt {
            cadence,
            minutes: cost,
            night,
            at_ms: now_ms,
            confirmed_at_ms: None,
        };
        ledger.attempts.push(attempt);
        ledger.persist()?;
        return Ok(Some(attempt));
    }
    Ok(None)
}

/// Acknowledge Chaster's 201, never remove a reservation or refund budget.
pub(crate) fn confirm(
    directory: &Path,
    lock: &str,
    attempt: Attempt,
    now: DateTime<Utc>,
) -> io::Result<()> {
    let mut ledger = Ledger::open(directory, lock)?;
    let saved = ledger
        .attempts
        .iter_mut()
        .rev()
        .find(|saved| **saved == attempt)
        .ok_or_else(invalid)?;
    saved.confirmed_at_ms = Some(now.timestamp_millis().max(attempt.at_ms));
    ledger.persist()
}
