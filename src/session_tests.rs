use super::{Chaster, SessionUpstream, app, chaster_client};
use axum::{
    Router,
    body::{Body, to_bytes},
    extract::Path,
    http::{Request, StatusCode, header},
    routing::get,
};
use chrono::{TimeZone, Utc};
use serde_json::{Value, json};
use tower::ServiceExt;

fn view(role: &str, schedule: Value) -> Value {
    let upstream: SessionUpstream = serde_json::from_value(json!({
        "role": role,
        "user": "private user",
        "session": {
            "lock": {"endDate": "private lock date"},
            "config": {
                "bedtime": schedule,
                "homeAssistantSecretEncrypted": "private ciphertext",
                "other": "private upstream config"
            }
        }
    }))
    .unwrap();
    let now = Utc.with_ymd_and_hms(2026, 12, 30, 23, 0, 0).unwrap();
    serde_json::to_value(upstream.into_view(now)).unwrap()
}

#[test]
fn both_roles_receive_only_the_validated_schedule_and_legacy_today() {
    let schedule = json!({
        "timezone": "Pacific/Auckland",
        "weekdays": [null, null, null, "22:00", null, null, null],
        "wakeups": [null, null, null, "07:00", null, null, null],
        "overrides": [{"date": "2026-12-31", "mode": "custom", "time": "23:30"}]
    });
    for role in ["wearer", "keyholder"] {
        assert_eq!(
            view(role, schedule.clone()),
            json!({
                "role": role,
                "schedule": schedule,
                "today": {
                    "date": "2026-12-31", "timezone": "Pacific/Auckland",
                    "time": "23:30", "instant": "2026-12-31T10:30:00+00:00"
                }
            })
        );
    }
}

#[test]
fn legacy_schedules_remain_visible_but_invalid_schedules_do_not() {
    let mut schedule = json!({
        "timezone": "UTC",
        "weekdays": [null, null, "22:00", null, null, null, null],
        "overrides": []
    });
    assert_eq!(view("wearer", schedule.clone())["schedule"], schedule);
    schedule["timezone"] = json!("private unknown timezone");
    assert_eq!(view("wearer", schedule), json!({"role": "wearer"}));
}

#[tokio::test]
async fn verified_session_endpoint_exposes_no_private_config() {
    let upstream = Router::new().route("/auth/{token}", get(|Path(token): Path<String>| async move {
        if token == "invalid" { return (StatusCode::UNAUTHORIZED, axum::Json(json!({}))); }
        (StatusCode::OK, axum::Json(json!({
            "role": token,
            "session": {
                "lock": {"id": "private-lock"},
                "config": {
                    "bedtime": {"timezone": "UTC", "weekdays": [null,null,null,null,null,null,null], "wakeups": [null,null,null,null,null,null,null], "overrides": []},
                    "secret": "private-secret"
                }
            }
        })))
    }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
        reqwest::Url::parse(&format!("http://{}/auth/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let router = app(Chaster {
        client: chaster_client().unwrap(),
        sessions_url: url.clone(),
        configurations_url: url.clone(),
        extension_sessions_url: url,
        developer_token: Some("developer".into()),
        extension_slug: None,
        master_key: None,
        light_states: Default::default(),
    });
    for token in ["wearer", "keyholder", "invalid"] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/session")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"mainToken": token}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        if token == "invalid" {
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
            continue;
        }
        assert_eq!(response.status(), StatusCode::OK);
        let result: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(result["role"], token);
        assert_eq!(result["schedule"]["timezone"], "UTC");
        assert!(result.get("today").is_some());
        assert!(!result.to_string().contains("private"));
        assert!(result.get("session").is_none());
    }
    server.abort();
}

