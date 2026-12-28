CREATE TABLE jobs (
    id INTEGER PRIMARY KEY,
    data TEXT NOT NULL CHECK (json_valid(data))
);

CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    job_id INTEGER REFERENCES jobs(id),
    kind TEXT NOT NULL,
    at TEXT NOT NULL,
    metadata TEXT NOT NULL CHECK (json_valid(metadata))
);
CREATE INDEX events_by_job ON events(job_id, id);

-- One monitor owns this database. This row is replaced on lifecycle changes.
CREATE TABLE checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    printer_id TEXT NOT NULL,
    data TEXT NOT NULL CHECK (json_valid(data))
);
