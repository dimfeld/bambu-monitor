//! The printer supplies a file and sometimes a task ID. Each observed run gets
//! its own local ID, including successive prints of the same file.
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::state::{Connection, Phase, PrinterState};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Job {
    pub id: i64,
    pub printer_job_id: Option<String>,
    pub filename: Option<String>,
    pub first_seen_at: DateTime<Utc>,
    pub started_at: Option<DateTime<Utc>>,
    pub ended_at: Option<DateTime<Utc>>,
    pub outcome: Option<Phase>,
    pub progress_percent: Option<u8>,
    pub total_layers: Option<u32>,
    pub duration_seconds: Option<i64>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    PrintStarted,
    PrintPaused,
    PrintResumed,
    PrintCompleted,
    PrintFailed,
    PrintCancelled,
    FilamentRequired,
    TrackingEnded,
    PrinterDisconnected,
    PrinterReconnected,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Event {
    pub job_id: Option<i64>,
    pub kind: Kind,
    pub at: DateTime<Utc>,
    pub metadata: Value,
}

#[derive(Debug, Default)]
pub struct Changes {
    pub jobs: Vec<Job>,
    pub events: Vec<Event>,
    pub checkpoint: bool,
}

impl Changes {
    fn event(&mut self, job_id: Option<i64>, kind: Kind, at: DateTime<Utc>, metadata: Value) {
        self.events.push(Event {
            job_id,
            kind,
            at,
            metadata,
        });
    }
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Tracker {
    sequence: i64,
    online: Option<bool>,
    // Keep the last finished job until an idle report or a new print.
    #[serde(alias = "active")]
    job: Option<Job>,
    phase: Phase,
    filament: bool,
}

impl Tracker {
    pub fn observe(&mut self, state: &mut PrinterState, at: DateTime<Utc>) -> Changes {
        let before = self.clone();
        let mut changes = Changes::default();
        let id = self
            .job
            .as_ref()
            .filter(|job| job.outcome.is_none())
            .map(|job| job.id);
        match state.connection_state {
            Connection::Connecting => {}
            Connection::Connected => {
                if self.online == Some(false) {
                    changes.event(id, Kind::PrinterReconnected, at, json!({}));
                }
                self.online = Some(true);
                self.update_print(state, at, &mut changes);
            }
            other => {
                if self.online == Some(true) {
                    changes.event(id, Kind::PrinterDisconnected, at, json!({"reason":other}));
                    self.online = Some(false);
                }
            }
        }
        changes.checkpoint = *self != before || !changes.events.is_empty();
        if self.job != before.job
            && let Some(job) = &self.job
        {
            changes.jobs.push(job.clone());
        }
        changes
    }

    fn update_print(&mut self, state: &mut PrinterState, at: DateTime<Utc>, changes: &mut Changes) {
        let print = &mut state.print;
        let phase = print.state;
        if phase == Phase::Unknown {
            return;
        }

        let different_id = self.job.as_ref().is_some_and(|job| {
            crate::state::different_jobs(&job.printer_job_id, &print.printer_job_id)
        });
        if let Some(job) = &mut self.job
            && let Some(outcome) = job.outcome
        {
            if phase.terminal() && !different_id {
                // A terminal report can precede the error, name or last progress.
                // Ignore subsequent resets. The original event and end time stand.
                if phase == outcome && print.job_id == Some(job.id) {
                    if job.filename.is_none() {
                        job.filename.clone_from(&print.filename);
                    }
                    if job.printer_job_id.is_none() {
                        job.printer_job_id.clone_from(&print.printer_job_id);
                    }
                    job.total_layers = job.total_layers.or(print.total_layers);
                    job.progress_percent = job.progress_percent.max(print.progress_percent);
                    if job.errors.is_empty() && outcome == Phase::Failed {
                        job.errors.clone_from(&state.alerts.active_errors);
                    }
                }
                return;
            }
            self.job = None;
        }

        if (phase == Phase::Idle || different_id)
            && let Some(mut old) = self.job.take()
        {
            // We did not observe this job's outcome. Never send an inferred failure.
            old.outcome = Some(Phase::Unknown);
            changes.event(
                Some(old.id),
                Kind::TrackingEnded,
                at,
                json!({"reason":if different_id {"different_job"} else {"idle"}}),
            );
            changes.jobs.push(old);
            self.filament = false;
        }
        if phase == Phase::Idle || different_id {
            print.job_id = None;
            print.started_at = None;
        }

        if phase.active() && self.job.is_none() {
            self.sequence += 1;
            let observed_start = phase == Phase::Preparing
                || self.phase == Phase::Idle
                || self.phase.terminal()
                || different_id;
            self.job = Some(Job {
                id: self.sequence,
                printer_job_id: None,
                filename: None,
                first_seen_at: at,
                started_at: observed_start.then_some(at),
                ended_at: None,
                outcome: None,
                progress_percent: None,
                total_layers: None,
                duration_seconds: None,
                errors: vec![],
            });
            changes.event(
                Some(self.sequence),
                Kind::PrintStarted,
                at,
                json!({"observed_start":observed_start}),
            );
            self.phase = Phase::Unknown;
            self.filament = false;
        }

        if let Some(job) = &mut self.job {
            let id = Some(job.id);
            print.job_id = id;
            print.started_at = job.started_at;
            if let Some(name) = &print.filename {
                job.filename = Some(name.clone());
            }
            if let Some(key) = &print.printer_job_id {
                job.printer_job_id = Some(key.clone());
            }
            job.progress_percent = print.progress_percent.or(job.progress_percent);
            job.total_layers = print.total_layers.or(job.total_layers);
            if !state.alerts.active_errors.is_empty() {
                job.errors.clone_from(&state.alerts.active_errors);
            }
            if phase.terminal() {
                let kind = match phase {
                    Phase::Completed => Kind::PrintCompleted,
                    Phase::Failed => Kind::PrintFailed,
                    Phase::Cancelled => Kind::PrintCancelled,
                    _ => unreachable!(),
                };
                job.outcome = Some(phase);
                job.ended_at = Some(at);
                job.duration_seconds = job
                    .started_at
                    .map(|start| (at - start).num_seconds())
                    .filter(|s| *s >= 0);
                changes.event(
                    id,
                    kind,
                    at,
                    json!({"progress_percent":job.progress_percent,"errors":job.errors}),
                );
                self.filament = false;
            } else {
                if phase == Phase::Paused && self.phase != Phase::Paused {
                    changes.event(
                        id,
                        Kind::PrintPaused,
                        at,
                        json!({"stage":state.alerts.stage}),
                    );
                } else if self.phase == Phase::Paused && phase == Phase::Printing {
                    changes.event(id, Kind::PrintResumed, at, json!({}));
                }
                if state.alerts.filament_required && !self.filament {
                    changes.event(
                        id,
                        Kind::FilamentRequired,
                        at,
                        json!({"stage":state.alerts.stage}),
                    );
                }
                self.filament = state.alerts.filament_required;
            }
        }
        self.phase = phase;
    }
}
