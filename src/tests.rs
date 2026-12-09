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
            Json(serde_json::json!({"config":{"other":42},"user":"private","sessionId":"private"}))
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
        r#"{"schedule":null,"secret":null}"#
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
