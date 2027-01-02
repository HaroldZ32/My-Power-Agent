//! Apply a complete, already authorized selection inside the provider.
//! Callers bind the provider, grant, snapshot root and recipient separately.
//! No paths are opened on the host. Only projected UTF-8 bytes leave this module.

use super::tree::{self, Archive, Entry};
use serde::de::{self, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::{fmt, io};
use unicode_normalization::UnicodeNormalization;

pub(crate) const FORMAT: &str = "mpa-material-v1-sha256";
const MAX_FILES: usize = 16;
const MAX_BYTES: usize = 512 << 10;
const MAX_TOTAL: usize = 2 << 20;
const MAX_FIELDS: usize = 128;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct Selection {
    pub path: String,
    pub projection: Projection,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub(crate) enum Projection {
    Text {},
    Json { fields: Vec<String> },
    Csv { columns: Vec<String> },
}

/// A point-in-time decision of the mailbox authorizer, never a wire request.
/// The same decision must still hold when the bytes have been projected.
/// The project revision and both order versions have different origins.
#[derive(Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub(crate) struct ReadPlan {
    pub project: String,
    pub uid: String,
    pub order_id: String,
    /// Live provider root Order.version, as pinned by the candidate grant.
    pub order_version: u64,
    /// Project baseline revision from the authorized composition plan.
    pub revision: i64,
    pub integration_id: String,
    /// Root version at composition time, recorded in Snapshot.source.
    pub integration_version: u64,
    pub snapshot_id: String,
    pub root: String,
    /// Stable digest of authorization, recipient/run, purpose, scope and
    /// frozen inputs. The authorizer must check the underlying facts live.
    pub authorization_digest: String,
    pub expires_ms: i64,
    pub selections: Vec<Selection>,
}

// No automatic logging or serialization of material.
pub(crate) struct Bundle {
    pub format: &'static str,
    pub digest: String,
    pub files: Vec<File>,
}

pub(crate) struct File {
    pub path: String,
    pub content: String,
    pub digest: String,
}

fn invalid() -> io::Error {
    io::Error::other("snapshot_material_unavailable")
}

fn distinct(names: &mut BTreeSet<String>, s: &str) -> bool {
    !s.is_empty()
        && s.trim() == s
        && !s.contains(char::is_control)
        && s.nfc().eq(s.chars())
        && names.insert(unicase::UniCase::new(s).to_folded_case().nfc().collect())
}

fn labels(mut fields: impl Iterator<Item = impl AsRef<str>>) -> bool {
    let mut names = BTreeSet::new();
    fields.all(|field| {
        let name = field.as_ref();
        names.len() < MAX_FIELDS
            && name.len() <= 128
            && !name.contains(['*', ',', '"'])
            && distinct(&mut names, name)
    }) && !names.is_empty()
}

pub(crate) fn validate(selections: &[Selection]) -> io::Result<()> {
    if selections.is_empty() || selections.len() > MAX_FILES {
        return Err(invalid());
    }
    let mut paths = BTreeSet::new();
    for selection in selections {
        let path = &selection.path;
        if path.len() > tree::MAX_PATH
            || !path.split('/').all(tree::safe_name)
            || !distinct(&mut paths, path)
            || !match &selection.projection {
                Projection::Text {} => true,
                Projection::Json { fields } => labels(fields.iter()),
                Projection::Csv { columns } => {
                    labels(columns.iter()) && columns.iter().all(|v| csv_cell(v))
                }
            }
        {
            return Err(invalid());
        }
    }
    Ok(())
}

pub(crate) fn select(
    archive: &Archive,
    expected_root: &str,
    selections: &[Selection],
) -> io::Result<Bundle> {
    validate(selections)?;
    if !tree::is_hex(expected_root, 64) || archive.root().map_err(|_| invalid())? != expected_root {
        return Err(invalid());
    }
    let mut files = Vec::with_capacity(selections.len());
    let mut total = 0;
    for selection in selections {
        let Some(Entry('f', hash)) = archive.tree.get(&selection.path) else {
            return Err(invalid());
        };
        let blob = archive.blobs.get(hash).ok_or_else(invalid)?;
        if blob.size == 0 || blob.size > MAX_BYTES as u64 || total + blob.size as usize > MAX_TOTAL
        {
            return Err(invalid());
        }
        let bytes = blob.range(0, MAX_BYTES).map_err(|_| invalid())?;
        if tree::digest(&bytes) != *hash {
            return Err(invalid());
        }
        let text = String::from_utf8(bytes).map_err(|_| invalid())?;
        if text.starts_with('\u{feff}')
            || text
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\r' | '\n'))
        {
            return Err(invalid());
        }
        let content = match &selection.projection {
            Projection::Text {} => text,
            Projection::Json { fields } => json_fields(&text, fields)?,
            Projection::Csv { columns } => csv_columns(&text, columns)?,
        };
        total += content.len().max(blob.size as usize);
        if content.len() > MAX_BYTES || total > MAX_TOTAL {
            return Err(invalid());
        }
        files.push(File {
            path: selection.path.clone(),
            digest: tree::digest(content.as_bytes()),
            content,
        });
    }
    // Bind exactly the projection and its declared order. A private column
    // or another file has no representation in this digest.
    let digests: Vec<_> = files.iter().map(|f| &f.digest).collect();
    let manifest = serde_json::to_vec(&(FORMAT, selections, digests)).map_err(|_| invalid())?;
    Ok(Bundle {
        format: FORMAT,
        digest: tree::digest(&manifest),
        files,
    })
}

// This is data only. Keep spreadsheet expressions out of projected cells,
// including headings, but retain negative integer and fixed-point values.
fn csv_cell(s: &str) -> bool {
    if s.is_empty()
        || s.trim() != s
        || s.contains(char::is_control)
        || s.contains(['"', '\u{2028}', '\u{2029}', '\u{feff}'])
        || s.starts_with(['=', '+', '@'])
    {
        return false;
    }
    let Some(number) = s.strip_prefix('-') else {
        return true;
    };
    let digits = |n: &str| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit());
    match number.split_once('.') {
        Some((whole, fraction)) => digits(whole) && digits(fraction),
        None => digits(number),
    }
}

