use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use chrono::Utc;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::types::Json as SqlJson;
use uuid::Uuid;

use super::{ApiError, App};
use crate::notifications::{self, Environment, Preferences};

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Registration {
    device_id: String,
    token: String,
    environment: Environment,
    push_to_start_token: Option<String>,
    #[serde(default)]
    preferences: Preferences,
}

fn device_id(input: &str) -> Result<String, ApiError> {
    Uuid::parse_str(input)
        .map(|id| id.to_string())
        .map_err(|_| ApiError::Invalid("Expected a device UUID"))
}

fn token(input: &str) -> Result<String, ApiError> {
    if !(32..=512).contains(&input.len())
        || !input.len().is_multiple_of(2)
        || !input.bytes().all(|b| b.is_ascii_hexdigit())
    {
        return Err(ApiError::Invalid("Expected a hexadecimal APNs token"));
    }
    Ok(input.to_ascii_lowercase())
}

pub async fn register(
    State(app): State<App>,
    Json(input): Json<Registration>,
) -> Result<Json<Value>, ApiError> {
    let id = device_id(&input.device_id)?;
    let start_token = input
        .push_to_start_token
        .as_deref()
        .filter(|_| input.preferences.live_activities)
        .map(token)
        .transpose()?;
    let token = token(&input.token)?;
    if app.environment.is_some_and(|env| env != input.environment) {
        return Err(ApiError::Invalid(
            "APNs environment does not match this server",
        ));
    }
    let mut tx = app.db.begin().await?;
    // A reinstall can give a device a different local ID. An environment change
    // must never redirect old sandbox work to a production device.
    sqlx::query("DELETE FROM devices WHERE (environment=? AND token=? AND id!=?) OR (id=? AND environment!=?)")
        .bind(input.environment).bind(&token).bind(&id).bind(&id).bind(input.environment)
        .execute(&mut *tx).await?;
    sqlx::query(
        "INSERT INTO devices(id,token,environment,preferences,registered_at,start_token) VALUES(?,?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET token=excluded.token,preferences=excluded.preferences,
        registered_at=excluded.registered_at,start_token=excluded.start_token",
    )
    .bind(&id)
    .bind(token)
    .bind(input.environment)
    .bind(SqlJson(input.preferences))
    .bind(Utc::now().timestamp())
    .bind(&start_token)
    .execute(&mut *tx)
    .await?;
    let prefs = input.preferences;
    if !prefs.live_activities {
        sqlx::query("DELETE FROM live_activities WHERE device_id=?")
            .bind(&id)
            .execute(&mut *tx)
            .await?;
    }
    if start_token.is_none() {
        sqlx::query("UPDATE outbox SET status='dropped' WHERE device_id=? AND kind='live_start' AND status='pending'")
            .bind(&id).execute(&mut *tx).await?;
    }
    sqlx::query(
        "UPDATE outbox SET status='dropped' WHERE device_id=? AND status='pending' AND
        ((kind='completed' AND NOT ?) OR (kind='failed' AND NOT ?) OR (kind='paused' AND NOT ?)
          OR (kind='started' AND NOT ?) OR (kind='filament' AND NOT ?))",
    )
    .bind(&id)
    .bind(prefs.completed)
    .bind(prefs.failed)
    .bind(prefs.paused)
    .bind(prefs.started)
    .bind(prefs.filament)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    Ok(Json(
        json!({"device_id":id,"enabled":app.environment.is_some()}),
    ))
}

pub async fn unregister(
    State(app): State<App>,
    Path(id): Path<String>,
) -> Result<StatusCode, ApiError> {
    sqlx::query("DELETE FROM devices WHERE id=?")
        .bind(device_id(&id)?)
        .execute(&app.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn test(State(app): State<App>, Path(id): Path<String>) -> Result<StatusCode, ApiError> {
    let id = device_id(&id)?;
    let env = app.environment.ok_or(ApiError::Disabled)?;
    let mut tx = app.db.begin().await?;
    let registered: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM devices WHERE id=? AND environment=?)")
            .bind(&id)
            .bind(env)
            .fetch_one(&mut *tx)
            .await?;
    if !registered {
        return Err(ApiError::Missing);
    }
    if !notifications::test_push(&mut tx, &id, env).await? {
        return Ok(StatusCode::TOO_MANY_REQUESTS);
    }
    tx.commit().await?;
    Ok(StatusCode::ACCEPTED)
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActivityInput {
    job_id: i64,
    token: String,
}

fn validate_activity_id(id: &str) -> Result<(), ApiError> {
    if !(1..=128).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
    {
        return Err(ApiError::Invalid("Invalid ActivityKit ID"));
    }
    Ok(())
}

pub async fn activity(
    State(app): State<App>,
    Path((device, activity)): Path<(String, String)>,
    Json(input): Json<ActivityInput>,
) -> Result<StatusCode, ApiError> {
    let id = device_id(&device)?;
    validate_activity_id(&activity)?;
    let env = app.environment.ok_or(ApiError::Disabled)?;
    let mut tx = app.db.begin_with("BEGIN IMMEDIATE").await?;
    let allowed: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM devices d JOIN jobs j ON j.id=?
        WHERE d.id=? AND d.environment=? AND json_extract(d.preferences,'$.live_activities')=1)",
    )
    .bind(input.job_id)
    .bind(&id)
    .bind(env)
    .fetch_one(&mut *tx)
    .await?;
    if !allowed {
        return Err(ApiError::Missing);
    }
    let now = Utc::now().timestamp();
    let registered = sqlx::query(
        "INSERT INTO live_activities(device_id,activity_id,job_id,token,registered)
        VALUES(?,?,?,?,?) ON CONFLICT(device_id,activity_id) DO UPDATE SET token=excluded.token
        WHERE job_id=excluded.job_id",
    )
    .bind(&id)
    .bind(&activity)
    .bind(input.job_id)
    .bind(token(&input.token)?)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    if registered.rows_affected() == 0 {
        return Err(ApiError::Invalid("Activity belongs to a different print"));
    }
    sqlx::query(
        "UPDATE outbox SET status='dropped' WHERE device_id=? AND job_id=?
        AND kind='live_start' AND status='pending'",
    )
    .bind(id)
    .bind(input.job_id)
    .execute(&mut *tx)
    .await?;
    let state = app.states.borrow().clone();
    notifications::live_activity::sync(&mut tx, env, &state, now).await?;
    tx.commit().await?;
    Ok(StatusCode::NO_CONTENT)
}

pub async fn remove_activity(
    State(app): State<App>,
    Path((device, activity)): Path<(String, String)>,
) -> Result<StatusCode, ApiError> {
    let id = device_id(&device)?;
    validate_activity_id(&activity)?;
    sqlx::query("DELETE FROM live_activities WHERE device_id=? AND activity_id=?")
        .bind(id)
        .bind(activity)
        .execute(&app.db)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
