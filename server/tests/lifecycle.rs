use bambu_monitor::{
    lifecycle::{Kind, Tracker},
    printer::protocol::{Report, reduce},
    state::{Connection, Phase, PrinterState},
    storage,
};
use chrono::{DateTime, TimeDelta, Utc};
use proptest::prelude::*;
use serde_json::{Value, json};

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}

fn apply(state: &mut PrinterState, tracker: &mut Tracker, patch: Value) -> Vec<Kind> {
    let report = Report::parse(&serde_json::to_vec(&json!({"print": patch})).unwrap()).unwrap();
    *state = reduce(state, &report, now());
    tracker
        .observe(state, now())
        .events
        .into_iter()
        .map(|e| e.kind)
        .collect()
}

#[test]
fn job_identity_is_independent_of_filenames_and_delayed_task_ids() {
    use Kind::*;
    let mut tracker = Tracker::default();
    let mut state = PrinterState::default();
    let file = json!({"gcode_state":"RUNNING","subtask_id":"0","gcode_file":"same.gcode"});
    assert_eq!(
        apply(&mut state, &mut tracker, file.clone()),
        [PrintStarted]
    );
    assert_eq!(state.print.started_at, None);
    for patch in [
        json!({"task_id":"10"}),
        json!({"subtask_id":123}),
        json!({"task_id":10}),
        json!({"subtask_name":"Better name"}),
        json!({"gcode_state":"UNRECOGNIZED"}),
        json!({"gcode_state":"RUNNING"}),
    ] {
        assert!(apply(&mut state, &mut tracker, patch).is_empty());
    }
    assert_eq!(state.print.job_id, Some(1));
    assert_eq!(
        apply(
            &mut state,
            &mut tracker,
            json!({"gcode_state":"PAUSE","stg_cur":6})
        ),
        [PrintPaused, FilamentRequired]
    );
    assert!(apply(&mut state, &mut tracker, json!({"stg_cur":6})).is_empty());
    assert_eq!(
        apply(
            &mut state,
            &mut tracker,
            json!({"gcode_state":"RUNNING","stg_cur":0})
        ),
        [PrintResumed]
    );
    assert_eq!(
        apply(&mut state, &mut tracker, json!({"gcode_state":"FINISH"})),
        [PrintCompleted]
    );
    assert_eq!(apply(&mut state, &mut tracker, file), [PrintStarted]);
    assert_eq!(state.print.job_id, Some(2));
    assert_eq!(
        apply(&mut state, &mut tracker, json!({"print_error":50348044})),
        [PrintCancelled]
    );
    assert!(apply(&mut state, &mut tracker, json!({"gcode_state":"FAILED"})).is_empty());
}

#[test]
fn unexplained_job_changes_do_not_report_failure() {
    let mut t = Tracker::default();
    let mut s = PrinterState::default();
    apply(
        &mut s,
        &mut t,
        json!({"gcode_state":"RUNNING","subtask_id":"aaa","mc_percent":77}),
    );
    assert_eq!(
        apply(
            &mut s,
            &mut t,
            json!({"subtask_id":"bbb","gcode_state":"PREPARE"})
        ),
        [Kind::TrackingEnded, Kind::PrintStarted]
    );
    assert_eq!(s.print.progress_percent, None);
    assert_eq!(
        apply(&mut s, &mut t, json!({"gcode_state":"IDLE"})),
        [Kind::TrackingEnded]
    );
    assert_eq!(s.print.job_id, None);
}

#[tokio::test]
async fn wal_checkpoint_survives_process_restarts_and_deduplicates_terminal_events() {
    let directory = tempfile::tempdir().unwrap();
    let file = directory.path().join("history.sqlite");
    for (index, data) in [
        json!({"gcode_state":"PREPARE","subtask_name":"same"}),
        json!({"gcode_state":"RUNNING","mc_percent":37,"total_layer_num":50}),
        json!({"nozzle_temper":219.5}),
        json!({"gcode_state":"FAILED","print_error":123}),
        json!({"gcode_state":"FAILED"}),
    ]
    .into_iter()
    .enumerate()
    {
        let db = storage::open(&file).await.unwrap();
        let mut state = PrinterState::new("A1", "Demo", false);
        let mut tracker = storage::restore(&db, &mut state).await.unwrap();
        let at = now() + TimeDelta::minutes(index as i64);
        let report = Report::parse(&serde_json::to_vec(&json!({"print":data})).unwrap()).unwrap();
        state = reduce(&state, &report, at);
        let changes = tracker.observe(&mut state, at);
        if changes.checkpoint {
            storage::save(&db, &tracker, &state, &changes, None)
                .await
                .unwrap();
        }
        assert_eq!(state.print.job_id, Some(1));
        db.close().await;
    }
    let db = storage::open(&file).await.unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, String>("PRAGMA journal_mode")
            .fetch_one(&db)
            .await
            .unwrap(),
        "wal"
    );
    assert!(
        storage::restore(&db, &mut PrinterState::new("other", "Other", false))
            .await
            .is_err()
    );
    let jobs = storage::jobs(&db, None, 5).await.unwrap();
    assert_eq!(jobs.len(), 1);
    let job = storage::job(&db, 1).await.unwrap().unwrap();
    assert_eq!(job.outcome, Some(Phase::Failed));
    assert_eq!(job.total_layers, Some(50));
    assert_eq!(job.progress_percent, Some(37));
    assert_eq!(job.duration_seconds, Some(180));
    assert_eq!(job.errors, ["Print error 0000007B"]);
    let events = storage::events(&db, 1).await.unwrap();
    assert_eq!(
        events.iter().map(|e| e.kind.as_str()).collect::<Vec<_>>(),
        ["print_failed", "print_started"]
    );
}

