//! The HTTP interface: what the phones send, what they get back, and what is refused.

use crate::push::Push;
use crate::store::{self, CODE_SECONDS, Device, Join, Poke, Store};
use axum::extract::{DefaultBodyLimit, FromRequestParts, State};
use axum::http::request::Parts;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::net::IpAddr;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use tower_http::timeout::TimeoutLayer;
use tower_http::trace::TraceLayer;

const BODY_LIMIT: usize = 256 * 1024;
const MAX_PLOTS: usize = 1_000;
/// More than the app uses, so that a new land does not need a new server.
const GARDEN_CELLS: u16 = 500;
/// Phones that one network can register in a day, so that a stranger cannot take every place at once.
const REGISTRATIONS_PER_ADDRESS: u32 = 50;
/// Attempts per minute. Carriers put thousands of phones behind one IPv4 address, so only the limit
/// per phone is tight. With 2^30 codes, the total only has to stop a crowd.
const CODE_CALLS_PER_DEVICE: u32 = 10;
const GUESSES_PER_ADDRESS: u32 = 600;
const GUESSES_IN_TOTAL: u32 = 30_000;
/// The app needs about 20 a minute while it waits for a partner.
const SYNCS_PER_DEVICE: u32 = 60;
const DAY_SECONDS: i64 = 24 * 60 * 60;
const MAX_DAY_ML: u32 = 10_000;

type Clock = Arc<dyn Fn() -> i64 + Send + Sync>;

#[derive(Clone)]
pub struct App {
    store: Arc<Mutex<Store>>,
    push: Option<Push>,
    clock: Clock,
    attempts: Arc<Mutex<Attempts>>,
    registrations: Arc<Mutex<Attempts>>,
}

/// What was tried in the current minute or day.
#[derive(Default)]
struct Attempts {
    window: i64,
    counts: HashMap<String, u32>,
}

/// How a day is going. Nothing else about a person leaves their phone.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub name: String,
    pub animal: String,
    pub drunk_ml: u32,
    pub target_ml: u32,
    pub streak: u32,
    pub last_drink_at: Option<i64>,
    pub day_ends_at: i64,
}

/// One plot. Without an item it has been emptied.
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Plot {
    pub month: String,
    pub cell: u16,
    pub item: Option<String>,
    pub fullness: u8,
    pub mine: bool,
}

/// With `merge`, plots that are already taken stay as they are.
#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SyncRequest {
    pub status: Status,
    pub couple: Option<i64>,
    #[serde(default)]
    pub since: i64,
    #[serde(default)]
    pub merge: bool,
    #[serde(default)]
    pub plots: Vec<Plot>,
    pub push_token: Option<String>,
}

#[derive(Debug, Default, Serialize)]
pub struct SyncResponse {
    pub couple: Option<i64>,
    pub rev: i64,
    pub partner: Option<Partner>,
    pub plots: Vec<Plot>,
    pub poked_at: Option<i64>,
    pub poke_wait_seconds: i64,
}

#[derive(Debug, Serialize)]
pub struct Partner {
    #[serde(flatten)]
    pub status: Status,
}

#[derive(Deserialize)]
struct JoinRequest {
    code: String,
}

