use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use sqlx::{
    SqlitePool,
    sqlite::{SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous},
    types::Json,
};

use crate::{
    lifecycle::{Changes, Job, Tracker},
    state::{Alerts, Print, PrinterState},
};

#[derive(Serialize, Deserialize)]
struct Checkpoint {
    tracker: Tracker,
    print: Print,
    alerts: Alerts,
    last_update_at: Option<DateTime<Utc>>,
    revision: u64,
}

pub async fn open(path: &Path) -> Result<SqlitePool> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).context("Cannot create data directory")?;
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(true)
        .foreign_keys(true)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Full)
        .busy_timeout(Duration::from_secs(2));
    let pool = SqlitePoolOptions::new()
        .max_connections(4)
        .acquire_timeout(Duration::from_secs(4))
        .connect_with(options)
        .await?;
    sqlx::migrate!("src/storage/migrations").run(&pool).await?;
    Ok(pool)
}

pub async fn restore(db: &SqlitePool, state: &mut PrinterState) -> Result<Tracker> {
    let row = sqlx::query_as::<_, (String, Json<Checkpoint>)>(
        "SELECT printer_id, data FROM checkpoint WHERE id=1",
    )
    .fetch_optional(db)
    .await?;
    let Some((printer, Json(saved))) = row else {
        return Ok(Tracker::default());
    };
    ensure!(
        printer == state.printer_id,
        "Use a separate database for each printer and mock mode"
    );
    state.print = saved.print;
    state.alerts = saved.alerts;
    state.last_update_at = saved.last_update_at;
    state.revision = saved.revision + 1;
    Ok(saved.tracker)
}

pub async fn save(
    db: &SqlitePool,
    tracker: &Tracker,
    state: &PrinterState,
    changes: &Changes,
    environment: Option<crate::notifications::Environment>,
) -> Result<()> {
    let mut tx = db.begin().await?;
    for job in &changes.jobs {
        sqlx::query("INSERT INTO jobs(id, data) VALUES(?, ?) ON CONFLICT(id) DO UPDATE SET data=excluded.data")
            .bind(job.id).bind(Json(job)).execute(&mut *tx).await?;
    }
    for event in &changes.events {
        let event_id = sqlx::query("INSERT INTO events(job_id,kind,at,metadata) VALUES(?,?,?,?)")
            .bind(event.job_id)
            .bind(serde_json::to_value(event.kind)?.as_str().unwrap())
            .bind(event.at)
            .bind(Json(&event.metadata))
            .execute(&mut *tx)
            .await?
            .last_insert_rowid();
        if let Some(env) = environment {
            crate::notifications::schedule(&mut tx, env, state, event, event_id).await?;
        }
    }
    if let Some(env) = environment {
        crate::notifications::live_activity::sync(&mut tx, env, state, Utc::now().timestamp())
            .await?;
    }
    let data = Checkpoint {
        tracker: tracker.clone(),
        print: state.print.clone(),
        alerts: state.alerts.clone(),
        last_update_at: state.last_update_at,
        revision: state.revision,
    };
    sqlx::query("INSERT INTO checkpoint(id,printer_id,data) VALUES(1,?,?) ON CONFLICT(id) DO UPDATE SET data=excluded.data")
        .bind(&state.printer_id).bind(Json(data)).execute(&mut *tx).await?;
    tx.commit().await?;
    Ok(())
}

#[derive(Serialize, sqlx::FromRow)]
pub struct StoredEvent {
    pub id: i64,
    pub kind: String,
    pub at: DateTime<Utc>,
    pub metadata: Json<serde_json::Value>,
}

pub async fn jobs(
    db: &SqlitePool,
    before: Option<i64>,
    limit: u32,
) -> Result<Vec<Json<Job>>, sqlx::Error> {
    sqlx::query_scalar("SELECT data FROM jobs WHERE id < ? ORDER BY id DESC LIMIT ?")
        .bind(before.unwrap_or(i64::MAX))
        .bind(limit)
        .fetch_all(db)
        .await
}

pub async fn job(db: &SqlitePool, id: i64) -> Result<Option<Json<Job>>, sqlx::Error> {
    sqlx::query_scalar("SELECT data FROM jobs WHERE id = ?")
        .bind(id)
        .fetch_optional(db)
        .await
}

pub async fn events(db: &SqlitePool, id: i64) -> Result<Vec<StoredEvent>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id,kind,at,metadata FROM events WHERE job_id=? ORDER BY id DESC LIMIT 200",
    )
    .bind(id)
    .fetch_all(db)
    .await
}
