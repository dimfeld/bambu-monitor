use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Map, Value};
use thiserror::Error;

use crate::state::{Connection, Phase, PrinterState};

pub const MAX_REPORT: usize = 256 * 1024;
const CANCELLED: u32 = 50_348_044;

#[derive(Debug, Error, PartialEq)]
pub enum ReportError {
    #[error("oversize report")]
    Oversize,
    #[error("malformed JSON")]
    Malformed,
    #[error("no print report")]
    Unrelated,
}

#[derive(Debug)]
pub struct Report(Map<String, Value>);

impl Report {
    pub fn parse(bytes: &[u8]) -> Result<Self, ReportError> {
        if bytes.len() > MAX_REPORT {
            return Err(ReportError::Oversize);
        }
        let mut root: Value = serde_json::from_slice(bytes).map_err(|_| ReportError::Malformed)?;
        match root.get_mut("print").map(Value::take) {
            Some(Value::Object(print))
                if !print.is_empty()
                    && print
                        .get("command")
                        .is_none_or(|value| value == "push_status") =>
            {
                Ok(Self(print))
            }
            _ => Err(ReportError::Unrelated),
        }
    }
}

fn phase(raw: &str) -> Phase {
    match raw.to_ascii_uppercase().as_str() {
        "IDLE" => Phase::Idle,
        "PREPARE" | "SLICING" | "PREPARING" => Phase::Preparing,
        "RUNNING" | "PRINTING" => Phase::Printing,
        "PAUSE" | "PAUSED" => Phase::Paused,
        "FINISH" | "COMPLETED" => Phase::Completed,
        "FAILED" | "FAIL" => Phase::Failed,
        "CANCELLED" | "CANCELED" => Phase::Cancelled,
        _ => Phase::Unknown,
    }
}

// Bambu sends both JSON numbers and decimal strings for these fields.
fn integer(v: &Value) -> Option<u32> {
    if let Some(s) = v.as_str() {
        return s.trim().parse().ok();
    }
    v.as_u64()?.try_into().ok()
}

fn temperature(v: &Value) -> Option<f64> {
    let n = v.as_f64().or_else(|| v.as_str()?.parse().ok())?;
    (-100.0..=600.0).contains(&n).then_some(n)
}

fn fan(v: &Value) -> Option<u8> {
    let raw = integer(v)?;
    (raw <= 15).then(|| ((raw * 100 + 7) / 15) as u8)
}

fn string(v: &Value) -> Option<String> {
    let text = v.as_str()?.trim();
    Some(text.chars().take(512).collect())
}

// A missing or malformed value does not erase a good reading. JSON null does.
fn patch<T>(to: &mut Option<T>, value: Option<&Value>, parse: impl FnOnce(&Value) -> Option<T>) {
    match value {
        Some(Value::Null) => *to = None,
        Some(v) => {
            if let Some(value) = parse(v) {
                *to = Some(value);
            }
        }
        None => {}
    }
}

fn identifier(v: &Value) -> Option<String> {
    string(v).or_else(|| v.as_u64().map(|n| n.to_string()))
}

fn job_identity(previous: &Option<String>, p: &Map<String, Value>) -> Option<String> {
    if let Some(v) = p.get("subtask_id") {
        if v.is_null() {
            return None;
        }
        if let Some(id) = identifier(v)
            && !id.is_empty()
            && id != "0"
        {
            return Some(id);
        }
    }
    // Empty and zero are sentinels on local jobs. A fallback task ID cannot
    // replace a known subtask in the middle of a print.
    if previous.as_ref().is_some_and(|id| !id.starts_with("task:")) {
        return previous.clone();
    }
    let mut id = previous.clone();
    patch(&mut id, p.get("task_id"), |v| {
        identifier(v).map(|s| format!("task:{s}"))
    });
    id.filter(|s| s != "task:" && s != "task:0")
}

fn warnings(v: &Value) -> Option<Vec<String>> {
    Some(
        v.as_array()?
            .iter()
            .filter_map(|entry| {
                let attr = integer(entry.get("attr")?)?;
                let code = integer(entry.get("code")?)?;
                Some(format!("HMS {attr:08X}-{code:08X}"))
            })
            .take(32)
            .collect(),
    )
}

