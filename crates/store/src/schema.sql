CREATE TABLE counters (
    name  TEXT PRIMARY KEY,
    value INTEGER NOT NULL
) WITHOUT ROWID;

CREATE TABLE settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) WITHOUT ROWID;

-- Controller: profiles ------------------------------------------------------

CREATE TABLE profiles (
    id         TEXT PRIMARY KEY,
    name       TEXT NOT NULL,
    created_at TEXT NOT NULL,
    deleted_at TEXT
);
CREATE UNIQUE INDEX profiles_by_name ON profiles (name) WHERE deleted_at IS NULL;

-- Digests repeat when an edit is undone, so they are not unique here.
CREATE TABLE profile_revisions (
    profile_id TEXT NOT NULL REFERENCES profiles (id),
    number     INTEGER NOT NULL,
    digest     TEXT NOT NULL,
    created_at TEXT NOT NULL,
    spec       TEXT NOT NULL,
    PRIMARY KEY (profile_id, number)
);
CREATE INDEX profile_revisions_by_digest ON profile_revisions (digest);

CREATE TABLE revision_assets (
    revision TEXT NOT NULL,
    digest   TEXT NOT NULL,
    PRIMARY KEY (revision, digest)
) WITHOUT ROWID;

-- Controller: queue ---------------------------------------------------------

CREATE TABLE batches (
    seq             INTEGER PRIMARY KEY AUTOINCREMENT,
    id              TEXT NOT NULL UNIQUE,
    project         TEXT NOT NULL,
    external_id     TEXT NOT NULL,
    created_at      TEXT NOT NULL,
    finished_at     TEXT,
    finished_cursor INTEGER,
    UNIQUE (project, external_id)
);

CREATE TABLE jobs (
    seq              INTEGER PRIMARY KEY AUTOINCREMENT,
    id               TEXT NOT NULL UNIQUE,
    project          TEXT NOT NULL,
    external_id      TEXT NOT NULL,
    batch_id         TEXT REFERENCES batches (id),
    batch_index      INTEGER NOT NULL,
    state            TEXT NOT NULL,
    attempt          INTEGER NOT NULL,
    input_digest     TEXT NOT NULL,
    profile_revision TEXT NOT NULL,
    worker           TEXT NOT NULL,
    created_at       TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    started_at       TEXT,
    finished_at      TEXT,
    progress         TEXT NOT NULL,
    error            TEXT,
    artifacts        TEXT,
    cursor           INTEGER NOT NULL,
    manifest         TEXT NOT NULL,
    output_dir       TEXT NOT NULL,
    output_label     TEXT,
    UNIQUE (project, external_id)
);
CREATE INDEX jobs_by_batch ON jobs (batch_id, batch_index);
CREATE INDEX jobs_by_state ON jobs (state);
CREATE INDEX jobs_by_revision ON jobs (profile_revision);

CREATE TABLE job_inputs (
    job_id   TEXT NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    name     TEXT NOT NULL,
    digest   TEXT NOT NULL,
    size     INTEGER NOT NULL,
    filename TEXT NOT NULL,
    PRIMARY KEY (job_id, name)
) WITHOUT ROWID;

CREATE TABLE attempts (
    job_id      TEXT NOT NULL REFERENCES jobs (id) ON DELETE CASCADE,
    attempt     INTEGER NOT NULL,
    state       TEXT NOT NULL,
    created_at  TEXT NOT NULL,
    started_at  TEXT,
    finished_at TEXT,
    error       TEXT,
    PRIMARY KEY (job_id, attempt)
) WITHOUT ROWID;

-- `published_at` stays NULL until the attempt completes.
CREATE TABLE deliveries (
    job_id       TEXT NOT NULL,
    attempt      INTEGER NOT NULL,
    directory    TEXT NOT NULL,
    video        TEXT NOT NULL,
    report       TEXT NOT NULL,
    log          TEXT,
    digest       TEXT NOT NULL,
    bytes        INTEGER NOT NULL,
    planned_at   TEXT NOT NULL,
    published_at TEXT,
    PRIMARY KEY (job_id, attempt),
    FOREIGN KEY (job_id, attempt) REFERENCES attempts (job_id, attempt) ON DELETE CASCADE
) WITHOUT ROWID;
CREATE INDEX deliveries_by_destination ON deliveries (directory, video);

-- AUTOINCREMENT keeps cursors unique after pruning.
CREATE TABLE events (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    at       TEXT NOT NULL,
    job_id   TEXT,
    batch_id TEXT,
    terminal INTEGER NOT NULL,
    body     TEXT NOT NULL
);
CREATE INDEX events_by_job ON events (job_id, id);
CREATE INDEX events_by_batch ON events (batch_id, id);

