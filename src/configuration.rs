use crate::Chaster;
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

type LocalNight = (
    chrono::DateTime<chrono_tz::Tz>,
    chrono::DateTime<chrono_tz::Tz>,
);
type UtcWindow = (chrono::DateTime<chrono::Utc>, chrono::DateTime<chrono::Utc>);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct LoadRequest {
    configuration_token: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SaveRequest {
    configuration_token: String,
    schedule: Schedule,
    #[serde(default)]
    secret: Option<String>,
    #[serde(default)]
    punishment_policy: Option<crate::enforcement::Policy>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Schedule {
    timezone: String,
    // Monday through Sunday; null means disabled.
    weekdays: [Option<String>; 7],
    // Absent in legacy configurations. Never infer a wake-up time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wakeups: Option<[Option<String>; 7]>,
    overrides: Vec<Override>,
}

#[derive(Serialize)]
pub(crate) struct Today {
    date: String,
    timezone: String,
    time: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    instant: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Override {
    date: String,
    time: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    wakeup: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    mode: Option<OverrideMode>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum OverrideMode {
    Custom,
    Disabled,
}

impl Schedule {
    // Preserve legacy overrides as-is, even when incomplete. Only explicit custom
    // overrides inherit; missing wakeups in legacy schedules are never inferred.
    fn resolved(&self, date: NaiveDate) -> (Option<&str>, Option<&str>) {
        use chrono::Datelike;
        let index = date.weekday().num_days_from_monday() as usize;
        let weekly = (
            self.weekdays[index].as_deref(),
            self.wakeups
                .as_ref()
                .and_then(|wakeups| wakeups[index].as_deref()),
        );
        let date_string = date.format("%Y-%m-%d").to_string();
        match self
            .overrides
            .iter()
            .find(|entry| entry.date == date_string)
        {
            None => weekly,
            Some(entry) => match entry.mode {
                Some(OverrideMode::Disabled) => (None, None),
                Some(OverrideMode::Custom) => (
                    entry.time.as_deref().or(weekly.0),
                    entry.wakeup.as_deref().or(weekly.1),
                ),
                None => (entry.time.as_deref(), entry.wakeup.as_deref()),
            },
        }
    }

    pub(crate) fn announcement_timezone(&self) -> Option<chrono_tz::Tz> {
        self.complete()
            .then(|| self.timezone.parse().ok())
            .flatten()
    }

    // Call with the timezone returned by announcement_timezone. None is an
    // explicitly disabled night; unresolvable DST endpoints are errors.
    pub(crate) fn announcement_night(
        &self,
        tz: chrono_tz::Tz,
        day: NaiveDate,
    ) -> Result<Option<LocalNight>, ()> {
        use chrono::{NaiveTime, TimeZone};
        let (bed, wake) = self.resolved(day);
        let endpoint = |date: NaiveDate, time| {
            let time = NaiveTime::parse_from_str(time, "%H:%M").map_err(|_| ())?;
            tz.from_local_datetime(&date.and_time(time))
                .single()
                .ok_or(())
        };
        match (bed, wake) {
            (None, None) => Ok(None),
            (Some(bed), Some(wake)) => {
                let start = endpoint(day, bed)?;
                let end = endpoint(day.succ_opt().ok_or(())?, wake)?;
                (start < end).then_some(Some((start, end))).ok_or(())
            }
            _ => Err(()),
        }
    }

    pub(crate) fn today(&self, now: chrono::DateTime<chrono::Utc>) -> Option<Today> {
        if !self.valid() {
            return None;
        }
        let tz: chrono_tz::Tz = self.timezone.parse().ok()?;
        let date = now.with_timezone(&tz).date_naive();
        let date_string = date.format("%Y-%m-%d").to_string();
        let time = self.resolved(date).0;
        use chrono::TimeZone;
        let instant = time.and_then(|value| {
            let time = chrono::NaiveTime::parse_from_str(value, "%H:%M").ok()?;
            tz.from_local_datetime(&date.and_time(time))
                .single()
                .map(|datetime| datetime.with_timezone(&chrono::Utc).to_rfc3339())
        });
        Some(Today {
            date: date_string,
            timezone: self.timezone.clone(),
            time: time.map(str::to_owned),
            instant,
        })
    }

    // Legacy schedules remain readable, but cannot be saved or evaluated until migrated.
    pub(crate) fn complete(&self) -> bool {
        self.valid()
            && self.wakeups.as_ref().is_some_and(|wakeups| {
                self.weekdays
                    .iter()
                    .zip(wakeups)
                    .all(|(bed, wake)| pair_valid(bed.as_deref(), wake.as_deref()))
                    && self.overrides.iter().all(|entry| {
                        NaiveDate::parse_from_str(&entry.date, "%Y-%m-%d").is_ok_and(|date| {
                            let (bed, wake) = self.resolved(date);
                            pair_valid(bed, wake)
                        })
                    })
            })
    }

    pub(crate) fn nighttime(&self, now: chrono::DateTime<chrono::Utc>) -> Result<bool, ()> {
        self.night(now).map(|night| night.is_some())
    }

    pub(crate) fn night(
        &self,
        now: chrono::DateTime<chrono::Utc>,
    ) -> Result<Option<NaiveDate>, ()> {
        use chrono::TimeZone;
        if !self.complete() {
            return Err(());
        }
        let tz: chrono_tz::Tz = self.timezone.parse().map_err(|_| ())?;
        let date = now.with_timezone(&tz).date_naive();
        let yesterday = date.pred_opt().ok_or(())?;
        let mut intervals = Vec::new();
        for day in [yesterday, date] {
            let (bed, wake) = self.resolved(day);
            if let (Some(bed), Some(wake)) = (bed, wake) {
                let bed = chrono::NaiveTime::parse_from_str(bed, "%H:%M").map_err(|_| ())?;
                let wake = chrono::NaiveTime::parse_from_str(wake, "%H:%M").map_err(|_| ())?;
                // Wake-up belongs to the local day after this bedtime, regardless
                // of the relative clock times.
                let end_day = day.succ_opt().ok_or(())?;
                let start = tz
                    .from_local_datetime(&day.and_time(bed))
                    .single()
                    .ok_or(())?
                    .with_timezone(&chrono::Utc);
                let end = tz
                    .from_local_datetime(&end_day.and_time(wake))
                    .single()
                    .ok_or(())?
                    .with_timezone(&chrono::Utc);
                if end <= start {
                    return Err(());
                }
                intervals.push((day, start, end));
            }
        }
        // Evaluate both intervals before taking their union, so an ambiguous or
        // nonexistent endpoint in either one still fails closed.
        Ok(intervals
            .into_iter()
            .rev()
            .find_map(|(day, start, end)| (start <= now && now < end).then_some(day)))
    }

    pub(crate) fn wakeup_window(
        &self,
        day: NaiveDate,
        window_minutes: u64,
    ) -> Result<Option<UtcWindow>, ()> {
        use chrono::{TimeDelta, TimeZone};
        if !self.complete() {
            return Err(());
        }
        let tz: chrono_tz::Tz = self.timezone.parse().map_err(|_| ())?;
        let (_, Some(wake)) = self.resolved(day) else {
            return Ok(None);
        };
        let wake = chrono::NaiveTime::parse_from_str(wake, "%H:%M").map_err(|_| ())?;
        let end_day = day.succ_opt().ok_or(())?;
        let start = tz
            .from_local_datetime(&end_day.and_time(wake))
            .single()
            .ok_or(())?
            .with_timezone(&chrono::Utc);
        let end = start + TimeDelta::minutes(window_minutes as i64);
        Ok(Some((start, end)))
    }

    pub(crate) fn valid(&self) -> bool {
        self.timezone.parse::<chrono_tz::Tz>().is_ok()
            && self
                .weekdays
                .iter()
                .all(|v| v.as_deref().is_none_or(valid_time))
            && self
                .wakeups
                .as_ref()
                .is_none_or(|times| times.iter().all(|v| v.as_deref().is_none_or(valid_time)))
            && self.overrides.len() <= 50
            && self.overrides.iter().enumerate().all(|(i, entry)| {
                entry.date.len() == 10
                    && NaiveDate::parse_from_str(&entry.date, "%Y-%m-%d")
                        .is_ok_and(|date| date.format("%Y-%m-%d").to_string() == entry.date)
                    && entry.time.as_deref().is_none_or(valid_time)
                    && entry.wakeup.as_deref().is_none_or(valid_time)
                    && (!matches!(entry.mode, Some(OverrideMode::Disabled))
                        || (entry.time.is_none() && entry.wakeup.is_none()))
                    && !self.overrides[..i]
                        .iter()
                        .any(|other| other.date == entry.date)
            })
    }
}

pub(crate) fn valid_secret(secret: &str) -> bool {
    secret.len() == 64
        && secret
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn pair_valid(bed: Option<&str>, wake: Option<&str>) -> bool {
    // Equal clock times are valid: the next-day wake-up makes a 24-hour
    // local interval, rather than an empty interval or a validation error.
    bed.is_some() == wake.is_some()
}

fn valid_time(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 5
        && b[2] == b':'
        && b[0..2].iter().all(u8::is_ascii_digit)
        && b[3..5].iter().all(u8::is_ascii_digit)
        && (b[0] - b'0') * 10 + b[1] - b'0' < 24
        && (b[3] - b'0') * 10 + b[4] - b'0' < 60
}

fn token_url(chaster: &Chaster, token: &str) -> Result<reqwest::Url, StatusCode> {
    if token.is_empty()
        || token.len() > 512
        || matches!(token, "." | "..")
        || token.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let mut url = chaster.configurations_url.clone();
    url.path_segments_mut()
        .map_err(|_| StatusCode::BAD_GATEWAY)?
        .pop_if_empty()
        .push(token);
    Ok(url)
}

struct ConfigContext {
    config: Value,
    session_id: Option<String>,
    can_manage_secret: bool,
    can_manage_punishments: bool,
}

async fn fetch_config(chaster: &Chaster, token: &str) -> Result<ConfigContext, StatusCode> {
    let url = token_url(chaster, token)?;
    let developer = chaster
        .developer_token
        .as_deref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let response = chaster
        .client
        .get(url)
        .bearer_auth(developer)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    match response.status() {
        StatusCode::OK => {
            let value: Value = response.json().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
            let config = value
                .get("config")
                .filter(|v| v.is_object())
                .ok_or_else(|| {
                    eprintln!(
                        "configuration: Chaster response did not contain a configuration object"
                    );
                    StatusCode::BAD_GATEWAY
                })?;
            let slug = chaster
                .extension_slug
                .as_deref()
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            if value["extensionSlug"].as_str() != Some(slug) {
                eprintln!("configuration: extension slug missing or does not match");
                return Err(StatusCode::UNAUTHORIZED);
            }
            if !matches!(value["role"].as_str(), Some("wearer" | "keyholder")) {
                eprintln!("configuration: role missing or unsupported");
                return Err(StatusCode::UNAUTHORIZED);
            }
            let user = value["user"]
                .as_str()
                .filter(|s| crate::lights::safe_id(s))
                .ok_or_else(|| {
                    eprintln!("configuration: user missing or invalid");
                    StatusCode::BAD_GATEWAY
                })?;
            let session_id = match value.get("sessionId") {
                Some(Value::Null) => None,
                Some(Value::String(id)) if crate::lights::safe_id(id) => Some(id.clone()),
                _ => {
                    eprintln!("configuration: session identifier missing or invalid");
                    return Err(StatusCode::BAD_GATEWAY);
                }
            };
            let mut can_manage_secret = false;
            if let Some(id) = &session_id {
                let response = chaster
                    .client
                    .get(crate::lights::session_url(chaster, id, &[])?)
                    .bearer_auth(developer)
                    .send()
                    .await
                    .map_err(|_| StatusCode::BAD_GATEWAY)?;
                if response.status() != StatusCode::OK {
                    eprintln!(
                        "configuration: Chaster session lookup failed ({})",
                        response.status()
                    );
                    return Err(StatusCode::BAD_GATEWAY);
                }
                let response: Value = response.json().await.map_err(|_| StatusCode::BAD_GATEWAY)?;
                let session = &response["session"];
                if session["sessionId"].as_str() != Some(id.as_str())
                    || session["slug"].as_str() != Some(slug)
                    || session.pointer("/lock/status").and_then(Value::as_str) != Some("locked")
                    || !session
                        .pointer("/lock/_id")
                        .and_then(Value::as_str)
                        .is_some_and(crate::lights::safe_id)
                {
                    eprintln!(
                        "configuration: session verification failed (id={}, slug={}, locked={}, lock_id={})",
                        session["sessionId"].as_str() == Some(id.as_str()),
                        session["slug"].as_str() == Some(slug),
                        session.pointer("/lock/status").and_then(Value::as_str) == Some("locked"),
                        session
                            .pointer("/lock/_id")
                            .and_then(Value::as_str)
                            .is_some_and(crate::lights::safe_id)
                    );
                    return Err(StatusCode::FORBIDDEN);
                }
                // A Chaster configuration token alone is not enough to disclose the secret.
                // Match its actor context against the corresponding participant on the lock.
                let actor = match value["role"].as_str() {
                    Some("keyholder") => session.pointer("/lock/keyholder/_id"),
                    Some("wearer") => session.pointer("/lock/user/_id"),
                    _ => None,
                };
                can_manage_secret = actor.and_then(Value::as_str) == Some(user);
            }
            Ok(ConfigContext {
                config: config.clone(),
                session_id,
                can_manage_secret,
                // Both verified participants may request policy changes, subject
                // to Chaster's configuration permissions.
                can_manage_punishments: can_manage_secret,
            })
        }
        StatusCode::BAD_REQUEST
        | StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND => {
            eprintln!("configuration: Chaster rejected the configuration token");
            Err(StatusCode::UNAUTHORIZED)
        }
        status => {
            eprintln!("configuration: Chaster configuration lookup failed ({status})");
            Err(StatusCode::BAD_GATEWAY)
        }
    }
}

pub(crate) async fn load(
    State(chaster): State<Chaster>,
    request: Result<Json<LoadRequest>, JsonRejection>,
) -> Result<Json<Value>, StatusCode> {
    let Json(request) = request.map_err(|e| e.status())?;
    let context = fetch_config(&chaster, &request.configuration_token).await?;
    let config = &context.config;
    let schedule = config.get("bedtime").cloned().unwrap_or(Value::Null);
    if !schedule.is_null() {
        let parsed: Schedule = serde_json::from_value(schedule.clone()).map_err(|_| {
            eprintln!("configuration: stored schedule has an unsupported structure");
            StatusCode::BAD_GATEWAY
        })?;
        if !parsed.valid() {
            eprintln!("configuration: stored schedule has invalid values");
            return Err(StatusCode::BAD_GATEWAY);
        }
    }
    let secret = match (
        context.can_manage_secret,
        context.session_id.as_deref(),
        config.get("homeAssistantSecretEncrypted"),
    ) {
        (false, _, _) | (_, None, _) => None,
        (_, Some(_), None | Some(Value::Null)) => None,
        (true, Some(id), Some(Value::String(value))) => {
            let key = chaster
                .master_key
                .as_ref()
                .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
            // Legacy and inherited ciphertext cannot authenticate for this session.
            crate::crypto::decrypt(key, id, value).filter(|s| valid_secret(s))
        }
        _ => return Err(StatusCode::BAD_GATEWAY),
    };
    let policy = if context.can_manage_punishments
        && context.session_id.is_some()
        && config["punishmentPolicySession"].as_str() == context.session_id.as_deref()
    {
        &config["punishmentPolicy"]
    } else {
        &Value::Null
    };
    Ok(Json(json!({
        "schedule": schedule,
        "secret": secret,
        "canManageSecret": context.can_manage_secret,
        "canManagePunishments": context.can_manage_punishments,
        "punishmentPolicy": policy
    })))
}

pub(crate) async fn save(
    State(chaster): State<Chaster>,
    request: Result<Json<SaveRequest>, JsonRejection>,
) -> Result<StatusCode, StatusCode> {
    let Json(request) = request.map_err(|e| e.status())?;
    if !request.schedule.complete() || request.secret.as_deref().is_some_and(|s| !valid_secret(s)) {
        return Err(StatusCode::BAD_REQUEST);
    }
    let context = fetch_config(&chaster, &request.configuration_token).await?;
    if request.secret.is_some() && !context.can_manage_secret {
        return Err(StatusCode::FORBIDDEN);
    }
    if request.punishment_policy.is_some() && !context.can_manage_punishments {
        return Err(StatusCode::FORBIDDEN);
    }
    let mut config = context.config;
    if let Some(policy) = request.punishment_policy {
        if !policy.valid() {
            return Err(StatusCode::BAD_REQUEST);
        }
        config["punishmentPolicy"] =
            serde_json::to_value(policy).map_err(|_| StatusCode::BAD_REQUEST)?;
        config["punishmentPolicySession"] = json!(context.session_id);
    }
    if context.session_id.is_none() {
        let object = config.as_object_mut().ok_or(StatusCode::BAD_GATEWAY)?;
        object.remove("punishmentPolicy");
        object.remove("punishmentPolicySession");
        config
            .as_object_mut()
            .ok_or(StatusCode::BAD_GATEWAY)?
            .remove("homeAssistantSecretEncrypted");
    }
    config
        .as_object_mut()
        .ok_or(StatusCode::BAD_GATEWAY)?
        .insert(
            "bedtime".into(),
            serde_json::to_value(request.schedule).map_err(|_| StatusCode::BAD_REQUEST)?,
        );
    config
        .as_object_mut()
        .ok_or(StatusCode::BAD_GATEWAY)?
        .remove("homeAssistantSecret");
    if let Some(secret) = request.secret {
        let key = chaster
            .master_key
            .as_ref()
            .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        let encrypted = crate::crypto::encrypt(
            key,
            context.session_id.as_deref().ok_or(StatusCode::FORBIDDEN)?,
            &secret,
        )
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
        config
            .as_object_mut()
            .ok_or(StatusCode::BAD_GATEWAY)?
            .insert(
                "homeAssistantSecretEncrypted".into(),
                Value::String(encrypted),
            );
    }
    let url = token_url(&chaster, &request.configuration_token)?;
    let developer = chaster
        .developer_token
        .as_deref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;
    let response = chaster
        .client
        .put(url)
        .bearer_auth(developer)
        .json(&json!({"config": config}))
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    match response.status() {
        status if status.is_success() => Ok(StatusCode::NO_CONTENT),
        StatusCode::BAD_REQUEST
        | StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND => Err(StatusCode::UNAUTHORIZED),
        _ => Err(StatusCode::BAD_GATEWAY),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_date_and_override_replace_weekly_time() {
        let schedule: Schedule = serde_json::from_value(json!({"timezone":"Europe/Berlin", "weekdays":["21:00","22:00",null,null,null,null,null], "overrides":[{"date":"2026-01-06","time":null},{"date":"2026-01-07","time":"23:30"}]})).unwrap();
        let instant = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().to_utc();
        let resolve = |s| serde_json::to_value(schedule.today(instant(s)).unwrap()).unwrap();
        assert_eq!(resolve("2026-01-05T20:00:00Z")["time"], "21:00");
        assert_eq!(resolve("2026-01-05T23:30:00Z")["date"], "2026-01-06");
        assert!(resolve("2026-01-05T23:30:00Z")["time"].is_null());
        assert_eq!(resolve("2026-01-07T10:00:00Z")["time"], "23:30");
        assert_eq!(
            resolve("2026-01-07T10:00:00Z")["instant"],
            "2026-01-07T22:30:00+00:00"
        );
    }

    #[test]
    fn nighttime_uses_bedtime_date_and_rejects_legacy_and_dst() {
        let schedule: Schedule = serde_json::from_value(json!({"timezone":"Europe/Berlin", "weekdays":["22:00",null,null,null,null,null,null], "wakeups":["07:00",null,null,null,null,null,null], "overrides":[{"date":"2026-01-06","time":null}]})).unwrap();
        let at = |s: &str| chrono::DateTime::parse_from_rfc3339(s).unwrap().to_utc();
        assert_eq!(schedule.nighttime(at("2026-01-05T21:00:00Z")), Ok(true));
        assert_eq!(schedule.nighttime(at("2026-01-06T05:59:00Z")), Ok(true));
        assert_eq!(schedule.nighttime(at("2026-01-06T06:00:00Z")), Ok(false));
        let legacy: Schedule = serde_json::from_value(json!({"timezone":"UTC","weekdays":["22:00",null,null,null,null,null,null],"overrides":[]})).unwrap();
        assert!(legacy.valid());
        assert!(legacy.nighttime(at("2026-01-05T23:00:00Z")).is_err());
        let dst: Schedule = serde_json::from_value(json!({"timezone":"Europe/Berlin","weekdays":[null,null,null,null,null,null,"02:30"],"wakeups":[null,null,null,null,null,null,"07:00"],"overrides":[]})).unwrap();
        for date in ["2026-03-29T12:00:00Z", "2026-10-25T12:00:00Z"] {
            assert!(dst.nighttime(at(date)).is_err());
        }
    }

    fn at(value: &str) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::parse_from_rfc3339(value)
            .unwrap()
            .to_utc()
    }

    fn schedule(overrides: Value) -> Schedule {
        serde_json::from_value(json!({
            "timezone": "Europe/Berlin",
            "weekdays": ["22:00", "22:00", "22:00", "22:00", "22:00", "22:00", null],
            "wakeups": ["07:00", "07:00", "07:00", "07:00", "07:00", "07:00", null],
            "overrides": overrides
        }))
        .unwrap()
    }

    #[test]
    fn custom_overrides_inherit_independently_and_legacy_does_not() {
        let schedule = schedule(json!([
            {"date":"2026-01-05", "mode":"custom", "time":"23:00"},
            {"date":"2026-01-06", "mode":"custom", "wakeup":"06:00"},
            {"date":"2026-01-07", "mode":"custom", "time":"21:00", "wakeup":"08:00"},
            {"date":"2026-01-08", "mode":"custom", "time":null, "wakeup":null},
            {"date":"2026-01-09", "mode":"disabled"},
            {"date":"2026-01-10", "time":"20:00", "wakeup":"05:00"},
            {"date":"2026-01-11", "mode":"custom"}
        ]));
        assert!(schedule.complete());
        for (date, bed, wake) in [
            ("2026-01-05", Some("23:00"), Some("07:00")),
            ("2026-01-06", Some("22:00"), Some("06:00")),
            ("2026-01-07", Some("21:00"), Some("08:00")),
            ("2026-01-08", Some("22:00"), Some("07:00")),
            ("2026-01-09", None, None),
            ("2026-01-10", Some("20:00"), Some("05:00")),
            ("2026-01-11", None, None),
        ] {
            let day = NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap();
            assert_eq!(schedule.resolved(day), (bed, wake), "{date}");
            let today = schedule.today(at(&format!("{date}T12:00:00Z"))).unwrap();
            assert_eq!(today.time.as_deref(), bed, "{date}");
        }
        let serialized = serde_json::to_value(&schedule).unwrap();
        assert_eq!(serialized["overrides"][0]["mode"], "custom");
        assert_eq!(serialized["overrides"][4]["mode"], "disabled");
        assert!(serialized["overrides"][5].get("mode").is_none());
    }

    #[test]
    fn custom_overrides_apply_to_the_local_bedtime_date_across_midnight() {
        let schedule = schedule(json!([
            {"date":"2026-01-05", "mode":"custom", "time":"23:00", "wakeup":"06:30"},
            {"date":"2026-01-06", "mode":"custom", "wakeup":"08:00"},
            {"date":"2026-01-07", "mode":"disabled"}
        ]));
        assert!(schedule.complete());
        for (instant, expected) in [
            ("2026-01-05T21:59:00Z", false),
            ("2026-01-05T22:00:00Z", true),
            ("2026-01-05T23:30:00Z", true),
            ("2026-01-06T05:29:00Z", true),
            ("2026-01-06T05:30:00Z", false),
            ("2026-01-06T21:00:00Z", true),
            ("2026-01-07T06:59:00Z", true),
            ("2026-01-07T07:00:00Z", false),
            ("2026-01-07T21:30:00Z", false),
        ] {
            assert_eq!(schedule.nighttime(at(instant)), Ok(expected), "{instant}");
        }
        let today = schedule.today(at("2026-01-05T23:30:00Z")).unwrap();
        assert_eq!(today.date, "2026-01-06");
        assert_eq!(today.time.as_deref(), Some("22:00"));
        assert_eq!(today.instant.as_deref(), Some("2026-01-06T21:00:00+00:00"));
        let disabled = schedule.today(at("2026-01-06T23:30:00Z")).unwrap();
        assert_eq!(disabled.date, "2026-01-07");
        assert!(disabled.time.is_none());
    }

    #[test]
    fn later_wakeup_is_on_the_next_day_even_when_today_is_disabled() {
        let schedule: Schedule = serde_json::from_value(json!({
            "timezone": "UTC",
            "weekdays": ["20:00", "22:00", null, null, null, null, null],
            "wakeups": ["23:00", "07:00", null, null, null, null, null],
            "overrides": [{"date":"2026-01-06", "mode":"disabled"}]
        }))
        .unwrap();
        assert!(schedule.complete());
        for (instant, expected) in [
            ("2026-01-05T19:59:59Z", false),
            ("2026-01-05T20:00:00Z", true),
            ("2026-01-05T23:00:00Z", true),
            ("2026-01-06T12:00:00Z", true),
            ("2026-01-06T22:00:00Z", true),
            ("2026-01-06T22:59:59Z", true),
            ("2026-01-06T23:00:00Z", false),
            ("2026-01-07T00:00:00Z", false),
        ] {
            assert_eq!(schedule.nighttime(at(instant)), Ok(expected), "{instant}");
        }
    }

    #[test]
    fn overlapping_nights_use_the_union_of_independently_resolved_overrides() {
        let schedule: Schedule = serde_json::from_value(json!({
            "timezone": "UTC",
            "weekdays": ["20:00", "20:00", null, null, null, null, null],
            "wakeups": ["21:00", "21:00", null, null, null, null, null],
            "overrides": [
                {"date":"2026-01-05", "mode":"custom", "time":"19:00"},
                {"date":"2026-01-06", "mode":"custom", "wakeup":"23:00"},
                {"date":"2026-01-07", "mode":"disabled"}
            ]
        }))
        .unwrap();
        assert!(schedule.complete());
        for (instant, expected) in [
            ("2026-01-05T18:59:59Z", false),
            ("2026-01-05T19:00:00Z", true),
            ("2026-01-06T19:59:59Z", true),
            ("2026-01-06T20:00:00Z", true),
            ("2026-01-06T21:00:00Z", true),
            ("2026-01-07T12:00:00Z", true),
            ("2026-01-07T22:59:59Z", true),
            ("2026-01-07T23:00:00Z", false),
            ("2026-01-08T12:00:00Z", false),
        ] {
            assert_eq!(schedule.nighttime(at(instant)), Ok(expected), "{instant}");
        }
    }

    #[test]
    fn equal_clock_times_are_a_full_local_day_and_saveable() {
        let schedule: Schedule = serde_json::from_value(json!({
            "timezone": "UTC",
            "weekdays": ["20:00", null, null, null, null, null, null],
            "wakeups": ["20:00", null, null, null, null, null, null],
            "overrides": []
        }))
        .unwrap();
        assert!(schedule.complete());
        for (instant, expected) in [
            ("2026-01-05T19:59:59Z", false),
            ("2026-01-05T20:00:00Z", true),
            ("2026-01-06T12:00:00Z", true),
            ("2026-01-06T19:59:59Z", true),
            ("2026-01-06T20:00:00Z", false),
        ] {
            assert_eq!(schedule.nighttime(at(instant)), Ok(expected), "{instant}");
        }
    }

    #[test]
    fn next_day_endpoints_follow_dst_offset_changes() {
        let schedule: Schedule = serde_json::from_value(json!({
            "timezone": "Europe/Berlin",
            "weekdays": [null, null, null, null, null, "03:30", null],
            "wakeups": [null, null, null, null, null, "03:30", null],
            "overrides": []
        }))
        .unwrap();
        assert!(schedule.complete());
        // Equal local times span 23 or 25 elapsed hours when the offset changes.
        for (instant, expected) in [
            ("2026-03-28T02:29:59Z", false),
            ("2026-03-28T02:30:00Z", true),
            ("2026-03-29T01:29:59Z", true),
            ("2026-03-29T01:30:00Z", false),
            ("2026-10-24T01:29:59Z", false),
            ("2026-10-24T01:30:00Z", true),
            ("2026-10-25T02:29:59Z", true),
            ("2026-10-25T02:30:00Z", false),
        ] {
            assert_eq!(schedule.nighttime(at(instant)), Ok(expected), "{instant}");
        }
    }

    #[test]
    fn ambiguous_or_missing_endpoints_fail_closed_even_if_another_night_covers_now() {
        let bad_start: Schedule = serde_json::from_value(json!({
            "timezone": "Europe/Berlin",
            "weekdays": [null, null, null, null, null, "22:00", "02:30"],
            "wakeups": [null, null, null, null, null, "07:00", "07:00"],
            "overrides": []
        }))
        .unwrap();
        let bad_end: Schedule = serde_json::from_value(json!({
            "timezone": "Europe/Berlin",
            "weekdays": [null, null, null, null, null, "22:00", "00:00"],
            "wakeups": [null, null, null, null, null, "02:30", "07:00"],
            "overrides": []
        }))
        .unwrap();
        assert!(bad_start.complete());
        assert!(bad_end.complete());
        for instant in ["2026-03-29T00:30:00Z", "2026-10-25T00:30:00Z"] {
            assert_eq!(bad_start.nighttime(at(instant)), Err(()), "{instant}");
        }
        for instant in ["2026-03-29T02:00:00Z", "2026-10-25T03:00:00Z"] {
            assert_eq!(bad_end.nighttime(at(instant)), Err(()), "{instant}");
        }
    }

    #[test]
    fn previous_weekday_is_used_across_the_week_boundary() {
        let schedule: Schedule = serde_json::from_value(json!({
            "timezone": "UTC",
            "weekdays": [null, null, null, null, null, null, "22:00"],
            "wakeups": [null, null, null, null, null, null, "07:00"],
            "overrides": []
        }))
        .unwrap();
        for (instant, expected) in [
            ("2026-01-11T21:59:59Z", false),
            ("2026-01-11T22:00:00Z", true),
            ("2026-01-12T06:59:59Z", true),
            ("2026-01-12T07:00:00Z", false),
        ] {
            assert_eq!(schedule.nighttime(at(instant)), Ok(expected), "{instant}");
        }
    }

    #[test]
    fn validation_checks_the_resolved_pair_and_legacy_migration() {
        for (entry, valid, complete) in [
            (
                json!({"date":"2026-01-11", "mode":"custom", "time":"22:00"}),
                true,
                false,
            ),
            (
                json!({"date":"2026-01-11", "mode":"custom", "wakeup":"07:00"}),
                true,
                false,
            ),
            (json!({"date":"2026-01-11", "mode":"custom"}), true, true),
            (
                json!({"date":"2026-01-11", "mode":"custom", "time":"22:00", "wakeup":"07:00"}),
                true,
                true,
            ),
            (
                json!({"date":"2026-01-05", "mode":"custom", "time":"07:00"}),
                true,
                true,
            ),
            (
                json!({"date":"2026-01-05", "mode":"custom", "wakeup":"22:00"}),
                true,
                true,
            ),
            (
                json!({"date":"2026-01-05", "mode":"custom", "time":"20:00", "wakeup":"20:00"}),
                true,
                true,
            ),
            (
                json!({"date":"2026-01-05", "mode":"disabled", "time":"22:00"}),
                false,
                false,
            ),
            (
                json!({"date":"2026-01-05", "mode":"disabled", "wakeup":"07:00"}),
                false,
                false,
            ),
            (
                json!({"date":"2026-01-05", "mode":"disabled", "time":null, "wakeup":null}),
                true,
                true,
            ),
            (json!({"date":"2026-01-05", "time":"23:00"}), true, false),
            (json!({"date":"2026-01-05", "wakeup":"06:00"}), true, false),
            (json!({"date":"2026-01-05", "time":null}), true, true),
        ] {
            let schedule = schedule(json!([entry]));
            assert_eq!(schedule.valid(), valid);
            assert_eq!(schedule.complete(), complete);
            if !complete {
                assert!(schedule.nighttime(at("2026-01-05T23:00:00Z")).is_err());
            }
        }
        let duplicate = schedule(json!([
            {"date":"2026-01-05", "mode":"custom"},
            {"date":"2026-01-05", "mode":"disabled"}
        ]));
        assert!(!duplicate.valid());
        let mut unknown = serde_json::to_value(schedule(json!([]))).unwrap();
        unknown["overrides"] = json!([{"date":"2026-01-05", "mode":"other"}]);
        assert!(serde_json::from_value::<Schedule>(unknown).is_err());

        let mut legacy = json!({"timezone":"UTC", "weekdays":["22:00",null,null,null,null,null,null],
            "overrides":[{"date":"2026-01-05", "time":"23:00"}]});
        let old: Schedule = serde_json::from_value(legacy.clone()).unwrap();
        assert!(old.valid());
        assert!(!old.complete());
        assert_eq!(
            old.today(at("2026-01-05T12:00:00Z"))
                .unwrap()
                .time
                .as_deref(),
            Some("23:00")
        );
        legacy["wakeups"] = json!(["07:00", null, null, null, null, null, null]);
        let partial: Schedule = serde_json::from_value(legacy.clone()).unwrap();
        assert!(!partial.complete());
        legacy["overrides"][0]["mode"] = json!("custom");
        let migrated: Schedule = serde_json::from_value(legacy).unwrap();
        assert!(migrated.complete());
        assert_eq!(migrated.nighttime(at("2026-01-06T06:59:00Z")), Ok(true));
    }

    #[test]
    fn daylight_saving_gaps_and_folds_are_not_converted() {
        let schedule: Schedule = serde_json::from_value(json!({"timezone":"Europe/Berlin", "weekdays":[null,null,null,null,null,null,"02:30"], "overrides":[]})).unwrap();
        for date in ["2026-03-29T12:00:00Z", "2026-10-25T12:00:00Z"] {
            let now = chrono::DateTime::parse_from_rfc3339(date).unwrap().to_utc();
            let today = schedule.today(now).unwrap();
            assert_eq!(today.time.as_deref(), Some("02:30"));
            assert!(today.instant.is_none());
        }
    }
}
