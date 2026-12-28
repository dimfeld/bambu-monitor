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

#[tokio::test]
async fn schedules_start_updates_coalescing_rotation_and_end_independently() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("live.sqlite");
    let db = storage::open(&path).await.unwrap();
    let device = Uuid::new_v4().to_string();
    let status = request(
        &db,
        "devices",
        Method::POST,
        json!({
            "device_id":device,"token":"11".repeat(32),"push_to_start_token":"22".repeat(32),
            "environment":"sandbox","preferences":{"live_activities":true,"completed":false}
        }),
    )
    .await;
    assert_eq!(status, 200);
    let mut s = PrinterState::new("A1", "Bambu A1", false);
    let mut t = Tracker::default();
    s.print.filename = Some("Tower".into());
    step(&db, &mut t, &mut s, Phase::Preparing).await;
    let now = Utc::now().timestamp();
    assert!(next(&db, ENV, now).await.unwrap().is_none());
    let start = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(start.token, "22".repeat(32));
    assert_eq!(start.payload["aps"]["attributes-type"], "PrintAttributes");
    assert_eq!(start.payload["aps"]["attributes"]["jobID"], 1);
    assert_eq!(start.payload["aps"]["input-push-token"], 1);
    assert_eq!(start.payload["aps"]["event"], "start");
    let reg = json!({
        "device_id":device,"token":"11".repeat(32),"push_to_start_token":"55".repeat(32),
        "environment":"sandbox","preferences":{"live_activities":true,"completed":false}
    });
    assert_eq!(request(&db, "devices", Method::POST, reg).await, 200);
    finish(&db, ENV, &start, Outcome::RemoveToken, now)
        .await
        .unwrap();
    let start = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(start.token, "55".repeat(32));
    finish(&db, ENV, &start, Outcome::Accepted, now)
        .await
        .unwrap();
    let route = format!("devices/{device}/activities/ABC-123");
    let activity = |token: &str| json!({"job_id":1,"token":token.repeat(32)});
    assert_eq!(request(&db, &route, Method::PUT, activity("33")).await, 204);
    s.print.progress_percent = Some(30);
    s.print.estimated_completion_at = chrono::DateTime::from_timestamp(now + 1200, 0);
    step(&db, &mut t, &mut s, Phase::Printing).await;
    let update = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(update.payload["aps"]["event"], "update");
    assert_eq!(update.payload["aps"]["content-state"]["eta"], now + 1200);
    assert_eq!(update.priority, 5);
    assert_eq!(update.token, "33".repeat(32));
    finish(&db, ENV, &update, Outcome::Accepted, now)
        .await
        .unwrap();
    db.close().await;
    let db = storage::open(&path).await.unwrap();
    let mut t = storage::restore(&db, &mut s).await.unwrap();
    s.print.progress_percent = Some(31);
    step(&db, &mut t, &mut s, Phase::Printing).await;
    assert!(next(&db, ENV, now + 10).await.unwrap().is_none());
    s.print.progress_percent = Some(32);
    step(&db, &mut t, &mut s, Phase::Printing).await;
    let in_flight = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(request(&db, &route, Method::PUT, activity("44")).await, 204);
    finish(&db, ENV, &in_flight, Outcome::RemoveToken, now)
        .await
        .unwrap();
    let rotated = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(rotated.token, "44".repeat(32));
    s.alerts.stage = Some(16);
    step(&db, &mut t, &mut s, Phase::Paused).await;
    let pause = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(pause.priority, 10);
    assert_eq!(pause.payload["aps"]["content-state"]["state"], "paused");
    s.print.progress_percent = Some(100);
    step(&db, &mut t, &mut s, Phase::Completed).await;
    let end = next(&db, ENV, now + 10).await.unwrap().unwrap();
    assert_eq!(end.payload["aps"]["event"], "end");
    assert_eq!(end.payload["aps"]["content-state"]["state"], "completed");
    finish(&db, ENV, &end, Outcome::Accepted, now)
        .await
        .unwrap();
    assert!(next(&db, ENV, now + 10).await.unwrap().is_none());
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM live_activities")
            .fetch_one(&db)
            .await
            .unwrap(),
        0
    );
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM devices")
            .fetch_one(&db)
            .await
            .unwrap(),
        1
    );
}

