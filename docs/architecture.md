# Architecture

One server monitors one A1. Only the server needs the printer address and
access code. The iPhone uses the [HTTP API](openapi.yaml) and Apple services.

```text
A1 status (MQTT/TLS)  ──► reports ──► reducer ──► print tracker ──► SQLite
                                            │                       │
                                            ▼                       ▼
                                       status + SSE           delivery queue
                                            │                       │
A1 camera (TLS) ──► latest JPEG ──► snapshot + MJPEG                 APNs
                                            │                       │
                                            └──────► iPhone ◄───────┘
```

## Status and recovery

The MQTT task subscribes even when there are no clients. It requests one
full report per subscription. It rejects reports over 256 KiB and ignores
malformed data. A 10-second connection timeout and a configurable report
timeout detect failures. Reconnect delays increase with jitter to 60 seconds.
The [protocol notes](printer-protocol.md) describe the firmware assumptions.

The connection task and camera supervisor share a bounded channel with
32 slots. One task merges reports in order. It keeps absent readings, clears
explicit nulls and retains unknown print states in `raw_state`. Times in
the API use UTC. The server calculates an ETA when the reported time changes.
It clears the ETA on pause and calculates it again on resume.

Each HTTP client reads an immutable snapshot. The SSE stream starts with
the latest snapshot and sends a comment every 15 seconds during quiet periods.
A slow client can skip intermediate revisions. A revision identifies an
update in a running process. Use the new snapshot after reconnection. There
is no event replay or requirement for continuous revision numbers.

The tracker assigns a local job ID. A changed printer ID for a job, an
observed end or an idle interval can separate two runs of the same file.
The first observation of a running print may be late. In that case its
start and duration can be unknown. Lost connectivity keeps the active job.
If an idle report or a new job replaces it without a terminal report, the
old outcome is unknown. Identical runs with no IDs and no observed boundary
cannot be separated reliably.

## Persistence and delivery

SQLx runs embedded migrations at startup. SQLite uses WAL and full synchronous
writes. One transaction records job changes, events, the recovery checkpoint
and pending notifications. The checkpoint includes the current print,
alerts and tracker state. The database excludes camera images and raw reports.
After restart, the connection starts in the connecting state. The server
keeps the last saved print until it receives fresh data.

If a write fails, the server logs the error, marks the snapshot stale and
retries the transaction. The input queue limits memory use during a database
outage. Check disk space and permissions if updates stop. The health check
only tests HTTP availability. Check the authenticated status for freshness.

A separate task sends pending requests to APNs over HTTP/2. A unique key
per device, environment and job prevents duplicate terminal alerts. A
short delay allows a resume or filament event to suppress a pause alert.
The server shortens long display names in alerts to stay within the
[APNs payload limit](https://developer.apple.com/documentation/usernotifications/generating-a-remote-notification).
This does not change the name in history.
Disconnects do not send alerts. Delivery uses the current device token,
bounded retries and expiry times. An APNs response confirms acceptance only.
A crash after acceptance and before the database commit can cause a retry.

The phone can register a push-to-start token and a separate token for each
Live Activity. The server waits eight seconds before a remote start so a
local activity can register first. It keeps one pending update per activity.
A change of two percentage points, two minutes of ETA, state, connectivity
or attention can trigger an update. The server also refreshes active content
after ten minutes of reports. The phone renders the countdown locally.
See [iPhone setup](ios-setup.md) for delivery limits and device checks.

## Camera, app and shutdown

The first viewer starts the camera task. Up to 16 viewers share the latest
frame. The parser checks the frame length, JPEG markers and dimensions.
The compressed image limit is 2 MiB. The server sends the original JPEG.
Slow viewers skip frames. A missing first frame returns HTTP 503 after
six seconds. A stalled MJPEG stream closes so clients can reconnect.
The idle timer releases the printer camera when no viewers remain.

The app loads a cached snapshot for its saved server, fetches status and
opens SSE. A network change or return to the foreground starts a fresh
subscription. A rejected token needs a settings change. One camera feed
serves the dashboard and viewer. It stops when hidden or suspended. The
last image stays in memory during brief interruptions.

On SIGINT or SIGTERM the server stops accepting requests, signals clients,
allows up to three seconds to drain HTTP, cancels the remaining tasks and
closes the database. Uncommitted transactions roll back. The next start
uses the last committed checkpoint.
