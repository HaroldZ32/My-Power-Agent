//! Group records belong to an instance, never to a reusable project name.
//! Departures close memberships in the same transaction as the roster change.
use super::*;

pub(in crate::store) fn initialize_groups(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "work_groups")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE work_groups(
            uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
            group_id TEXT NOT NULL, name TEXT NOT NULL, version INTEGER NOT NULL,
            contact TEXT, archived INTEGER NOT NULL DEFAULT 0 CHECK(archived IN (0,1)),
            created_ms INTEGER NOT NULL, updated_ms INTEGER NOT NULL,
            PRIMARY KEY(uid, group_id));
         CREATE TABLE work_group_members(
            seq INTEGER PRIMARY KEY AUTOINCREMENT, uid TEXT NOT NULL, group_id TEXT NOT NULL,
            agent TEXT NOT NULL, identity TEXT NOT NULL, appointment TEXT NOT NULL, mode TEXT NOT NULL,
            display_name TEXT NOT NULL, joined_ms INTEGER NOT NULL, ended_ms INTEGER,
            FOREIGN KEY(uid,group_id) REFERENCES work_groups(uid,group_id) ON DELETE CASCADE);
         CREATE UNIQUE INDEX work_group_current ON work_group_members(uid,group_id,agent)
            WHERE ended_ms IS NULL;
         CREATE INDEX work_group_roster ON work_group_members(uid,agent,identity,appointment)
            WHERE ended_ms IS NULL;
         CREATE TABLE work_group_orders(
            seq INTEGER PRIMARY KEY AUTOINCREMENT,
            uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
            order_id TEXT NOT NULL, group_id TEXT, collaborators TEXT NOT NULL,
            assigned_ms INTEGER, ended_ms INTEGER,
            CHECK(assigned_ms IS NOT NULL OR ended_ms IS NOT NULL),
            FOREIGN KEY(uid,group_id) REFERENCES work_groups(uid,group_id) ON DELETE CASCADE);
         CREATE UNIQUE INDEX work_group_primary ON work_group_orders(uid,order_id)
            WHERE ended_ms IS NULL;
         CREATE INDEX work_group_history ON work_group_orders(uid,group_id,seq);
         CREATE TABLE work_group_receipts(
            uid TEXT NOT NULL REFERENCES project_instances(uid) ON DELETE CASCADE,
            request_id TEXT NOT NULL, digest TEXT NOT NULL, reply TEXT NOT NULL,
            created_ms INTEGER NOT NULL, PRIMARY KEY(uid,request_id));

         CREATE TRIGGER work_group_departure AFTER UPDATE OF ended_ms ON work_group_members
         WHEN old.ended_ms IS NULL AND new.ended_ms IS NOT NULL BEGIN
            UPDATE work_groups SET contact=CASE WHEN contact=old.agent THEN NULL ELSE contact END,
                version=version+1,updated_ms=new.ended_ms
             WHERE uid=old.uid AND group_id=old.group_id;
         END;
         CREATE TRIGGER work_group_resident_departure AFTER DELETE ON project_members BEGIN
            UPDATE work_group_members SET ended_ms=max(joined_ms,CAST(unixepoch('subsec')*1000 AS INTEGER))
             WHERE uid=(SELECT uid FROM project_instances WHERE project=old.project_name)
               AND agent=old.agent_id AND mode='resident' AND ended_ms IS NULL;
         END;
         CREATE TRIGGER work_group_seat_departure AFTER UPDATE OF body ON work_boards
         WHEN old.body->'enabled' IS NOT new.body->'enabled'
           OR old.body->'seats' IS NOT new.body->'seats'
           OR old.body->'appointments' IS NOT new.body->'appointments' BEGIN
            UPDATE work_group_members SET ended_ms=max(joined_ms,CAST(unixepoch('subsec')*1000 AS INTEGER))
             WHERE uid=(SELECT uid FROM project_instances WHERE project=old.project)
               AND mode='on_demand' AND ended_ms IS NULL AND (
                 NOT new.body->>'enabled'
                 OR NOT EXISTS(SELECT 1 FROM json_each(new.body,'$.seats') s
                                WHERE s.key=work_group_members.agent)
                 OR EXISTS(SELECT 1 FROM json_each(new.body,'$.appointments') a
                            WHERE a.key=work_group_members.agent AND a.value!=work_group_members.appointment));
         END;",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::GROUPS_WRITER; 2],
    )?;
    tx.commit()
}
