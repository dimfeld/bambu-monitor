use std::time::Duration;

use bambu_monitor::{
    config::{Config, Scenario, Settings},
    run,
};
use reqwest::Client;
use serde_json::Value;
use tokio::{net::TcpListener, time::timeout};
use tokio_util::sync::CancellationToken;

// Exercise a real HTTP listener and the same background tasks used by the binary.
#[tokio::test]
async fn replays_jobs_with_no_clients_and_serves_history_over_http() {
    let dir = tempfile::tempdir().unwrap();
    let mut config = Config::default();
    config.server.database = dir.path().join("monitor.sqlite");
    let token = uuid::Uuid::new_v4().to_string();
    let settings = Settings {
        config,
        api_token: token.clone(),
        access: None,
        scenario: Scenario::Normal,
        replay: Some(include_str!("fixtures/replay.jsonl").into()),
        tick: Duration::from_millis(15),
    };
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v1", listener.local_addr().unwrap());
    let stop = CancellationToken::new();
    let task = tokio::spawn(run(listener, settings, stop.clone()));
    let http = Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(4))
        .build()
        .unwrap();
    let get = |path: &str| http.get(format!("{url}/{path}")).bearer_auth(&token);
    tokio::time::sleep(Duration::from_millis(250)).await;
    let mut stream = get("events")
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap();
    let mut data = Vec::new();
    while let Some(chunk) = stream.chunk().await.unwrap() {
        data.extend_from_slice(&chunk);
        if String::from_utf8_lossy(&data).contains("\"print_error_code\":123") {
            break;
        }
    }
    let status: Value = get("status").send().await.unwrap().json().await.unwrap();
    assert_eq!(status["print"]["job_id"], 2);
    assert_eq!(status["print"]["state"], "failed");
    let page: Value = get("history?limit=1")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(page["next_before"], 2);
    assert_eq!(page["jobs"][0]["outcome"], "failed");
    assert_eq!(page["jobs"][0]["errors"][0], "Print error 0000007B");
    let second: Value = get("history?limit=1&before=2")
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert!(second["next_before"].is_null());
    assert_eq!(second["jobs"][0]["outcome"], "completed");
    let detail: Value = get("history/1").send().await.unwrap().json().await.unwrap();
    assert_eq!(detail["job"]["filename"], "Vase.3mf");
    assert_eq!(detail["job"]["total_layers"], 64);
    let kinds: Vec<_> = detail["events"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v["kind"].as_str().unwrap())
        .collect();
    assert_eq!(
        kinds,
        [
            "print_completed",
            "print_resumed",
            "filament_required",
            "print_paused",
            "printer_reconnected",
            "printer_disconnected",
            "print_started"
        ]
    );
    assert_eq!(get("history/3").send().await.unwrap().status(), 404);
    assert_eq!(get("history?limit=101").send().await.unwrap().status(), 400);
    let frame = get("camera/snapshot")
        .send()
        .await
        .unwrap()
        .bytes()
        .await
        .unwrap();
    assert!(frame.starts_with(&[255, 216, 255]));
    stop.cancel();
    timeout(Duration::from_secs(5), task)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}
