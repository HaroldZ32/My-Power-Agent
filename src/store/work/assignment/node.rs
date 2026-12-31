//! An installation has its own local identity outside the portable mailbox.
//! Backup, migration and restore never create or transfer this anchor.
use super::*;
use std::fs::{File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::PathBuf;

fn anchor(mailbox: &Path) -> io::Result<String> {
    let mut raw = mailbox.as_os_str().to_owned();
    raw.push(".installation");
    let path = PathBuf::from(raw);
    let parent = path
        .parent()
        .filter(|s| !s.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let open = || {
        OpenOptions::new()
            .read(true)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
            .open(&path)
    };
    let file = match open() {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let id = mint_random_hex(16).map_err(io::Error::other)?;
            let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
            tmp.write_all(id.as_bytes())?;
            tmp.as_file().sync_all()?;
            match tmp.persist_noclobber(&path) {
                Ok(_) => File::open(parent)?.sync_all()?,
                Err(e) if e.error.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e.error),
            }
            open()?
        }
        old => old?,
    };
    let meta = file.metadata()?;
    if !meta.is_file()
        || meta.uid() != rustix::process::geteuid().as_raw()
        || meta.mode() & 0o077 != 0
        || meta.nlink() != 1
    {
        return Err(io::Error::other("unsafe assignment installation identity"));
    }
    let mut id = String::new();
    file.take(33).read_to_string(&mut id)?;
    if id.len() != 32
        || !id
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
    {
        return Err(io::Error::other("invalid assignment installation identity"));
    }
    Ok(id)
}

pub(in crate::store) fn install(db: &Connection, path: &Path) -> rusqlite::Result<()> {
    let node = if path == Path::new(":memory:") || path.as_os_str().is_empty() {
        mint_random_hex(16).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?
    } else {
        anchor(path).map_err(|e| rusqlite::Error::ToSqlConversionFailure(Box::new(e)))?
    };
    db.execute_batch("CREATE TEMP TABLE assignment_installation(node TEXT PRIMARY KEY, cursor_key BLOB NOT NULL) WITHOUT ROWID")?;
    db.execute(
        "INSERT INTO temp.assignment_installation VALUES(?,randomblob(32))",
        [node],
    )?;
    Ok(())
}

pub(in crate::store::work) fn origin(db: &Connection) -> Result<String> {
    Ok(
        db.query_row("SELECT node FROM temp.assignment_installation", [], |r| {
            r.get(0)
        })?,
    )
}

pub(super) fn cursor_key(db: &Connection) -> Result<aws_lc_rs::hmac::Key> {
    let key: Vec<u8> = db.query_row(
        "SELECT cursor_key FROM temp.assignment_installation",
        [],
        |r| r.get(0),
    )?;
    Ok(aws_lc_rs::hmac::Key::new(
        aws_lc_rs::hmac::HMAC_SHA256,
        &key,
    ))
}
