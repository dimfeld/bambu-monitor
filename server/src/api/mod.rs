mod camera;
mod devices;
mod history;

use std::{convert::Infallible, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{DefaultBodyLimit, Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{
        Html, IntoResponse, Response, Sse,
        sse::{Event, KeepAlive},
    },
    routing::{delete, get, post, put},
};
use futures_util::Stream;
use serde_json::json;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tower_http::timeout::TimeoutLayer;

use crate::state::PrinterState;

#[derive(Clone)]
pub struct App {
    pub environment: Option<crate::notifications::Environment>,
    pub db: sqlx::SqlitePool,
    pub camera: Option<crate::printer::camera::Camera>,
    pub states: watch::Receiver<Arc<PrinterState>>,
    pub stop: CancellationToken,
}

pub fn router(app: App, token: &str) -> Router {
    let digest: [u8; 32] = Sha256::digest(token.as_bytes()).into();
    let api = Router::new()
        .route("/status", get(status))
        .route("/devices", post(devices::register))
        .route(
            "/devices/{id}/activities/{activity}",
            put(devices::activity).delete(devices::remove_activity),
        )
        .route("/devices/{id}", delete(devices::unregister))
        .route("/devices/{id}/test", post(devices::test))
        .route("/history", get(history::list))
        .route("/history/{id}", get(history::detail))
        .route("/events", get(events))
        .route("/camera/snapshot", get(camera::snapshot))
        .route("/camera/stream", get(camera::stream))
        .route_layer(middleware::from_fn_with_state(digest, authorize))
        .layer(DefaultBodyLimit::max(16 * 1024))
        .with_state(app.clone());

    Router::new()
        .route("/", get(async || {
            (
                [
                    (header::CACHE_CONTROL, "no-store"),
                    (header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; img-src blob:; connect-src 'self'; base-uri 'none'; frame-ancestors 'none'"),
                    (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
                ],
                Html(include_str!("../../assets/dashboard.html")),
            )
        }))
        .route("/dashboard/status", get(status))
        .route("/dashboard/camera/snapshot", get(camera::snapshot))
        .route_layer(middleware::from_fn(no_store))
        .with_state(app)
        .route("/healthz", get(async || Json(json!({"healthy":true}))))
        .nest("/api/v1", api)
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(15),
        ))
}

async fn no_store(req: Request, next: Next) -> Response {
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn authorize(State(digest): State<[u8; 32]>, req: Request, next: Next) -> Response {
    let valid = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .is_some_and(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && bool::from(digest.ct_eq(&Sha256::digest(token.as_bytes())[..]))
        });
    if !valid {
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Bearer")],
            Json(json!({"error":"Invalid or missing API token"})),
        )
            .into_response();
    }
    let mut response = next.run(req).await;
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
    response
}

async fn status(State(app): State<App>) -> Response {
    Json(app.states.borrow().as_ref()).into_response()
}

async fn events(State(app): State<App>) -> impl IntoResponse {
    (
        [("x-accel-buffering", "no")],
        Sse::new(snapshots(app)).keep_alive(KeepAlive::new().interval(Duration::from_secs(15))),
    )
}

fn snapshots(mut app: App) -> impl Stream<Item = Result<Event, Infallible>> {
    async_stream::stream! {
        loop {
            let snapshot = app.states.borrow_and_update().clone();
            let event = Event::default().event("printer_state")
                .id(snapshot.revision.to_string()).json_data(snapshot.as_ref())
                .expect("a normalized printer state is JSON serializable");
            yield Ok(event);
            tokio::select! {
                _ = app.stop.cancelled() => break,
                changed = app.states.changed() => if changed.is_err() { break },
            }
        }
    }
}

pub enum ApiError {
    Invalid(&'static str),
    Missing,
    Disabled,
    Storage(sqlx::Error),
}

impl From<sqlx::Error> for ApiError {
    fn from(e: sqlx::Error) -> Self {
        Self::Storage(e)
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let (code, reason) = match self {
            Self::Invalid(message) => (StatusCode::BAD_REQUEST, message),
            Self::Disabled => (
                StatusCode::SERVICE_UNAVAILABLE,
                "APNs is disabled on this server",
            ),
            Self::Missing => (StatusCode::NOT_FOUND, "No such record"),
            Self::Storage(error) => {
                tracing::error!(%error, "API database request failed");
                (StatusCode::SERVICE_UNAVAILABLE, "Database unavailable")
            }
        };
        (code, Json(json!({"error":reason}))).into_response()
    }
}