// Accept only a rectangular, comma-delimited, unquoted table. Never guess
// escaping or a delimiter. Emit canonical LF rows in the permitted order.
fn csv_columns(text: &str, columns: &[String]) -> io::Result<String> {
    let ending = if text.contains('\r') { "\r\n" } else { "\n" };
    let mut lines = text.split_terminator(ending);
    let header = lines.next().ok_or_else(invalid)?;
    if !labels(header.split(',')) || !header.split(',').all(csv_cell) {
        return Err(invalid());
    }
    let fields: Vec<_> = header.split(',').collect();
    let indexes: Vec<_> = columns
        .iter()
        .map(|name| fields.iter().position(|&f| f == name).ok_or_else(invalid))
        .collect::<io::Result<_>>()?;
    let mut out = columns.join(",");
    out.push('\n');
    let mut rows = 0;
    for line in lines {
        rows += 1;
        let cells: Vec<_> = line.split(',').take(fields.len() + 1).collect();
        if rows > 4096 || cells.len() != fields.len() || !cells.iter().all(|s| csv_cell(s)) {
            return Err(invalid());
        }
        for (i, &index) in indexes.iter().enumerate() {
            if i > 0 {
                out.push(',');
            }
            out.push_str(cells[index]);
        }
        out.push('\n');
    }
    if rows == 0 {
        return Err(invalid());
    }
    Ok(out)
}

// Decode without serde_json::Value's last-key-wins behavior, even inside
// discarded branches. Only exact top-level scalar fields may cross projects.
// Decimal quantities must be strings to avoid a lossy number conversion.
struct Checked(Value);

impl<'de> Deserialize<'de> for Checked {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(CheckedVisitor)
    }
}

struct CheckedVisitor;

impl<'de> Visitor<'de> for CheckedVisitor {
    type Value = Checked;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("unambiguous JSON material")
    }

    fn visit_bool<E>(self, v: bool) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }

    fn visit_i64<E>(self, v: i64) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }

    fn visit_u64<E>(self, v: u64) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }

    fn visit_str<E>(self, v: &str) -> Result<Checked, E> {
        Ok(Checked(v.into()))
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut a: A) -> Result<Checked, A::Error> {
        while a.next_element::<Checked>()?.is_some() {}
        Ok(Checked(Value::Null))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut a: A) -> Result<Checked, A::Error> {
        let mut result = serde_json::Map::new();
        let mut names = BTreeSet::new();
        while let Some(key) = a.next_key::<String>()? {
            if names.len() >= MAX_FIELDS || key.len() > 128 || !distinct(&mut names, &key) {
                return Err(de::Error::custom("invalid material field"));
            }
            result.insert(key, a.next_value::<Checked>()?.0);
        }
        Ok(Checked(Value::Object(result)))
    }
}

fn json_fields(text: &str, fields: &[String]) -> io::Result<String> {
    let Checked(Value::Object(mut obj)) = serde_json::from_str(text).map_err(|_| invalid())? else {
        return Err(invalid());
    };
    let mut out = BTreeMap::new();
    for name in fields {
        let value = obj.remove(name).ok_or_else(invalid)?;
        if !matches!(value, Value::Bool(_) | Value::Number(_) | Value::String(_))
            || value.as_str().is_some_and(str::is_empty)
        {
            return Err(invalid());
        }
        out.insert(name, value);
    }
    serde_json::to_string(&out).map_err(|_| invalid())
}

#[cfg(test)]
mod tests;
