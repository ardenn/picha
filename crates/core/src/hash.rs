//! Checksums of file contents.

use std::{
    convert::Infallible,
    fmt,
    fs::File,
    io::{self, ErrorKind, Read, Write},
    ops::ControlFlow,
    path::Path,
};

use sha1::{Digest, Sha1};

/// How much of a file is held in memory at a time: 1 MiB.
const BUFFER_SIZE: usize = 1024 * 1024;

/// The SHA-1 of a file's contents, which Immich uses to recognise duplicates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Checksum([u8; 20]);

impl Checksum {
    pub(crate) fn from_bytes(bytes: [u8; 20]) -> Self {
        Self(bytes)
    }

    pub(crate) fn as_bytes(&self) -> &[u8] {
        &self.0
    }
}

/// Writes the checksum as lowercase hex, as `sha1sum` does.
impl fmt::Display for Checksum {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

/// Computes the checksum of the file at `path`, reading it in chunks.
///
/// # Errors
///
/// Returns an error if the file can't be opened or read.
pub fn hash_file(path: &Path) -> io::Result<Checksum> {
    hash_file_with(path, |_| {})
}

/// Does the same as [`hash_file`], and calls `on_read` with the number of bytes read so far after each chunk.
pub(crate) fn hash_file_with(path: &Path, on_read: impl FnMut(u64)) -> io::Result<Checksum> {
    hash_reader_with(File::open(path)?, on_read)
}

#[cfg(test)]
pub(crate) fn hash_reader(reader: impl Read) -> io::Result<Checksum> {
    hash_reader_with(reader, |_| {})
}

fn hash_reader_with(reader: impl Read, mut on_read: impl FnMut(u64)) -> io::Result<Checksum> {
    // `Infallible` has no values, so there can't be a `Break` to handle.
    let ControlFlow::Continue(checksum) = copy_and_hash(reader, io::sink(), |read| {
        on_read(read);
        ControlFlow::<Infallible>::Continue(())
    })?;
    Ok(checksum)
}

/// Copies everything from `reader` to `writer`, and returns the checksum of what was read.
///
/// `on_read` gets the number of bytes read so far, after each chunk. If it breaks, so does this, with the same value.
pub(crate) fn copy_and_hash<B>(
    mut reader: impl Read,
    mut writer: impl Write,
    mut on_read: impl FnMut(u64) -> ControlFlow<B>,
) -> io::Result<ControlFlow<B, Checksum>> {
    let mut hasher = Sha1::new();
    let mut buffer = vec![0; BUFFER_SIZE];
    let mut read = 0;
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => {
                let checksum = Checksum(hasher.finalize().into());
                return Ok(ControlFlow::Continue(checksum));
            }
            // A read may fill only part of the buffer; the rest is left over from earlier reads.
            Ok(count) => {
                let chunk = &buffer[..count];
                hasher.update(chunk);
                writer.write_all(chunk)?;
                read += chunk.len() as u64;
                if let ControlFlow::Break(value) = on_read(read) {
                    return Ok(ControlFlow::Break(value));
                }
            }
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::fs;

    use super::*;

    #[test]
    fn matches_known_checksums() {
        let empty = hash_reader(&b""[..]).unwrap();
        assert_eq!(
            empty.to_string(),
            "da39a3ee5e6b4b0d3255bfef95601890afd80709"
        );
        let abc = hash_reader(&b"abc"[..]).unwrap();
        assert_eq!(abc.to_string(), "a9993e364706816aba3e25717850c26c9cd0d89d");
    }

    #[test]
    fn hashes_data_larger_than_the_buffer() {
        let data: Vec<u8> = (0..=250).cycle().take(BUFFER_SIZE * 2 + 123).collect();
        let expected = Checksum(Sha1::digest(&data).into());
        assert_eq!(hash_reader(data.as_slice()).unwrap(), expected);
    }

    #[test]
    fn copies_what_it_hashes() {
        let data = vec![7; BUFFER_SIZE + 123];
        let mut copy = Vec::new();
        let mut reports = Vec::new();
        let result = copy_and_hash(data.as_slice(), &mut copy, |read| {
            reports.push(read);
            ControlFlow::<()>::Continue(())
        });
        assert_eq!(copy, data);
        let checksum = hash_reader(data.as_slice()).unwrap();
        assert_eq!(result.unwrap(), ControlFlow::Continue(checksum));
        assert_eq!(reports, [BUFFER_SIZE as u64, data.len() as u64]);
    }

    #[test]
    fn stops_when_told_to() {
        let data = vec![7; BUFFER_SIZE * 3];
        let mut copy = Vec::new();
        let result = copy_and_hash(data.as_slice(), &mut copy, |_| ControlFlow::Break("enough"));
        assert_eq!(result.unwrap(), ControlFlow::Break("enough"));
        assert_eq!(copy.len(), BUFFER_SIZE);
    }

    #[test]
    fn hashes_a_file() {
        let folder = tempfile::tempdir().unwrap();
        let path = folder.path().join("a.jpg");
        fs::write(&path, "abc").unwrap();
        assert_eq!(hash_file(&path).unwrap(), hash_reader(&b"abc"[..]).unwrap());
    }

    #[test]
    fn reports_a_missing_file() {
        let error = hash_file(Path::new("missing.jpg")).unwrap_err();
        assert_eq!(error.kind(), ErrorKind::NotFound);
    }
}
