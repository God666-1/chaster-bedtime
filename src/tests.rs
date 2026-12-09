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
