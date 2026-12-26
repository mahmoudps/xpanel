//! Hard links as GNU tar reads them.
//!
//! pkgacct writes a hard link with the size of its file in the header and no data after it, and
//! GNU tar reads every hard link as an entry without data. The `tar` crate would skip that many
//! bytes and lose its place in the archive, so such a header is handed on with size 0.

use std::io::{self, Read};

const BLOCK: usize = 512;
/// The longest record that names or describes the entry after it.
const PAX_CAP: usize = 1 << 20;

pub(super) struct LinkSizes<R> {
    inner: R,
    block: [u8; BLOCK],
    /// Bytes of `block` that hold a header, and how many of them were handed on.
    held: usize,
    served: usize,
    /// Entry data and padding still to hand on unchanged.
    data: u64,
    /// The records of the pax header being handed on, and its bytes still to come.
    pax: Vec<u8>,
    pax_left: u64,
    /// The size a pax header gave the entry that follows it.
    pax_size: Option<u64>,
}

impl<R: Read> LinkSizes<R> {
    pub(super) fn new(inner: R) -> Self {
        Self {
            inner,
            block: [0; BLOCK],
            held: 0,
            served: 0,
            data: 0,
            pax: Vec::new(),
            pax_left: 0,
            pax_size: None,
        }
    }

    /// Reads the next header block and sets how much data follows it, as the `tar` crate counts it.
    fn next_header(&mut self) -> io::Result<()> {
        (self.held, self.served) = (0, 0);
        while self.held < BLOCK {
            match self.inner.read(&mut self.block[self.held..]) {
                Ok(0) => break,
                Ok(n) => self.held += n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(e),
            }
        }
        if self.held > 0 && self.held < BLOCK {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        if self.held == 0 || self.block.iter().all(|b| *b == 0) {
            return Ok(());
        }
        let mut header = tar::Header::new_old();
        header.as_mut_bytes().copy_from_slice(&self.block);
        // A header the reader will refuse is handed on as it is.
        let Ok(mut size) = header.entry_size() else {
            return Ok(());
        };
        let kind = header.entry_type();
        let pax_header = kind.is_pax_local_extensions()
            && (header.as_gnu().is_some() || header.as_ustar().is_some());
        let describes_next = pax_header
            || kind.is_gnu_longname()
            || kind.is_gnu_longlink()
            || kind.is_pax_global_extensions();
        // The `tar` crate holds such a record whole, before anything counts it.
        if describes_next && size > PAX_CAP as u64 {
            return Err(io::Error::other("a name in the archive is too long"));
        }
        if pax_header {
            self.pax.clear();
            self.pax_left = size;
        } else if !describes_next {
            match self.pax_size.take() {
                Some(given) => size = given,
                None if kind.is_hard_link() && size != 0 => {
                    header.set_size(0);
                    header.set_cksum();
                    self.block.copy_from_slice(header.as_bytes());
                    size = 0;
                }
                None => {}
            }
        }
        self.data = size
            .checked_add(BLOCK as u64 - 1)
            .map(|s| s & !(BLOCK as u64 - 1))
            .ok_or_else(|| io::Error::other("size overflow"))?;
        Ok(())
    }
}

impl<R: Read> Read for LinkSizes<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.served == self.held && self.data == 0 {
            self.next_header()?;
        }
        if self.served < self.held {
            let n = buf.len().min(self.held - self.served);
            buf[..n].copy_from_slice(&self.block[self.served..self.served + n]);
            self.served += n;
            return Ok(n);
        }
        let want = buf
            .len()
            .min(usize::try_from(self.data).unwrap_or(usize::MAX));
        let n = self.inner.read(&mut buf[..want])?;
        if n == 0 && want > 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        self.data -= n as u64;
        if self.pax_left > 0 {
            let records = n.min(usize::try_from(self.pax_left).unwrap_or(usize::MAX));
            self.pax.extend_from_slice(&buf[..records]);
            self.pax_left -= records as u64;
            if self.pax_left == 0 {
                self.pax_size = tar::PaxExtensions::new(&self.pax)
                    .filter_map(|r| r.ok())
                    .find(|r| r.key() == Ok("size"))
                    .and_then(|r| r.value().ok()?.parse().ok());
            }
        }
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn header(name: &str, kind: tar::EntryType, size: u64, link: Option<&str>) -> Vec<u8> {
        let mut h = tar::Header::new_gnu();
        h.set_path(name).unwrap();
        h.set_entry_type(kind);
        h.set_mode(0o644);
        h.set_size(size);
        if let Some(target) = link {
            h.set_link_name(target).unwrap();
        }
        h.set_cksum();
        h.as_bytes().to_vec()
    }

