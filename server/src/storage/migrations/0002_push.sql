CREATE TABLE devices (
    id TEXT PRIMARY KEY,
    token TEXT NOT NULL,
    environment TEXT NOT NULL CHECK (environment IN ('sandbox','production')),
    preferences TEXT NOT NULL CHECK (json_valid(preferences)),
    registered_at INTEGER NOT NULL,
    UNIQUE(environment, token)
);

CREATE TABLE outbox (
    id INTEGER PRIMARY KEY,
    device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    environment TEXT NOT NULL,
    event_id INTEGER REFERENCES events(id),
    job_id INTEGER REFERENCES jobs(id),
    kind TEXT NOT NULL,
    dedupe_key TEXT NOT NULL,
    apns_id TEXT NOT NULL UNIQUE,
    payload TEXT NOT NULL CHECK (json_valid(payload)),
    priority INTEGER NOT NULL,
    created INTEGER NOT NULL,
    due INTEGER NOT NULL,
    expires INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending' CHECK(status IN ('pending','sent','dropped')),
    UNIQUE(device_id, environment, dedupe_key)
);
CREATE INDEX pending_deliveries ON outbox(environment, status, due);
