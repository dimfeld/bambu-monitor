# Bambu Monitor

<img src="docs/dashboard.jpeg" width="232" align="right" alt="iPhone dashboard during a simulated A1 print at 43 percent">

Use a Linux server and an iPhone to monitor one Bambu Lab A1. The server
reads printer status over the LAN, keeps print history and shares the built-in
camera. The iPhone app shows progress, time, temperatures, layers and alerts.
You can enable Apple push notifications and a Live Activity on the Lock Screen
and Dynamic Island. There are no printer controls.

The server works without an open app. SQLite, the web API and the printer
adapters run in one process. The iPhone connects only to the server.

## Try the demo

Install stable Rust, a C toolchain, CMake and Perl. From the repository root,
run these commands on macOS or Linux.

```sh
cd server
cargo run --locked -- --mock-printer
```

The demo listens on `127.0.0.1:8080`. If the port is in use, add
`--listen 127.0.0.1:18080` and use the new port below. The demo keeps its
history in `server/data/mock.sqlite`. It creates a private token file at
`server/data/mock-token` unless you set `BAMBU_API_TOKEN` or its file path.

On a Mac, open [BambuMonitor.xcodeproj](ios/BambuMonitor.xcodeproj) in Xcode.
Run **BambuMonitor** on an iOS 18 or later simulator. In **Settings**, enter
`http://127.0.0.1:8080` and the token from the file. Tap **Save**. You should
see a simulated print and a [sample camera image](server/assets/README.md).
The demo advances one percent per second. The time estimate uses simulated
minutes.

To check the API directly, open another terminal in `server`. Use the token
file for the authorization header. Stop the event stream with Control-C.

```sh
curl -fsS http://127.0.0.1:8080/healthz
printf 'Authorization: Bearer %s\n' "$(cat data/mock-token)" |
  curl -fsS --header @- http://127.0.0.1:8080/api/v1/status
printf 'Authorization: Bearer %s\n' "$(cat data/mock-token)" |
  curl -fsSN --header @- http://127.0.0.1:8080/api/v1/events
```

Use Control-C to stop the server. Restart it to resume an active demo job.
Choose a scenario with `--mock-scenario`. The choices are `normal`, `pause`,
`filament`, `failure`, `cancel`, `disconnect` and `malformed`. Interruptions
occur at 25% and failure or cancellation occurs at 60%. Change the tick
duration with `--mock-interval-ms`. To play a sequence once and keep its
last state, use this command in `server`.

```sh
cargo run --locked -- --mock-printer --mock-replay tests/fixtures/replay.jsonl
```

A replay accepts one JSON report or connection change per line. Use a separate
database for each printer and for the demo. An explicit `--config` also applies
to mock mode, including its notification settings.

## Web dashboard

Open the server URL in a browser. The dashboard shows printer status, progress,
temperatures and camera snapshots. It refreshes every five seconds. The dashboard
and its read-only status and camera endpoints do not require a token. Restrict
access to a trusted network and use private HTTPS for access from another device.
The other API endpoints still require the API token.

## Install and test

1. Read the [A1 protocol notes and hardware checks](docs/printer-protocol.md).
2. [Build and install the server](docs/deployment.md). Keep the printer on the
   private LAN. Use HTTPS for the iPhone.
3. [Sign and install the app](docs/ios-setup.md). Enable push delivery if needed.

The [architecture](docs/architecture.md) describes the data flow and recovery
rules. See the [OpenAPI contract](docs/openapi.yaml) for the HTTP API and the
[checklist](docs/checklist.md) for checks that still need equipment.

## Development checks

Run the Rust checks in `server`.

```sh
cargo fmt --check
cargo clippy --all-targets --all-features -- -D warnings
cargo test --locked
```

On a Mac with Xcode and a simulator, run these checks from the repository root.

```sh
(cd ios && xcrun swift-format lint --strict --recursive BambuMonitor BambuMonitorTests BambuMonitorWidgets Shared)
python3 scripts/test-ios.py
```

The script builds the server, starts a private demo on a free loopback port,
runs the app tests and stops that server. It uses a separate app ID for the
tests. The Xcode test report contains screen captures. The default simulator
is iPhone 17 Pro. You can pass another installed simulator as the first
argument, for example `'platform=iOS Simulator,name=iPhone 16e'`.
