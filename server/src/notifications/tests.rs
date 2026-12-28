use super::*;
use crate::{
    api::{App, router},
    lifecycle::Tracker,
    state::{Connection, Phase},
    storage,
};
use axum::{
    body::Body,
    http::{Method, Request, StatusCode},
};
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

const ENV: Environment = Environment::Sandbox;

async fn request(db: &SqlitePool, path: &str, method: Method, body: Value) -> StatusCode {
    let (_, states) = watch::channel(std::sync::Arc::new(PrinterState::default()));
    let app = router(
        App {
            db: db.clone(),
            states,
            environment: Some(ENV),
            camera: None,
            stop: CancellationToken::new(),
        },
        "test",
    );
    let req = Request::builder()
        .method(method)
        .uri(format!("/api/v1/{path}"))
        .header("Authorization", "Bearer test")
        .header("Content-Type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    app.oneshot(req).await.unwrap().status()
}

async fn register(db: &SqlitePool, id: &str, token: u8, prefs: Value) {
    let status=request(db,"devices",Method::POST,json!({
        "device_id":id,"token":hex::encode([token;32]),"environment":"sandbox","preferences":prefs
    })).await;
    assert_eq!(status, 200);
}

async fn step(db: &SqlitePool, tracker: &mut Tracker, state: &mut PrinterState, phase: Phase) {
    state.print.state = phase;
    state.connection_state = Connection::Connected;
    let changes = tracker.observe(state, Utc::now());
    if changes.checkpoint {
        storage::save(db, tracker, state, &changes, Some(ENV))
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn retains_one_completion_across_restarts_retries_and_token_rotation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("outbox.sqlite");
    let db = storage::open(&path).await.unwrap();
    let id = Uuid::new_v4().to_string();
    register(&db, &id, 1, json!({})).await;
    register(
        &db,
        &Uuid::new_v4().to_string(),
        2,
        json!({"completed":false}),
    )
    .await;
    let mut state = PrinterState::new("A1", "A1", false);
    let mut tracker = Tracker::default();
    step(&db, &mut tracker, &mut state, Phase::Preparing).await;
    step(&db, &mut tracker, &mut state, Phase::Completed).await;
    db.close().await;
    let db = storage::open(&path).await.unwrap();
    let mut tracker = storage::restore(&db, &mut state).await.unwrap();
    step(&db, &mut tracker, &mut state, Phase::Completed).await;
    let now = Utc::now().timestamp();
    assert!(
        next(&db, Environment::Production, now)
            .await
            .unwrap()
            .is_none()
    );
    let delivery = next(&db, ENV, now).await.unwrap().unwrap();
    assert_eq!(delivery.device_id, id);
    assert_eq!(delivery.payload["job_id"], 1);
    assert_eq!(delivery.kind, "completed");
    finish(&db, ENV, &delivery, Outcome::Retry(60), now)
        .await
        .unwrap();
    assert!(next(&db, ENV, now + 5).await.unwrap().is_none());
    register(&db, &id, 3, json!({})).await;
    let retry = next(&db, ENV, now + 120).await.unwrap().unwrap();
    assert_eq!(retry.apns_id, delivery.apns_id);
    assert_eq!(retry.attempts, 1);
    assert_eq!(retry.token, hex::encode([3; 32]));
    finish(&db, ENV, &retry, Outcome::Accepted, now + 120)
        .await
        .unwrap();
    assert!(next(&db, ENV, now + 120).await.unwrap().is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM outbox")
            .fetch_one(&db)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn controls_device_registration_notifications_and_invalid_tokens() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("devices.sqlite"))
        .await
        .unwrap();
    let id = Uuid::new_v4().to_string();
    let path = format!("devices/{id}/test");
    let wrong_env = json!({"device_id":id,"token":"a".repeat(64),"environment":"production"});
    assert_eq!(request(&db, "devices", Method::POST, wrong_env).await, 400);
    assert_eq!(request(&db, &path, Method::POST, Value::Null).await, 404);
    register(&db, &id, 1, json!({})).await;
    assert_eq!(request(&db, &path, Method::POST, Value::Null).await, 202);
    let now = Utc::now().timestamp();
    let msg = next(&db, ENV, now).await.unwrap().unwrap();
    assert_eq!(msg.kind, "test");
    finish(&db, ENV, &msg, Outcome::RemoveToken, now)
        .await
        .unwrap();
    assert_eq!(request(&db, &path, Method::POST, Value::Null).await, 404);
    register(&db, &id, 2, json!({})).await;
    assert_eq!(
        request(&db, &format!("devices/{id}"), Method::DELETE, Value::Null).await,
        204
    );
    assert_eq!(request(&db, &path, Method::POST, Value::Null).await, 404);
}

#[tokio::test]
async fn prefers_one_filament_alert_and_suppresses_intentional_pauses() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("filament.sqlite"))
        .await
        .unwrap();
    register(&db, &Uuid::new_v4().to_string(), 4, json!({})).await;
    let mut state = PrinterState::default();
    let mut tracker = Tracker::default();
    step(&db, &mut tracker, &mut state, Phase::Printing).await;
    state.alerts.stage = Some(16);
    step(&db, &mut tracker, &mut state, Phase::Paused).await;
    let later = Utc::now().timestamp() + 10;
    assert!(next(&db, ENV, later).await.unwrap().is_none());
    state.alerts.stage = None;
    step(&db, &mut tracker, &mut state, Phase::Printing).await;
    step(&db, &mut tracker, &mut state, Phase::Paused).await;
    assert_eq!(next(&db, ENV, later).await.unwrap().unwrap().kind, "paused");
    state.alerts.filament_required = true;
    step(&db, &mut tracker, &mut state, Phase::Paused).await;
    step(&db, &mut tracker, &mut state, Phase::Paused).await;
    let delivery = next(&db, ENV, later).await.unwrap().unwrap();
    assert_eq!(delivery.kind, "filament");
    finish(&db, ENV, &delivery, Outcome::Accepted, later)
        .await
        .unwrap();
    assert!(next(&db, ENV, later).await.unwrap().is_none());
}
