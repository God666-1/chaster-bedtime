use super::*;
use axum::{
    body::{Body, to_bytes},
    http::{HeaderMap, Request},
    response::Response,
};
use tower::ServiceExt;

async fn lookup(app: Router, body: &'static str) -> Response {
    app.oneshot(
        Request::post("/api/session")
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap(),
    )
    .await
    .unwrap()
}

fn state(sessions_url: Url, developer_token: Option<String>) -> Chaster {
    Chaster {
        client: chaster_client().unwrap(),
        configurations_url: sessions_url.clone(),
        extension_sessions_url: sessions_url.clone(),
        extension_slug: Some("bedtime".into()),
        master_key: Some([7; 32]),
        light_states: Default::default(),
        sessions_url,
        developer_token,
    }
}

#[tokio::test]
async fn preview_works_without_credentials() {
    let app = app(state(
        Url::parse("https://api.chaster.app/api/extensions/auth/sessions/").unwrap(),
        None,
    ));
    let page = app
        .clone()
        .oneshot(Request::get("/").body(Body::empty()).unwrap())
        .await
        .unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors https://chaster.app")
    );
    let response = lookup(app, r#"{"mainToken":"test"}"#).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.headers()[header::X_CONTENT_TYPE_OPTIONS],
        "nosniff"
    );
}

