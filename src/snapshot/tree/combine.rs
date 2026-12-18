//! Three-way composition for work orders. A draft is always restorable.
//! Competing paths keep the left side until reviewed by a resolver.
use super::*;

const TEXT_LIMIT: usize = 1024 * 1024;
const MAX_CELLS: usize = 4_000_000;

#[derive(PartialEq, Eq)]
struct Edit<'a> {
    start: usize,
    end: usize,
    lines: &'a [&'a [u8]],
}

// Bound both the table and the total diff work in a single composition.
// Fall back to a conflict if the compressed regions are still too large.
fn edits<'a>(base: &[&[u8]], next: &'a [&'a [u8]], budget: &mut usize) -> Option<Vec<Edit<'a>>> {
    let start = base.iter().zip(next).take_while(|(a, b)| a == b).count();
    let suffix = base[start..]
        .iter()
        .rev()
        .zip(next[start..].iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let a = &base[start..base.len() - suffix];
    let b = &next[start..next.len() - suffix];
    let w = b.len() + 1;
    let cells = w.checked_mul(a.len() + 1)?;
    if cells > MAX_CELLS || cells > *budget {
        return None;
    }
    *budget -= cells;
    let mut table = vec![0u32; cells];
    for i in (0..a.len()).rev() {
        for j in (0..b.len()).rev() {
            let pos = i * w + j;
            table[pos] = if a[i] == b[j] {
                table[pos + w + 1] + 1
            } else {
                table[pos + 1].max(table[pos + w])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    let mut out = vec![];
    while i < a.len() || j < b.len() {
        if i < a.len() && j < b.len() && a[i] == b[j] {
            i += 1;
            j += 1;
            continue;
        }
        let (from, added) = (i, j);
        while i < a.len() || j < b.len() {
            if i < a.len() && j < b.len() && a[i] == b[j] {
                break;
            }
            let p = i * w + j;
            if j == b.len() || (i < a.len() && table[p + w] >= table[p + 1]) {
                i += 1;
            } else {
                j += 1;
            }
        }
        out.push(Edit {
            start: start + from,
            end: start + i,
            lines: &b[added..j],
        });
    }
    Some(out)
}

fn lines(data: &[u8]) -> Option<Vec<&[u8]>> {
    if data.contains(&0) || std::str::from_utf8(data).is_err() {
        return None;
    }
    let lines = data
        .split_inclusive(|v| *v == b'\n')
        .take(32769)
        .collect::<Vec<_>>();
    (lines.len() <= 32768).then_some(lines)
}

fn merge_text(base: &[u8], left: &[u8], right: &[u8], budget: &mut usize) -> Option<Vec<u8>> {
    let (a, b, c) = (lines(base)?, lines(left)?, lines(right)?);
    let mut changes = edits(&a, &b, budget)?;
    changes.extend(edits(&a, &c, budget)?);
    changes.sort_by_key(|e| (e.start, e.end));
    changes.dedup();
    let mut out = vec![];
    let mut append = |line: &[u8]| {
        // A concurrent append must not fuse two independent lines when
        // the other side removed the final line terminator.
        if !out.is_empty() && !out.ends_with(b"\n") {
            return None;
        }
        out.extend_from_slice(line);
        Some(())
    };
    let mut at = 0;
    let mut previous = None;
    for e in changes {
        if e.start < at || previous == Some(e.start) {
            return None;
        }
        for line in a[at..e.start].iter().chain(e.lines) {
            append(line)?;
        }
        at = e.end;
        previous = Some(e.start);
    }
    for line in &a[at..] {
        append(line)?;
    }
    Some(out)
}

fn merge_file(
    files: [(&Archive, &Entry); 3],
    budget: &mut usize,
    spool: &mut Spool,
) -> io::Result<Option<(Entry, Blob)>> {
    let mut bodies = vec![];
    for (archive, entry) in files {
        if !matches!(entry.0, 'x' | 'f') || archive.blobs[&entry.1].size > TEXT_LIMIT as u64 {
            return Ok(None);
        }
        bodies.push(archive.blobs[&entry.1].range(0, TEXT_LIMIT)?);
    }
    let Some(content) = merge_text(&bodies[0], &bodies[1], &bodies[2], budget) else {
        return Ok(None);
    };
    let (id, blob) = spool.append(content.as_slice(), content.len() as u64)?;
    let mode = if files[0].1 .0 == files[1].1 .0 {
        files[2].1 .0
    } else {
        files[1].1 .0
    };
    Ok(Some((Entry(mode, id), blob)))
}

impl Archive {
    // An absent parent can be created implicitly by a Run. Replacing a
    // file or link requires an explicit grant, even several levels up.
    // Walk the manifest only. Never follow a link into its target.
    fn obstruction(&self, path: &str) -> Option<String> {
        let mut parent = split(path).0;
        while !parent.is_empty() {
            if let Some(entry) = self.tree.get(parent) {
                return (entry.0 != 'd').then(|| parent.to_owned());
            }
            parent = split(parent).0;
        }
        None
    }

    pub fn combine(
        &self,
        left: &Self,
        right: &Self,
        scratch: &Path,
    ) -> io::Result<(Self, Vec<String>)> {
        let mut draft = left.clone();
        let mut conflicts = BTreeSet::new();
        let mut budget = MAX_CELLS * 4;
        let mut spool = Spool::new(scratch)?;
        let delta = self.diff(right);
        let left_delta = self.diff(left);
        for path in &delta {
            let base = self.tree.get(path);
            let a = left.tree.get(path);
            let b = right.tree.get(path);
            if a == b {
                continue;
            }
            if a != base {
                if let (Some(orig), Some(ours), Some(theirs)) = (base, a, b) {
                    if let Some((entry, blob)) = merge_file(
                        [(self, orig), (left, ours), (right, theirs)],
                        &mut budget,
                        &mut spool,
                    )? {
                        draft.blobs.insert(entry.1.clone(), blob);
                        draft.tree.insert(path.clone(), entry);
                        continue;
                    }
                }
                conflicts.insert(path.clone());
                continue;
            }
            if matches!(a, Some(Entry('d', _))) {
                let prefix = format!("{path}/");
                let i = left_delta.partition_point(|k| k < &prefix);
                if left_delta.get(i).is_some_and(|k| k.starts_with(&prefix)) {
                    conflicts.insert(path.clone());
                    continue;
                }
            }
            if let Some(entry) = b {
                let parent = split(path).0;
                if !parent.is_empty() && !matches!(draft.tree.get(parent), Some(Entry('d', _))) {
                    conflicts.insert(path.clone());
                    continue;
                }
                if matches!(entry.0, 'x' | 'f') {
                    draft
                        .blobs
                        .insert(entry.1.clone(), right.blobs[&entry.1].clone());
                }
                draft.tree.insert(path.clone(), entry.clone());
            } else {
                draft.tree.remove(path);
            }
        }
        // Two safe trees can create a case collision or unsafe link when
        // combined. Hand the complete incoming delta to the resolver in that
        // case, never materialize an unsafe partial result.
        if !issues(&draft.tree).is_empty() {
            draft = left.clone();
            conflicts.extend(delta);
        }
        // Covers both a modified child removed by the left side and a
        // new child that could not be applied to the draft. All grants
        // still go through the goal's scope check before an order opens.
        let parents: Vec<_> = conflicts
            .iter()
            .filter_map(|path| draft.obstruction(path))
            .collect();
        conflicts.extend(parents);
        // The private archive admits exactly the blobs reachable from its
        // manifest. A replacement can leave old bytes in the left clone.
        let live = draft
            .tree
            .values()
            .filter(|e| matches!(e.0, 'x' | 'f'))
            .map(|e| &e.1)
            .collect::<BTreeSet<_>>();
        draft.blobs.retain(|key, _| live.contains(key));
        Ok((draft, conflicts.into_iter().collect()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn snapshot_conflict_append_after_removing_final_newline_needs_review() {
        for (left, right) in [(b"X".as_slice(), b"x\ny\n".as_slice()), (b"x\ny\n", b"X")] {
            assert!(merge_text(b"x\n", left, right, &mut 4096).is_none());
        }
    }

    #[test]
    fn snapshot_conflict_text_merge_handles_adjacent_edits_crlf_and_binary() {
        let merge = |a: &[u8], b: &[u8], c: &[u8]| merge_text(a, b, c, &mut 4096);
        assert_eq!(
            merge(b"x\r\ny\r\n", b"a\r\ny\r\n", b"x\r\nb\r\n").unwrap(),
            b"a\r\nb\r\n"
        );
        assert_eq!(
            merge(b"1\n2\n3", b"A\n2\nC", b"1\nB\n3").unwrap(),
            b"A\nB\nC"
        );
        assert_eq!(merge(b"x\n", b"a\nx\n", b"x\nb").unwrap(), b"a\nx\nb");
        assert!(merge(b"x\n", b"a\nx\n", b"b\nx\n").is_none());
        assert!(merge(b"x\0", b"a", b"b").is_none());
        assert!(merge(b"x\n", b"x\nfoo", b"x\nbar").is_none());
    }
}