#[derive(Debug)]
pub enum ApiError {
    Invalid(&'static str),
    Unauthorized,
    WrongCode,
    AlreadyPaired,
    NotPaired,
    Full,
    TooMany { wait_seconds: i64 },
    Internal(String),
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (status, code, detail) = match self {
            Self::Invalid(detail) => (StatusCode::UNPROCESSABLE_ENTITY, "invalid", Some(detail)),
            Self::Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized", None),
            Self::WrongCode => (StatusCode::NOT_FOUND, "wrong_code", None),
            Self::AlreadyPaired => (StatusCode::CONFLICT, "already_paired", None),
            Self::NotPaired => (StatusCode::CONFLICT, "not_paired", None),
            Self::Full => (StatusCode::SERVICE_UNAVAILABLE, "full", None),
            Self::TooMany { wait_seconds } => {
                let body = Json(json!({ "error": "too_soon", "wait_seconds": wait_seconds }));
                let retry = [(header::RETRY_AFTER, wait_seconds.to_string())];
                return (StatusCode::TOO_MANY_REQUESTS, retry, body).into_response();
            }
            Self::Internal(cause) => {
                tracing::error!(cause, "request failed");
                (StatusCode::INTERNAL_SERVER_ERROR, "internal", None)
            }
        };
        (status, Json(json!({ "error": code, "detail": detail }))).into_response()
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

impl From<getrandom::Error> for ApiError {
    fn from(error: getrandom::Error) -> Self {
        Self::Internal(error.to_string())
    }
}

impl App {
    pub fn new(store: Store, push: Option<Push>, clock: Clock) -> Self {
        Self {
            store: Arc::new(Mutex::new(store)),
            push,
            clock,
            attempts: Arc::default(),
            registrations: Arc::default(),
        }
    }

    pub fn router(self) -> Router {
        Router::new()
            .route("/healthz", get(health))
            .route("/v1/devices", post(register))
            .route("/v1/device", delete(forget))
            .route("/v1/invites", post(invite))
            .route("/v1/couple", post(join))
            .route("/v1/sync", post(sync))
            .route("/v1/pokes", post(poke))
            .layer(DefaultBodyLimit::max(BODY_LIMIT))
            .layer(TimeoutLayer::with_status_code(
                StatusCode::REQUEST_TIMEOUT,
                Duration::from_secs(15),
            ))
            .layer(TraceLayer::new_for_http())
            .with_state(self)
    }

    fn now(&self) -> i64 {
        (self.clock)()
    }

    async fn with_store<T: Send + 'static>(
        &self,
        work: impl FnOnce(&mut Store) -> rusqlite::Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let store = Arc::clone(&self.store);
        tokio::task::spawn_blocking(move || {
            work(&mut store.lock().unwrap_or_else(PoisonError::into_inner))
        })
        .await
        .map_err(|error| ApiError::Internal(error.to_string()))?
        .map_err(ApiError::from)
    }

    fn spend_attempt(&self, key: String, limit: u32) -> Result<(), ApiError> {
        spend(&self.attempts, 60, self.now(), key, limit)
    }
}

fn spend(
    attempts: &Mutex<Attempts>,
    window_seconds: i64,
    now: i64,
    key: String,
    limit: u32,
) -> Result<(), ApiError> {
    let window = now.div_euclid(window_seconds);
    let mut attempts = attempts.lock().unwrap_or_else(PoisonError::into_inner);
    if attempts.window != window {
        *attempts = Attempts {
            window,
            counts: HashMap::new(),
        };
    }
    let count = attempts.counts.entry(key).or_default();
    if *count >= limit {
        return Err(ApiError::TooMany {
            wait_seconds: window_seconds - now.rem_euclid(window_seconds),
        });
    }
    *count += 1;
    Ok(())
}

impl FromRequestParts<App> for Device {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Self, ApiError> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .ok_or(ApiError::Unauthorized)?
            .to_owned();
        let now = app.now();
        app.with_store(move |store| store.authenticate(&token, now))
            .await?
            .ok_or(ApiError::Unauthorized)
    }
}

async fn health(State(app): State<App>) -> Result<StatusCode, ApiError> {
    app.with_store(|store| store.check()).await?;
    Ok(StatusCode::NO_CONTENT)
}

/// The caller's network, as the reverse proxy reports it in `X-Real-IP`. One IPv6 customer owns a
/// whole /64, so that counts as one. Without the header, all callers share one network.
fn network(headers: &HeaderMap) -> String {
    let address = headers
        .get("x-real-ip")
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<IpAddr>().ok())
        .map(|address| address.to_canonical());
    match address {
        Some(IpAddr::V6(address)) => format!("{:x}", address.to_bits() >> 64),
        Some(IpAddr::V4(address)) => address.to_string(),
        None => "unknown".to_owned(),
    }
}

async fn register(State(app): State<App>, headers: HeaderMap) -> Result<Response, ApiError> {
    let now = app.now();
    spend(
        &app.registrations,
        DAY_SECONDS,
        now,
        network(&headers),
        REGISTRATIONS_PER_ADDRESS,
    )?;
    let token = store::new_token()?;
    let saved = token.clone();
    if !app
        .with_store(move |store| store.register(&saved, now))
        .await?
    {
        tracing::warn!("no room for another device");
        return Err(ApiError::Full);
    }
    Ok((StatusCode::CREATED, Json(json!({ "token": token }))).into_response())
}

