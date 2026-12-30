DROP TABLE personal_control_receipts;
DROP TABLE staffing_drafts; DROP TABLE personal_host_slots;
DROP TABLE personal_queue_clock; DROP INDEX chat_staffing_plan_history;
DROP INDEX personal_queue; ALTER TABLE personal_turns DROP COLUMN queue_seq;
CREATE INDEX personal_queue ON personal_turns(identity,seq) WHERE status IN ('queued','generating');
