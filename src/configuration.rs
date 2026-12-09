use crate::Chaster;
use axum::{
    Json,
    extract::{State, rejection::JsonRejection},
    http::StatusCode,
};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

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
}

impl Schedule {
    pub(crate) fn today(&self, now: chrono::DateTime<chrono::Utc>) -> Option<Today> {
        use chrono::Datelike;
        if !self.valid() {
            return None;
        }
        let tz: chrono_tz::Tz = self.timezone.parse().ok()?;
        let date = now.with_timezone(&tz).date_naive();
        let date_string = date.format("%Y-%m-%d").to_string();
        let time = self
            .overrides
            .iter()
            .find(|entry| entry.date == date_string)
            .map(|entry| entry.time.clone())
            .unwrap_or_else(|| {
                self.weekdays[date.weekday().num_days_from_monday() as usize].clone()
            });
        use chrono::TimeZone;
        let instant = time.as_deref().and_then(|value| {
            let time = chrono::NaiveTime::parse_from_str(value, "%H:%M").ok()?;
            tz.from_local_datetime(&date.and_time(time))
                .single()
                .map(|datetime| datetime.with_timezone(&chrono::Utc).to_rfc3339())
        });
        Some(Today {
            date: date_string,
            timezone: self.timezone.clone(),
            time,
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
                    .all(|(bed, wake)| pair_valid(bed, wake))
                    && self
                        .overrides
                        .iter()
                        .all(|entry| pair_valid(&entry.time, &entry.wakeup))
            })
    }

    pub(crate) fn nighttime(&self, now: chrono::DateTime<chrono::Utc>) -> Result<bool, ()> {
        use chrono::{Datelike, TimeZone};
        if !self.complete() {
            return Err(());
        }
        let tz: chrono_tz::Tz = self.timezone.parse().map_err(|_| ())?;
        let date = now.with_timezone(&tz).date_naive();
        let yesterday = date.pred_opt().ok_or(())?;
        let mut intervals = Vec::new();
        for day in [yesterday, date] {
            let day_string = day.format("%Y-%m-%d").to_string();
            let index = day.weekday().num_days_from_monday() as usize;
            let (bed, wake) = self
                .overrides
                .iter()
                .find(|entry| entry.date == day_string)
                .map(|entry| (&entry.time, &entry.wakeup))
                .unwrap_or((
                    &self.weekdays[index],
                    &self.wakeups.as_ref().ok_or(())?[index],
                ));
            if let (Some(bed), Some(wake)) = (bed, wake) {
                let bed = chrono::NaiveTime::parse_from_str(bed, "%H:%M").map_err(|_| ())?;
                let wake = chrono::NaiveTime::parse_from_str(wake, "%H:%M").map_err(|_| ())?;
                let end_day = if wake < bed {
                    day.succ_opt().ok_or(())?
                } else {
                    day
                };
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
                intervals.push((start, end));
            }
        }
        if intervals.len() == 2 && intervals[0].1 > intervals[1].0 {
            return Err(());
        }
        Ok(intervals
            .iter()
            .any(|(start, end)| *start <= now && now < *end))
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
                    && NaiveDate::parse_from_str(&entry.date, "%Y-%m-%d").is_ok()
                    && entry.time.as_deref().is_none_or(valid_time)
                    && entry.wakeup.as_deref().is_none_or(valid_time)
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

fn pair_valid(bed: &Option<String>, wake: &Option<String>) -> bool {
    match (bed, wake) {
        (None, None) => true,
        (Some(bed), Some(wake)) => bed != wake,
        _ => false,
    }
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
    Ok(Json(
        json!({ "schedule": schedule, "secret": secret, "canManageSecret": context.can_manage_secret }),
    ))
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
    let mut config = context.config;
    if context.session_id.is_none() {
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