pub fn reduce(old: &PrinterState, report: &Report, now: DateTime<Utc>) -> PrinterState {
    let p = &report.0;
    let mut next = old.clone();
    next.last_update_at = Some(now);
    next.connection_state = Connection::Connected;
    let print = &mut next.print;
    patch(&mut print.raw_state, p.get("gcode_state"), string);
    if p.contains_key("gcode_state") {
        print.state = print.raw_state.as_deref().map_or(Phase::Unknown, phase);
    }
    let id = job_identity(&old.print.printer_job_id, p);
    let new_id = crate::state::different_jobs(&old.print.printer_job_id, &id);
    let fresh = print.state.active()
        && (old.print.state.terminal() || old.print.state == Phase::Idle || new_id);
    if fresh {
        // Do not carry a finished job's progress, name or alerts into a new job.
        let state = print.state;
        let raw_state = print.raw_state.take();
        *print = Default::default();
        print.state = state;
        print.raw_state = raw_state;
        print.printer_job_id = job_identity(&None, p);
        next.alerts = Default::default();
    } else {
        print.printer_job_id = id;
    }

    let name = p
        .get("subtask_name")
        .filter(|v| v.as_str() != Some(""))
        .or_else(|| p.get("gcode_file"))
        .or_else(|| p.get("subtask_name"));
    patch(&mut print.filename, name, string);
    print.filename = print.filename.take().filter(|s| !s.is_empty());
    patch(&mut print.progress_percent, p.get("mc_percent"), |v| {
        integer(v).filter(|&n| n <= 100).map(|n| n as u8)
    });
    patch(&mut print.current_layer, p.get("layer_num"), integer);
    patch(&mut print.total_layers, p.get("total_layer_num"), integer);
    let remaining = p.get("mc_remaining_time");
    patch(&mut print.remaining_seconds, remaining, |v| {
        integer(v)?.checked_mul(60)
    });

    let t = &mut next.temperatures;
    patch(&mut t.nozzle_actual, p.get("nozzle_temper"), temperature);
    patch(
        &mut t.nozzle_target,
        p.get("nozzle_target_temper"),
        temperature,
    );
    patch(&mut t.bed_actual, p.get("bed_temper"), temperature);
    patch(&mut t.bed_target, p.get("bed_target_temper"), temperature);

    let fans = &mut next.hardware.fan_speeds;
    patch(&mut fans.part, p.get("cooling_fan_speed"), fan);
    patch(&mut fans.hotend, p.get("heatbreak_fan_speed"), fan);
    patch(&mut fans.auxiliary, p.get("big_fan1_speed"), fan);
    patch(&mut fans.chamber, p.get("big_fan2_speed"), fan);
    let spool = p.get("vt_tray").and_then(|v| {
        if v.is_null() {
            Some(v)
        } else {
            v.get("tray_type")
        }
    });
    patch(&mut next.hardware.filament_information, spool, string);

    let alerts = &mut next.alerts;
    if old.print.state == Phase::Paused
        && print.state != Phase::Paused
        && print.state != Phase::Unknown
    {
        // Pause and resume reports can arrive separately from a stage change.
        alerts.stage = None;
    }
    patch(&mut alerts.stage, p.get("stg_cur"), integer);
    if let Some(v) = p.get("hms") {
        if v.is_null() {
            alerts.warnings.clear();
        } else if let Some(list) = warnings(v) {
            alerts.warnings = list;
        }
    }
    if let Some(v) = p.get("print_error") {
        let code = integer(v);
        if code.is_some() || v.is_null() {
            alerts.active_errors.clear();
            alerts.print_error_code = code.filter(|&n| n != 0 && n != CANCELLED);
        }
        match code {
            Some(CANCELLED) => print.state = Phase::Cancelled,
            Some(0) | None => {}
            Some(code) => alerts.active_errors.push(format!("Print error {code:08X}")),
        }
    }
    if !fresh && old.print.state == Phase::Cancelled && print.state == Phase::Failed {
        print.state = Phase::Cancelled;
    }
    alerts.filament_required =
        alerts.stage == Some(6) || matches!(alerts.print_error_code, Some(0x07FF8007 | 0x07FE8007));
    if !matches!(print.state, Phase::Preparing | Phase::Printing) {
        print.estimated_completion_at = None;
    } else if print.remaining_seconds != old.print.remaining_seconds
        || print.estimated_completion_at.is_none()
        || fresh
    {
        print.estimated_completion_at = print
            .remaining_seconds
            .and_then(|s| now.checked_add_signed(TimeDelta::seconds(s.into())));
    }
    next
}
