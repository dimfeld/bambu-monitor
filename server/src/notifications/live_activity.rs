//! The wire keys here match PrintAttributes and ContentState in the widget.
//! ActivityKit requires Unix seconds for timestamps in APNs payloads.
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{SqliteConnection, types::Json};
use uuid::Uuid;

use super::{Environment, Message, label, queue};
use crate::{
    lifecycle::Job,
    state::{Connection, Phase, PrinterState},
};

const STALE: i64 = 15 * 60;
const LIFETIME: i64 = 8 * 3600;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Content {
    state: Phase,
    progress: Option<u8>,
    eta: Option<i64>,
    remaining_seconds: Option<u32>,
    needs_attention: bool,
    connected: bool,
}

impl Content {
    fn from_state(state: &PrinterState) -> Self {
        Self {
            state: state.print.state,
            progress: state.print.progress_percent,
            eta: state.print.estimated_completion_at.map(|d| d.timestamp()),
            remaining_seconds: state.print.remaining_seconds,
            needs_attention: state.alerts.filament_required
                || !state.alerts.active_errors.is_empty()
                || state.print.state == Phase::Failed,
            connected: state.connection_state == Connection::Connected,
        }
    }

    fn changed(&self, old: &Self) -> bool {
        let progress = match (self.progress, old.progress) {
            (Some(a), Some(b)) => a.abs_diff(b) >= 2,
            (a, b) => a != b,
        };
        let eta = match (self.eta, old.eta) {
            (Some(a), Some(b)) => a.abs_diff(b) >= 120,
            (a, b) => a != b,
        };
        self.state != old.state
            || self.connected != old.connected
            || self.needs_attention != old.needs_attention
            || progress
            || eta
    }
}

pub async fn start(
    db: &mut SqliteConnection,
    env: Environment,
    state: &PrinterState,
    job_id: i64,
    event_id: i64,
    now: i64,
) -> sqlx::Result<()> {
    let devices: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM devices WHERE environment=? AND start_token IS NOT NULL",
    )
    .bind(env)
    .fetch_all(&mut *db)
    .await?;
    let name = label(&state.printer_name);
    let file = state.print.filename.as_deref().map(label);
    for device in devices {
        let payload = json!({"aps":{
            "event":"start","timestamp":now,"stale-date":now+STALE,
            "input-push-token":1,"attributes-type":"PrintAttributes",
            "attributes":{"printerName":name,"jobID":job_id,"filename":file},
            "content-state":Content::from_state(state),
            "alert":{"title":"Print started","body":file.as_ref().unwrap_or(&name)}
        }});
        // A foreground app can register its local activity during this delay.
        queue(
            db,
            Message {
                device: &device,
                environment: env,
                job_id: Some(job_id),
                event_id: Some(event_id),
                activity_id: None,
                kind: "live_start",
                key: format!("live_start:{job_id}"),
                payload,
                priority: 10,
                due: now + 8,
                expires: now + 300,
            },
            now,
        )
        .await?;
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
struct Activity {
    device_id: String,
    activity_id: String,
    job_id: i64,
    last_content: Option<Json<Content>>,
    last_queued: Option<i64>,
}

// Use the last queued content, including after a server restart. Only one
// pending update per activity can remain in the queue.
pub async fn sync(
    db: &mut SqliteConnection,
    env: Environment,
    state: &PrinterState,
    now: i64,
) -> sqlx::Result<()> {
    sqlx::query("DELETE FROM live_activities WHERE registered < ?")
        .bind(now - LIFETIME)
        .execute(&mut *db)
        .await?;
    let activities:Vec<Activity> = sqlx::query_as("SELECT a.device_id,a.activity_id,a.job_id,a.last_content,a.last_queued
        FROM live_activities a JOIN devices d ON d.id=a.device_id WHERE d.environment=? AND a.ending=0")
        .bind(env).fetch_all(&mut *db).await?;
    for a in activities {
        let mut content = Content::from_state(state);
        let ending = if state.print.job_id != Some(a.job_id) || state.print.state.terminal() {
            // Registration may arrive after the job ended, or after another job began.
            let job: Json<Job> = sqlx::query_scalar("SELECT data FROM jobs WHERE id=?")
                .bind(a.job_id)
                .fetch_one(&mut *db)
                .await?;
            let Some(outcome) = job.outcome else {
                continue;
            };
            content = Content {
                state: outcome,
                progress: job.progress_percent,
                eta: None,
                remaining_seconds: None,
                needs_attention: outcome == Phase::Failed,
                connected: true,
            };
            true
        } else {
            false
        };
        let last = a.last_content.as_deref();
        if !ending
            && last.is_some_and(|old| !content.changed(old))
            && a.last_queued.is_some_and(|at| now - at < 600)
        {
            continue;
        }
        let urgent = ending
            || last.is_some_and(|old| {
                old.state != content.state || old.needs_attention != content.needs_attention
            });
        let mut aps = json!({"timestamp":now, "event":if ending {"end"} else {"update"},
            "content-state":content});
        if ending {
            aps["dismissal-date"] = json!(now + 900);
        } else {
            aps["stale-date"] = json!(now + STALE);
        }
        sqlx::query(
            "UPDATE outbox SET status='dropped' WHERE device_id=? AND activity_id=?
            AND status='pending' AND kind='live_update'",
        )
        .bind(&a.device_id)
        .bind(&a.activity_id)
        .execute(&mut *db)
        .await?;
        queue(
            db,
            Message {
                device: &a.device_id,
                environment: env,
                activity_id: Some(&a.activity_id),
                job_id: Some(a.job_id),
                event_id: None,
                kind: if ending { "live_end" } else { "live_update" },
                key: Uuid::new_v4().to_string(),
                payload: json!({"aps":aps}),
                priority: if urgent { 10 } else { 5 },
                due: now,
                expires: now + if ending { 3600 } else { STALE },
            },
            now,
        )
        .await?;
        sqlx::query(
            "UPDATE live_activities SET last_content=?,last_queued=?,ending=?
            WHERE device_id=? AND activity_id=?",
        )
        .bind(Json(content))
        .bind(now)
        .bind(ending)
        .bind(a.device_id)
        .bind(a.activity_id)
        .execute(&mut *db)
        .await?;
    }
    Ok(())
}