#[tokio::test]
async fn a_locally_started_activity_cancels_the_remote_start_and_dismissal_stops_updates() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("live.sqlite"))
        .await
        .unwrap();
    let device = Uuid::new_v4().to_string();
    let reg = json!({"device_id":device,"token":"11".repeat(32),"push_to_start_token":"22".repeat(32),
        "environment":"sandbox","preferences":{"live_activities":true}});
    assert_eq!(request(&db, "devices", Method::POST, reg).await, 200);
    let mut s = PrinterState::default();
    let mut t = Tracker::default();
    step(&db, &mut t, &mut s, Phase::Preparing).await;
    let route = format!("devices/{device}/activities/local");
    let info = json!({"job_id":1,"token":"33".repeat(32)});
    assert_eq!(request(&db, &route, Method::PUT, info).await, 204);
    step(&db, &mut t, &mut s, Phase::Printing).await;
    let now = Utc::now().timestamp() + 30;
    assert_eq!(
        next(&db, ENV, now).await.unwrap().unwrap().kind,
        "live_update"
    );
    assert_eq!(request(&db, &route, Method::DELETE, Value::Null).await, 204);
    s.print.progress_percent = Some(32);
    step(&db, &mut t, &mut s, Phase::Printing).await;
    assert!(next(&db, ENV, now).await.unwrap().is_none());
}

#[tokio::test]
async fn a_late_manual_pause_reason_suppresses_the_pending_alert() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("manual.sqlite"))
        .await
        .unwrap();
    register(&db, &Uuid::new_v4().to_string(), 4, json!({})).await;
    let mut state = PrinterState::default();
    let mut tracker = Tracker::default();
    step(&db, &mut tracker, &mut state, Phase::Printing).await;
    step(&db, &mut tracker, &mut state, Phase::Paused).await;
    let later = Utc::now().timestamp() + 10;
    assert_eq!(next(&db, ENV, later).await.unwrap().unwrap().kind, "paused");
    // The stage can arrive in a separate patch within the five-second delay.
    state.alerts.stage = Some(16);
    let changes = tracker.observe(&mut state, Utc::now());
    assert!(changes.events.is_empty());
    storage::save(&db, &tracker, &state, &changes, Some(ENV))
        .await
        .unwrap();
    assert!(next(&db, ENV, later).await.unwrap().is_none());
}

#[tokio::test]
async fn an_invalid_old_token_does_not_drop_a_delivery_to_a_new_token() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("rotation.sqlite"))
        .await
        .unwrap();
    let device = Uuid::new_v4().to_string();
    register(&db, &device, 1, json!({})).await;
    let mut state = PrinterState::default();
    let mut tracker = Tracker::default();
    step(&db, &mut tracker, &mut state, Phase::Printing).await;
    step(&db, &mut tracker, &mut state, Phase::Failed).await;
    let now = Utc::now().timestamp();
    let old = next(&db, ENV, now).await.unwrap().unwrap();
    register(&db, &device, 2, json!({})).await;
    finish(&db, ENV, &old, Outcome::RemoveToken, now)
        .await
        .unwrap();
    let retry = next(&db, ENV, now + 15)
        .await
        .unwrap()
        .expect("retry the new token");
    assert_eq!(retry.token, hex::encode([2; 32]));
    assert_eq!(retry.apns_id, old.apns_id);
    finish(&db, ENV, &retry, Outcome::Accepted, now + 15)
        .await
        .unwrap();
    assert!(next(&db, ENV, now + 30).await.unwrap().is_none());
}

