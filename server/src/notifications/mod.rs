pub mod apns;
pub mod live_activity;

use std::time::Duration;

use chrono::Utc;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::{SqliteConnection, SqlitePool, types::Json};
use tokio::time::sleep;
use tracing::{error, warn};
use uuid::Uuid;

use crate::{
    lifecycle::{Event, Kind},
    state::PrinterState,
};
use apns::{Apns, Outcome};

#[derive(Debug, Default, Serialize, Deserialize, Clone, Copy, PartialEq, Eq, sqlx::Type)]
#[serde(rename_all = "snake_case")]
#[sqlx(rename_all = "snake_case")]
pub enum Environment {
    #[default]
    Sandbox,
    Production,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Preferences {
    pub completed: bool,
    pub failed: bool,
    pub paused: bool,
    pub filament: bool,
    pub started: bool,
    pub live_activities: bool,
}

impl Default for Preferences {
    fn default() -> Self {
        Self {
            completed: true,
            failed: true,
            paused: true,
            filament: true,
            started: false,
            live_activities: false,
        }
    }
}

struct Message<'a> {
    device: &'a str,
    environment: Environment,
    event_id: Option<i64>,
    job_id: Option<i64>,
    activity_id: Option<&'a str>,
    kind: &'a str,
    key: String,
    payload: Value,
    priority: u8,
    due: i64,
    expires: i64,
}

async fn queue(db: &mut SqliteConnection, message: Message<'_>, now: i64) -> sqlx::Result<bool> {
    let rows = sqlx::query("INSERT INTO outbox
        (device_id,environment,event_id,job_id,kind,dedupe_key,apns_id,payload,priority,created,due,expires,activity_id)
        VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?) ON CONFLICT(device_id,environment,dedupe_key) DO NOTHING")
        .bind(message.device).bind(message.environment).bind(message.event_id).bind(message.job_id)
        .bind(message.kind).bind(message.key).bind(Uuid::new_v4().to_string()).bind(Json(message.payload))
        .bind(message.priority).bind(now).bind(message.due).bind(message.expires).bind(message.activity_id)
        .execute(db).await?.rows_affected();
    Ok(rows == 1)
}

pub async fn test_push(
    db: &mut SqliteConnection,
    device: &str,
    environment: Environment,
) -> sqlx::Result<bool> {
    let now = Utc::now().timestamp();
    queue(db,Message {
        device,environment,activity_id:None,event_id:None,job_id:None,kind:"test",key:format!("test:{}",now/60),
        payload:json!({"aps":{"alert":{"title":"Bambu Monitor","body":"Test notification received."},"sound":"default"}}),
        priority:10,due:now,expires:now+120,
    },now).await
}

fn unexpected_pause(state: &PrinterState) -> bool {
    !state.alerts.filament_required && !matches!(state.alerts.stage, Some(5 | 16 | 30))
}

// The 4 KiB push-to-start payload can contain three names after JSON escaping.
fn label(text: &str) -> String {
    let mut label: String = text.chars().take(160).collect();
    if label.len() < text.len() {
        label.push('…');
    }
    label
}

pub async fn sync(
    db: &mut SqliteConnection,
    environment: Environment,
    state: &PrinterState,
    now: i64,
) -> sqlx::Result<()> {
    // A patch with the pause reason can follow the pause event.
    if let Some(job) = state.print.job_id
        && state.print.state == crate::state::Phase::Paused
        && !unexpected_pause(state)
    {
        sqlx::query(
            "UPDATE outbox SET status='dropped' WHERE job_id=? AND kind='paused' AND status='pending'",
        )
        .bind(job)
        .execute(&mut *db)
        .await?;
    }
    live_activity::sync(db, environment, state, now).await
}

