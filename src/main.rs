use std::{env, net::SocketAddr, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, State, rejection::JsonRejection},
    http::{HeaderValue, StatusCode, header},
    middleware,
    response::{Html, IntoResponse, Response},
    routing::{get, post},
};
use reqwest::{Client, Url};
use serde::{Deserialize, Serialize};

#[derive(Clone)]
struct Chaster {
    client: Client,
    sessions_url: Url,
    configurations_url: Url,
    developer_token: Option<String>,
    extension_sessions_url: Url,
    extension_slug: Option<String>,
    master_key: Option<[u8; 32]>,
    light_states: std::sync::Arc<tokio::sync::Mutex<lights::LightStates>>,
}

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let bind_addr: SocketAddr = env::var("BIND_ADDR")
        .unwrap_or_else(|_| "127.0.0.1:3000".into())
        .parse()?;
    let developer_token = env::var("CHASTER_DEVELOPER_TOKEN")
        .ok()
        .filter(|token| !token.is_empty());
    if developer_token.is_none() {
        eprintln!("Preview mode: CHASTER_DEVELOPER_TOKEN is not set");
    }
    let slug = env::var("CHASTER_EXTENSION_SLUG").ok().filter(|s| {
        !s.is_empty()
            && s.len() <= 128
            && s.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    let master_key = env::var("CHASTER_BEDTIME_MASTER_KEY")
        .ok()
        .and_then(|v| crypto::parse_key(&v));
    if slug.is_none() || master_key.is_none() {
        if developer_token.is_some() {
            return Err("CHASTER_EXTENSION_SLUG and a valid 64-character lowercase hex CHASTER_BEDTIME_MASTER_KEY are required".into());
        }
        eprintln!(
            "Preview mode: extension slug or master key missing/malformed; configuration and lights are not ready"
        );
    }
    let chaster = Chaster {
        client: chaster_client()?,
        sessions_url: Url::parse("https://api.chaster.app/api/extensions/auth/sessions/")?,
        configurations_url: Url::parse("https://api.chaster.app/api/extensions/configurations/")?,
        extension_sessions_url: Url::parse("https://api.chaster.app/api/extensions/sessions/")?,
        extension_slug: slug,
        master_key,
        light_states: Default::default(),
        developer_token,
    };
    let listener = tokio::net::TcpListener::bind(bind_addr).await?;
    eprintln!("Bedtime listening on {}", listener.local_addr()?);
    if let Some(directory) =
        env::var_os("BEDTIME_PUNISHMENT_CLAIM_DIR").filter(|path| !path.is_empty())
    {
        let directory = std::path::PathBuf::from(directory);
        if !directory.is_dir() {
            return Err("BEDTIME_PUNISHMENT_CLAIM_DIR must be an existing directory".into());
        }
        if chaster.developer_token.is_some() {
            tokio::spawn(enforcement::run(chaster.clone(), directory));
        }
    }
    if let Some(directory) = env::var_os("BEDTIME_ANNOUNCEMENT_DIR").filter(|path| !path.is_empty())
    {
        let directory = std::path::PathBuf::from(directory);
        if !directory.is_dir() {
            return Err("BEDTIME_ANNOUNCEMENT_DIR must be an existing directory".into());
        }
        if chaster.developer_token.is_some() {
            tokio::spawn(announcements::run(chaster.clone(), directory));
        }
    }
    axum::serve(listener, app(chaster)).await?;
    Ok(())
}

fn chaster_client() -> Result<Client, reqwest::Error> {
    // Never send credentials or the main token to a redirect target.
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .retry(reqwest::retry::never()) // Never replay a reserved action, even on protocol NACKs.
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
}

fn app(chaster: Chaster) -> Router {
    Router::new()
        .route("/", get(main_page))
        .route("/config", get(configuration_page))
        .route("/config.js", get(configuration_script))
        .route(
            "/api/configuration/load",
            post(configuration::load).layer(middleware::map_response(no_store)),
        )
        .route(
            "/api/configuration/save",
            post(configuration::save).layer(middleware::map_response(no_store)),
        )
        .route("/app.js", get(app_script))
        .route("/style.css", get(stylesheet))
        .route("/healthz", get(|| async { "ok" }))
        .route(
            "/api/lights",
            post(lights::event).layer(middleware::map_response(no_store)),
        )
        .route(
            "/api/session",
            post(session).layer(middleware::map_response(no_store)),
        )
        .layer(DefaultBodyLimit::max(4096))
        .layer(middleware::map_response(no_sniff))
        .with_state(chaster)
}

async fn no_store(mut response: Response) -> Response {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
}

async fn no_sniff(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

async fn main_page() -> ([(header::HeaderName, &'static str); 2], Html<&'static str>) {
    (
        [
            (
                header::CONTENT_SECURITY_POLICY,
                "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
                 base-uri 'none'; frame-ancestors https://chaster.app https://*.chaster.app",
            ),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        Html(include_str!("../web/index.html")),
    )
}

async fn configuration_page() -> ([(header::HeaderName, &'static str); 2], Html<&'static str>) {
    let (headers, _) = main_page().await;
    (headers, Html(include_str!("../web/config.html")))
}

async fn configuration_script() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../web/config.js"),
    )
}

async fn app_script() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
        include_str!("../web/app.js"),
    )
}

async fn stylesheet() -> ([(header::HeaderName, &'static str); 1], &'static str) {
    (
        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("../web/style.css"),
    )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionRequest {
    main_token: String,
}

// Read only the role and configuration container; never forward upstream lock or user data.
#[derive(Deserialize)]
struct SessionUpstream {
    role: Role,
    #[serde(default)]
    session: Option<SessionConfig>,
}

#[derive(Deserialize)]
struct SessionConfig {
    #[serde(default)]
    config: serde_json::Value,
}

#[derive(Serialize)]
struct SessionView {
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    today: Option<configuration::Today>,
    // Only the validated, typed Bedtime schedule—not the Chaster config object.
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule: Option<configuration::Schedule>,
}

impl SessionUpstream {
    fn into_view(self, now: chrono::DateTime<chrono::Utc>) -> SessionView {
        let schedule = self
            .session
            .and_then(|session| session.config.get("bedtime").cloned())
            .and_then(|value| serde_json::from_value::<configuration::Schedule>(value).ok());
        let today = schedule.as_ref().and_then(|schedule| schedule.today(now));
        SessionView {
            role: self.role,
            schedule: schedule.filter(|_| today.is_some()),
            today,
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Role {
    Wearer,
    Keyholder,
}

async fn session(
    State(chaster): State<Chaster>,
    request: Result<Json<SessionRequest>, JsonRejection>,
) -> Result<impl IntoResponse, StatusCode> {
    let Json(request) = request.map_err(|error| error.status())?;
    let token = &request.main_token;
    if token.is_empty()
        || matches!(token.as_str(), "." | "..")
        || token.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(StatusCode::BAD_REQUEST);
    }
    let developer_token = chaster
        .developer_token
        .as_deref()
        .ok_or(StatusCode::SERVICE_UNAVAILABLE)?;

    let mut url = chaster.sessions_url;
    url.path_segments_mut()
        .expect("Chaster API URL supports path segments")
        .pop_if_empty()
        .push(token);
    let upstream = chaster
        .client
        .get(url)
        .bearer_auth(developer_token)
        .send()
        .await
        .map_err(|_| StatusCode::BAD_GATEWAY)?;
    match upstream.status() {
        StatusCode::OK => upstream
            .json::<SessionUpstream>()
            .await
            .map(|upstream| Json(upstream.into_view(chrono::Utc::now())))
            .map_err(|_| StatusCode::BAD_GATEWAY),
        StatusCode::BAD_REQUEST
        | StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::NOT_FOUND => Err(StatusCode::UNAUTHORIZED),
        _ => Err(StatusCode::BAD_GATEWAY),
    }
}

mod announcements;
mod claims;
mod configuration;
mod crypto;
mod enforcement;
mod lights;
mod punishments;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;
