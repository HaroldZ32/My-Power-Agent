CREATE TABLE secretary_messages(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, project TEXT, uid TEXT, origin TEXT NOT NULL,
    kind TEXT NOT NULL, op TEXT, matter TEXT, revision INTEGER, body TEXT NOT NULL,
    created_ms INTEGER NOT NULL);
CREATE INDEX secretary_topic ON secretary_messages(uid,seq);
CREATE INDEX secretary_thread ON secretary_messages(matter,seq);
CREATE INDEX secretary_operation ON secretary_messages(op);
CREATE TABLE secretary_matters(
    id TEXT PRIMARY KEY, project TEXT, uid TEXT, revision INTEGER NOT NULL,
    goal TEXT NOT NULL, state TEXT NOT NULL, waiting_for TEXT, next_action TEXT NOT NULL,
    due_ms INTEGER, timezone TEXT NOT NULL, reminded INTEGER, order_id TEXT, op TEXT UNIQUE,
    source_seq INTEGER NOT NULL REFERENCES secretary_messages(seq), receipt TEXT NOT NULL,
    updated_ms INTEGER NOT NULL, since_event INTEGER NOT NULL);
CREATE INDEX secretary_due ON secretary_matters(due_ms) WHERE due_ms IS NOT NULL AND reminded IS NULL;
CREATE INDEX secretary_open ON secretary_matters(uid,state,updated_ms);
CREATE INDEX secretary_orders ON secretary_matters(uid,order_id);
CREATE TABLE secretary_events(
    seq INTEGER PRIMARY KEY AUTOINCREMENT, uid TEXT NOT NULL, project TEXT NOT NULL,
    kind TEXT NOT NULL, body TEXT NOT NULL);
CREATE TABLE secretary_cursor(slot INTEGER PRIMARY KEY CHECK(slot=1), seq INTEGER NOT NULL);
INSERT INTO secretary_cursor VALUES(1,0);
CREATE TABLE secretary_subscriptions(
    uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
    kind TEXT NOT NULL, enabled INTEGER NOT NULL, after_seq INTEGER NOT NULL,
    notified_seq INTEGER, next_ms INTEGER, minute INTEGER NOT NULL,
    timezone TEXT NOT NULL, last_ms INTEGER, PRIMARY KEY(uid,kind));
CREATE INDEX secretary_digest ON secretary_subscriptions(next_ms);

-- Record these on the sender's transaction, before any in-memory wakeup.
CREATE TRIGGER secretary_report AFTER INSERT ON submissions
WHEN new.destination='0' AND new.project_name IS NOT NULL AND new.sender!='0' BEGIN
    INSERT INTO secretary_events(uid,project,kind,body)
    SELECT uid,project,'report',json_object('submission_id',new.id,'sender',new.sender)
      FROM project_instances WHERE project=new.project_name;
END;

-- Import the v4 ledger without changing the request hashes or old receipts.
INSERT INTO secretary_messages(project,uid,origin,kind,op,matter,revision,body,created_ms)
SELECT json_extract(body,'$.project'),json_extract(body,'$.instance'),'user','user',op,
       CASE WHEN json_type(body,'$.pending')='array' THEN op END,
       CASE WHEN json_type(body,'$.pending')='array' THEN 1 END,input,created_ms
FROM secretary_requests ORDER BY created_ms,rowid;
INSERT INTO secretary_matters(id,project,uid,revision,goal,state,waiting_for,next_action,
                             timezone,order_id,op,source_seq,receipt,updated_ms,since_event)
SELECT r.op,m.project,m.uid,1,json_extract(r.input,'$.text'),
       CASE json_extract(r.body,'$.status')
           WHEN 'done' THEN CASE WHEN json_extract(r.body,'$.order_id') IS NOT NULL
                                  THEN 'waiting_member' ELSE 'done' END
           WHEN 'declined' THEN 'cancelled'
           WHEN 'confirm' THEN 'waiting_user'
           ELSE 'review' END,
       NULL,'核对原交办的回执','UTC',json_extract(r.body,'$.order_id'),r.op,m.seq,
       json_remove(r.body,'$.pending'),r.created_ms,0
FROM secretary_requests r JOIN secretary_messages m ON m.matter=r.op;
INSERT INTO secretary_messages(project,uid,origin,kind,op,matter,revision,body,created_ms)
SELECT m.project,m.uid,'secretary',
       CASE json_extract(r.body,'$.status') WHEN 'confirm' THEN 'confirmation' ELSE 'receipt' END,
       r.op,m.matter,m.revision,json_remove(r.body,'$.pending'),r.created_ms
FROM secretary_requests r JOIN secretary_messages m ON m.op=r.op WHERE m.origin='user'
ORDER BY r.created_ms,r.rowid;

-- Include an order that already reached a terminal state before v5. Restore
-- without running a host or writing a second receipt during migration.
INSERT INTO secretary_events(uid,project,kind,body)
SELECT DISTINCT i.uid,i.project,'order',
       json_object('order_id',m.order_id,'owner',json_extract(o.value,'$.owner'),
                   'state',json_extract(o.value,'$.state'))
FROM secretary_matters m JOIN project_instances i ON i.uid=m.uid
JOIN work_boards b ON b.project=i.project JOIN json_each(b.body,'$.orders') o
ON json_extract(o.value,'$.id')=m.order_id
WHERE m.state='waiting_member';