-- Peers and permissions -----------------------------------------------------

CREATE TABLE peers (
    id          TEXT PRIMARY KEY,
    name        TEXT NOT NULL,
    paired_at   TEXT NOT NULL,
    last_seen   TEXT,
    addresses   TEXT NOT NULL,
    permissions TEXT NOT NULL,
    roles       TEXT NOT NULL,
    revoked     INTEGER NOT NULL,
    connected   INTEGER NOT NULL DEFAULT 0
);

-- `caller` is `local` or a peer ID.
CREATE TABLE approvals (
    seq          INTEGER PRIMARY KEY AUTOINCREMENT,
    id           TEXT NOT NULL UNIQUE,
    caller       TEXT NOT NULL,
    permission   TEXT NOT NULL,
    digest       TEXT NOT NULL,
    label        TEXT NOT NULL,
    version      TEXT NOT NULL,
    source       TEXT NOT NULL,
    requested_at TEXT NOT NULL,
    granted      INTEGER
);
CREATE INDEX approvals_by_content ON approvals (caller, digest);

-- Worker journal ------------------------------------------------------------

-- Each device has its own list, so it cannot use a revision of another one.
CREATE TABLE worker_revisions (
    seq      INTEGER PRIMARY KEY AUTOINCREMENT,
    caller   TEXT NOT NULL,
    digest   TEXT NOT NULL,
    revision TEXT NOT NULL,
    UNIQUE (caller, digest)
);
CREATE INDEX worker_revisions_by_digest ON worker_revisions (digest);

CREATE TABLE worker_jobs (
    job_id           TEXT NOT NULL,
    attempt          INTEGER NOT NULL,
    caller           TEXT NOT NULL,
    offer            TEXT NOT NULL,
    profile_revision TEXT NOT NULL,
    state            TEXT NOT NULL,
    seq              INTEGER NOT NULL UNIQUE,
    status           TEXT NOT NULL,
    result_digest    TEXT,
    acknowledged     INTEGER NOT NULL DEFAULT 0,
    accepted_at      TEXT NOT NULL,
    updated_at       TEXT NOT NULL,
    PRIMARY KEY (job_id, attempt)
);

CREATE TABLE worker_inputs (
    job_id  TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    digest  TEXT NOT NULL,
    PRIMARY KEY (job_id, attempt, digest),
    FOREIGN KEY (job_id, attempt) REFERENCES worker_jobs (job_id, attempt) ON DELETE CASCADE
) WITHOUT ROWID;

-- A machine with both roles keeps its two copies apart by `role`.
CREATE TABLE attempt_logs (
    role    TEXT NOT NULL,
    job_id  TEXT NOT NULL,
    attempt INTEGER NOT NULL,
    seq     INTEGER NOT NULL,
    text    TEXT NOT NULL,
    PRIMARY KEY (role, job_id, attempt, seq)
);

-- Object store --------------------------------------------------------------

CREATE TABLE objects (
    digest       TEXT PRIMARY KEY,
    size         INTEGER NOT NULL,
    last_used_ms INTEGER NOT NULL
);
CREATE INDEX objects_by_use ON objects (last_used_ms);

-- The first `len` bytes of a partial file hash to `prefix`.
CREATE TABLE partials (
    digest TEXT PRIMARY KEY,
    size   INTEGER NOT NULL,
    len    INTEGER NOT NULL,
    prefix TEXT NOT NULL
);

CREATE VIEW pinned (digest) AS
    WITH live_jobs AS (
        SELECT id, profile_revision FROM jobs WHERE state NOT IN ('completed', 'failed', 'cancelled')
    ), live_attempts AS (
        SELECT job_id, attempt, profile_revision, result_digest FROM worker_jobs
        WHERE state NOT IN ('completed', 'failed', 'cancelled')
    ), live_revisions AS (
        SELECT profile_revision AS digest FROM live_jobs
        UNION SELECT profile_revision FROM live_attempts
        -- A saved profile may hold the only copy of an imported file.
        UNION SELECT r.digest FROM profile_revisions r JOIN profiles p ON p.id = r.profile_id
        WHERE p.deleted_at IS NULL
          AND r.number = (SELECT MAX(number) FROM profile_revisions WHERE profile_id = p.id)
    )
    SELECT i.digest FROM job_inputs i JOIN live_jobs j ON j.id = i.job_id
    UNION SELECT i.digest FROM worker_inputs i JOIN live_attempts w ON w.job_id = i.job_id AND w.attempt = i.attempt
    UNION SELECT result_digest FROM live_attempts WHERE result_digest IS NOT NULL
    UNION SELECT a.digest FROM revision_assets a JOIN live_revisions r ON r.digest = a.revision;