#[tokio::test]
async fn failure_during_checkpoint_rolls_back_jobs_events_and_outbox_together() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("atomic.sqlite"))
        .await
        .unwrap();
    register(&db, &Uuid::new_v4().to_string(), 42, json!({})).await;
    let mut state = PrinterState::default();
    let mut tracker = Tracker::default();
    step(&db, &mut tracker, &mut state, Phase::Preparing).await;
    sqlx::query(
        "CREATE TRIGGER fail_save BEFORE UPDATE ON checkpoint
        BEGIN SELECT RAISE(ABORT, 'test write failure'); END",
    )
    .execute(&db)
    .await
    .unwrap();
    state.print.state = Phase::Completed;
    let changes = tracker.observe(&mut state, Utc::now());
    assert!(
        storage::save(&db, &tracker, &state, &changes, Some(ENV))
            .await
            .is_err()
    );
    let mut restored = PrinterState::default();
    storage::restore(&db, &mut restored).await.unwrap();
    assert_eq!(restored.print.state, Phase::Preparing);
    assert_eq!(storage::job(&db, 1).await.unwrap().unwrap().outcome, None);
    assert_eq!(storage::events(&db, 1).await.unwrap().len(), 1);
    assert!(
        next(&db, ENV, Utc::now().timestamp())
            .await
            .unwrap()
            .is_none()
    );
    sqlx::query("DROP TRIGGER fail_save")
        .execute(&db)
        .await
        .unwrap();
    storage::save(&db, &tracker, &state, &changes, Some(ENV))
        .await
        .unwrap();
    assert_eq!(
        storage::job(&db, 1).await.unwrap().unwrap().outcome,
        Some(Phase::Completed)
    );
    assert_eq!(storage::events(&db, 1).await.unwrap().len(), 2);
    assert_eq!(
        next(&db, ENV, Utc::now().timestamp())
            .await
            .unwrap()
            .unwrap()
            .kind,
        "completed"
    );
}

#[tokio::test]
async fn long_unicode_names_fit_the_apns_payload_without_truncating_history() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("names.sqlite"))
        .await
        .unwrap();
    let device = Uuid::new_v4().to_string();
    let registration = json!({
        "device_id":device, "token":"31".repeat(32), "push_to_start_token":"32".repeat(32),
        "environment":"sandbox", "preferences":{"started":true,"live_activities":true}
    });
    assert_eq!(
        request(&db, "devices", Method::POST, registration).await,
        200
    );
    let mut state = PrinterState::new("A1", "A1", false);
    let mut tracker = Tracker::default();
    state.print.filename = Some("🧩".repeat(512));
    step(&db, &mut tracker, &mut state, Phase::Preparing).await;
    let now = Utc::now().timestamp() + 30;
    for kind in ["started", "live_start"] {
        let delivery = next(&db, ENV, now).await.unwrap().unwrap();
        assert_eq!(delivery.kind, kind);
        let bytes = serde_json::to_vec(&delivery.payload.0).unwrap();
        assert!(bytes.len() <= 4096, "{kind} has {} bytes", bytes.len());
        finish(&db, ENV, &delivery, Outcome::Accepted, now)
            .await
            .unwrap();
    }
    assert_eq!(
        storage::job(&db, 1).await.unwrap().unwrap().filename,
        state.print.filename
    );
}

#[tokio::test]
async fn live_updates_follow_eta_changes_refresh_and_expiry() {
    let dir = tempfile::tempdir().unwrap();
    let db = storage::open(&dir.path().join("eta.sqlite")).await.unwrap();
    let device = Uuid::new_v4().to_string();
    register(&db, &device, 1, json!({"live_activities":true})).await;
    let mut s = PrinterState::default();
    let mut t = Tracker::default();
    step(&db, &mut t, &mut s, Phase::Preparing).await;
    let route = format!("devices/{device}/activities/long");
    let info = json!({"job_id":1, "token":"33".repeat(32)});
    assert_eq!(request(&db, &route, Method::PUT, info).await, 204);
    let now: i64 = sqlx::query_scalar("SELECT registered FROM live_activities")
        .fetch_one(&db)
        .await
        .unwrap();
    for (elapsed, eta, should_update) in [
        (0, 3600, true),
        (20, 3719, false),
        (30, 3720, true),
        (629, 3720, false),
        (630, 3720, true),
        (8 * 3600 + 1, 4800, false),
    ] {
        let at = now + elapsed;
        s.print.estimated_completion_at = chrono::DateTime::from_timestamp(now + eta, 0);
        let mut tx = db.begin().await.unwrap();
        live_activity::sync(&mut tx, ENV, &s, at).await.unwrap();
        tx.commit().await.unwrap();
        let msg = next(&db, ENV, at).await.unwrap();
        assert_eq!(msg.is_some(), should_update, "after {elapsed} seconds");
        if let Some(delivery) = msg {
            assert_eq!(delivery.kind, "live_update");
            assert_eq!(delivery.payload["aps"]["stale-date"], at + 900);
            finish(&db, ENV, &delivery, Outcome::Accepted, at)
                .await
                .unwrap();
        }
    }
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM live_activities")
            .fetch_one(&db)
            .await
            .unwrap(),
        0
    );
}
