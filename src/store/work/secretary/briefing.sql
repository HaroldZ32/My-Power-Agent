-- This log is independent of reminders and the destructive subscription cursor.
CREATE TABLE briefing_settings(
    uid TEXT PRIMARY KEY REFERENCES project_instances(uid) ON DELETE CASCADE,
    enabled INTEGER NOT NULL CHECK(enabled IN (0,1)),
    version INTEGER NOT NULL CHECK(version>0), updated_ms INTEGER NOT NULL);
CREATE TABLE briefing_sources(
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    uid TEXT REFERENCES briefing_settings(uid) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK(kind IN ('order','matter','report','unread')),
    object TEXT NOT NULL, version INTEGER NOT NULL,
    source_ref TEXT NOT NULL, created_ms INTEGER NOT NULL,
    CHECK((kind='unread')=(uid IS NULL)));
CREATE INDEX briefing_object ON briefing_sources(uid,kind,object,seq);
CREATE INDEX briefing_age ON briefing_sources(created_ms);

-- Keep references only. Rendering checks the current grant and current business state.
CREATE TRIGGER briefing_report AFTER INSERT ON secretary_events WHEN new.kind='report' BEGIN
    INSERT INTO briefing_sources(uid,kind,object,version,source_ref,created_ms)
    SELECT g.uid,'report',cast(s.id AS TEXT),s.id,json_object('submission_id',s.id),s.created_ms
    FROM briefing_settings g JOIN submissions s ON s.id=new.body->>'submission_id'
    WHERE g.uid=new.uid AND g.enabled AND s.destination='0' AND s.project_name=new.project;
END;
CREATE TRIGGER briefing_matter AFTER INSERT ON secretary_matters
WHEN new.uid IS NOT NULL AND new.id NOT LIKE 'IQ-%' BEGIN
    INSERT INTO briefing_sources(uid,kind,object,version,source_ref,created_ms)
    SELECT uid,'matter',new.id,new.revision,json_object('source_seq',new.source_seq),new.updated_ms
    FROM briefing_settings WHERE uid=new.uid AND enabled;
END;
CREATE TRIGGER briefing_progress AFTER UPDATE ON secretary_matters
WHEN new.uid IS NOT NULL AND new.id NOT LIKE 'IQ-%'
    AND (new.revision!=old.revision OR new.state!=old.state OR new.waiting_for IS NOT old.waiting_for
    OR new.reminded IS NOT old.reminded OR new.next_action!=old.next_action) BEGIN
    INSERT INTO briefing_sources(uid,kind,object,version,source_ref,created_ms)
    SELECT uid,'matter',new.id,new.revision,json_object('source_seq',new.source_seq),new.updated_ms
    FROM briefing_settings WHERE uid=new.uid AND enabled;
END;
