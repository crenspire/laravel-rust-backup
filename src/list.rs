//! The backups stored on each disk.

use laravel::storage;
use laravel::stream::StreamExt;

use crate::date;
use crate::encrypt::ENCRYPTED_EXTENSION;

/// A backup stored on a disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackupFile {
    /// The disk the backup is on.
    pub disk: String,
    /// The backup's path on the disk, such as `Shop/2026-12-15-01-30-00.zip`.
    pub path: String,
    /// When the backup was made, in Unix seconds, read from its name.
    pub date: i64,
    /// The backup's size in bytes.
    pub size: u64,
    /// Whether the backup is encrypted.
    pub encrypted: bool,
}

/// The backups on one disk.
#[derive(Debug)]
pub struct DiskBackups {
    /// The disk's name.
    pub disk: String,
    /// The disk's backups, newest first.
    pub backups: Vec<BackupFile>,
    /// Why the disk couldn't be listed, such as an unreachable bucket.
    pub error: Option<laravel::Error>,
}

impl DiskBackups {
    /// The newest backup, if there is one.
    #[must_use]
    pub fn newest(&self) -> Option<&BackupFile> {
        self.backups.first()
    }

    /// The total size of the backups in bytes.
    #[must_use]
    pub fn size(&self) -> u64 {
        self.backups.iter().map(|backup| backup.size).sum()
    }
}

/// Reads a backup's file name, such as `2026-12-15-01-30-00.zip.enc`, as its date and whether
/// it's encrypted.
pub(crate) fn parse_file_name(name: &str) -> Option<(i64, bool)> {
    let (stem, encrypted) = match name.strip_suffix(ENCRYPTED_EXTENSION) {
        Some(stem) => (stem, true),
        None => (name, false),
    };

    date::parse_name(stem.strip_suffix(".zip")?).map(|date| (date, encrypted))
}

/// Lists the backups in `directory` on `disk`, newest first. Other files are ignored.
pub(crate) async fn list_disk(disk: &str, directory: &str) -> laravel::Result<Vec<BackupFile>> {
    let store = storage::disk(disk)?;
    let mut files = store.files(directory);
    let mut backups = Vec::new();
    while let Some(path) = files.next().await {
        let path = path?;
        let name = path.rsplit('/').next().unwrap_or(&path);
        let Some((date, encrypted)) = parse_file_name(name) else {
            continue;
        };
        let size = store.metadata(&path).await?.size;
        backups.push(BackupFile {
            disk: disk.to_owned(),
            path,
            date,
            size,
            encrypted,
        });
    }
    backups.sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.path.cmp(&a.path)));

    Ok(backups)
}
