CREATE TABLE presence_sessions(
    digest TEXT PRIMARY KEY,entered_ms INTEGER NOT NULL,expires_ms INTEGER NOT NULL);
CREATE INDEX session_expiry ON presence_sessions(expires_ms);
CREATE TABLE presence_state(
    slot INTEGER PRIMARY KEY CHECK(slot=1),epoch INTEGER NOT NULL,left_ms INTEGER,after_seq INTEGER NOT NULL);
CREATE TABLE briefings(
    id TEXT PRIMARY KEY,epoch INTEGER UNIQUE NOT NULL,since_ms INTEGER NOT NULL,
    returned_ms INTEGER NOT NULL,after_seq INTEGER NOT NULL,through_seq INTEGER NOT NULL,
    delivered_ms INTEGER,read_ms INTEGER);
CREATE TABLE briefing_entries(
    briefing TEXT NOT NULL REFERENCES briefings(id) ON DELETE CASCADE,
    seq INTEGER NOT NULL REFERENCES briefing_sources(seq) ON DELETE CASCADE,
    changes INTEGER NOT NULL,PRIMARY KEY(briefing,seq));
CREATE INDEX briefing_entry_source ON briefing_entries(seq);