#[tokio::test]
async fn verified_session_exposes_home_assistant_only_to_matching_participant() {
    let key = [7; 32];
    let secret = "a".repeat(64);
    let ciphertext = crate::crypto::encrypt(&key, "sess_1", &secret).unwrap();
    let upstream = Router::new().route(
        "/auth/{token}",
        get(move |Path(token): Path<String>| {
            let ciphertext = ciphertext.clone();
            async move {
                let (role, user_id, slug, ct) = match token.as_str() {
                    "wearer" => ("wearer", "w1", "bedtime", Some(ciphertext)),
                    "keyholder" => ("keyholder", "k1", "bedtime", Some(ciphertext)),
                    "no-secret" => ("wearer", "w1", "bedtime", None),
                    "wrong-user" => ("wearer", "intruder", "bedtime", Some(ciphertext)),
                    _ => ("wearer", "w1", "other-ext", Some(ciphertext)),
                };
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "role": role,
                        "userId": user_id,
                        "session": {
                            "sessionId": "sess_1",
                            "slug": slug,
                            "lock": {
                                "_id": "lock_1",
                                "user": {"_id": "w1"},
                                "keyholder": {"_id": "k1"}
                            },
                            "config": {
                                "homeAssistantSecretEncrypted": ct
                            }
                        }
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
        reqwest::Url::parse(&format!("http://{}/auth/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let router = app(Chaster {
        client: chaster_client().unwrap(),
        sessions_url: url.clone(),
        configurations_url: url.clone(),
        extension_sessions_url: url,
        developer_token: Some("developer".into()),
        extension_slug: Some("bedtime".into()),
        master_key: Some(key),
        light_states: Default::default(),
    });
    for (token, expected) in [
        ("wearer", json!({"lockId": "lock_1", "secret": secret})),
        ("keyholder", json!({"lockId": "lock_1", "secret": secret})),
        ("no-secret", json!({"lockId": "lock_1"})),
        ("wrong-user", Value::Null),
        ("wrong-slug", Value::Null),
    ] {
        let response = router
            .clone()
            .oneshot(
                Request::post("/api/session")
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(json!({"mainToken": token}).to_string()))
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::OK);
        let result: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(result["homeAssistant"], expected, "{token}");
        assert!(!result.to_string().contains("homeAssistantSecretEncrypted"));
    }
    server.abort();
}

#[tokio::test]
async fn verified_session_reports_recent_light_state_change_and_hides_expired_or_other_locks() {
    let key = [7; 32];
    let secret = "a".repeat(64);
    let ciphertext = crate::crypto::encrypt(&key, "sess_1", &secret).unwrap();
    let upstream = Router::new().route(
        "/auth/{token}",
        get(move || {
            let ciphertext = ciphertext.clone();
            async move {
                (
                    StatusCode::OK,
                    axum::Json(json!({
                        "role": "wearer",
                        "userId": "w1",
                        "session": {
                            "sessionId": "sess_1",
                            "slug": "bedtime",
                            "lock": {"_id": "lock_1", "user": {"_id": "w1"}, "keyholder": Value::Null},
                            "config": {"homeAssistantSecretEncrypted": ciphertext}
                        }
                    })),
                )
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url =
        reqwest::Url::parse(&format!("http://{}/auth/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async move { axum::serve(listener, upstream).await.unwrap() });
    let chaster = Chaster {
        client: chaster_client().unwrap(),
        sessions_url: url.clone(),
        configurations_url: url.clone(),
        extension_sessions_url: url,
        developer_token: Some("developer".into()),
        extension_slug: Some("bedtime".into()),
        master_key: Some(key),
        light_states: Default::default(),
    };
    let changed_at = Utc.with_ymd_and_hms(2026, 12, 10, 1, 15, 0).unwrap();
    {
        let mut states = chaster.light_states.lock().await;
        states.record_test_observation(
            "lock_other",
            "sess_other",
            "light.a",
            crate::crypto::plain_fingerprint(&secret),
            changed_at,
        );
        states.record_test_observation(
            "lock_1",
            "sess_1",
            "light.a",
            crate::crypto::plain_fingerprint(&secret),
            changed_at,
        );
    }
    let router = app(chaster.clone());
    let response = router
        .clone()
        .oneshot(
            Request::post("/api/session")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"mainToken": "wearer"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(
        result["homeAssistant"]["lastLightChangeAt"],
        "2026-12-10T01:15:00+00:00"
    );

    chaster.light_states.lock().await.expire();
    let response = router
        .oneshot(
            Request::post("/api/session")
                .header(header::CONTENT_TYPE, "application/json")
                .body(Body::from(json!({"mainToken": "wearer"}).to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let result: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert!(result["homeAssistant"].get("lastLightChangeAt").is_none());
    server.abort();
}
