ALTER TABLE devices ADD COLUMN start_token TEXT;
ALTER TABLE outbox ADD COLUMN activity_id TEXT;

CREATE TABLE live_activities (
    device_id TEXT NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    activity_id TEXT NOT NULL,
    job_id INTEGER NOT NULL REFERENCES jobs(id),
    token TEXT NOT NULL,
    registered INTEGER NOT NULL,
    last_content TEXT CHECK (json_valid(last_content)),
    last_queued INTEGER,
    ending INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (device_id,activity_id)
);

CREATE TRIGGER remove_activity_updates AFTER DELETE ON live_activities
BEGIN
    UPDATE outbox SET status='dropped' WHERE device_id=OLD.device_id
        AND activity_id=OLD.activity_id AND status='pending';
END;