async fn forget(State(app): State<App>, device: Device) -> Result<StatusCode, ApiError> {
    app.with_store(move |store| store.forget(device)).await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn invite(State(app): State<App>, device: Device) -> Result<Response, ApiError> {
    app.spend_attempt(format!("code {}", device.id), CODE_CALLS_PER_DEVICE)?;
    let code = store::new_code()?;
    let (saved, now) = (code.clone(), app.now());
    if !app
        .with_store(move |store| store.invite(device, &saved, now))
        .await?
    {
        return Err(ApiError::AlreadyPaired);
    }
    let body = json!({ "code": code, "expires_in_seconds": CODE_SECONDS });
    Ok((StatusCode::CREATED, Json(body)).into_response())
}

async fn join(
    State(app): State<App>,
    device: Device,
    headers: HeaderMap,
    Json(request): Json<JoinRequest>,
) -> Result<StatusCode, ApiError> {
    app.spend_attempt(format!("code {}", device.id), CODE_CALLS_PER_DEVICE)?;
    let network = network(&headers);
    app.spend_attempt(format!("guess {network}"), GUESSES_PER_ADDRESS)?;
    app.spend_attempt("guess".to_owned(), GUESSES_IN_TOTAL)?;
    let code = request.code.trim().to_ascii_uppercase();
    let now = app.now();
    match app
        .with_store(move |store| store.join(device, &code, now))
        .await?
    {
        Join::Paired => Ok(StatusCode::NO_CONTENT),
        Join::AlreadyPaired => Err(ApiError::AlreadyPaired),
        Join::WrongCode => Err(ApiError::WrongCode),
    }
}

async fn sync(
    State(app): State<App>,
    device: Device,
    Json(request): Json<SyncRequest>,
) -> Result<Json<SyncResponse>, ApiError> {
    app.spend_attempt(format!("sync {}", device.id), SYNCS_PER_DEVICE)?;
    let now = app.now();
    check(&request, now).map_err(ApiError::Invalid)?;
    app.with_store(move |store| store.sync(device, &request, now))
        .await
        .map(Json)
}

async fn poke(State(app): State<App>, device: Device) -> Result<StatusCode, ApiError> {
    let now = app.now();
    match app.with_store(move |store| store.poke(device, now)).await? {
        Poke::NotPaired => Err(ApiError::NotPaired),
        Poke::TooSoon { wait_seconds } => Err(ApiError::TooMany { wait_seconds }),
        Poke::Sent { push_token } => {
            if let (Some(push), Some(push_token)) = (app.push.clone(), push_token) {
                tokio::spawn(async move {
                    if push.wake(&push_token).await {
                        return;
                    }
                    if let Err(error) = app
                        .with_store(move |store| store.drop_push_token(&push_token))
                        .await
                    {
                        tracing::error!(?error, "could not drop a dead push token");
                    }
                });
            }
            Ok(StatusCode::NO_CONTENT)
        }
    }
}

fn check(request: &SyncRequest, now: i64) -> Result<(), &'static str> {
    let status = &request.status;
    let name_length = status.name.chars().count();
    if !(1..=20).contains(&name_length)
        || status.name.trim() != status.name
        || status.name.chars().any(char::is_control)
    {
        return Err("name");
    }
    if status.animal.len() > 60 || !status.animal.bytes().all(|byte| byte.is_ascii_graphic()) {
        return Err("animal");
    }
    if status.drunk_ml > MAX_DAY_ML || status.target_ml > MAX_DAY_ML || status.streak > 100_000 {
        return Err("status");
    }
    let soon = 0..=now + 2 * DAY_SECONDS;
    if !soon.contains(&status.day_ends_at)
        || status.last_drink_at.is_some_and(|at| !soon.contains(&at))
    {
        return Err("time");
    }
    if request
        .push_token
        .as_ref()
        .is_some_and(|token| token.is_empty() || token.len() > 4_096)
    {
        return Err("push_token");
    }
    if request.since < 0 || request.plots.len() > MAX_PLOTS {
        return Err("plots");
    }
    let next_year = 1970 + now / 31_556_952 + 1;
    if request.plots.iter().all(|plot| is_plot(plot, next_year)) {
        Ok(())
    } else {
        Err("plots")
    }
}

fn is_plot(plot: &Plot, next_year: i64) -> bool {
    let month = plot.month.as_bytes();
    let is_month = month.len() == 7
        && month[4] == b'-'
        && month
            .iter()
            .enumerate()
            .all(|(at, byte)| at == 4 || byte.is_ascii_digit())
        && plot.month[..4]
            .parse()
            .is_ok_and(|year: i64| (2025..=next_year).contains(&year))
        && plot.month[5..]
            .parse()
            .is_ok_and(|number: u8| (1..=12).contains(&number));
    is_month
        && plot.cell < GARDEN_CELLS
        && (1..=3).contains(&plot.fullness)
        && plot.item.as_ref().is_none_or(|item| {
            (1..=40).contains(&item.len())
                && item
                    .bytes()
                    .all(|byte| byte.is_ascii_uppercase() || byte == b'_')
        })
}
