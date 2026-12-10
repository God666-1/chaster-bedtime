use std::{env, net::SocketAddr, time::Duration};

use axum::{
    Json, Router,
    extract::{
        DefaultBodyLimit, Query, State,
        rejection::{JsonRejection, QueryRejection},
    },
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
    if env::var("BEDTIME_LOG_LEVEL").is_ok_and(|level| level.eq_ignore_ascii_case("debug")) {
        logging::set_debug(true);
    }
    spawn_log_signal_handlers()?;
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

fn spawn_log_signal_handlers() -> Result<(), std::io::Error> {
    use tokio::signal::unix::{SignalKind, signal};
    let mut enable = signal(SignalKind::user_defined1())?;
    let mut disable = signal(SignalKind::user_defined2())?;
    tokio::spawn(async move {
        loop {
            tokio::select! {
                Some(()) = enable.recv() => logging::set_debug(true),
                Some(()) = disable.recv() => logging::set_debug(false),
                else => break,
            }
        }
    });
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
        .route("/blueprint.yaml", get(blueprint))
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

// Read only the role, participant verification, and configuration container;
// never forward upstream lock or user data.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionUpstream {
    role: Role,
    #[serde(default)]
    user_id: Option<String>,
    #[serde(default)]
    session: Option<SessionConfig>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SessionConfig {
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default)]
    slug: Option<String>,
    #[serde(default)]
    lock: Option<SessionLock>,
    #[serde(default)]
    config: serde_json::Value,
}

#[derive(Deserialize)]
struct SessionLock {
    #[serde(rename = "_id", default)]
    id: Option<String>,
    #[serde(default)]
    user: Option<SessionParticipant>,
    #[serde(default)]
    keyholder: Option<SessionParticipant>,
}

