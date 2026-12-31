-- Only for disposable fixtures without assignments.
SAVEPOINT remove_test_assignments;
ALTER TABLE dispatch_call_items RENAME TO mappings_61;
CREATE TABLE dispatch_call_items(
    source_id TEXT NOT NULL REFERENCES dispatch_sources(id),
    protocol INTEGER NOT NULL CHECK(protocol=2),
    op_kind TEXT NOT NULL CHECK(length(op_kind)>0),
    item INTEGER NOT NULL CHECK(typeof(item)='integer' AND item>0),
    operation_id TEXT NOT NULL UNIQUE,
    call_id TEXT REFERENCES chat_calls(id),
    api_ref TEXT,
    question_id TEXT UNIQUE REFERENCES chat_requests(id),
    PRIMARY KEY(source_id,op_kind,item),
    CHECK((call_id IS NOT NULL AND api_ref IS NULL)
       OR (call_id IS NULL AND api_ref IS NOT NULL AND question_id IS NULL))
);
INSERT INTO dispatch_call_items(rowid,source_id,protocol,op_kind,item,operation_id,call_id,api_ref,question_id)
    SELECT rowid,source_id,protocol,op_kind,item,operation_id,call_id,api_ref,question_id FROM mappings_61;
DROP TABLE mappings_61;
DROP TABLE assignment_hosts;
DROP TABLE assignment_attempts;
DROP TABLE assignment_plans;
DROP TABLE assignment_outbox;
DROP TABLE assignment_revisions;
DROP TABLE assignments;
RELEASE remove_test_assignments;
