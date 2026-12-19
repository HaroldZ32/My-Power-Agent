-- Minimal unversioned mailbox from c07918c. Only tables needed for the recovery scenario.
CREATE TABLE submissions (
    id INTEGER PRIMARY KEY, sender TEXT NOT NULL, request_id TEXT NOT NULL,
    destination TEXT NOT NULL, payload TEXT NOT NULL, reply_to INTEGER,
    thread_id INTEGER, created_ms INTEGER NOT NULL, UNIQUE(sender, request_id)
);
CREATE TABLE messages (
    id INTEGER PRIMARY KEY, submission INTEGER NOT NULL REFERENCES submissions(id),
    recipient TEXT NOT NULL, read_ms INTEGER
);
CREATE TABLE meetings (
    id TEXT PRIMARY KEY, creator TEXT NOT NULL, revision INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE attendees (
    meeting TEXT NOT NULL REFERENCES meetings(id), agent TEXT NOT NULL,
    ready INTEGER NOT NULL DEFAULT 0, summary TEXT,
    PRIMARY KEY(meeting, agent)
);
CREATE TABLE agents (
    id TEXT PRIMARY KEY CHECK(
        length(id) BETWEEN 1 AND 18
        AND substr(id, 1, 1) BETWEEN '1' AND '9'
        AND id NOT GLOB '*[^0-9]*'
    ),
    name TEXT NOT NULL,
    token_hash TEXT NOT NULL UNIQUE,
    credentials_path TEXT NOT NULL,
    lifecycle_status TEXT NOT NULL DEFAULT 'idle' CHECK(
        lifecycle_status IN ('idle', 'starting', 'running', 'paused', 'degraded', 'failed', 'stopped')
    ),
    harness TEXT CHECK(harness IS NULL OR harness IN ('codex', 'dsh', 'agy', 'pi')),
    model TEXT,
    sub_model TEXT,
    pid INTEGER,
    host_session_id TEXT,
    last_heartbeat_ms INTEGER,
    last_error TEXT,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE projects (
    name TEXT PRIMARY KEY,
    location TEXT NOT NULL,
    hub_git_path TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'active' CHECK(status IN ('active', 'paused', 'aborted', 'deleted')),
    leader_id TEXT REFERENCES agents(id) ON DELETE SET NULL,
    created_ms INTEGER NOT NULL,
    updated_ms INTEGER NOT NULL
);
CREATE TABLE project_instances(
    project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,
    uid TEXT UNIQUE NOT NULL, memory_key TEXT NOT NULL);
CREATE TABLE work_boards(
    project TEXT PRIMARY KEY REFERENCES projects(name) ON DELETE CASCADE,
    body TEXT NOT NULL);
CREATE TABLE work_runs(
    id TEXT PRIMARY KEY, project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
    owner TEXT NOT NULL, order_id TEXT NOT NULL, started_ms INTEGER NOT NULL,
    result TEXT, ended_ms INTEGER);
CREATE TABLE director_entries(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT NOT NULL REFERENCES projects(name) ON DELETE CASCADE,
    author TEXT NOT NULL, epoch INTEGER NOT NULL, version INTEGER NOT NULL, request_id TEXT NOT NULL,
    input TEXT NOT NULL, reply TEXT NOT NULL, status TEXT NOT NULL, created_ms INTEGER NOT NULL,
    UNIQUE(project,author,request_id));
CREATE TABLE project_issues(
    id TEXT PRIMARY KEY, caller TEXT NOT NULL, provider TEXT NOT NULL, body TEXT NOT NULL);

INSERT INTO projects VALUES ('app', '/old/source', 'HUB', 'paused', NULL, 12, 12);
INSERT INTO project_instances VALUES ('app', 'app-instance', 'app-memory');
INSERT INTO work_boards VALUES ('app', '{"version":5,"automatic":false,"enabled":true,"seats":{},"orders":[
  {"id":"WO-1","issuer":"0","owner":"801","outcome":"test","scope":"src","acceptance":"pass",
  "depends_on":[],"hold":false,"approval":false,"state":"RUNNING","note":"","version":2,
  "run":"R-1","issues":["I-1"]}]}');
INSERT INTO work_runs VALUES ('R-1', 'app', '801', 'WO-1', 12, NULL, NULL);
INSERT INTO director_entries VALUES (1, 'app', 'secretary', 0, 5, 'request-1', 'test', '{}', 'pending', 12);
INSERT INTO project_issues VALUES ('I-1', 'app-instance', 'other-instance', '{"id":"I-1","state":"OPEN"}');
