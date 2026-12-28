use axum::{
    Json,
    extract::{Path, Query, State},
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{ApiError, App};
use crate::storage;

#[derive(Deserialize)]
pub struct Page {
    limit: Option<u32>,
    before: Option<i64>,
}

pub async fn list(
    State(app): State<App>,
    Query(page): Query<Page>,
) -> Result<Json<Value>, ApiError> {
    let limit = page.limit.unwrap_or(25);
    if !(1..=100).contains(&limit) || page.before.is_some_and(|id| id < 1) {
        return Err(ApiError::Invalid(
            "Use a limit of 1 to 100 and a positive cursor",
        ));
    }
    let mut jobs = storage::jobs(&app.db, page.before, limit + 1).await?;
    let next = if jobs.len() > limit as usize {
        jobs.pop();
        jobs.last().map(|job| job.id)
    } else {
        None
    };
    Ok(Json(json!({"jobs":jobs,"next_before":next})))
}

pub async fn detail(State(app): State<App>, Path(id): Path<i64>) -> Result<Json<Value>, ApiError> {
    let job = storage::job(&app.db, id).await?.ok_or(ApiError::Missing)?;
    let events = storage::events(&app.db, id).await?;
    Ok(Json(json!({"job":job,"events":events})))
}
