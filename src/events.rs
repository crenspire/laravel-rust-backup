//! The events the package dispatches. Listen for them like any event, such as with
//! `#[listener] async fn page(event: Event<BackupFailed>)`.

use laravel::event::Event;

/// A backup was stored on a disk. Dispatched once for each disk.
#[derive(Debug, Clone, Event)]
pub struct BackupSucceeded {
    /// The backup name, `BACKUP_NAME`.
    pub name: String,
    /// The disk the backup was stored on.
    pub disk: String,
    /// The backup's path on the disk.
    pub path: String,
    /// The backup's size in bytes.
    pub size: u64,
    /// How long making the backup took, in milliseconds.
    pub duration_ms: u64,
}

/// A backup couldn't be made (`disk` is `None`) or couldn't be stored on a disk.
#[derive(Debug, Clone, Event)]
pub struct BackupFailed {
    /// The backup name, `BACKUP_NAME`.
    pub name: String,
    /// The disk the backup couldn't be stored on, or `None` when it couldn't be made.
    pub disk: Option<String>,
    /// What went wrong.
    pub error: String,
}

/// `backup:clean` cleaned a disk.
#[derive(Debug, Clone, Event)]
pub struct CleanupSucceeded {
    /// The backup name, `BACKUP_NAME`.
    pub name: String,
    /// The disk that was cleaned.
    pub disk: String,
    /// The paths of the deleted backups.
    pub deleted: Vec<String>,
    /// How many backups are left.
    pub kept: usize,
    /// The total size in bytes of the backups that are left.
    pub size: u64,
}

/// `backup:clean` couldn't clean a disk.
#[derive(Debug, Clone, Event)]
pub struct CleanupFailed {
    /// The backup name, `BACKUP_NAME`.
    pub name: String,
    /// The disk that couldn't be cleaned.
    pub disk: String,
    /// What went wrong.
    pub error: String,
}

/// `backup:monitor` found a disk whose backups are missing, too old, or too large, or that
/// can't be read.
#[derive(Debug, Clone, Event)]
pub struct Unhealthy {
    /// The backup name, `BACKUP_NAME`.
    pub name: String,
    /// The unhealthy disk.
    pub disk: String,
    /// What is wrong, one sentence each.
    pub problems: Vec<String>,
}