#[tokio::test]
async fn session_lookup_authenticates_and_returns_only_role() {
    let path = "/api/extensions/auth/sessions";
    let mock = Router::new().route(
        &format!("{path}/{{token}}"),
        get(
            |axum::extract::Path(token): axum::extract::Path<String>, headers: HeaderMap| async move {
                if headers[header::AUTHORIZATION] != "Bearer developer-test-token" {
                    return (StatusCode::FORBIDDEN, "wrong developer token");
                }
                match token.as_str() {
                    "token/with?#chars" => (
                        StatusCode::OK,
                        r#"{"role":"wearer","session":{"lock":{"endDate":"private"}}}"#,
                    ),
                    "holder" => (StatusCode::OK, r#"{"role":"keyholder","session":{"lock":{"_id":"private"}}}"#),
                    "expired" => (StatusCode::NOT_FOUND, "upstream-only details"),
                    _ => (StatusCode::INTERNAL_SERVER_ERROR, "upstream-only details"),
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!("http://{}{path}/", listener.local_addr().unwrap())).unwrap();
    let server = tokio::spawn(async { axum::serve(listener, mock).await.unwrap() });
    let app = app(state(url, Some("developer-test-token".into())));

    let verified = lookup(app.clone(), r#"{"mainToken":"token/with?#chars"}"#).await;
    assert_eq!(verified.status(), StatusCode::OK);
    assert_eq!(verified.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        to_bytes(verified.into_body(), 1024).await.unwrap(),
        r#"{"role":"wearer"}"#
    );

    let holder = lookup(app.clone(), r#"{"mainToken":"holder"}"#).await;
    assert_eq!(holder.status(), StatusCode::OK);
    assert_eq!(
        to_bytes(holder.into_body(), 1024).await.unwrap(),
        r#"{"role":"keyholder"}"#
    );

    let expired = lookup(app.clone(), r#"{"mainToken":"expired"}"#).await;
    assert_eq!(expired.status(), StatusCode::UNAUTHORIZED);
    assert!(
        to_bytes(expired.into_body(), 1024)
            .await
            .unwrap()
            .is_empty()
    );

    let invalid = lookup(app.clone(), r#"{"mainToken":".."}"#).await;
    assert_eq!(invalid.status(), StatusCode::BAD_REQUEST);

    let unavailable = lookup(app, r#"{"mainToken":"other"}"#).await;
    assert_eq!(unavailable.status(), StatusCode::BAD_GATEWAY);
    server.abort();
}

#[tokio::test]
async fn configuration_roundtrip_uses_wrapped_body_and_hides_context() {
    use std::sync::{Arc, Mutex};
    let saved = Arc::new(Mutex::new(None::<serde_json::Value>));
    let capture = saved.clone();
    let mock = Router::new().route(
        "/config/{token}",
        get(|headers: HeaderMap| async move {
            assert_eq!(
                headers[header::AUTHORIZATION],
                "Bearer developer-test-token"
            );
            Json(serde_json::json!({"config":{"other":42},"user":"private","sessionId":null,"role":"wearer","extensionSlug":"bedtime"}))
        })
        .put(
            move |headers: HeaderMap, Json(body): Json<serde_json::Value>| {
                let capture = capture.clone();
                async move {
                    assert_eq!(
                        headers[header::AUTHORIZATION],
                        "Bearer developer-test-token"
                    );
                    *capture.lock().unwrap() = Some(body);
                    StatusCode::OK
                }
            },
        ),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://{}/config/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = tokio::spawn(async { axum::serve(listener, mock).await.unwrap() });
    let app = app(state(url, Some("developer-test-token".into())));
    let request = |path: &str, body: String| {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body))
            .unwrap()
    };
    let response = app
        .clone()
        .oneshot(request(
            "/api/configuration/load",
            r#"{"configurationToken":"abc"}"#.into(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        to_bytes(response.into_body(), 1024).await.unwrap(),
        r#"{"canManageDryRun":false,"canManageSecret":false,"punishmentDryRun":null,"schedule":null,"secret":null}"#
    );
    let schedule = serde_json::json!({"timezone":"Europe/Berlin","weekdays":["22:00",null,null,null,null,null,null],"wakeups":["07:00",null,null,null,null,null,null],"overrides":[{"date":"2026-12-09","time":null},{"date":"2026-12-10","time":"23:15","wakeup":"07:00"}]});
    let body = serde_json::json!({"configurationToken":"abc","schedule":schedule});
    let response = app
        .clone()
        .oneshot(request("/api/configuration/save", body.to_string()))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        *saved.lock().unwrap(),
        Some(serde_json::json!({"config":{"other":42,"bedtime":schedule}}))
    );
    for invalid in [
        serde_json::json!({"timezone":"invalid","weekdays":[null,null,null,null,null,null,null],"overrides":[]}),
        serde_json::json!({"timezone":"UTC","weekdays":["24:00",null,null,null,null,null,null],"overrides":[]}),
        serde_json::json!({"timezone":"UTC","weekdays":[null,null,null,null,null,null,null],"overrides":[{"date":"2026-02-30","time":null}]}),
        serde_json::json!({"timezone":"UTC","weekdays":[null,null,null,null,null,null,null],"overrides":[{"date":"2026-01-01","time":null},{"date":"2026-01-01","time":"22:00"}]}),
    ] {
        let response = app
            .clone()
            .oneshot(request(
                "/api/configuration/save",
                serde_json::json!({"configurationToken":"abc","schedule":invalid}).to_string(),
            ))
            .await
            .unwrap();
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    }
    let response = app
        .oneshot(request(
            "/api/configuration/load",
            r#"{"configurationToken":".."}"#.into(),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    server.abort();
}

#[tokio::test]
async fn override_modes_save_and_legacy_migration_roundtrip() {
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    let legacy = json!({"timezone":"UTC", "weekdays":["22:00",null,null,null,null,null,null],
        "overrides":[{"date":"2026-01-05", "time":"23:00"}]});
    let stored = Arc::new(Mutex::new(json!({"bedtime":legacy})));
    let get_config = stored.clone();
    let put_config = stored.clone();
    let mock = Router::new().route(
        "/config/{token}",
        get(move || {
            let get_config = get_config.clone();
            async move {
                Json(
                    json!({"config":get_config.lock().unwrap().clone(), "user":"private",
                    "sessionId":null, "role":"wearer", "extensionSlug":"bedtime"}),
                )
            }
        })
        .put(move |Json(body): Json<Value>| {
            let put_config = put_config.clone();
            async move {
                *put_config.lock().unwrap() = body["config"].clone();
                StatusCode::OK
            }
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = Url::parse(&format!(
        "http://{}/config/",
        listener.local_addr().unwrap()
    ))
    .unwrap();
    let server = tokio::spawn(async { axum::serve(listener, mock).await.unwrap() });
    let app = app(state(url, Some("developer-test-token".into())));
    let request = |path: &str, body: Value| {
        Request::post(path)
            .header(header::CONTENT_TYPE, "application/json")
            .body(Body::from(body.to_string()))
            .unwrap()
    };
    let load = || {
        request(
            "/api/configuration/load",
            json!({"configurationToken":"abc"}),
        )
    };
    let save = |schedule: Value| {
        request(
            "/api/configuration/save",
            json!({"configurationToken":"abc", "schedule":schedule}),
        )
    };

    let response = app.clone().oneshot(load()).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let loaded: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(loaded["schedule"], legacy);
    assert_eq!(
        app.clone()
            .oneshot(save(legacy.clone()))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );

    let mut partial = legacy.clone();
    partial["wakeups"] = json!(["07:00", null, null, null, null, null, null]);
    assert_eq!(
        app.clone()
            .oneshot(save(partial.clone()))
            .await
            .unwrap()
            .status(),
        StatusCode::BAD_REQUEST
    );
    let mut migrated = partial;
    migrated["overrides"][0]["mode"] = json!("custom");
    assert_eq!(
        app.clone()
            .oneshot(save(migrated.clone()))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored.lock().unwrap()["bedtime"], migrated);
    let response = app.clone().oneshot(load()).await.unwrap();
    let loaded: Value =
        serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
    assert_eq!(loaded["schedule"], migrated);

    // Equal bedtime and wake-up clocks represent a valid next-day interval.
    let mut equal_times = migrated.clone();
    equal_times["weekdays"][0] = json!("07:00");
    equal_times["overrides"][0]["time"] = json!("07:00");
    assert_eq!(
        app.clone()
            .oneshot(save(equal_times.clone()))
            .await
            .unwrap()
            .status(),
        StatusCode::NO_CONTENT
    );
    assert_eq!(stored.lock().unwrap()["bedtime"], equal_times);

    for entry in [
        json!({"date":"2026-01-11", "mode":"custom", "time":"23:00"}),
        json!({"date":"2026-01-11", "mode":"custom", "wakeup":"07:00"}),
        json!({"date":"2026-01-05", "mode":"disabled", "time":"23:00"}),
        json!({"date":"2026-01-05", "mode":"disabled", "wakeup":"07:00"}),
        json!({"date":"2026-01-05", "time":"23:00"}),
        json!({"date":"2026-01-05", "wakeup":"07:00"}),
    ] {
        let mut invalid = migrated.clone();
        invalid["overrides"] = json!([entry]);
        assert_eq!(
            app.clone().oneshot(save(invalid)).await.unwrap().status(),
            StatusCode::BAD_REQUEST
        );
    }
    let mut duplicate = migrated.clone();
    duplicate["overrides"] =
        json!([{"date":"2026-01-05", "mode":"custom"}, {"date":"2026-01-05", "mode":"disabled"}]);
    assert_eq!(
        app.clone().oneshot(save(duplicate)).await.unwrap().status(),
        StatusCode::BAD_REQUEST
    );
    let mut bad_mode = migrated;
    bad_mode["overrides"] = json!([{"date":"2026-01-05", "mode":"unknown"}]);
    assert!(
        app.oneshot(save(bad_mode))
            .await
            .unwrap()
            .status()
            .is_client_error()
    );
    server.abort();
}

// Partial fixtures cover fields used by the prototype. Endpoint shapes were checked against
// https://api.chaster.app/api-json; they are not full OpenAPI schema validation.
mod home_assistant {
    use super::*;
    use axum::extract::{Path, State};
    use chrono::{Duration, Utc};
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};

    const SECRET: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const OTHER_SECRET: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    fn schedule(night: bool) -> Value {
        let now = Utc::now();
        let start = now - Duration::hours(1);
        // Equal clock times form a full day, with now safely inside it.
        let time = start.format("%H:%M").to_string();
        let overrides = if night {
            vec![json!({"date":start.format("%Y-%m-%d").to_string(), "time":time, "wakeup":time})]
        } else {
            vec![]
        };
        json!({"timezone":"UTC","weekdays":[null,null,null,null,null,null,null],"wakeups":[null,null,null,null,null,null,null],"overrides":overrides})
    }

    #[derive(Clone)]
    struct Mock(Arc<Mutex<Data>>);
    struct Data {
        configs: std::collections::HashMap<String, Value>,
        searches: Vec<Value>,
        gets: Vec<String>,
        logs: Vec<(String, Value)>,
        log_status: StatusCode,
        pages: Option<Vec<Value>>,
    }
    impl Mock {
        fn new() -> Self {
            let config = |id| json!({"bedtime":schedule(true), "homeAssistantSecretEncrypted":crypto::encrypt(&[7; 32], id, SECRET).unwrap(), "other":42});
            Self(Arc::new(Mutex::new(Data {
                configs: [("one".into(), config("one")), ("two".into(), config("two"))].into(),
                searches: vec![],
                gets: vec![],
                logs: vec![],
                log_status: StatusCode::CREATED,
                pages: None,
            })))
        }
    }
    fn auth(headers: &HeaderMap) {
        assert_eq!(
            headers.get(header::AUTHORIZATION).unwrap(),
            "Bearer developer-test-token"
        );
    }
    async fn search(
        State(mock): State<Mock>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> Json<Value> {
        auth(&headers);
        assert_eq!(body["extensionSlug"], "bedtime");
        assert_eq!(body["status"], "locked");
        assert_eq!(body["limit"], 100);
        let mut data = mock.0.lock().unwrap();
        data.searches.push(body.clone());
        if let Some(pages) = &data.pages {
            let index = if body.get("paginationLastId").is_some() {
                1
            } else {
                0
            };
            return Json(pages[index.min(pages.len() - 1)].clone());
        }
        Json(
            json!({"results":[{"sessionId":"one","lock":{"_id":"one"}},{"sessionId":"two","lock":{"_id":"two"}}],"hasMore":false}),
        )
    }
    async fn session(
        State(mock): State<Mock>,
        Path(id): Path<String>,
        headers: HeaderMap,
    ) -> Json<Value> {
        auth(&headers);
        let mut data = mock.0.lock().unwrap();
        data.gets.push(id.clone());
        Json(
            json!({"session":{"sessionId":id,"slug":"bedtime","lock":{"_id":id,"status":"locked","keyholder":{"_id":"holder"}},"config":data.configs[&id]}}),
        )
    }
    async fn log(
        State(mock): State<Mock>,
        Path(id): Path<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> StatusCode {
        auth(&headers);
        if body["title"] != "Bedtime punishment dry run" {
            assert_eq!(
                body,
                json!({"title":"bedtime violated","description":"Light turned on during nighttime.","role":"extension"})
            );
        }
        let mut data = mock.0.lock().unwrap();
        data.logs.push((id, body));
        data.log_status
    }
    async fn config_get(State(mock): State<Mock>, headers: HeaderMap) -> Json<Value> {
        auth(&headers);
        Json(
            json!({"config":mock.0.lock().unwrap().configs["one"],"user":"holder","role":"keyholder","extensionSlug":"bedtime","sessionId":"one"}),
        )
    }
    async fn config_put(
        State(mock): State<Mock>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> StatusCode {
        auth(&headers);
        assert_eq!(body.as_object().unwrap().len(), 1);
        mock.0
            .lock()
            .unwrap()
            .configs
            .insert("one".into(), body["config"].clone());
        StatusCode::OK
    }
    async fn setup() -> (Router, Mock, tokio::task::JoinHandle<()>) {
        let (chaster, mock, server) = setup_chaster().await;
        (app(chaster), mock, server)
    }
    async fn setup_chaster() -> (Chaster, Mock, tokio::task::JoinHandle<()>) {
        let mock = Mock::new();
        let router = Router::new()
            .route("/sessions/search", post(search))
            .route("/sessions/{id}", get(session))
            .route("/sessions/{id}/logs/custom", post(log))
            .route("/config/{token}", get(config_get).put(config_put))
            .with_state(mock.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let mut chaster = state(
            Url::parse(&format!("{base}/config/")).unwrap(),
            Some("developer-test-token".into()),
        );
        chaster.extension_sessions_url = Url::parse(&format!("{base}/sessions/")).unwrap();
        (chaster, mock, server)
    }
    async fn post_json(app: &Router, path: &str, body: Value) -> Response {
        app.clone()
            .oneshot(
                Request::post(path)
                    .header(header::CONTENT_TYPE, "application/json")
                    .body(Body::from(body.to_string()))
                    .unwrap(),
            )
            .await
            .unwrap()
    }
    async fn event(
        app: &Router,
        lock: &str,
        entity: &str,
        state: &str,
        secret: &str,
    ) -> StatusCode {
        post_json(
            app,
            "/api/lights",
            json!({"lock_id":lock,"entity_id":entity,"new_state":state,"secret":secret}),
        )
        .await
        .status()
    }

    #[test]
    fn authenticated_encryption_rejects_corruption_and_wrong_keys() {
        let first = crypto::encrypt(&[7; 32], "one", SECRET).unwrap();
        let second = crypto::encrypt(&[7; 32], "one", SECRET).unwrap();
        assert_ne!(first, second);
        assert!(!first.contains(SECRET));
        assert_eq!(
            crypto::decrypt(&[7; 32], "one", &first).as_deref(),
            Some(SECRET)
        );
        assert!(crypto::decrypt(&[8; 32], "one", &first).is_none());
        assert!(crypto::decrypt(&[7; 32], "two", &first).is_none());
        let mut tampered = first.into_bytes();
        let last = tampered.len() - 1;
        tampered[last] = if tampered[last] == b'0' { b'1' } else { b'0' };
        assert!(
            crypto::decrypt(&[7; 32], "one", std::str::from_utf8(&tampered).unwrap()).is_none()
        );
        assert!(crypto::decrypt(&[7; 32], "one", "v2:00:00").is_none());
        assert!(crypto::parse_key(&"ab".repeat(32)).is_some());
        assert!(crypto::parse_key(&"AB".repeat(32)).is_none());
    }

    #[tokio::test]
    async fn secret_configuration_save_load_and_public_view() {
        let (app, mock, server) = setup().await;
        let response = post_json(
            &app,
            "/api/configuration/save",
            json!({"configurationToken":"token", "schedule":schedule(true), "secret":OTHER_SECRET}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let saved = mock.0.lock().unwrap().configs["one"].clone();
        let encrypted = saved["homeAssistantSecretEncrypted"].as_str().unwrap();
        assert!(!saved.to_string().contains(OTHER_SECRET));
        assert_eq!(
            crypto::decrypt(&[7; 32], "one", encrypted).as_deref(),
            Some(OTHER_SECRET)
        );
        assert_eq!(saved["other"], 42);
        let response = post_json(
            &app,
            "/api/configuration/load",
            json!({"configurationToken":"token"}),
        )
        .await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
        let loaded: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(loaded["secret"], OTHER_SECRET);
        assert!(loaded.get("homeAssistantSecretEncrypted").is_none());
        // The public main-token lookup must not expose either the ciphertext or secret.
        let session_view = Router::new().route(
            "/auth/{token}",
            get(move || {
                let saved = saved.clone();
                async move { Json(json!({"role":"wearer","session":{"config":saved}})) }
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = Url::parse(&format!("http://{}/auth/", listener.local_addr().unwrap())).unwrap();
        let auth_server =
            tokio::spawn(async move { axum::serve(listener, session_view).await.unwrap() });
        let response = lookup(
            super::app(state(url, Some("developer-test-token".into()))),
            r#"{"mainToken":"public"}"#,
        )
        .await;
        let body = String::from_utf8(to_bytes(response.into_body(), 4096).await.unwrap().to_vec())
            .unwrap();
        assert!(!body.contains(OTHER_SECRET));
        assert!(!body.contains("homeAssistantSecretEncrypted"));
        assert!(!body.contains("v1:"));
        auth_server.abort();
        server.abort();
    }

    // Partial mock responses exercise the server's authorization contract; they do not
    // establish that the live Chaster API uses these exact response shapes.
    #[tokio::test]
    async fn configuration_authorization_and_session_binding_fail_closed() {
        let ciphertext = crypto::encrypt(&[7; 32], "one", SECRET).unwrap();
        let mock = Router::new()
            .route("/config/{token}", get(move |Path(token): Path<String>| {
                let ciphertext = ciphertext.clone();
                async move {
                    let role = if matches!(token.as_str(), "wearer" | "wearer-denied") { "wearer" } else { "keyholder" };
                    let user = if token == "wrong-user" { "other" } else if role == "wearer" { "wearer" } else { "holder" };
                    let id = if token == "pre" { Value::Null } else if token == "cross" { json!("two") } else { json!("one") };
                    Json(json!({"config":{"homeAssistantSecretEncrypted":ciphertext},"role":role,"user":user,"extensionSlug":"bedtime","sessionId":id}))
                }
            }).put(|Path(token): Path<String>, Json(body): Json<Value>| async move {
                assert_eq!(body["config"]["punishmentDryRun"]["enabled"], true);
                assert_eq!(body["config"]["punishmentDryRunSession"], "one");
                match token.as_str() {
                    "wearer" => StatusCode::OK,
                    "wearer-denied" => StatusCode::FORBIDDEN,
                    _ => panic!("unexpected configuration write"),
                }
            }))
            .route("/sessions/{id}", get(|Path(id): Path<String>| async move {
                Json(json!({"session":{"sessionId":id,"slug":"bedtime","lock":{"_id":id,"status":"locked","user":{"_id":"wearer"},"keyholder":{"_id":"holder"}}}}))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, mock).await.unwrap() });
        let mut chaster = state(
            Url::parse(&format!("{base}/config/")).unwrap(),
            Some("developer-test-token".into()),
        );
        chaster.extension_sessions_url = Url::parse(&format!("{base}/sessions/")).unwrap();
        let app = super::app(chaster);
        let wearer = post_json(
            &app,
            "/api/configuration/load",
            json!({"configurationToken":"wearer"}),
        )
        .await;
        assert_eq!(wearer.status(), StatusCode::OK);
        let wearer: Value =
            serde_json::from_slice(&to_bytes(wearer.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(wearer["secret"], SECRET);
        assert_eq!(wearer["canManageSecret"], true);
        assert_eq!(wearer["canManageDryRun"], true);
        for (token, expected) in [
            ("wearer", StatusCode::NO_CONTENT),
            ("wearer-denied", StatusCode::UNAUTHORIZED),
            ("wrong-user", StatusCode::FORBIDDEN),
            ("pre", StatusCode::FORBIDDEN),
        ] {
            let response = post_json(&app, "/api/configuration/save", json!({
                "configurationToken":token,"schedule":schedule(false),
                "punishmentDryRun":{"enabled":true,"entities":["light.test"],"graceMinutes":0,"once":{"type":"addTime","minutes":5}}
            })).await;
            assert_eq!(response.status(), expected, "{token}");
        }

        let other = post_json(
            &app,
            "/api/configuration/load",
            json!({"configurationToken":"wrong-user"}),
        )
        .await;
        assert_eq!(other.status(), StatusCode::OK);
        let other: Value =
            serde_json::from_slice(&to_bytes(other.into_body(), 4096).await.unwrap()).unwrap();
        assert!(other["secret"].is_null());
        assert_eq!(other["canManageSecret"], false);
        assert_eq!(post_json(&app, "/api/configuration/save", json!({"configurationToken":"wrong-user","schedule":schedule(false),"secret":SECRET})).await.status(), StatusCode::FORBIDDEN);
        for token in ["pre", "cross"] {
            let response = post_json(
                &app,
                "/api/configuration/load",
                json!({"configurationToken":token}),
            )
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let body: Value =
                serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap())
                    .unwrap();
            assert!(body["secret"].is_null());
        }
        assert_eq!(
            post_json(
                &app,
                "/api/configuration/save",
                json!({"configurationToken":"pre","schedule":schedule(false),"secret":SECRET})
            )
            .await
            .status(),
            StatusCode::FORBIDDEN
        );
        server.abort();
    }

    #[tokio::test]
    async fn cross_session_ciphertext_cannot_authenticate_light_events() {
        let (app, mock, server) = setup().await;
        let ciphertext =
            mock.0.lock().unwrap().configs["one"]["homeAssistantSecretEncrypted"].clone();
        mock.0.lock().unwrap().configs.get_mut("two").unwrap()["homeAssistantSecretEncrypted"] =
            ciphertext;
        assert_eq!(
            event(&app, "two", "light.a", "on", SECRET).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn events_fetch_fresh_config_and_isolate_locks_and_entities() {
        let (app, mock, server) = setup().await;
        assert_eq!(
            event(&app, "one", "light.bedroom", "on", OTHER_SECRET).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());
        assert_eq!(
            event(&app, "one", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "one", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "two", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "one", "light.other", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 3);
        assert_eq!(
            event(&app, "one", "light.bedroom", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(false);
        assert_eq!(
            event(&app, "one", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 3);
        assert_eq!(
            event(&app, "one", "light.bedroom", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(true);
        assert_eq!(
            event(&app, "one", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        let data = mock.0.lock().unwrap();
        assert_eq!(data.logs.len(), 4);
        assert_eq!(data.gets.len(), 17);
        drop(data);
        server.abort();
    }

    #[tokio::test]
    async fn rotated_secret_and_invalid_schedules_fail_closed() {
        let (app, mock, server) = setup().await;
        let encrypted = crypto::encrypt(&[7; 32], "one", OTHER_SECRET).unwrap();
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["homeAssistantSecretEncrypted"] =
            json!(encrypted);
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::UNAUTHORIZED
        );
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = json!({"timezone":"UTC","weekdays":[null,null,null,null,null,null,null],"overrides":[]});
        assert_eq!(
            event(&app, "one", "light.a", "on", OTHER_SECRET).await,
            StatusCode::UNPROCESSABLE_ENTITY
        );
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["homeAssistantSecretEncrypted"] =
            json!("v1:bad:bad");
        assert_eq!(
            event(&app, "one", "light.a", "on", OTHER_SECRET).await,
            StatusCode::UNAUTHORIZED
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn failed_writes_retry_only_when_outcome_is_definite() {
        let (app, mock, server) = setup().await;
        mock.0.lock().unwrap().log_status = StatusCode::INTERNAL_SERVER_ERROR;
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::CONFLICT
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        mock.0.lock().unwrap().log_status = StatusCode::BAD_REQUEST;
        assert_eq!(
            event(&app, "one", "light.b", "on", SECRET).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            event(&app, "one", "light.b", "on", SECRET).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 3);
        mock.0.lock().unwrap().log_status = StatusCode::REQUEST_TIMEOUT;
        assert_eq!(
            event(&app, "one", "light.c", "on", SECRET).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            event(&app, "one", "light.c", "on", SECRET).await,
            StatusCode::CONFLICT
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 4);
        mock.0.lock().unwrap().log_status = StatusCode::CREATED;
        assert_eq!(
            event(&app, "one", "light.c", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "one", "light.c", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 5);
        server.abort();
    }

    #[tokio::test]
    async fn dry_run_requires_all_fresh_states_and_claim_survives_evaluator_restart() {
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = std::env::temp_dir().join(format!(
            "bedtime-test-{}-{}",
            std::process::id(),
            chrono::Utc::now().timestamp_nanos_opt().unwrap()
        ));
        std::fs::create_dir(&directory).unwrap();
        let policy = json!({"enabled":true,"entities":["light.a","light.b"],"graceMinutes":0,"once":{"type":"addTime","minutes":5},"repeat":{"intervalMinutes":10,"action":{"type":"addTime","minutes":2}}});
        let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(true),"punishmentDryRun":policy})).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let epoch = Instant::now();
        let mut evaluator = crate::dry_run::Evaluator::default();
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory)
                .await
                .is_none()
        );
        assert_eq!(
            event(&app, "one", "light.b", "unavailable", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory)
                .await
                .is_none()
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1); // Only the legacy edge event.
        assert_eq!(
            event(&app, "one", "light.b", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory)
                .await
                .is_some()
        );
        assert_eq!(
            mock.0.lock().unwrap().logs[1].1["description"],
            "Once per night: would add 5 minute(s) of lock time. No lock action taken."
        );
        let mut restarted = crate::dry_run::Evaluator::default();
        assert!(
            restarted
                .evaluate(&chaster, "one", "one", epoch, &directory)
                .await
                .is_some()
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 2);
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(false);
        assert!(
            restarted
                .evaluate(&chaster, "one", "one", epoch, &directory)
                .await
                .is_none()
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 2);
        std::fs::remove_dir_all(directory).unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn pagination_and_invalid_requests_fail_closed() {
        let (app, mock, server) = setup().await;
        mock.0.lock().unwrap().pages = Some(vec![
            json!({"results":[{"paginationId":"cursor1","lock":{"_id":"other"}}],"hasMore":true}),
            json!({"results":[{"sessionId":"one","lock":{"_id":"one"}}],"hasMore":false}),
        ]);
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            mock.0.lock().unwrap().searches[1]["paginationLastId"],
            "cursor1"
        );
        mock.0.lock().unwrap().pages = Some(vec![
            json!({"results":[{"paginationId":"same","lock":{"_id":"other"}}],"hasMore":true});
            2
        ]);
        assert_eq!(
            event(&app, "one", "light.b", "on", SECRET).await,
            StatusCode::BAD_GATEWAY
        );
        assert_eq!(
            event(&app, "../one", "light.a", "on", SECRET).await,
            StatusCode::BAD_REQUEST
        );
        assert_eq!(
            event(&app, "one", "switch.a", "on", SECRET).await,
            StatusCode::BAD_REQUEST
        );
        mock.0.lock().unwrap().pages = None;
        assert_eq!(
            event(&app, "one", "light.a", "unknown", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        server.abort();
    }
}
