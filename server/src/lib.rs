pub mod api;
pub mod config;
pub mod lifecycle;
pub mod notifications;
pub mod printer;
pub mod state;
pub mod storage;

use std::{sync::Arc, time::Duration};

use anyhow::{Result, bail};
use chrono::Utc;
use tokio::{
    net::TcpListener,
    sync::{mpsc, watch},
    task::JoinSet,
    time::timeout,
};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use config::Settings;
use printer::{Input, protocol};
use state::PrinterState;

pub async fn run(listener: TcpListener, settings: Settings, stop: CancellationToken) -> Result<()> {
    let access = settings.access.map(Arc::new);
    let (id, name) = access.as_ref().map_or(("mock-a1", "Bambu A1 · Demo"), |p| {
        (p.printer.serial.as_str(), p.printer.name.as_str())
    });
    let mut initial = PrinterState::new(id, name, settings.config.camera.enabled);
    let db = storage::open(&settings.config.server.database).await?;
    let tracker = storage::restore(&db, &mut initial).await?;
    let resume = initial.print.clone();
    let (states, rx) = watch::channel(Arc::new(initial));
    let (tx, inputs) = mpsc::channel(32);
    let mut tasks = JoinSet::new();
    let camera = settings.config.camera.enabled.then(|| {
        let idle = Duration::from_secs(settings.config.camera.idle_disconnect_seconds);
        let (camera, supervisor) = printer::camera::channel(tx.clone(), idle);
        tasks.spawn(supervisor.run(access.clone()));
        camera
    });
    let environment = if settings.config.notifications.enabled {
        match notifications::apns::Apns::new(&settings.config.notifications) {
            Ok(client) => {
                let env = client.environment;
                tasks.spawn(notifications::dispatch(db.clone(), client));
                Some(env)
            }
            Err(error) => {
                tracing::error!(%error,"APNs disabled. Check notification settings");
                None
            }
        }
    } else {
        None
    };
    let app = api::App {
        environment,
        db: db.clone(),
        camera,
        states: rx,
        stop: stop.clone(),
    };
    let router = api::router(app, &settings.api_token);

    tasks.spawn(printer::supervise(
        access,
        settings.scenario,
        settings.tick,
        settings.replay,
        resume,
        tx,
    ));
    tasks.spawn(process(inputs, states, db.clone(), tracker, environment));
    info!(listen = %listener.local_addr()?, "Monitor ready");
    let server = axum::serve(listener, router)
        .with_graceful_shutdown(stop.clone().cancelled_owned())
        .into_future();
    tokio::pin!(server);
    tokio::select! {
        result = &mut server => {
            result?;
            if !stop.is_cancelled() { bail!("HTTP server exited early"); }
        }
        result = tasks.join_next() => bail!("Monitor task stopped: {result:?}"),
        _ = stop.cancelled() => {
            // Slow or unresponsive stream clients must not prevent shutdown.
            match timeout(Duration::from_secs(3), &mut server).await {
                Ok(result) => result?,
                Err(_) => warn!("HTTP connection drain timed out"),
            }
        }
    }
    tasks.shutdown().await;
    db.close().await;
    info!("Monitor stopped");
    Ok(())
}

async fn process(
    mut inputs: mpsc::Receiver<Input>,
    states: watch::Sender<Arc<PrinterState>>,
    db: sqlx::SqlitePool,
    mut tracker: lifecycle::Tracker,
    environment: Option<notifications::Environment>,
) {
    let mut last_saved = tokio::time::Instant::now();
    while let Some(input) = inputs.recv().await {
        let last = states.borrow().clone();
        let is_camera = matches!(input, Input::Camera(_));
        let mut next = match input {
            Input::Connection(connection_state) => {
                if last.connection_state == connection_state {
                    continue;
                }
                PrinterState {
                    connection_state,
                    ..(*last).clone()
                }
            }
            Input::Report(report) => protocol::reduce(&last, &report, Utc::now()),
            Input::Camera(available) => {
                if last.camera.available == available {
                    continue;
                }
                let mut next = (*last).clone();
                next.camera.available = available;
                next
            }
        };
        next.revision = last.revision + 1;
        if !is_camera {
            let changes = tracker.observe(&mut next, Utc::now());
            let refresh_live = environment.is_some()
                && next.print.state.active()
                && (next.print.estimated_completion_at != last.print.estimated_completion_at
                    || next.alerts != last.alerts
                    || next.connection_state != last.connection_state
                    // A checkpoint might not have sent an update. Check often
                    // enough to refresh after 10 minutes, before the 15-minute stale date.
                    || last_saved.elapsed() >= Duration::from_secs(120));
            if changes.checkpoint || refresh_live {
                while let Err(error) =
                    storage::save(&db, &tracker, &next, &changes, environment).await
                {
                    tracing::error!(%error, "Cannot save print changes. Retrying in two seconds");
                    let mut stale = next.clone();
                    stale.connection_state = state::Connection::Stale;
                    states.send_replace(Arc::new(stale));
                    next.revision += 1;
                    tokio::time::sleep(Duration::from_secs(2)).await;
                }
                last_saved = tokio::time::Instant::now();
            }
        }
        states.send_replace(Arc::new(next));
    }
}
