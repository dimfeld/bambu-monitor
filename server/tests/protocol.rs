use bambu_monitor::{
    printer::protocol::{MAX_REPORT, Report, ReportError, reduce},
    state::{Connection, Phase, PrinterState},
};
use chrono::{DateTime, TimeDelta, Utc};
use proptest::prelude::*;
use serde_json::{Value, json};

fn time() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

fn active() -> PrinterState {
    let report = Report::parse(include_bytes!("fixtures/active.json")).unwrap();
    reduce(&PrinterState::default(), &report, time())
}

fn patch(old: &PrinterState, obj: Value) -> PrinterState {
    let bytes = serde_json::to_vec(&json!({"print":obj})).unwrap();
    reduce(
        old,
        &Report::parse(&bytes).unwrap(),
        time() + TimeDelta::seconds(10),
    )
}

#[test]
fn decodes_an_a1_report_and_merges_only_present_fields() {
    let state = active();
    assert_eq!(state.connection_state, Connection::Connected);
    assert_eq!(state.print.state, Phase::Printing);
    assert_eq!(state.print.printer_job_id.as_deref(), Some("123"));
    assert_eq!(state.print.progress_percent, Some(37));
    assert_eq!(state.print.remaining_seconds, Some(1680));
    assert_eq!(
        state.print.estimated_completion_at,
        Some(time() + TimeDelta::minutes(28))
    );
    assert_eq!(state.temperatures.nozzle_actual, Some(219.5));
    assert_eq!(state.hardware.fan_speeds.part, Some(80));
    assert_eq!(state.hardware.filament_information.as_deref(), Some("PLA"));
    assert_eq!(state.alerts.warnings, ["HMS 0000007B-000001C8"]);
    let updated = patch(
        &state,
        json!({"bed_temper":null, "mc_percent":-1, "nozzle_temper":"NaN",
        "mc_remaining_time":28,"cooling_fan_speed":999,"unknown":false}),
    );
    assert_eq!(updated.print, state.print);
    assert_eq!(updated.hardware, state.hardware);
    assert_eq!(updated.temperatures.bed_actual, None);
    assert_eq!(updated.temperatures.nozzle_actual, Some(219.5));
    assert!(updated.last_update_at > state.last_update_at);
    let cleared = patch(
        &updated,
        json!({"hms":[], "mc_remaining_time":null, "subtask_id":null, "layer_num":null}),
    );
    assert!(cleared.alerts.warnings.is_empty());
    assert_eq!(cleared.print.printer_job_id, None);
    assert_eq!(cleared.print.current_layer, None);
    assert_eq!(cleared.print.estimated_completion_at, None);
}

#[test]
fn preserves_unknown_states_and_clears_job_fields_on_a_new_print() {
    let unknown = patch(&active(), json!({"gcode_state":"LevelNext"}));
    assert_eq!(unknown.print.state, Phase::Unknown);
    assert_eq!(unknown.print.raw_state.as_deref(), Some("LevelNext"));
    let paused = patch(&active(), json!({"gcode_state":"PAUSE","stg_cur":6}));
    assert!(paused.alerts.filament_required);
    assert_eq!(paused.print.estimated_completion_at, None);
    let resumed = patch(&paused, json!({"gcode_state":"RUNNING","stg_cur":0}));
    assert!(!resumed.alerts.filament_required);
    assert_eq!(
        resumed.print.estimated_completion_at,
        Some(time() + TimeDelta::seconds(1690))
    );
    let cancelled = patch(&resumed, json!({"print_error":50348044}));
    let end = patch(&cancelled, json!({"gcode_state":"FAILED","print_error":0}));
    assert_eq!(end.print.state, Phase::Cancelled);
    let begin = patch(&end, json!({"gcode_state":"PREPARE","subtask_id":"0"}));
    assert_eq!(begin.print.printer_job_id, None);
    assert_eq!(begin.print.filename, None);
    assert_eq!(begin.print.progress_percent, None);
    assert_eq!(begin.print.current_layer, None);
    assert_eq!(begin.print.remaining_seconds, None);
    assert_eq!(begin.temperatures, active().temperatures);
}

#[test]
fn rejects_unrelated_malformed_and_large_traffic() {
    assert_eq!(Report::parse(b"{").unwrap_err(), ReportError::Malformed);
    assert_eq!(
        Report::parse(br#"{"print":[]}"#).unwrap_err(),
        ReportError::Unrelated
    );
    assert_eq!(
        Report::parse(&vec![0; MAX_REPORT + 1]).unwrap_err(),
        ReportError::Oversize
    );
}

proptest! {
    #[test]
    fn arbitrary_messages_are_safe(payload in prop::collection::vec(any::<u8>(), 0..4096)) {
        if let Ok(report) = Report::parse(&payload) {
            let _ = reduce(&active(), &report, time());
        }
    }

    #[test]
    fn partial_telemetry_preserves_other_fields(layer in any::<u32>(), left in any::<u32>()) {
        let state = active();
        let next = patch(&state, json!({"layer_num":layer, "mc_remaining_time":left}));
        prop_assert_eq!(state.print.filename, next.print.filename);
        prop_assert_eq!(next.print.current_layer, Some(layer));
        prop_assert_eq!(next.print.remaining_seconds, left.checked_mul(60).or(Some(1680)));
        prop_assert_eq!(state.temperatures, next.temperatures);
        prop_assert_eq!(state.alerts, next.alerts);
    }
}

#[test]
fn command_responses_do_not_count_as_fresh_status() {
    let ack = br#"{"print":{"command":"pause","result":"success","sequence_id":"8"}}"#;
    assert_eq!(Report::parse(ack).unwrap_err(), ReportError::Unrelated);
}

#[test]
fn a_resumed_print_does_not_keep_a_pause_reason_without_a_new_stage() {
    let paused = patch(&active(), json!({"gcode_state":"PAUSE", "stg_cur":6}));
    let partial = patch(&paused, json!({"mc_percent":38}));
    assert!(partial.alerts.filament_required);
    let running = patch(&partial, json!({"gcode_state":"RUNNING"}));
    assert!(!running.alerts.filament_required);
    assert_eq!(running.alerts.stage, None);
    for code in [0x07FF8007, 0x07FE8007] {
        let loading = patch(&running, json!({"print_error":code}));
        assert!(loading.alerts.filament_required);
        assert!(
            patch(&loading, json!({"stg_cur":0}))
                .alerts
                .filament_required
        );
        assert!(
            !patch(&loading, json!({"print_error":0}))
                .alerts
                .filament_required
        );
    }
}

#[test]
fn a_missing_subtask_does_not_downgrade_the_active_job_identifier() {
    let first = active();
    let next = patch(&first, json!({"subtask_id":"0","task_id":"12"}));
    assert_eq!(next.print.printer_job_id, first.print.printer_job_id);
    let second = patch(&next, json!({"subtask_id":"124"}));
    assert_eq!(second.print.filename, None);
    assert_eq!(second.print.progress_percent, None);
}
