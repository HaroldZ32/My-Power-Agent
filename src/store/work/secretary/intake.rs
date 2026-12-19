//! Bind an approved import to its original operation and record the revision
//! seen at goal creation. Run claims record their actual inputs separately.
use super::*;

pub(in crate::store) fn initialize_secretary_goals(db: &mut Connection) -> rusqlite::Result<()> {
    if database::has_table(db, "secretary_snapshot_goals")? {
        return Ok(());
    }
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE secretary_snapshot_goals(
            op TEXT PRIMARY KEY REFERENCES secretary_requests(op),uid TEXT NOT NULL,
            order_id TEXT NOT NULL,revision INTEGER NOT NULL,snapshot_id TEXT NOT NULL,
            write_paths TEXT NOT NULL,UNIQUE(uid,order_id));",
    )?;
    tx.execute(
        "UPDATE mpa_format SET min_writer=? WHERE slot=1 AND min_writer<?",
        [database::SECRETARY_GOAL_WRITER; 2],
    )?;
    tx.commit()
}

pub(super) fn matches_baseline(
    tx: &Transaction<'_>,
    uid: &str,
    project: &str,
    path: &Path,
    source: &Value,
) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM snapshot_imports i
        JOIN snapshot_projects s ON s.uid=i.uid AND s.baseline=i.id
        WHERE i.uid=? AND i.name=? AND i.location=? AND i.input=? AND i.state='created')",
        params![uid, project, path.to_str(), source.as_str()],
        |r| r.get(0),
    )?)
}

impl Service {
    // The public import API can alias the same input under a second key.
    // Only the operation that actually created this instance may bind it.
    pub(super) fn verify_origin(
        &self,
        tx: &Transaction<'_>,
        project: &str,
        uid: &str,
        key: &str,
        receipt: Option<&str>,
    ) -> Result<()> {
        let key = format!("internal:secretary:{key}");
        let original: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM snapshot_imports i
            JOIN snapshot_import_requests r ON i.name=r.name AND i.id=r.id
            JOIN snapshot_operations o ON i.uid=o.uid AND i.id=o.id
            JOIN snapshot_projects s ON s.uid=i.uid AND s.baseline=i.id
            WHERE i.name=?1 AND i.uid=?2 AND i.state='created' AND r.request_id=?3
            AND o.request_id=?4 AND (?5 IS NULL OR i.id=?5) AND i.location=?6 AND i.input=?7)",
            params![
                project,
                uid,
                key,
                format!("baseline:{key}"),
                receipt,
                self.policy.roots[project].to_str(),
                self.bindings["sources"][project].as_str()
            ],
            |r| r.get(0),
        )?;
        if !original {
            return conflict("secretary_import_receipt_mismatch");
        }
        Ok(())
    }
}

pub(super) fn record(
    tx: &Transaction<'_>,
    plan: &Value,
    board: &Board,
    outcome: &mut Value,
) -> Result<()> {
    let uid = field(plan, "instance")?;
    let id = field(outcome, "id")?;
    let paths = &board.orders[board.index(id)?].write_paths;
    let (revision, head): (i64, String) = tx.query_row(
        "SELECT revision,head FROM snapshot_projects WHERE uid=?",
        [uid],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )?;
    tx.execute(
        "INSERT INTO secretary_snapshot_goals VALUES(?,?,?,?,?,?)",
        params![
            field(plan, "operation_id")?,
            uid,
            id,
            revision,
            head,
            json!(paths).to_string()
        ],
    )?;
    outcome["intake"] = json!({"revision":revision,"snapshot_id":head,"write_paths":paths});
    Ok(())
}
