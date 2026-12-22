//! Produce bounded line pages. For large rewrites emit the changed middle
//! as a replacement, without allocating a quadratic table.
use super::*;

fn text(bytes: &[u8]) -> Result<&str, String> {
    std::str::from_utf8(bytes)
        .ok()
        .filter(|s| !s.contains('\0'))
        .ok_or_else(|| "candidate_binary_file".into())
}

fn row(kind: &str, line: &str, number: usize) -> Value {
    let mut end = line.len().min(2048);
    while !line.is_char_boundary(end) {
        end -= 1;
    }
    json!({"kind":kind,"line":number+1,"text":&line[..end],"truncated":end<line.len()})
}

pub(super) fn file(bytes: &[u8], page: Page) -> Result<Value, String> {
    let lines = text(bytes)?.split_inclusive('\n');
    let count = lines.clone().count();
    let rows = lines
        .enumerate()
        .skip(page.0)
        .take(page.1)
        .map(|(n, line)| row("context", line, n))
        .collect();
    Ok(page.output(rows, count))
}

pub(super) fn diff(from: &[u8], to: &[u8], page: Page) -> Result<Value, String> {
    let a: Vec<_> = text(from)?.split_inclusive('\n').collect();
    let b: Vec<_> = text(to)?.split_inclusive('\n').collect();
    let head = a.iter().zip(&b).take_while(|(l, r)| l == r).count();
    let tail = a[head..]
        .iter()
        .rev()
        .zip(b[head..].iter().rev())
        .take_while(|(l, r)| l == r)
        .count();
    let left = &a[head..a.len() - tail];
    let right = &b[head..b.len() - tail];
    let width = right.len() + 1;
    let size = (left.len() + 1).saturating_mul(width);
    let coarse = size > 1_000_000;
    let mut lcs = vec![0_u32; if coarse { 0 } else { size }];
    if !coarse {
        for i in (0..left.len()).rev() {
            for j in (0..right.len()).rev() {
                let pos = i * width + j;
                lcs[pos] = if left[i] == right[j] {
                    1 + lcs[pos + width + 1]
                } else {
                    lcs[pos + width].max(lcs[pos + 1])
                };
            }
        }
    }
    let (mut i, mut j, mut n) = (0, 0, 0);
    let mut rows = vec![];
    while i < left.len() || j < right.len() {
        if i < left.len() && j < right.len() && left[i] == right[j] {
            i += 1;
            j += 1;
            continue;
        }
        let emit = n >= page.0 && rows.len() < page.1;
        let pos = i * width + j;
        if i < left.len() && (coarse || j == right.len() || lcs[pos + width] >= lcs[pos + 1]) {
            if emit {
                rows.push(row("remove", left[i], head + i));
            }
            i += 1;
        } else {
            if emit {
                rows.push(row("add", right[j], head + j));
            }
            j += 1;
        }
        n += 1;
    }
    let mut result = page.output(rows, n);
    result["coarse"] = json!(coarse);
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_pages_preserve_positions_trailing_newlines_and_truncation() {
        let page = Page(1, 2);
        let changes = diff(b"same\nold\nmiddle\nend", b"same\nnew\nmiddle\nend\n", page).unwrap();
        assert_eq!(changes["total"], 4);
        assert_eq!(changes["items"][0]["line"], 2);
        assert_eq!(changes["items"][0]["text"], "new\n");
        assert_eq!(changes["items"][1]["text"], "end");
        assert_eq!(changes["next"], 3);
        assert!(file(b"a\0", page).is_err());
        let long = "汉".repeat(1024);
        let page = file(long.as_bytes(), Page(0, 1)).unwrap();
        assert_eq!(page["items"][0]["truncated"], true);
        assert!(page["next"].is_null());
        let bulk = diff(&b"a\n".repeat(1200), &b"b\n".repeat(1200), Page(2399, 3)).unwrap();
        assert_eq!(bulk["coarse"], true);
        assert_eq!(bulk["items"][0]["line"], 1200);
    }
}