    fn padded(data: &[u8]) -> Vec<u8> {
        let mut out = data.to_vec();
        out.resize(data.len().div_ceil(BLOCK) * BLOCK, 0);
        out
    }

    /// One byte at a time, so a header and its data cross every read boundary.
    struct Trickle<'a>(&'a [u8]);
    impl Read for Trickle<'_> {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let n = self.0.len().min(buf.len()).min(1);
            buf[..n].copy_from_slice(&self.0[..n]);
            self.0 = &self.0[n..];
            Ok(n)
        }
    }

    fn entries(archive: &[u8]) -> Vec<(String, u64, Vec<u8>)> {
        let mut out = Vec::new();
        let mut a = tar::Archive::new(LinkSizes::new(Trickle(archive)));
        a.set_ignore_zeros(true);
        for e in a.entries().unwrap() {
            let mut e = e.unwrap();
            let mut body = Vec::new();
            e.read_to_end(&mut body).unwrap();
            out.push((
                e.path().unwrap().to_string_lossy().into_owned(),
                e.header().entry_size().unwrap(),
                body,
            ));
        }
        out
    }

    #[test]
    fn a_hard_link_with_a_size_and_no_data_keeps_the_archive_readable() {
        let regular = tar::EntryType::Regular;
        let mut archive = Vec::new();
        archive.extend(header("a.txt", regular, 15, None));
        archive.extend(padded(b"fifteen bytes.\n"));
        // As pkgacct writes it: the file's size, nothing after the header.
        archive.extend(header("b.txt", tar::EntryType::Link, 15, Some("a.txt")));
        archive.extend(header("c.txt", regular, 3, None));
        archive.extend(padded(b"end"));
        // Without the reader the `tar` crate takes c.txt's header for b.txt's data.
        let mut plain = tar::Archive::new(&archive[..]);
        assert!(plain.entries().unwrap().any(|e| e.is_err()));
        assert_eq!(
            entries(&archive),
            vec![
                ("a.txt".to_owned(), 15, b"fifteen bytes.\n".to_vec()),
                ("b.txt".to_owned(), 0, Vec::new()),
                ("c.txt".to_owned(), 3, b"end".to_vec()),
            ]
        );
    }

    #[test]
    fn a_record_that_names_an_entry_has_a_limit() {
        for kind in [
            tar::EntryType::GNULongName,
            tar::EntryType::GNULongLink,
            tar::EntryType::XHeader,
        ] {
            let archive = header("long", kind, PAX_CAP as u64 + 1, None);
            let mut read = tar::Archive::new(LinkSizes::new(&archive[..]));
            let refused = read.entries().unwrap().next().unwrap().err().unwrap();
            assert!(refused.to_string().contains("too long"), "{refused}");
        }
    }

    #[test]
    fn long_names_pax_sizes_and_later_parts_pass_unchanged() {
        let regular = tar::EntryType::Regular;
        let long = format!("{}/file.txt", "d".repeat(150));
        let mut archive = Vec::new();
        // A GNU long name before a hard link, then the link itself.
        let mut name = long.clone().into_bytes();
        name.push(0);
        archive.extend(header(
            "././@LongLink",
            tar::EntryType::GNULongName,
            name.len() as u64,
            None,
        ));
        archive.extend(padded(&name));
        archive.extend(header("short", tar::EntryType::Link, 9, Some("a.txt")));
        // A pax header gives the size of the file after it; the header itself says 0.
        let record = b"10 size=5\n";
        archive.extend(header(
            "pax",
            tar::EntryType::XHeader,
            record.len() as u64,
            None,
        ));
        archive.extend(padded(record));
        archive.extend(header("sized.txt", regular, 0, None));
        archive.extend(padded(b"12345"));
        // The end of one part and a second part after it.
        archive.extend([0u8; 2 * BLOCK]);
        archive.extend(header("second.txt", regular, 2, None));
        archive.extend(padded(b"ok"));
        let read = entries(&archive);
        assert_eq!(
            read.iter()
                .map(|(n, _, b)| (n.as_str(), b.as_slice()))
                .collect::<Vec<_>>(),
            vec![
                (long.as_str(), &b""[..]),
                ("sized.txt", &b"12345"[..]),
                ("second.txt", &b"ok"[..]),
            ]
        );
    }
}
