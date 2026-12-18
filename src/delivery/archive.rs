//! Deterministic uncompressed POSIX tar. No shell, checkout, filters, platform
//! metadata or stored credentials participate. PAX carries long and UTF-8 names.
use super::*;
use crate::snapshot::tree::Entry;
use sha2::{Digest, Sha256};
use std::io::{self, Write};

struct HashWriter<W> {
    writer: W,
    digest: Sha256,
    size: u64,
}
impl<W: Write> Write for HashWriter<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let n = self.writer.write(bytes)?;
        self.digest.update(&bytes[..n]);
        self.size += n as u64;
        Ok(n)
    }
    fn flush(&mut self) -> io::Result<()> {
        self.writer.flush()
    }
}

fn attribute(key: &str, value: &str) -> String {
    let field = format!(" {key}={value}\n");
    let mut n = field.len() + 1;
    loop {
        let s = format!("{n}{field}");
        if n == s.len() {
            return s;
        }
        n = s.len();
    }
}

fn header(
    out: &mut impl Write,
    path: &str,
    kind: u8,
    mode: u32,
    len: u64,
    link: &str,
) -> io::Result<()> {
    let mut block = [0_u8; 512];
    block[..path.len()].copy_from_slice(path.as_bytes());
    block[100..108].copy_from_slice(format!("{mode:07o}\0").as_bytes());
    block[108..116].copy_from_slice(b"0000000\0");
    block[116..124].copy_from_slice(b"0000000\0");
    block[124..136].copy_from_slice(format!("{len:011o}\0").as_bytes());
    block[136..148].copy_from_slice(b"00000000000\0");
    block[148..156].fill(b' ');
    block[156] = kind;
    block[157..157 + link.len()].copy_from_slice(link.as_bytes());
    block[257..263].copy_from_slice(b"ustar\0");
    block[263..265].copy_from_slice(b"00");
    let sum: u32 = block.iter().map(|v| u32::from(*v)).sum();
    block[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    out.write_all(&block)
}

fn pad(out: &mut impl Write, len: u64) -> io::Result<()> {
    out.write_all(&[0_u8; 512][..((512 - len % 512) % 512) as usize])
}

pub(super) fn write(source: &Archive, writer: impl Write) -> io::Result<(String, u64)> {
    let mut out = HashWriter {
        writer,
        digest: Sha256::new(),
        size: 0,
    };
    for (name, Entry(kind, value)) in &source.tree {
        let (ty, mode, size, mut link) = match kind {
            'f' | 'x' => (
                b'0',
                if *kind == 'x' { 0o755 } else { 0o644 },
                source.blobs[value].size,
                "",
            ),
            'd' => (b'5', 0o755, 0, ""),
            'l' => (b'2', 0o777, 0, value.as_str()),
            _ => return Err(io::Error::other("invalid_archive_entry")),
        };
        let mut attrs = String::new();
        let path = if name.len() > 100 || !name.is_ascii() {
            attrs.push_str(&attribute("path", name));
            "PaxItem"
        } else {
            name
        };
        if link.len() > 100 || !link.is_ascii() {
            attrs.push_str(&attribute("linkpath", link));
            link = "";
        }
        if !attrs.is_empty() {
            header(&mut out, "PaxHeader", b'x', 0o600, attrs.len() as u64, "")?;
            out.write_all(attrs.as_bytes())?;
            pad(&mut out, attrs.len() as u64)?;
        }
        header(&mut out, path, ty, mode, size, link)?;
        if ty == b'0' {
            source.blobs[value].write_to(&mut out)?;
            pad(&mut out, size)?;
        }
    }
    out.write_all(&[0_u8; 1024])?;
    out.flush()?;
    Ok((hex::encode(out.digest.finalize()), out.size))
}
