CREATE TABLE meeting_policy(
    uid TEXT PRIMARY KEY REFERENCES project_instances(uid) ON DELETE CASCADE,
    body TEXT NOT NULL);
CREATE TABLE requirement_meetings(
    uid TEXT NOT NULL, id TEXT NOT NULL, goal TEXT NOT NULL,
    phase TEXT NOT NULL, due_ms INTEGER, body TEXT NOT NULL,
    created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL, PRIMARY KEY(uid,id));
CREATE INDEX meeting_due ON requirement_meetings(due_ms) WHERE due_ms IS NOT NULL;
CREATE INDEX meeting_goals ON requirement_meetings(uid,goal,updated_ms);
CREATE INDEX meeting_phases ON requirement_meetings(uid,phase);
CREATE TABLE meeting_runs(
    run TEXT PRIMARY KEY REFERENCES work_runs(id) ON DELETE CASCADE,
    uid TEXT NOT NULL, meeting TEXT NOT NULL, cell TEXT NOT NULL, round INTEGER NOT NULL,
    stage TEXT NOT NULL, owner TEXT NOT NULL, material INTEGER NOT NULL, receipt TEXT,
    FOREIGN KEY(uid,meeting) REFERENCES requirement_meetings(uid,id));
CREATE UNIQUE INDEX meeting_live ON meeting_runs(uid,meeting,cell,stage) WHERE receipt IS NULL;
CREATE TABLE meeting_events(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, uid TEXT NOT NULL, meeting TEXT NOT NULL,
    round INTEGER NOT NULL, actor TEXT NOT NULL, kind TEXT NOT NULL, body TEXT NOT NULL,
    created_ms INTEGER NOT NULL, FOREIGN KEY(uid,meeting) REFERENCES requirement_meetings(uid,id));
CREATE INDEX meeting_thread ON meeting_events(uid,meeting,seq);
CREATE TABLE meeting_receipts(
    uid TEXT NOT NULL, actor TEXT NOT NULL, request_id TEXT NOT NULL,
    digest TEXT NOT NULL, reply TEXT NOT NULL, PRIMARY KEY(uid,actor,request_id));
CREATE TABLE meeting_minutes(
    uid TEXT NOT NULL, meeting TEXT NOT NULL, revision INTEGER NOT NULL,
    goal TEXT NOT NULL, body TEXT NOT NULL, excerpt TEXT NOT NULL, created_ms INTEGER NOT NULL,
    PRIMARY KEY(uid,meeting,revision),
    FOREIGN KEY(uid,meeting) REFERENCES requirement_meetings(uid,id));
