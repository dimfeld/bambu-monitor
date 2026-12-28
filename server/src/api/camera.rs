use std::{convert::Infallible, time::Duration};

use axum::{
    Json,
    body::Body,
    extract::State,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use bytes::Bytes;
use serde_json::json;
use tokio::time::timeout;

use super::App;
use crate::printer::camera::Viewer;

type Unavailable = (StatusCode, Json<serde_json::Value>);

fn unavailable(reason: &str) -> Unavailable {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error":reason})),
    )
}

async fn first(app: &App) -> Result<(Viewer, Bytes), Unavailable> {
    let camera = app
        .camera
        .as_ref()
        .ok_or_else(|| unavailable("Camera disabled"))?;
    let mut viewer = camera
        .subscribe()
        .ok_or_else(|| unavailable("Too many viewers"))?;
    let frame = tokio::select! {
        _ = app.stop.cancelled() => None,
        result = timeout(Duration::from_secs(6), viewer.next_frame()) => result.ok().flatten(),
    }
    .ok_or_else(|| unavailable("No camera frame available"))?;
    Ok((viewer, frame))
}

pub async fn snapshot(State(app): State<App>) -> Result<Response, Unavailable> {
    let (_, frame) = first(&app).await?;
    Ok(([(header::CONTENT_TYPE, "image/jpeg")], frame).into_response())
}

pub async fn stream(State(app): State<App>) -> Result<Response, Unavailable> {
    let (mut viewer, mut frame) = first(&app).await?;
    let output = async_stream::stream! {
        loop {
            yield Ok::<_, Infallible>(Bytes::from(format!(
                "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n", frame.len())));
            yield Ok(frame);
            yield Ok(Bytes::from_static(b"\r\n"));
            tokio::select! {
                _ = app.stop.cancelled() => break,
                result = timeout(Duration::from_secs(20), viewer.next_frame()) => match result {
                    Ok(Some(next)) => frame = next,
                    _ => break,
                }
            }
        }
    };
    Ok((
        [
            (
                header::CONTENT_TYPE,
                "multipart/x-mixed-replace; boundary=frame",
            ),
            (header::HeaderName::from_static("x-accel-buffering"), "no"),
        ],
        Body::from_stream(output),
    )
        .into_response())
}
