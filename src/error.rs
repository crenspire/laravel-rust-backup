//! The package's errors.

/// Why a backup, cleanup, or decryption failed.
#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    /// A dump program exited with a failure.
    #[error("backup: {program} failed with exit code {code:?}: {output}")]
    DumpFailed {
        /// The program, such as `pg_dump`.
        program: String,
        /// Its exit code, or `None` when it was killed.
        code: Option<i32>,
        /// The end of what it wrote to standard error.
        output: String,
    },
    /// A database connection can't be dumped.
    #[error("backup: the database connection `{connection}` {reason}")]
    Connection {
        /// The connection's name.
        connection: String,
        /// Why it can't be dumped.
        reason: String,
    },
    /// Neither a database nor a file was selected.
    #[error("backup: there is nothing to back up: no databases were dumped and BACKUP_PATHS selects no files")]
    NothingToBackUp,
    /// A disk that isn't configured.
    #[error("backup: there's no disk named `{0}` in config.filesystems.disks")]
    UnknownDisk(String),
    /// A backup couldn't be stored on some disks.
    #[error("backup: the backup couldn't be stored on {}", .0.join(", "))]
    NotStored(Vec<String>),
    /// Some disks couldn't be cleaned.
    #[error("backup: the old backups couldn't be cleaned up on {}", .0.join(", "))]
    NotCleaned(Vec<String>),
    /// `BACKUP_ENCRYPTION_KEY` isn't set, so nothing can be decrypted.
    #[error("backup: BACKUP_ENCRYPTION_KEY isn't set, so there is no key to decrypt with")]
    NoKey,
}
