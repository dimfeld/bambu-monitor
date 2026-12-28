use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Connection {
    #[default]
    Connecting,
    Connected,
    Disconnected,
    Stale,
    AuthenticationFailed,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    #[default]
    Unknown,
    Idle,
    Preparing,
    Printing,
    Paused,
    Completed,
    Failed,
    Cancelled,
}

impl Phase {
    pub fn active(self) -> bool {
        matches!(self, Self::Preparing | Self::Printing | Self::Paused)
    }

    pub fn terminal(self) -> bool {
        matches!(self, Self::Completed | Self::Failed | Self::Cancelled)
    }
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Print {
    pub job_id: Option<i64>,
    pub printer_job_id: Option<String>,
    pub filename: Option<String>,
    pub state: Phase,
    pub raw_state: Option<String>,
    pub progress_percent: Option<u8>,
    pub current_layer: Option<u32>,
    pub total_layers: Option<u32>,
    pub remaining_seconds: Option<u32>,
    pub estimated_completion_at: Option<DateTime<Utc>>,
    pub started_at: Option<DateTime<Utc>>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Temperatures {
    pub nozzle_actual: Option<f64>,
    pub nozzle_target: Option<f64>,
    pub bed_actual: Option<f64>,
    pub bed_target: Option<f64>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Hardware {
    pub fan_speeds: Fans,
    pub filament_information: Option<String>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Fans {
    pub part: Option<u8>,
    pub hotend: Option<u8>,
    pub auxiliary: Option<u8>,
    pub chamber: Option<u8>,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct Alerts {
    pub active_errors: Vec<String>,
    pub print_error_code: Option<u32>,
    pub warnings: Vec<String>,
    pub stage: Option<u32>,
    pub filament_required: bool,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct CameraState {
    pub enabled: bool,
    pub available: bool,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
pub struct PrinterState {
    pub printer_id: String,
    pub printer_name: String,
    pub connection_state: Connection,
    pub last_update_at: Option<DateTime<Utc>>,
    pub revision: u64,
    pub print: Print,
    pub temperatures: Temperatures,
    pub hardware: Hardware,
    pub alerts: Alerts,
    pub camera: CameraState,
}

impl PrinterState {
    pub fn new(id: &str, name: &str, camera: bool) -> Self {
        Self {
            printer_id: id.into(),
            printer_name: name.into(),
            camera: CameraState {
                enabled: camera,
                available: camera,
            },
            ..Self::default()
        }
    }
}

// Subtask IDs take precedence over fallback task IDs. Learning a more
// specific identifier during a print does not establish a new job.
pub fn different_jobs(a: &Option<String>, b: &Option<String>) -> bool {
    matches!((a, b), (Some(a),Some(b)) if a.starts_with("task:") == b.starts_with("task:") && a != b)
}