pub async fn schedule(
    db: &mut SqliteConnection,
    environment: Environment,
    state: &PrinterState,
    event: &Event,
    event_id: i64,
) -> sqlx::Result<()> {
    let Some(job_id) = event.job_id else {
        return Ok(());
    };
    let now = event.at.timestamp();
    if matches!(
        event.kind,
        Kind::PrintResumed
            | Kind::FilamentRequired
            | Kind::PrintCompleted
            | Kind::PrintFailed
            | Kind::PrintCancelled
            | Kind::TrackingEnded
    ) {
        sqlx::query(
            "UPDATE outbox SET status='dropped' WHERE job_id=? AND status='pending'
            AND (kind='paused' OR (kind='filament' AND ?))",
        )
        .bind(job_id)
        .bind(event.kind != Kind::FilamentRequired)
        .execute(&mut *db)
        .await?;
    }
    if matches!(
        event.kind,
        Kind::PrintCompleted | Kind::PrintFailed | Kind::PrintCancelled | Kind::TrackingEnded
    ) {
        sqlx::query("UPDATE outbox SET status='dropped' WHERE job_id=? AND status='pending' AND kind IN ('started','live_start')")
            .bind(job_id).execute(&mut *db).await?;
    }
    if event.kind == Kind::PrintStarted && event.metadata["observed_start"] == true {
        live_activity::start(db, environment, state, job_id, event_id, now).await?;
    }
    let devices = sqlx::query_as::<_, (String, Json<Preferences>)>(
        "SELECT id,preferences FROM devices WHERE environment=?",
    )
    .bind(environment)
    .fetch_all(&mut *db)
    .await?;
    for (device, Json(p)) in devices {
        let (kind, title) = match event.kind {
            Kind::PrintCompleted if p.completed => ("completed", "Print complete"),
            Kind::PrintFailed if p.failed => ("failed", "Print failed"),
            Kind::PrintPaused if p.paused && unexpected_pause(state) => ("paused", "Print paused"),
            Kind::FilamentRequired if p.filament => ("filament", "Check the filament"),
            Kind::PrintStarted if p.started && event.metadata["observed_start"] == true => {
                ("started", "Print started")
            }
            _ => continue,
        };
        let attention = matches!(kind, "paused" | "filament");
        if attention {
            let recent: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM outbox WHERE device_id=?
                AND job_id=? AND kind=? AND created>? AND status!='dropped')",
            )
            .bind(&device)
            .bind(job_id)
            .bind(kind)
            .bind(now - 120)
            .fetch_one(&mut *db)
            .await?;
            if recent {
                continue;
            }
        }
        let key = if attention {
            format!("{kind}:{event_id}")
        } else {
            format!("{kind}:{job_id}")
        };
        let body = state
            .print
            .filename
            .as_deref()
            .unwrap_or(&state.printer_name);
        let payload = json!({
            "aps":{"alert":{"title":title,"body":label(body)},"sound":"default","thread-id":"print"},
            "job_id":job_id,"kind":kind,
        });
        queue(
            db,
            Message {
                device: &device,
                environment,
                event_id: Some(event_id),
                activity_id: None,
                job_id: Some(job_id),
                kind,
                key,
                payload,
                priority: 10,
                due: now + if kind == "paused" { 5 } else { 0 },
                expires: now + 3600,
            },
            now,
        )
        .await?;
    }
    Ok(())
}

// Tokens are resolved immediately before dispatch so registration changes take
// effect on pending deliveries. Never derive Debug for this row.
#[derive(sqlx::FromRow)]
pub struct Delivery {
    id: i64,
    device_id: String,
    activity_id: Option<String>,
    token: String,
    apns_id: String,
    kind: String,
    payload: Json<Value>,
    priority: i64,
    expires: i64,
    attempts: u32,
}

async fn next(db: &SqlitePool, env: Environment, now: i64) -> sqlx::Result<Option<Delivery>> {
    sqlx::query_as(
        "SELECT o.id,o.device_id,o.activity_id,
        CASE WHEN o.kind='live_start' THEN d.start_token WHEN o.activity_id IS NOT NULL
            THEN a.token ELSE d.token END AS token,
        o.apns_id,o.kind,o.payload,o.priority,o.expires,o.attempts
        FROM outbox o JOIN devices d ON d.id=o.device_id AND d.environment=o.environment
        LEFT JOIN live_activities a ON a.device_id=o.device_id AND a.activity_id=o.activity_id
        WHERE o.status='pending' AND o.environment=? AND o.due<=?
        AND (o.kind!='live_start' OR d.start_token IS NOT NULL)
        AND (o.activity_id IS NULL OR a.token IS NOT NULL)
        ORDER BY o.due,o.id LIMIT 1",
    )
    .bind(env)
    .bind(now)
    .fetch_optional(db)
    .await
}

