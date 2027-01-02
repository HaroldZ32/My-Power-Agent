-- Two sealed references on the disposable M16 project. The origin is opaque
-- protocol data only. No message is submitted and no dispatch slot is issued.
BEGIN;
INSERT INTO personal_turns(identity,request_id,digest,status,body,created_ms,updated_ms)
VALUES ('a','t','d','done',json_object(
    'dispatch_protocol',2,'session','s','text',lower(hex(zeroblob(16))),
    'origin_node',lower(hex(zeroblob(16))),'source','local_human_composer',
    'to',json_object('identity','a')),1,1);
INSERT INTO dispatch_sources VALUES('src','0','local','t','a','s',lower(hex(zeroblob(16))),1,1);
INSERT INTO assignments(id,source_id,item,operation_id,issuer,device,audience,origin_turn,
    needs_appointment,authority,revision,bound_uid,created_ms)
VALUES ('aa','src',1,'op1','0','local','a','t',1,'{}',1,'app-instance',2),
       ('ab','src',2,'op2','0','local','a','t',1,'{}',1,'app-instance',2);
INSERT INTO assignment_revisions(assignment_id,revision,kind,turn,item,digest,origin_node,
    intent,project,project_uid,goal,constraints_json,sources,review_refs,authority,paused,created_ms)
SELECT id,1,'create',origin_turn,item,lower(hex(zeroblob(32))),lower(hex(zeroblob(16))),
    'record','app',bound_uid,id,'{}','[]','[]',authority,0,2 FROM assignments;
INSERT INTO dispatch_call_items(source_id,protocol,op_kind,item,operation_id,assignment_ref)
SELECT source_id,3,'root',item,operation_id,id FROM assignments;
INSERT INTO arrangement_revisions VALUES(
    'aa',1,'0','local','a','req',lower(hex(zeroblob(32))),'p',NULL,
    '[{"inputs":["aa","ab"],"verifier_ref":"ab"}]',7);
INSERT INTO arrangement_members VALUES
    ('aa',1,1,'aa',1,'op1','app-instance',1,'x','{"agent":"801","appointment":"term"}',0),
    ('aa',1,2,'ab',1,'op2','app-instance',0,'y',NULL,1);
-- The caller commits the deferred references with the other historical rows.
