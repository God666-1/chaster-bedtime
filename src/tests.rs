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
        r#"{"canManagePunishments":false,"canManageSecret":false,"punishmentPolicy":null,"schedule":null,"secret":null}"#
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
        actions: Vec<(String, Value)>,
        action_status: StatusCode,
        writes: Vec<Value>,
        write_statuses: std::collections::VecDeque<StatusCode>,
        change_schedule_after_write: bool,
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
                actions: vec![],
                action_status: StatusCode::CREATED,
                writes: vec![],
                write_statuses: Default::default(),
                change_schedule_after_write: false,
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
        assert_eq!(body["role"], "extension");
        let mut data = mock.0.lock().unwrap();
        data.logs.push((id.clone(), body.clone()));
        if body["title"] == "bedtime violated" {
            return data.log_status;
        }
        record_write(&mut data, &id, body).unwrap_or(data.log_status)
    }
    async fn action(
        State(mock): State<Mock>,
        Path(id): Path<String>,
        headers: HeaderMap,
        Json(body): Json<Value>,
    ) -> StatusCode {
        auth(&headers);
        let mut data = mock.0.lock().unwrap();
        data.actions.push((id.clone(), body.clone()));
        record_write(&mut data, &id, body).unwrap_or(data.action_status)
    }
    fn record_write(data: &mut Data, id: &str, body: Value) -> Option<StatusCode> {
        data.writes.push(body);
        if data.change_schedule_after_write {
            data.configs.get_mut(id).unwrap()["bedtime"] = schedule(false);
        }
        data.write_statuses.pop_front()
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
            .route("/sessions/{id}/action", post(action))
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
                assert_eq!(body["config"]["punishmentPolicy"]["enabled"], true);
                assert_eq!(body["config"]["punishmentPolicySession"], "one");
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
        assert_eq!(wearer["canManagePunishments"], true);
        for (token, expected) in [
            ("wearer", StatusCode::NO_CONTENT),
            ("wearer-denied", StatusCode::UNAUTHORIZED),
            ("wrong-user", StatusCode::FORBIDDEN),
            ("pre", StatusCode::FORBIDDEN),
        ] {
            let response = post_json(&app, "/api/configuration/save", json!({
                "configurationToken":token,"schedule":schedule(false),
                "punishmentPolicy":{"enabled":true,"entities":["light.test"],"graceMinutes":0,"once":{"type":"addTime","minutes":5}}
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
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let fp = crypto::plain_fingerprint(SECRET);
        let now = std::time::Instant::now();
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
            event(&app, "two", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "one", "light.other", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        // Light transitions alone never write "bedtime violated" before the grace period.
        assert!(mock.0.lock().unwrap().logs.is_empty());
        {
            let states = chaster.light_states.lock().await;
            assert!(
                states
                    .aggregate("one", "one", &["light.bedroom".into()], fp, now)
                    .is_some_and(|(on, _)| on)
            );
            assert!(
                states
                    .aggregate("two", "two", &["light.bedroom".into()], fp, now)
                    .is_some_and(|(on, _)| on)
            );
        }
        assert_eq!(
            event(&app, "one", "light.bedroom", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        {
            let states = chaster.light_states.lock().await;
            assert!(
                states
                    .aggregate("one", "one", &["light.bedroom".into()], fp, now)
                    .is_some_and(|(on, _)| !on)
            );
            assert!(
                states
                    .aggregate("one", "one", &["light.other".into()], fp, now)
                    .is_some_and(|(on, _)| on)
            );
            assert!(
                states
                    .aggregate("two", "two", &["light.bedroom".into()], fp, now)
                    .is_some_and(|(on, _)| on)
            );
        }
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(false);
        assert_eq!(
            event(&app, "one", "light.bedroom", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());
        assert_eq!(mock.0.lock().unwrap().gets.len(), 11);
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
    async fn bedtime_violated_log_waits_for_grace_period_and_does_not_repeat_within_violation() {
        use crate::enforcement::Evaluator;
        use std::time::{Duration, Instant};
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let policy = json!({
            "enabled": true,
            "entities": [],
            "graceMinutes": 5,
            "once": null,
            "repeat": {"intervalMinutes": 5, "action": {"type": "freeze"}}
        });
        assert_eq!(
            post_json(
                &app,
                "/api/configuration/save",
                json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy})
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());

        let mut evaluator = Evaluator::default();
        let epoch = Instant::now() - Duration::from_secs(600);
        // Starts grace at ~600s elapsed: not logged during grace (600s..900s).
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_some()
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());
        assert!(
            evaluator
                .evaluate(
                    &chaster,
                    "one",
                    "one",
                    epoch - Duration::from_secs(299),
                    &directory.0
                )
                .await
                .is_some()
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());

        // Grace (5m = 300s) expires while repeat (5m + 5m = 600s) is not yet due: logs "bedtime violated" once.
        assert!(
            evaluator
                .evaluate(
                    &chaster,
                    "one",
                    "one",
                    epoch - Duration::from_secs(300),
                    &directory.0
                )
                .await
                .is_some()
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        assert_eq!(
            mock.0.lock().unwrap().logs[0].1["title"],
            "bedtime violated"
        );
        assert!(mock.0.lock().unwrap().actions.is_empty());

        // Subsequent ticks during the same continuous violation do not duplicate "bedtime violated",
        // and repeat punishment still fires at grace + interval.
        assert!(
            evaluator
                .evaluate(
                    &chaster,
                    "one",
                    "one",
                    epoch - Duration::from_secs(600),
                    &directory.0
                )
                .await
                .is_some()
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        assert_eq!(
            mock.0.lock().unwrap().actions,
            vec![("one".into(), json!({"action":{"name":"freeze"}}))]
        );
        server.abort();
    }

    struct ClaimDir(std::path::PathBuf);
    impl ClaimDir {
        fn new() -> Self {
            use std::sync::atomic::{AtomicUsize, Ordering};
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let path = std::env::temp_dir().join(format!(
                "bedtime-test-{}-{}-{}",
                std::process::id(),
                chrono::Utc::now().timestamp_nanos_opt().unwrap(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            std::fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for ClaimDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn sample_custom_logs() -> Value {
        json!({"type":"customLogs","logs":[
            {"title":"A","description":"First log"},
            {"title":"B","description":"Second log"}
        ]})
    }

    fn sample_sequence() -> Value {
        json!({"type":"sequence","actions":[
            {"type":"addTime","minutes":5}, sample_custom_logs(), {"type":"freeze"}
        ]})
    }

    async fn exercise_sequence(
        action: Value,
        statuses: impl IntoIterator<Item = StatusCode>,
        change_schedule: bool,
    ) -> (Vec<Value>, Value) {
        use crate::enforcement::Evaluator;
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let policy = json!({"enabled":true,"entities":["light.a"],"graceMinutes":0,"maxTimePunishments":5,"once":action,"repeat":null});
        let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy})).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        assert_eq!(
            mock.0.lock().unwrap().configs["one"]["punishmentPolicy"],
            policy
        );
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        {
            let mut data = mock.0.lock().unwrap();
            data.write_statuses.extend(statuses);
            data.change_schedule_after_write = change_schedule;
        }
        let epoch = Instant::now();
        let mut evaluator = Evaluator::default();
        evaluator
            .evaluate(&chaster, "one", "one", epoch, &directory.0)
            .await;
        let writes = {
            let mut data = mock.0.lock().unwrap();
            data.change_schedule_after_write = false;
            data.configs.get_mut("one").unwrap()["bedtime"] = schedule(true);
            data.writes.clone()
        };
        // Neither another evaluation nor a fresh worker can replay the claim.
        evaluator
            .evaluate(&chaster, "one", "one", epoch, &directory.0)
            .await;
        Evaluator::default()
            .evaluate(&chaster, "one", "one", epoch, &directory.0)
            .await;
        assert_eq!(mock.0.lock().unwrap().writes, writes);
        let ledger: Value =
            serde_json::from_slice(&std::fs::read(directory.0.join("live-v1_one.json")).unwrap())
                .unwrap();
        assert_eq!(ledger.as_array().unwrap().len(), 1);
        server.abort();
        (writes, ledger[0].clone())
    }

    #[test]
    fn validates_custom_logs_and_flat_sequences_for_either_cadence() {
        use crate::{claims::MAX_MINUTES, enforcement::Policy};
        let valid = |action: Value| {
            let policy = json!({"enabled":true,"entities":[],"graceMinutes":0,
                "once":action,"repeat":{"intervalMinutes":5,"action":action}});
            serde_json::from_value::<Policy>(policy).is_ok_and(|p| p.valid())
        };
        let logs = |title: &str, description: &str, count: usize| json!({"type":"customLogs","logs":vec![json!({"title":title,"description":description});count]});
        let sequence = |actions: Vec<Value>| json!({"type":"sequence","actions":actions});
        let add_time = |minutes| json!({"type":"addTime","minutes":minutes});
        let freeze = json!({"type":"freeze"});
        let hide = json!({"type":"hideTimer"});
        assert!(valid(logs(&"a".repeat(80), &"b".repeat(200), 5)));
        assert!(valid(logs(&"😀".repeat(40), "literal text", 1)));
        assert!(valid(add_time(120)));
        assert!(valid(sequence(vec![
            logs("A", "B", 2),
            add_time(MAX_MINUTES),
            logs("C", "D", 3)
        ])));
        for action in [
            logs("A", "B", 0),
            logs("A", "B", 6),
            logs("", "B", 1),
            logs("A", "  ", 1),
            logs("  ", "B", 1),
            logs("A", "", 1),
            logs(&"a".repeat(81), "B", 1),
            logs("A", &"b".repeat(201), 1),
            logs(&"😀".repeat(41), "B", 1),
            logs("%USER% did this", "B", 1),
            logs("A", "\0", 1),
            logs("A", "[link](https://example.com)", 1),
            logs("<b>Title</b>", "B", 1),
            json!({"type":"customLogs","logs":[{"title":"A","description":"B","role":"wearer"}]}),
            json!({"type":"customLogs","logs":[{"title":"A"}]}),
            sequence(vec![]),
            sequence(vec![sequence(vec![freeze.clone()])]),
            sequence(vec![freeze.clone(), freeze.clone()]),
            sequence(vec![hide.clone(), hide.clone()]),
            sequence(vec![add_time(1), add_time(2)]),
            sequence(vec![add_time(MAX_MINUTES + 1)]),
            sequence(vec![logs("A", "B", 3), logs("C", "D", 3)]),
            sequence(vec![freeze, hide, add_time(1), logs("A", "B", 1)]),
        ] {
            assert!(!valid(action.clone()), "accepted {action}");
        }
        assert!(
            !serde_json::from_value::<Policy>(json!({
                "enabled":true,"entities":[],"graceMinutes":0,
                "once":null,"repeat":{"intervalMinutes":4,"action":{"type":"freeze"}}
            }))
            .is_ok_and(|p| p.valid())
        );
    }

    #[tokio::test]
    async fn custom_logs_and_mixed_sequence_post_in_order_and_confirm_once() {
        let expected_logs = [
            json!({"title":"A","description":"First log","role":"extension"}),
            json!({"title":"B","description":"Second log","role":"extension"}),
        ];
        let (writes, claim) = exercise_sequence(sample_custom_logs(), [], false).await;
        assert_eq!(writes, expected_logs);
        assert_eq!(claim["minutes"], 0);
        assert!(claim["confirmed_at_ms"].is_i64());

        let (writes, claim) = exercise_sequence(sample_sequence(), [], false).await;
        assert_eq!(writes.len(), 4);
        assert_eq!(
            writes[0],
            json!({"action":{"name":"add_time","params":300}})
        );
        assert_eq!(writes[1..3], expected_logs);
        assert_eq!(writes[3], json!({"action":{"name":"freeze"}}));
        assert_eq!(claim["minutes"], 5);
        assert!(claim["confirmed_at_ms"].is_i64());
    }

    #[tokio::test]
    async fn partial_sequence_is_never_replayed_or_confirmed() {
        for (action, statuses, change_schedule, count) in [
            (
                sample_custom_logs(),
                vec![StatusCode::CREATED, StatusCode::INTERNAL_SERVER_ERROR],
                false,
                2,
            ),
            (
                sample_sequence(),
                vec![StatusCode::CREATED, StatusCode::BAD_REQUEST],
                false,
                2,
            ),
            (
                sample_sequence(),
                vec![StatusCode::SERVICE_UNAVAILABLE],
                false,
                1,
            ),
            (sample_sequence(), vec![], true, 1),
        ] {
            let (writes, claim) = exercise_sequence(action, statuses, change_schedule).await;
            assert_eq!(writes.len(), count);
            assert!(claim["confirmed_at_ms"].is_null());
        }
    }

    #[tokio::test]
    async fn live_policy_requires_fresh_known_states_and_storage_in_window() {
        use crate::enforcement::Evaluator;
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let policy = json!({"enabled":true,"entities":["light.a","light.b"],"graceMinutes":0,"once":{"type":"addTime","minutes":5}});
        let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy})).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        let mut evaluator = Evaluator::default();
        let epoch = Instant::now();
        for second in [None, Some("unavailable"), Some("off")] {
            assert_eq!(
                event(&app, "one", "light.a", "on", SECRET).await,
                StatusCode::NO_CONTENT
            );
            if let Some(value) = second {
                assert_eq!(
                    event(&app, "one", "light.b", value, SECRET).await,
                    StatusCode::NO_CONTENT
                );
                if value == "off" {
                    chaster.light_states.lock().await.expire();
                }
            }
            assert!(
                evaluator
                    .evaluate(&chaster, "one", "one", epoch, &directory.0)
                    .await
                    .is_none()
            );
        }
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert_eq!(
            event(&app, "one", "light.b", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0.join("absent"))
                .await
                .is_none()
        );
        let blocked = directory.0.join("live-v1_one.tmp");
        std::fs::create_dir(&blocked).unwrap(); // Creating a durable claim must succeed before sending.
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_none()
        );
        std::fs::remove_dir(&blocked).unwrap();
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(false);
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_none()
        );
        assert!(mock.0.lock().unwrap().actions.is_empty());
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(true);
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_some()
        );
        assert_eq!(
            mock.0.lock().unwrap().actions[0].1,
            json!({"action":{"name":"add_time","params":300}})
        );
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1); // Only the post-grace violation log.
        server.abort();
    }

    #[tokio::test]
    async fn legacy_policy_is_inert_and_old_claim_does_not_block_explicit_live_policy() {
        use crate::enforcement::Evaluator;
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let policy = json!({"enabled":true,"entities":["light.a"],"graceMinutes":0,"once":{"type":"freeze"}});
        {
            let mut data = mock.0.lock().unwrap();
            let config = data.configs.get_mut("one").unwrap();
            config["punishmentDryRunSession"] = json!("one");
            config["punishmentDryRun"] = json!({"enabled":true,"entities":["light.a"],"graceMinutes":0,"once":{"type":"addTime","minutes":5}});
            let night =
                serde_json::from_value::<configuration::Schedule>(config["bedtime"].clone())
                    .unwrap()
                    .night(chrono::Utc::now())
                    .unwrap()
                    .unwrap();
            std::fs::File::create(directory.0.join(format!("{night}_one"))).unwrap();
        }
        let response = post_json(
            &app,
            "/api/configuration/load",
            json!({"configurationToken":"token"}),
        )
        .await;
        let loaded: Value =
            serde_json::from_slice(&to_bytes(response.into_body(), 4096).await.unwrap()).unwrap();
        assert_eq!(loaded["canManagePunishments"], true);
        assert!(loaded["punishmentPolicy"].is_null());
        assert!(loaded.get("punishmentDryRun").is_none());
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        let epoch = Instant::now();
        assert!(
            Evaluator::default()
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_none()
        );
        assert!(mock.0.lock().unwrap().actions.is_empty());
        let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy})).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);
        for _ in 0..2 {
            assert!(
                Evaluator::default()
                    .evaluate(&chaster, "one", "one", epoch, &directory.0)
                    .await
                    .is_some()
            );
        }
        let data = mock.0.lock().unwrap();
        assert_eq!(
            data.actions,
            vec![("one".into(), json!({"action":{"name":"freeze"}}))]
        );
        assert_eq!(data.logs.len(), 1); // Violation log written once on the first post-grace evaluation.
        server.abort();
    }

    #[tokio::test]
    async fn unconfirmed_actions_are_never_retried_after_restart_or_policy_edit() {
        use crate::enforcement::Evaluator;
        use std::time::Instant;
        for status in [StatusCode::BAD_REQUEST, StatusCode::GATEWAY_TIMEOUT] {
            let (chaster, mock, server) = setup_chaster().await;
            let app = app(chaster.clone());
            let directory = ClaimDir::new();
            let policy = json!({"enabled":true,"entities":["light.a"],"graceMinutes":0,"once":{"type":"hideTimer"}});
            let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy})).await;
            assert_eq!(response.status(), StatusCode::NO_CONTENT);
            mock.0.lock().unwrap().action_status = status;
            assert_eq!(
                event(&app, "one", "light.a", "on", SECRET).await,
                StatusCode::NO_CONTENT
            );
            let epoch = Instant::now();
            Evaluator::default()
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .unwrap();
            mock.0.lock().unwrap().configs.get_mut("one").unwrap()["punishmentPolicy"]["once"] =
                json!({"type":"freeze"});
            Evaluator::default()
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .unwrap();
            assert_eq!(
                mock.0.lock().unwrap().actions,
                vec![(
                    "one".into(),
                    json!({"action":{"name":"set_display_remaining_time","params":false}})
                )]
            );
            server.abort();
        }
    }

    #[test]
    fn repeat_claims_keep_spacing_and_nightly_budgets_on_disk() {
        use crate::claims::{Cadence, claim, confirm};
        use chrono::{TimeDelta, Utc};
        let directory = ClaimDir::new();
        let start = Utc::now();
        let night = start.date_naive();
        let next = night.succ_opt().unwrap();
        let at = |minutes| start + TimeDelta::minutes(minutes);
        let reserve = |lock, date, minutes, cadence, cost, cap| {
            claim(
                &directory.0,
                lock,
                date,
                &[(cadence, cost)],
                cap,
                at(minutes),
            )
            .unwrap()
        };
        let repeat = |interval_minutes| Cadence::Repeat { interval_minutes };
        let first = reserve("one", night, 0, repeat(60), 45, 2).unwrap();
        confirm(&directory.0, "one", first, at(1)).unwrap();
        // Every call reopens the ledger. Policy edits cannot shorten the old spacing,
        // including changing the active bedtime date or changing the cadence to once.
        for (date, cadence, minutes) in [
            (night, repeat(5), 60),
            (next, Cadence::Once, 60),
            (night, repeat(90), 90),
            (night, repeat(5), -1),
        ] {
            assert!(reserve("one", date, minutes, cadence, 45, 2).is_none());
        }
        let second = reserve("one", night, 61, repeat(5), 2880, 2).unwrap();
        confirm(&directory.0, "one", second, at(61)).unwrap();
        // Instance cap (2) reached: time-adding actions stop regardless of minutes,
        // zero-minute actions still run, and repeat count is unbounded.
        assert!(reserve("one", night, 66, Cadence::Once, 1, 2).is_none());
        assert!(reserve("one", night, 66, repeat(5), 1, 2).is_none());
        for i in 0..4 {
            let t = 66 + i * 5;
            let extra = reserve("one", night, t, repeat(5), 0, 2).unwrap();
            confirm(&directory.0, "one", extra, at(t)).unwrap();
        }
        let once = reserve("one", night, 86, Cadence::Once, 0, 2).unwrap();
        confirm(&directory.0, "one", once, at(86)).unwrap();
        assert!(reserve("one", night, 91, Cadence::Once, 0, 2).is_none());
        // Next night resets the instance budget; higher caps allow more time punishments.
        assert!(reserve("one", next, 91, Cadence::Once, 2880, 5).is_some());
        assert!(reserve("two", night, 0, repeat(5), 60, 5).is_some());
        // A failed or interrupted attempt (no confirmation) also blocks the other cadence.
        assert!(reserve("two", night, 60, repeat(5), 60, 5).is_none());
        assert!(reserve("two", night, 60, Cadence::Once, 0, 5).is_none());
    }

    #[test]
    fn corrupt_live_claims_fail_closed() {
        use crate::claims::{Cadence, claim};
        let directory = ClaimDir::new();
        let now = chrono::Utc::now();
        std::fs::write(directory.0.join("live-v1_one.json"), b"[").unwrap();
        assert!(
            claim(
                &directory.0,
                "one",
                now.date_naive(),
                &[(Cadence::Once, 5)],
                5,
                now
            )
            .is_err()
        );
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
        assert!(mock.0.lock().unwrap().logs.is_empty());
        server.abort();
    }

    #[tokio::test]
    async fn hashed_entities_and_empty_entity_list_trigger_change_only_punishments() {
        use crate::enforcement::Evaluator;
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let hashed_id = "c".repeat(64);
        let policy =
            json!({"enabled":true,"entities":[],"graceMinutes":0,"once":{"type":"freeze"}});
        let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy})).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        for bad_entity in ["bedroom", &"c".repeat(63), &"G".repeat(64), "light.bad/id"] {
            assert_eq!(
                event(&app, "one", bad_entity, "on", SECRET).await,
                StatusCode::BAD_REQUEST
            );
        }

        assert_eq!(
            event(&app, "one", &hashed_id, "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        let epoch = Instant::now();
        let mut evaluator = Evaluator::default();
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_some()
        );
        assert_eq!(
            mock.0.lock().unwrap().actions,
            vec![("one".into(), json!({"action":{"name":"freeze"}}))]
        );
        assert_eq!(
            event(&app, "one", &hashed_id, "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_none()
        );
        server.abort();
    }

    #[tokio::test]
    async fn blueprint_endpoint_validates_inputs_and_renders_yaml() {
        let app = super::app(state(
            Url::parse("https://api.chaster.app/api/extensions/auth/sessions/").unwrap(),
            None,
        ));
        let default_response = app
            .clone()
            .oneshot(Request::get("/blueprint.yaml").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(default_response.status(), StatusCode::OK);
        assert_eq!(
            default_response.headers()[header::CONTENT_TYPE],
            "text/yaml; charset=utf-8"
        );
        assert_eq!(
            default_response.headers()[header::CACHE_CONTROL],
            "no-store"
        );
        assert_eq!(
            default_response.headers()[header::REFERRER_POLICY],
            "no-referrer"
        );
        let default_yaml = String::from_utf8(
            to_bytes(default_response.into_body(), 16 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(default_yaml.contains("default: \"YOUR_LOCK_ID\""));
        assert!(default_yaml.contains("default: \"YOUR_PER_LOCK_SECRET\""));
        assert!(default_yaml.contains("| sha256"));

        let filled_response = app
            .clone()
            .oneshot(
                Request::get(format!("/blueprint.yaml?lock_id=lock_abc&secret={SECRET}"))
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(filled_response.status(), StatusCode::OK);
        let filled_yaml = String::from_utf8(
            to_bytes(filled_response.into_body(), 16 * 1024)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(filled_yaml.contains("default: \"lock_abc\""));
        assert!(filled_yaml.contains(&format!("default: \"{SECRET}\"")));

        for bad in [
            "/blueprint.yaml?lock_id=bad%20id",
            "/blueprint.yaml?secret=not-hex",
            "/blueprint.yaml?lock_id=ok&secret=ABC",
        ] {
            let response = app
                .clone()
                .oneshot(Request::get(bad).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
        }
    }

    #[tokio::test]
    async fn light_on_before_bedtime_and_overlapping_lights_keep_grace() {
        use crate::enforcement::Evaluator;
        use std::time::{Duration, Instant};
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let policy =
            json!({"enabled":true,"entities":[],"graceMinutes":1,"once":{"type":"freeze"}});
        let response = post_json(&app, "/api/configuration/save", json!({"configurationToken":"token","schedule":schedule(false),"punishmentPolicy":policy})).await;
        assert_eq!(response.status(), StatusCode::NO_CONTENT);

        // Light turns on before bedtime: no immediate violation log, but state stays tracked.
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(mock.0.lock().unwrap().logs.is_empty());
        let epoch = Instant::now() - Duration::from_secs(70);
        let mut evaluator = Evaluator::default();
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_none()
        );

        // Bedtime begins while light.a is already on: starts grace from the bedtime entry check.
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = schedule(true);
        assert!(
            evaluator
                .evaluate(&chaster, "one", "one", epoch, &directory.0)
                .await
                .is_some()
        );
        assert!(mock.0.lock().unwrap().actions.is_empty());

        // Turning a second light on, waiting a tick, and then turning the first off keeps grace.
        assert_eq!(
            event(&app, "one", "light.b", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(
                    &chaster,
                    "one",
                    "one",
                    epoch - Duration::from_secs(30),
                    &directory.0
                )
                .await
                .is_some()
        );
        assert!(mock.0.lock().unwrap().actions.is_empty());
        assert_eq!(
            event(&app, "one", "light.a", "off", SECRET).await,
            StatusCode::NO_CONTENT
        );
        assert!(
            evaluator
                .evaluate(
                    &chaster,
                    "one",
                    "one",
                    epoch - Duration::from_secs(60),
                    &directory.0
                )
                .await
                .is_some()
        );
        assert_eq!(
            mock.0.lock().unwrap().actions,
            vec![("one".into(), json!({"action":{"name":"freeze"}}))]
        );
        server.abort();
    }

    #[tokio::test]
    async fn resaving_schedule_with_same_secret_keeps_active_light_observations() {
        use crate::enforcement::Evaluator;
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let app = app(chaster.clone());
        let directory = ClaimDir::new();
        let policy =
            json!({"enabled":true,"entities":[],"graceMinutes":0,"once":{"type":"freeze"}});
        assert_eq!(
            post_json(
                &app,
                "/api/configuration/save",
                json!({"configurationToken":"token","schedule":schedule(false),"punishmentPolicy":policy,"secret":SECRET})
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        let first_ciphertext =
            mock.0.lock().unwrap().configs["one"]["homeAssistantSecretEncrypted"]
                .as_str()
                .unwrap()
                .to_owned();
        assert_eq!(
            event(&app, "one", "light.a", "on", SECRET).await,
            StatusCode::NO_CONTENT
        );

        // Resave schedule with the same secret: produces a new ciphertext nonce, but keeps light.a valid.
        assert_eq!(
            post_json(
                &app,
                "/api/configuration/save",
                json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy,"secret":SECRET})
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        let second_ciphertext =
            mock.0.lock().unwrap().configs["one"]["homeAssistantSecretEncrypted"]
                .as_str()
                .unwrap()
                .to_owned();
        assert_ne!(first_ciphertext, second_ciphertext);
        assert!(
            Evaluator::default()
                .evaluate(&chaster, "one", "one", Instant::now(), &directory.0)
                .await
                .is_some()
        );
        assert_eq!(
            mock.0.lock().unwrap().actions,
            vec![("one".into(), json!({"action":{"name":"freeze"}}))]
        );

        // Rotating to a different secret still invalidates observations from the old secret.
        assert_eq!(
            post_json(
                &app,
                "/api/configuration/save",
                json!({"configurationToken":"token","schedule":schedule(true),"punishmentPolicy":policy,"secret":OTHER_SECRET})
            )
            .await
            .status(),
            StatusCode::NO_CONTENT
        );
        assert!(
            Evaluator::default()
                .evaluate(&chaster, "one", "one", Instant::now(), &directory.0)
                .await
                .is_none()
        );
        server.abort();
    }

    #[test]
    fn wakeup_policy_validation_and_legacy_defaults() {
        use crate::enforcement::Policy;
        // Existing live locks lack `wakeup` and `maxTimePunishments`, or have legacy `maxAddedMinutesPerNight`,
        // and default cleanly to 5 time punishments with wake-up checking off.
        let legacy: Policy = serde_json::from_value(json!({
            "enabled": true, "entities": [], "graceMinutes": 5,
            "maxAddedMinutesPerNight": 60,
            "once": {"type": "freeze"}, "repeat": null
        }))
        .unwrap();
        assert!(legacy.valid());
        let reserialized = serde_json::to_value(&legacy).unwrap();
        assert_eq!(reserialized["maxTimePunishments"], 5);
        assert!(reserialized.get("maxAddedMinutesPerNight").is_none());

        // Wake-up-only policy is valid when window_minutes > grace_minutes.
        let wakeup_only: Policy = serde_json::from_value(json!({
            "enabled": true, "entities": [], "graceMinutes": 5,
            "once": null, "repeat": null,
            "wakeup": {"windowMinutes": 6, "action": {"type": "addTime", "minutes": 15}}
        }))
        .unwrap();
        assert!(wakeup_only.valid());

        for bad_window in [0, 5, 1441] {
            let invalid: Policy = serde_json::from_value(json!({
                "enabled": true, "entities": [], "graceMinutes": 5,
                "once": null, "repeat": null,
                "wakeup": {"windowMinutes": bad_window, "action": {"type": "freeze"}}
            }))
            .unwrap();
            assert!(!invalid.valid(), "accepted window={bad_window}");
        }
    }

    #[test]
    fn wakeup_window_satisfaction_requires_grace_inside_window() {
        use chrono::{TimeDelta, TimeZone, Utc};
        use std::time::{Duration, Instant};
        let mut states = lights::LightStates::default();
        let fp = crypto::plain_fingerprint(SECRET);
        let start = Utc.with_ymd_and_hms(2026, 12, 10, 7, 0, 0).unwrap();
        let end = start + TimeDelta::minutes(30);
        let grace = Duration::from_secs(5 * 60);
        let now_mono = Instant::now();

        // Span mostly before wake-up (06:50..07:03 = 3m inside window) does not count alone.
        states.push_span(
            "one",
            "one",
            fp,
            start - TimeDelta::minutes(10),
            start + TimeDelta::minutes(3),
        );
        assert!(!states.satisfied_in_window(
            "one",
            "one",
            &[],
            fp,
            start,
            end,
            grace,
            end,
            now_mono
        ));

        // Overlapping earlier span only adds non-overlapping time (still 4m total < 5m).
        states.push_span(
            "one",
            "one",
            fp,
            start + TimeDelta::minutes(1),
            start + TimeDelta::minutes(4),
        );
        assert!(!states.satisfied_in_window(
            "one",
            "one",
            &[],
            fp,
            start,
            end,
            grace,
            end,
            now_mono
        ));

        // Separate 1-minute span (07:20..07:21) brings cumulative time in window to 5m -> satisfied.
        states.push_span(
            "one",
            "one",
            fp,
            start + TimeDelta::minutes(20),
            start + TimeDelta::minutes(21),
        );
        assert!(states.satisfied_in_window(
            "one",
            "one",
            &[],
            fp,
            start,
            end,
            grace,
            end,
            now_mono
        ));
    }

    #[tokio::test]
    async fn missed_and_satisfied_wakeup_windows_execute_once_without_false_positives() {
        use crate::enforcement::Evaluator;
        use chrono::{TimeDelta, TimeZone, Utc};
        use std::time::Instant;
        let (chaster, mock, server) = setup_chaster().await;
        let directory = ClaimDir::new();
        let fixed_schedule = json!({
            "timezone": "UTC",
            "weekdays": vec!["22:00"; 7],
            "wakeups": vec!["07:00"; 7],
            "overrides": []
        });
        // Even with a legacy minute cap (< 2880) in stored config, the new default 5-instance cap
        // disregards it and executes +2 days (2880 minutes).
        let policy = json!({
            "enabled": true,
            "entities": [],
            "graceMinutes": 5,
            "maxAddedMinutesPerNight": 20,
            "once": null,
            "repeat": null,
            "wakeup": {"windowMinutes": 30, "action": {"type": "addTime", "minutes": 2880}}
        });
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["bedtime"] = fixed_schedule;
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["punishmentPolicy"] = policy;
        mock.0.lock().unwrap().configs.get_mut("one").unwrap()["punishmentPolicySession"] =
            json!("one");

        let wake = Utc.with_ymd_and_hms(2026, 12, 11, 7, 0, 0).unwrap();
        let window_end = wake + TimeDelta::minutes(30);
        let epoch = Instant::now();

        // Mid-window restart (first observed after wake) does not falsely punish when window closes.
        let mut late_watcher = Evaluator::default();
        late_watcher
            .evaluate_at(
                &chaster,
                "one",
                "one",
                epoch,
                &directory.0,
                wake + TimeDelta::minutes(5),
            )
            .await;
        late_watcher
            .evaluate_at(&chaster, "one", "one", epoch, &directory.0, window_end)
            .await;
        assert!(mock.0.lock().unwrap().logs.is_empty());
        assert!(mock.0.lock().unwrap().actions.is_empty());

        // Watcher running before wake triggers missed log + one-time punishment when window closes.
        let mut evaluator = Evaluator::default();
        evaluator
            .evaluate_at(
                &chaster,
                "one",
                "one",
                epoch,
                &directory.0,
                wake - TimeDelta::minutes(5),
            )
            .await;
        evaluator
            .evaluate_at(&chaster, "one", "one", epoch, &directory.0, window_end)
            .await;
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        assert_eq!(mock.0.lock().unwrap().logs[0].1["title"], "wakeup missed");
        assert_eq!(
            mock.0.lock().unwrap().actions,
            vec![(
                "one".into(),
                json!({"action":{"name":"add_time","params":2880 * 60}})
            )]
        );

        // Subsequent ticks and fresh evaluator restarts never duplicate missed wake-up for that night.
        evaluator
            .evaluate_at(
                &chaster,
                "one",
                "one",
                epoch,
                &directory.0,
                window_end + TimeDelta::minutes(1),
            )
            .await;
        let mut restarted = Evaluator::default();
        restarted
            .evaluate_at(
                &chaster,
                "one",
                "one",
                epoch,
                &directory.0,
                wake - TimeDelta::minutes(1),
            )
            .await;
        restarted
            .evaluate_at(
                &chaster,
                "one",
                "one",
                epoch,
                &directory.0,
                window_end + TimeDelta::minutes(2),
            )
            .await;
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        assert_eq!(mock.0.lock().unwrap().actions.len(), 1);

        // Next night: light stays on for 5 minutes inside wake-up window -> satisfied, no punishment.
        let next_wake = wake + TimeDelta::days(1);
        let next_end = next_wake + TimeDelta::minutes(30);
        restarted
            .evaluate_at(
                &chaster,
                "one",
                "one",
                epoch,
                &directory.0,
                next_wake - TimeDelta::minutes(5),
            )
            .await;
        chaster.light_states.lock().await.push_span(
            "one",
            "one",
            crypto::plain_fingerprint(SECRET),
            next_wake + TimeDelta::minutes(5),
            next_wake + TimeDelta::minutes(10),
        );
        restarted
            .evaluate_at(&chaster, "one", "one", epoch, &directory.0, next_end)
            .await;
        assert_eq!(mock.0.lock().unwrap().logs.len(), 1);
        assert_eq!(mock.0.lock().unwrap().actions.len(), 1);
        server.abort();
    }
}