// A token can rotate while APNs processes the request. Only invalidate the
// exact token used for this delivery. A newer registration can take its place.
async fn invalidate(
    db: &mut SqliteConnection,
    env: Environment,
    delivery: &Delivery,
) -> sqlx::Result<bool> {
    let result = if let Some(id) = &delivery.activity_id {
        sqlx::query("DELETE FROM live_activities WHERE device_id=? AND activity_id=? AND token=?")
            .bind(&delivery.device_id)
            .bind(id)
            .bind(&delivery.token)
            .execute(db)
            .await?
    } else {
        let statement = if delivery.kind == "live_start" {
            "UPDATE devices SET start_token=NULL WHERE id=? AND environment=? AND start_token=?"
        } else {
            "DELETE FROM devices WHERE id=? AND environment=? AND token=?"
        };
        sqlx::query(statement)
            .bind(&delivery.device_id)
            .bind(env)
            .bind(&delivery.token)
            .execute(db)
            .await?
    };
    Ok(result.rows_affected() != 0)
}

async fn finish(
    db: &SqlitePool,
    env: Environment,
    delivery: &Delivery,
    outcome: Outcome,
    now: i64,
) -> sqlx::Result<()> {
    let mut tx = db.begin().await?;
    let mut due = now;
    let status = match outcome {
        Outcome::Accepted => "sent",
        Outcome::RemoveToken => {
            if invalidate(&mut tx, env, delivery).await?
                || delivery.attempts >= 8
                || now >= delivery.expires
            {
                "dropped"
            } else {
                "pending"
            }
        }
        Outcome::Retry(minimum) if delivery.attempts < 8 => {
            let delay = (5_i64 << delivery.attempts).max(minimum);
            due += delay + rand::random_range(0..=delay / 4);
            if due < delivery.expires {
                "pending"
            } else {
                "dropped"
            }
        }
        _ => "dropped",
    };
    sqlx::query(
        "UPDATE outbox SET status=?, attempts=attempts+1,due=?
        WHERE id=? AND apns_id=? AND status='pending'",
    )
    .bind(status)
    .bind(due)
    .bind(delivery.id)
    .bind(&delivery.apns_id)
    .execute(&mut *tx)
    .await?;
    if delivery.kind == "live_end" && status != "pending" && outcome != Outcome::RemoveToken {
        invalidate(&mut tx, env, delivery).await?;
    }
    tx.commit().await
}

pub async fn dispatch(db: SqlitePool, mut apns: Apns) {
    let mut cleanup = 0;
    loop {
        let now = Utc::now().timestamp();
        if now >= cleanup {
            if let Err(error) = sqlx::query("DELETE FROM outbox WHERE expires < ?")
                .bind(now - 14 * 86400)
                .execute(&db)
                .await
            {
                error!(%error,"Cannot remove expired delivery records");
            }
            cleanup = now + 86400;
        }
        match next(&db, apns.environment, now).await {
            Ok(Some(delivery)) => {
                let outcome = if now >= delivery.expires {
                    Outcome::Discard
                } else {
                    apns.send(&delivery).await
                };
                if outcome != Outcome::Accepted {
                    warn!(
                        delivery = delivery.id,
                        kind = delivery.kind,
                        ?outcome,
                        "APNs delivery incomplete"
                    );
                }
                if let Err(error) = finish(
                    &db,
                    apns.environment,
                    &delivery,
                    outcome,
                    Utc::now().timestamp(),
                )
                .await
                {
                    error!(%error,"Cannot record APNs response");
                    sleep(Duration::from_secs(10)).await;
                }
            }
            Ok(None) => sleep(Duration::from_secs(2)).await,
            Err(error) => {
                error!(%error,"Cannot read notification queue");
                sleep(Duration::from_secs(5)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests;
