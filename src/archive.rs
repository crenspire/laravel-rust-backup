//! Writing the zip archive and encrypting it. Both block, so run them on the blocking pool.

use std::fs::File;
use std::io::{self, BufReader, BufWriter};
use std::path::{Path, PathBuf};

use zip::CompressionMethod;
use zip::write::{SimpleFileOptions, ZipWriter};

use crate::encrypt::{EncryptWriter, Key};

/// A file to add to the archive under a name.
#[derive(Debug, Clone)]
pub(crate) struct Entry {
    /// The file's path on this machine.
    pub path: PathBuf,
    /// Its name in the archive.
    pub name: String,
}

/// Writes a zip archive of the entries to `destination`, and returns how many entries it added.
/// A file that was deleted since it was collected is skipped.
pub(crate) fn write(destination: &Path, entries: &[Entry]) -> io::Result<usize> {
    let mut zip = ZipWriter::new(BufWriter::new(File::create(destination)?));
    let mut added = 0;
    for entry in entries {
        let mut file = match File::open(&entry.path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error),
        };
        let size = file.metadata()?.len();
        let options = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .large_file(size >= u64::from(u32::MAX));
        zip.start_file(entry.name.trim_start_matches('/').to_owned(), options)
            .map_err(io::Error::other)?;
        io::copy(&mut file, &mut zip)?;
        added += 1;
    }
    let mut out = zip.finish().map_err(io::Error::other)?;
    io::Write::flush(&mut out)?;

    Ok(added)
}

/// Encrypts the file at `source` into `destination`.
pub(crate) fn encrypt(source: &Path, destination: &Path, key: &Key) -> io::Result<()> {
    let mut input = BufReader::new(File::open(source)?);
    let mut writer = EncryptWriter::new(BufWriter::new(File::create(destination)?), key)?;
    io::copy(&mut input, &mut writer)?;
    writer.finish()?;

    Ok(())
}
