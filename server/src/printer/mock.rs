use std::time::Duration;

use serde_json::json;
use tokio::{sync::mpsc, time::sleep};
use tracing::warn;
use uuid::Uuid;

use super::{Input, protocol::Report};
use crate::{config::Scenario, state::Connection};

pub async fn run(scenario: Scenario, tick: Duration, tx: mpsc::Sender<Input>) {
    loop {
        let id = Uuid::new_v4().to_string();
        for progress in 0..=100 {
            if progress == 25 {
                match scenario {
                    Scenario::Disconnect => {
                        if tx
                            .send(Input::Connection(Connection::Disconnected))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        sleep(tick * 10).await;
                        if tx
                            .send(Input::Connection(Connection::Connecting))
                            .await
                            .is_err()
                        {
                            return;
                        }
                        sleep(tick).await;
                    }
                    Scenario::Malformed => {
                        if let Err(error) = Report::parse(b"{bad") {
                            warn!(%error, "Ignored simulated malformed report");
                        }
                    }
                    Scenario::Pause | Scenario::Filament => {
                        let stage = if matches!(scenario, Scenario::Filament) {
                            6
                        } else {
                            17
                        };
                        let data = json!({"print":{"gcode_state":"PAUSE","stg_cur":stage}});
                        if !send(&tx, data).await {
                            return;
                        }
                        sleep(tick * 10).await;
                    }
                    _ => {}
                }
            }
            let state = match (scenario, progress) {
                (Scenario::Failure, 60) => "FAILED",
                (Scenario::Cancel, 60) => "CANCELLED",
                (_, 100) => "FINISH",
                (_, 0) => "PREPARE",
                _ => "RUNNING",
            };
            let data = json!({"print":{
                "command":"push_status", "gcode_state":state,
                "subtask_id":id, "subtask_name":"Helix planter.3mf",
                "mc_percent":progress, "mc_remaining_time":100-progress,
                "layer_num":progress*3, "total_layer_num":300,
                "nozzle_temper":220.0 + f64::from(progress % 7 - 3) / 4.0,
                "nozzle_target_temper":220, "bed_temper":59.7 + f64::from(progress % 5) / 10.0,
                "bed_target_temper":60, "cooling_fan_speed":"12",
                "vt_tray":{"tray_type":"PLA"}, "stg_cur":0,
                "print_error": if state == "FAILED" { 117473286 } else { 0 }
            }});
            if !send(&tx, data).await {
                return;
            }
            if state == "FAILED" || state == "CANCELLED" || state == "FINISH" {
                break;
            }
            sleep(tick).await;
        }
        sleep(tick * 10).await;
        if !send(&tx, json!({"print":{"gcode_state":"IDLE","print_error":0}})).await {
            return;
        }
        sleep(tick * 3).await;
    }
}

async fn send(tx: &mpsc::Sender<Input>, data: serde_json::Value) -> bool {
    let report = Report::parse(&serde_json::to_vec(&data).unwrap()).unwrap();
    tx.send(Input::Report(report)).await.is_ok()
}