proptest! {
    #[test]
    fn event_counts_follow_an_independent_model(steps in prop::collection::vec(0u8..12, 1..160)) {
        let mut model_running = false;
        let mut starts = 0;
        let mut terminals = 0;
        let mut state = PrinterState::default();
        let mut tracker = Tracker::default();
        let mut actual_starts = 0;
        let mut actual_ends = std::collections::HashSet::new();
        for step in steps {
            match step {
                0..=2 => {
                    if !model_running {starts+=1;}
                    model_running = true;
                    state.connection_state = Connection::Connected;
                    state.print.state = [Phase::Preparing,Phase::Printing,Phase::Paused][step as usize];
                }
                3..=5 => {
                    if model_running {terminals+=1;}
                    model_running = false;
                    state.connection_state = Connection::Connected;
                    state.print.state = [Phase::Failed, Phase::Cancelled, Phase::Completed][step as usize-3];
                }
                6 => state.connection_state=Connection::Disconnected,
                7 => state.connection_state=Connection::Connected,
                8 => {
                    tracker = serde_json::from_value(serde_json::to_value(tracker).unwrap()).unwrap();
                    state.connection_state=Connection::Connecting;
                }
                9 => {
                    model_running=false;
                    state.print.state=Phase::Idle;
                    state.connection_state=Connection::Connected;
                }
                10 => state.connection_state=Connection::Stale,
                _ => {} // duplicate or unrelated patch
            }
            for event in tracker.observe(&mut state,now()).events {
                match event.kind {
                    Kind::PrintStarted => actual_starts+=1,
                    Kind::PrintCompleted|Kind::PrintFailed|Kind::PrintCancelled =>
                        prop_assert!(actual_ends.insert(event.job_id.unwrap())),
                    _ => {}
                }
            }
            prop_assert_eq!(actual_starts,starts);
            prop_assert_eq!(actual_ends.len(),terminals);
            prop_assert!(tracker.observe(&mut state,now()).events.is_empty());
        }
    }
}

#[test]
fn late_terminal_fields_improve_history_without_a_second_end_event() {
    let mut tracker = Tracker::default();
    let mut state = PrinterState::default();
    apply(
        &mut state,
        &mut tracker,
        json!({"gcode_state":"PREPARE","subtask_id":"123","mc_percent":0}),
    );
    assert_eq!(
        apply(&mut state, &mut tracker, json!({"gcode_state":"FAILED"})),
        [Kind::PrintFailed]
    );
    tracker = serde_json::from_value(serde_json::to_value(&tracker).unwrap()).unwrap();
    let data = json!({"print":{"print_error":123,"mc_percent":72,"total_layer_num":274,"subtask_name":"Cube"}});
    state = reduce(
        &state,
        &Report::parse(&serde_json::to_vec(&data).unwrap()).unwrap(),
        now(),
    );
    let changes = tracker.observe(&mut state, now() + TimeDelta::seconds(5));
    assert!(changes.events.is_empty());
    assert_eq!(changes.jobs.len(), 1);
    let saved = &changes.jobs[0];
    assert_eq!(saved.id, 1);
    assert_eq!(saved.outcome, Some(Phase::Failed));
    assert_eq!(saved.ended_at, Some(now()));
    assert_eq!(saved.errors, ["Print error 0000007B"]);
    assert_eq!(saved.progress_percent, Some(72));
    assert_eq!(saved.total_layers, Some(274));
    assert_eq!(saved.filename.as_deref(), Some("Cube"));
    assert!(!tracker.observe(&mut state, now()).checkpoint);
    state.print.progress_percent = Some(0);
    state.alerts.active_errors.clear();
    assert!(tracker.observe(&mut state, now()).jobs.is_empty());
    assert_eq!(
        apply(
            &mut state,
            &mut tracker,
            json!({"gcode_state":"PREPARE","subtask_id":"124"})
        ),
        [Kind::PrintStarted]
    );
    assert_eq!(state.print.job_id, Some(2));
    assert_eq!(state.print.filename, None);
}
