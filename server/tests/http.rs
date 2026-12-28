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
            environment: None,
            db: sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap(),
            camera: None,
            states,
            stop: CancellationToken::new(),
        },
        "fixture",
    );
    let page = app.clone().oneshot(request("/", None)).await.unwrap();
    assert_eq!(page.status(), StatusCode::OK);
    assert_eq!(page.headers()[header::CACHE_CONTROL], "no-store");
    assert!(
        page.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap()
            .contains("frame-ancestors 'none'")
    );
    let body = page.into_body().collect().await.unwrap().to_bytes();
    assert!(
        std::str::from_utf8(&body)
            .unwrap()
            .contains("Bambu Monitor")
    );
    let dashboard_status = app
        .clone()
        .oneshot(request("/dashboard/status", None))
        .await
        .unwrap();
    assert_eq!(dashboard_status.status(), StatusCode::OK);
    assert_eq!(
        dashboard_status.headers()[header::CACHE_CONTROL],
        "no-store"
    );
    let dashboard_camera = app
        .clone()
        .oneshot(request("/dashboard/camera/snapshot", None))
        .await
        .unwrap();
    assert_eq!(dashboard_camera.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        dashboard_camera.headers()[header::CACHE_CONTROL],
        "no-store"
    );
    let health = app
        .clone()
        .oneshot(request("/healthz", None))
        .await
        .unwrap();
    assert_eq!(health.status(), StatusCode::OK);
    for path in [
        "/api/v1/status",
        "/api/v1/events",
        "/api/v1/camera/snapshot",
        "/api/v1/camera/stream",
    ] {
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
            environment: None,
            db: sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap(),
            camera: None,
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

#[tokio::test]
async fn snapshot_and_multipart_stream_share_a_valid_frame() {
    let (_, states) = watch::channel(Arc::new(PrinterState::new("demo", "Demo", true)));
    let (tx, _) = tokio::sync::mpsc::channel(1);
    let (camera, supervisor) =
        bambu_monitor::printer::camera::channel(tx, std::time::Duration::ZERO);
    let task = tokio::spawn(supervisor.run(None));
    let stop = CancellationToken::new();
    let app = router(
        App {
            environment: None,
            db: sqlx::SqlitePool::connect_lazy("sqlite::memory:").unwrap(),
            camera: Some(camera),
            states,
            stop: stop.clone(),
        },
        "fixture",
    );
    let response = app
        .clone()
        .oneshot(request("/api/v1/camera/stream", Some("fixture")))
        .await
        .unwrap();
    assert_eq!(
        response.headers()[header::CONTENT_TYPE],
        "multipart/x-mixed-replace; boundary=frame"
    );
    let mut body = response.into_body();
    let headers = read_event(&mut body).await;
    let jpeg = body.frame().await.unwrap().unwrap().into_data().unwrap();
    assert!(headers.starts_with("--frame\r\nContent-Type: image/jpeg\r\n"));
    assert!(headers.contains(&format!("Content-Length: {}\r\n\r\n", jpeg.len())));
    assert!(jpeg.starts_with(&[255, 216, 255]) && jpeg.ends_with(&[255, 217]));
    let response = app
        .oneshot(request("/api/v1/camera/snapshot", Some("fixture")))
        .await
        .unwrap();
    assert_eq!(response.headers()[header::CONTENT_TYPE], "image/jpeg");
    assert_eq!(response.headers()[header::CACHE_CONTROL], "no-store");
    assert_eq!(
        response.into_body().collect().await.unwrap().to_bytes(),
        jpeg
    );
    stop.cancel();
    assert_eq!(read_event(&mut body).await, "\r\n");
    assert!(body.frame().await.is_none());
    drop(body);
    task.await.unwrap();
}
