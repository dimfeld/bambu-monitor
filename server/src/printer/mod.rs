pub mod camera;
mod mock;
mod mqtt;
pub mod protocol;
mod tls;

use std::{sync::Arc, time::Duration};

use tokio::sync::mpsc;

use crate::{
    config::{PrinterAccess, Scenario},
    state::Connection,
};
use protocol::Report;

pub enum Input {
    Connection(Connection),
    Report(Report),
    Camera(bool),
}

pub async fn supervise(
    access: Option<Arc<PrinterAccess>>,
    scenario: Scenario,
    tick: Duration,
    replay: Option<String>,
    resume: crate::state::Print,
    tx: mpsc::Sender<Input>,
) {
    if let Some(access) = access {
        mqtt::supervise(access, tx).await;
    } else if let Some(lines) = replay {
        mock::replay(lines, tick, tx).await;
    } else {
        mock::run(scenario, tick, resume, tx).await;
    }
}

fn retry_delay(failures: u32) -> Duration {
    let ceiling_ms = (1000_u64 << failures.min(6)).min(60_000);
    Duration::from_millis(rand::random_range(ceiling_ms / 2..=ceiling_ms))
}