#[derive(Deserialize)]
struct SessionParticipant {
    #[serde(rename = "_id", default)]
    id: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct HomeAssistantView {
    lock_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    secret: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_light_change_at: Option<String>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionView {
    role: Role,
    #[serde(skip_serializing_if = "Option::is_none")]
    today: Option<configuration::Today>,
    // Only the validated, typed Bedtime schedule—not the Chaster config object.
    #[serde(skip_serializing_if = "Option::is_none")]
    schedule: Option<configuration::Schedule>,
    #[serde(skip_serializing_if = "Option::is_none")]
    home_assistant: Option<HomeAssistantView>,
}

impl SessionUpstream {
    #[cfg(test)]
    fn into_view(self, now: chrono::DateTime<chrono::Utc>) -> SessionView {
        self.into_view_for_session(now, None, None, None)
    }

    fn into_view_for_session(
        self,
        now: chrono::DateTime<chrono::Utc>,
        master_key: Option<&[u8; 32]>,
        expected_slug: Option<&str>,
        light_states: Option<&lights::LightStates>,
    ) -> SessionView {
        let user_id = self.user_id.as_deref().filter(|s| lights::safe_id(s));
        let session = self.session;
        let home_assistant = session.as_ref().and_then(|session| {
            let key = master_key?;
            let slug = expected_slug?;
            if session.slug.as_deref() != Some(slug) {
                return None;
            }
            let session_id = session
                .session_id
                .as_deref()
                .filter(|s| lights::safe_id(s))?;
            let lock = session.lock.as_ref()?;
            let lock_id = lock.id.as_deref().filter(|s| lights::safe_id(s))?;
            let actor = match self.role {
                Role::Wearer => lock.user.as_ref()?.id.as_deref(),
                Role::Keyholder => lock.keyholder.as_ref()?.id.as_deref(),
            };
            if actor != user_id || user_id.is_none() {
                return None;
            }
            let secret = session
                .config
                .get("homeAssistantSecretEncrypted")
                .and_then(|v| v.as_str())
                .and_then(|ciphertext| crypto::decrypt(key, session_id, ciphertext))
                .filter(|s| configuration::valid_secret(s));
            let last_light_change_at = secret.as_deref().and_then(|secret| {
                light_states?
                    .last_light_change(
                        lock_id,
                        session_id,
                        crypto::plain_fingerprint(secret),
                        std::time::Instant::now(),
                    )
                    .map(|at| at.to_rfc3339())
            });
            Some(HomeAssistantView {
                lock_id: lock_id.to_owned(),
                secret,
                last_light_change_at,
            })
        });
        let schedule = session
            .and_then(|session| session.config.get("bedtime").cloned())
            .and_then(|value| serde_json::from_value::<configuration::Schedule>(value).ok());
        let today = schedule.as_ref().and_then(|schedule| schedule.today(now));
        SessionView {
            role: self.role,
            schedule: schedule.filter(|_| today.is_some()),
            today,
            home_assistant,
        }
    }
}

#[derive(Deserialize)]
struct BlueprintQuery {
    lock_id: Option<String>,
    secret: Option<String>,
}

async fn blueprint(
    query: Result<Query<BlueprintQuery>, QueryRejection>,
) -> Result<impl IntoResponse, StatusCode> {
    let Query(query) = query.map_err(|_| StatusCode::BAD_REQUEST)?;
    let lock_id = match query.lock_id.as_deref() {
        Some(value) if lights::safe_id(value) => value,
        Some(_) => return Err(StatusCode::BAD_REQUEST),
        None => "YOUR_LOCK_ID",
    };
    let secret = match query.secret.as_deref() {
        Some(value) if configuration::valid_secret(value) => value,
        Some(_) => return Err(StatusCode::BAD_REQUEST),
        None => "YOUR_PER_LOCK_SECRET",
    };
    let body = format!(
        r#"blueprint:
  name: Notify Chaster on light change
  description: >
    Automatically triggers whenever any light entity changes between on and off,
    and sends a POST request with a SHA-256 obfuscated entity ID.
  domain: automation
  input:
    rest_command_action:
      name: REST Command Action
      description: The rest_command action configured in configuration.yaml.
      default: rest_command.light_state_webhook
      selector:
        text:
    hash_salt:
      name: Hash Salt (Optional)
      description: >
        Secret salt mixed into the SHA-256 hash so external callers cannot
        reverse-lookup common entity_ids.
      default: ""
      selector:
        text:
    lock_id:
      name: Lock ID
      description: Value sent in the JSON payload as lock_id.
      default: "{lock_id}"
      selector:
        text:
    secret:
      name: Secret
      description: Value sent in the JSON payload as secret.
      default: "{secret}"
      selector:
        text:

mode: parallel
max: 50

variables:
  hash_salt_var: !input hash_salt
  lock_id_var: !input lock_id
  secret_var: !input secret

triggers:
  - trigger: event
    event_type: state_changed

conditions:
  - condition: template
    value_template: >
      {{% set eid = trigger.event.data.entity_id | default('') %}}
      {{% set old_s = trigger.event.data.old_state.state if trigger.event.data.old_state is not none else '' %}}
      {{% set new_s = trigger.event.data.new_state.state if trigger.event.data.new_state is not none else '' %}}
      {{{{
        eid.startswith('light.')
        and old_s != new_s
        and new_s in ['on', 'off']
      }}}}

actions:
  - alias: Send POST with obfuscated light ID
    action: !input rest_command_action
    data:
      payload: >
        {{% set raw_id = trigger.event.data.entity_id %}}
        {{% set obfuscated_id = (hash_salt_var ~ raw_id) | sha256 %}}
        {{{{
          {{
            "entity_id": obfuscated_id,
            "new_state": trigger.event.data.new_state.state,
            "lock_id": lock_id_var,
            "secret": secret_var
          }} | to_json
        }}}}
"#
    );
    Ok((
        [
            (header::CONTENT_TYPE, "text/yaml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
            (header::REFERRER_POLICY, "no-referrer"),
        ],
        body,
    ))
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
        StatusCode::OK => {
            let upstream = upstream
                .json::<SessionUpstream>()
                .await
                .map_err(|_| StatusCode::BAD_GATEWAY)?;
            let states = chaster.light_states.lock().await;
            Ok(Json(upstream.into_view_for_session(
                chrono::Utc::now(),
                chaster.master_key.as_ref(),
                chaster.extension_slug.as_deref(),
                Some(&states),
            )))
        }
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
mod logging;
mod punishments;
#[cfg(test)]
mod session_tests;
#[cfg(test)]
mod tests;
