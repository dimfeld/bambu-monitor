use std::sync::Arc;

use axum::{
    body::Body,
    http::{Request, StatusCode, header},
};
use bambu_monitor::{
    api::{App, router},
    state::PrinterState,
};
use http_body_util::BodyExt;
use tokio::sync::watch;
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

fn request(path: &str, token: Option<&str>) -> Request<Body> {
    let mut builder = Request::get(path);
    if let Some(token) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {token}"));
    }
    builder.body(Body::empty()).unwrap()
}

#[tokio::test]
async fn health_is_independent_and_all_data_is_private() {
    let (_, states) = watch::channel(Arc::new(PrinterState::new("demo", "Demo", false)));
    let app = router(
        App {
            states,
            stop: CancellationToken::new(),
        },
        "fixture",
    );
    let health = app
        .clone()
        .oneshot(request("/healthz", None))
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    for path in ["/api/v1/status", "/api/v1/events"] {
        for token in [None, Some("wrong")] {
            let response = app.clone().oneshot(request(path, token)).await.unwrap();
            assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
        }
    }
    let response = app
        .oneshot(request("/api/v1/status", Some("fixture")))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    let body = response.into_body().collect().await.unwrap().to_bytes();
    let state: PrinterState = serde_json::from_slice(&body).unwrap();
    assert_eq!(state.printer_name, "Demo");
    assert_eq!(state.print.progress_percent, None);
}

#[tokio::test]
async fn slow_and_reconnecting_clients_receive_the_latest_snapshot() {
    let (tx, states) = watch::channel(Arc::new(PrinterState::default()));
    let stop = CancellationToken::new();
    let app = router(
        App {
            states,
            stop: stop.clone(),
        },
        "fixture",
    );
    let open = || {
        app.clone()
            .oneshot(request("/api/v1/events", Some("fixture")))
    };
    let response = open().await.unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "text/event-stream"
    );
    let mut stream = response.into_body();
    let first = read_event(&mut stream).await;
    assert!(first.contains("event: printer_state\n"));
    assert!(first.contains("id: 0\n"));
    for revision in 1..=10_000 {
        tx.send_replace(Arc::new(PrinterState {
            revision,
            ..Default::default()
        }));
    }
    let last = read_event(&mut stream).await;
    assert!(last.contains("id: 10000\n"));
    assert!(last.contains("\"revision\":10000"));
    let reconnect = read_event(&mut open().await.unwrap().into_body()).await;
    assert_eq!(last, reconnect);
    stop.cancel();
    assert!(stream.frame().await.is_none());
}

async fn read_event(body: &mut Body) -> String {
    let bytes = body.frame().await.unwrap().unwrap().into_data().unwrap();
    String::from_utf8(bytes.to_vec()).unwrap()
}
