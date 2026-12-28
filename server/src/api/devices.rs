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
        "INSERT INTO devices(id,token,environment,preferences,registered_at) VALUES(?,?,?,?,?)
        ON CONFLICT(id) DO UPDATE SET token=excluded.token,preferences=excluded.preferences,
        registered_at=excluded.registered_at",
    )
    .bind(&id)
    .bind(token)
    .bind(input.environment)
    .bind(SqlJson(input.preferences))
    .bind(Utc::now().timestamp())
    .execute(&mut *tx)
    .await?;
    let prefs = input.preferences;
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
