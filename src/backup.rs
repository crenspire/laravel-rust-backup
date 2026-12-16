//! The `Backup` service: making, listing, cleaning, and monitoring backups.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use laravel::config::Config;
use laravel::storage::{self, Bytes};
use tokio::io::AsyncReadExt;

use crate::archive::{self, Entry};
use crate::config::BackupConfig;
use crate::encrypt::{ENCRYPTED_EXTENSION, Key};
use crate::error::BackupError;
use crate::events::{BackupFailed, BackupSucceeded, CleanupFailed, CleanupSucceeded, Unhealthy};
use crate::list::{self, BackupFile, DiskBackups};
use crate::notify::emit;
use crate::retention::Strategy;
use crate::{date, dump, files};

/// What one backup holds and where it goes.
#[derive(Debug, Clone, Default)]
pub struct RunOptions {
    /// Leave the files out.
    pub only_databases: bool,
    /// Leave the database dumps out.
    pub only_files: bool,
    /// Store the backup on these disks instead of `BACKUP_DISKS`.
    pub disks: Vec<String>,
}

/// A backup that [`Backup::run`] made.
#[derive(Debug, Default)]
pub struct RunResult {
    /// The backup's path on each disk, such as `Shop/2026-12-15-01-30-00.zip`.
    pub path: String,
    /// The backup's size in bytes.
    pub size: u64,
    /// The disks the backup was stored on.
    pub stored: Vec<String>,
    /// The disks the backup couldn't be stored on, and why.
    pub failed: Vec<(String, laravel::Error)>,
    /// The connections whose dumps the backup holds.
    pub databases: Vec<String>,
    /// How many files the backup holds besides the dumps.
    pub files: usize,
    /// How long the backup took, in milliseconds.
    pub duration_ms: u64,
}

/// What [`Backup::clean`] did on one disk.
#[derive(Debug)]
pub struct CleanResult {
    /// The disk's name.
    pub disk: String,
    /// The deleted backups, oldest first.
    pub deleted: Vec<BackupFile>,
    /// The backups that are left, newest first.
    pub kept: Vec<BackupFile>,
    /// Why the disk couldn't be cleaned.
    pub error: Option<laravel::Error>,
}

/// The state of the backups on one disk, from [`Backup::monitor`].
#[derive(Debug)]
pub struct Health {
    /// The disk's name.
    pub disk: String,
    /// The disk's backups, newest first.
    pub backups: Vec<BackupFile>,
    /// What is wrong, one sentence each. A healthy disk has none.
    pub problems: Vec<String>,
}

impl Health {
    /// Whether the disk has no problems.
    #[must_use]
    pub fn healthy(&self) -> bool {
        self.problems.is_empty()
    }
}

/// The package's service. Inject it with `Inject<Backup>`.
pub struct Backup {
    config: BackupConfig,
    name: String,
    databases: Vec<String>,
    key: Option<Key>,
    base_path: PathBuf,
    strategy: Arc<dyn Strategy>,
}

impl std::fmt::Debug for Backup {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Backup")
            .field("name", &self.name)
            .field("disks", &self.config.disks)
            .field("databases", &self.databases)
            .field("encrypted", &self.key.is_some())
            .finish_non_exhaustive()
    }
}

impl Backup {
    /// Builds the service from the application's configuration.
    ///
    /// # Errors
    ///
    /// Fails when `BACKUP_ENCRYPTION_KEY` isn't 32 bytes.
    pub fn new(config: &Config, strategy: Option<Arc<dyn Strategy>>) -> laravel::Result<Self> {
        let section = config.section::<BackupConfig>().clone();
        let key = section.key()?;

        Ok(Self {
            name: section.backup_name(config),
            databases: section.database_names(config),
            key,
            base_path: config.app.base_path.clone(),
            strategy: strategy.unwrap_or_else(|| Arc::new(section.retention())),
            config: section,
        })
    }

    /// The settings the service was built with.
    #[must_use]
    pub const fn config(&self) -> &BackupConfig {
        &self.config
    }

    /// The backup name: the directory the backups are stored in on each disk.
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The encryption key, when backups are encrypted.
    #[must_use]
    pub const fn key(&self) -> Option<&Key> {
        self.key.as_ref()
    }

    /// Makes a backup and stores it on every disk. Dispatches [`BackupSucceeded`] for each disk
    /// that stored it and [`BackupFailed`] for each disk that didn't, or once when the backup
    /// couldn't be made.
    ///
    /// # Errors
    ///
    /// Fails when the backup can't be made, or when a disk didn't store it (the other disks
    /// still get it, and the events say which disks did).
    pub async fn run(&self, options: RunOptions) -> laravel::Result<RunResult> {
        let started = Instant::now();
        let now = laravel::now().timestamp().as_second();
        let mut result = RunResult {
            path: format!(
                "{}/{}.zip{}",
                self.name,
                date::format_name(now),
                if self.key.is_some() { ENCRYPTED_EXTENSION } else { "" }
            ),
            ..RunResult::default()
        };
        let disks = if options.disks.is_empty() {
            self.config.disks.clone()
        } else {
            options.disks.clone()
        };
        let configured = laravel::config();
        if let Some(disk) = disks
            .iter()
            .find(|disk| !configured.filesystems.disks.contains_key(*disk))
        {
            return Err(BackupError::UnknownDisk(disk.clone()).into());
        }

        let directory = self.temporary_directory().await?;
        let archive = self.make_archive(&directory, &options, &mut result).await;
        let archive = match archive {
            Ok(archive) => archive,
            Err(error) => {
                remove_directory(&directory).await;
                let event = BackupFailed {
                    name: self.name.clone(),
                    disk: None,
                    error: error.to_string(),
                };
                emit(&self.config, event).await;
                return Err(error);
            }
        };

        for disk in disks {
            let stored = upload(&archive, &disk, &result.path).await;
            result.duration_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
            match stored {
                Ok(()) => {
                    let event = BackupSucceeded {
                        name: self.name.clone(),
                        disk: disk.clone(),
                        path: result.path.clone(),
                        size: result.size,
                        duration_ms: result.duration_ms,
                    };
                    emit(&self.config, event).await;
                    result.stored.push(disk);
                }
                Err(error) => {
                    let event = BackupFailed {
                        name: self.name.clone(),
                        disk: Some(disk.clone()),
                        error: format!("storing the backup on the {disk} disk: {error}"),
                    };
                    emit(&self.config, event).await;
                    result.failed.push((disk, error));
                }
            }
        }
        remove_directory(&directory).await;

        if result.failed.is_empty() {
            Ok(result)
        } else {
            Err(BackupError::NotStored(result.failed.iter().map(|(disk, _)| disk.clone()).collect()).into())
        }
    }

    async fn temporary_directory(&self) -> laravel::Result<PathBuf> {
        let parent = match &self.config.temp_dir {
            Some(directory) if Path::new(directory).is_absolute() => PathBuf::from(directory),
            Some(directory) => self.base_path.join(directory),
            None => std::env::temp_dir(),
        };
        let mut random = [0_u8; 8];
        getrandom::fill(&mut random).map_err(|error| std::io::Error::other(error.to_string()))?;
        let suffix: String = random.iter().map(|byte| format!("{byte:02x}")).collect();
        let directory = parent.join(format!("backup-{suffix}"));
        tokio::fs::create_dir_all(&directory).await?;

        Ok(directory)
    }

    /// Writes the archive to a temporary file in `directory` and returns its path.
    async fn make_archive(
        &self,
        directory: &Path,
        options: &RunOptions,
        result: &mut RunResult,
    ) -> laravel::Result<PathBuf> {
        let mut entries = Vec::new();
        if !options.only_files {
            for name in &self.databases {
                let dump = dump::dump(name, directory, self.config.dump_timeout).await?;
                entries.push(Entry {
                    path: dump.path,
                    name: dump.entry,
                });
                result.databases.push(name.clone());
            }
        }
        let dumps = entries.len();
        if !options.only_databases {
            let (base, paths, exclude) = (
                self.base_path.clone(),
                self.config.paths.clone(),
                self.config.exclude.clone(),
            );
            let temporary = directory.parent().map(Path::to_path_buf);
            let selected = laravel::task::spawn_blocking(move || files::collect(&base, &paths, &exclude)).await??;
            entries.extend(
                selected
                    .into_iter()
                    // Leave out what other runs left in the temporary directory.
                    .filter(|file| {
                        temporary.as_ref().is_none_or(|parent| {
                            !file
                                .path
                                .strip_prefix(parent)
                                .is_ok_and(|rest| rest.to_string_lossy().starts_with("backup-"))
                        })
                    })
                    .map(|file| Entry {
                        path: file.path,
                        name: file.entry,
                    }),
            );
        }
        if entries.is_empty() {
            return Err(BackupError::NothingToBackUp.into());
        }

        let zip = directory.join("backup.zip");
        let target = zip.clone();
        let added = laravel::task::spawn_blocking(move || archive::write(&target, &entries)).await??;
        result.files = added.saturating_sub(dumps);

        let archive = match self.key {
            Some(key) => {
                let (source, encrypted) = (zip.clone(), directory.join("backup.zip.enc"));
                let target = encrypted.clone();
                laravel::task::spawn_blocking(move || archive::encrypt(&source, &target, &key)).await??;
                encrypted
            }
            None => zip,
        };
        result.size = tokio::fs::metadata(&archive).await?.len();

        Ok(archive)
    }

    /// The backups on every disk. A disk that can't be read has its `error` set.
    pub async fn list(&self) -> Vec<DiskBackups> {
        let mut all = Vec::new();
        for disk in &self.config.disks {
            let listed = list::list_disk(disk, &self.name).await;
            let (backups, error) = match listed {
                Ok(backups) => (backups, None),
                Err(error) => (Vec::new(), Some(error)),
            };
            all.push(DiskBackups {
                disk: disk.clone(),
                backups,
                error,
            });
        }

        all
    }

    /// The backups on one disk, newest first.
    ///
    /// # Errors
    ///
    /// Fails when the disk can't be read.
    pub async fn list_disk(&self, disk: &str) -> laravel::Result<Vec<BackupFile>> {
        list::list_disk(disk, &self.name).await
    }

    /// Deletes the backups on every disk that the strategy doesn't keep, never the newest.
    /// Dispatches [`CleanupSucceeded`] or [`CleanupFailed`] for each disk.
    ///
    /// # Errors
    ///
    /// Fails when a disk couldn't be cleaned; every disk is still tried.
    pub async fn clean(&self) -> laravel::Result<Vec<CleanResult>> {
        let now = laravel::now().timestamp().as_second();
        let mut results = Vec::new();
        let mut failed = Vec::new();
        for disk in &self.config.disks {
            let result = self.clean_disk(disk, now).await;
            match &result.error {
                Some(error) => {
                    failed.push(disk.clone());
                    let event = CleanupFailed {
                        name: self.name.clone(),
                        disk: disk.clone(),
                        error: error.to_string(),
                    };
                    emit(&self.config, event).await;
                }
                None => {
                    let event = CleanupSucceeded {
                        name: self.name.clone(),
                        disk: disk.clone(),
                        deleted: result.deleted.iter().map(|backup| backup.path.clone()).collect(),
                        kept: result.kept.len(),
                        size: result.kept.iter().map(|backup| backup.size).sum(),
                    };
                    emit(&self.config, event).await;
                }
            }
            results.push(result);
        }
        if failed.is_empty() {
            Ok(results)
        } else {
            Err(BackupError::NotCleaned(failed).into())
        }
    }

    async fn clean_disk(&self, disk: &str, now: i64) -> CleanResult {
        let mut result = CleanResult {
            disk: disk.to_owned(),
            deleted: Vec::new(),
            kept: Vec::new(),
            error: None,
        };
        let backups = match self.list_disk(disk).await {
            Ok(backups) => backups,
            Err(error) => {
                result.error = Some(error);
                return result;
            }
        };
        let mut remove = self.strategy.delete(now, &backups);
        if let Some(newest) = backups.first() {
            // Whatever the strategy says, the newest backup stays.
            remove.retain(|backup| backup.path != newest.path);
        }
        let store = match storage::disk(disk) {
            Ok(store) => store,
            Err(error) => {
                result.error = Some(error);
                return result;
            }
        };
        for backup in remove {
            if let Err(error) = store.delete(&backup.path).await {
                result.error = Some(error);
                break;
            }
            result.deleted.push(backup);
        }
        result.kept = backups
            .into_iter()
            .filter(|backup| !result.deleted.iter().any(|deleted| deleted.path == backup.path))
            .collect();

        result
    }

    /// Checks the backups on every disk: a disk is unhealthy when it can't be read, has no
    /// backups, its newest backup is older than `BACKUP_MONITOR_MAX_AGE_DAYS`, or its backups
    /// use more than `BACKUP_MONITOR_MAX_STORAGE_MB`. Dispatches [`Unhealthy`] for each unhealthy
    /// disk.
    pub async fn monitor(&self) -> Vec<Health> {
        let now = laravel::now().timestamp().as_second();
        let max_age = date::days(i64::from(self.config.monitor_max_age_days));
        let mut all = Vec::new();
        for listed in self.list().await {
            let mut problems = Vec::new();
            match (&listed.error, listed.newest()) {
                (Some(error), _) => problems.push(format!("The backups can't be read: {error}.")),
                (None, None) => problems.push("There are no backups.".to_owned()),
                (None, Some(newest)) if now - newest.date > max_age => problems.push(format!(
                    "The newest backup was made {}, more than {} ago.",
                    date::format_human(newest.date),
                    days(self.config.monitor_max_age_days)
                )),
                _ => {}
            }
            let limit = self.config.monitor_max_storage_mb.saturating_mul(1024 * 1024);
            if limit > 0 && listed.size() > limit {
                problems.push(format!(
                    "The backups use {}, more than the limit of {}.",
                    file_size(listed.size()),
                    file_size(limit)
                ));
            }
            if !problems.is_empty() {
                let event = Unhealthy {
                    name: self.name.clone(),
                    disk: listed.disk.clone(),
                    problems: problems.clone(),
                };
                emit(&self.config, event).await;
            }
            all.push(Health {
                disk: listed.disk,
                backups: listed.backups,
                problems,
            });
        }

        all
    }
}

fn days(n: u32) -> String {
    if n == 1 {
        "1 day".to_owned()
    } else {
        format!("{n} days")
    }
}

/// Formats a byte count in the largest binary unit that keeps it at least 1, such as `1.5 KB`.
pub(crate) fn file_size(bytes: u64) -> String {
    let units = ["B", "KB", "MB", "GB", "TB", "PB"];
    #[allow(clippy::cast_precision_loss, reason = "a rounded size for people")]
    let mut value = bytes as f64;
    let mut unit = 0;
    while (value * 10.0).round() / 10.0 >= 1024.0 && unit < units.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let rounded = (value * 10.0).round() / 10.0;
    if rounded.fract() == 0.0 {
        format!("{rounded:.0} {}", units[unit])
    } else {
        format!("{rounded:.1} {}", units[unit])
    }
}

/// Copies the archive to `path` on `disk`, streaming it in 64 KiB chunks.
async fn upload(archive: &Path, disk: &str, path: &str) -> laravel::Result<()> {
    let file = tokio::fs::File::open(archive).await?;
    let stream = futures_util::stream::unfold(Some(file), |file| async move {
        let mut file = file?;
        let mut buffer = vec![0_u8; 64 * 1024];
        match file.read(&mut buffer).await {
            Ok(0) => None,
            Ok(read) => {
                buffer.truncate(read);
                Some((Ok(Bytes::from(buffer)), Some(file)))
            }
            Err(error) => Some((Err(error), None)),
        }
    });

    storage::disk(disk)?.write_stream(path, stream).await
}

async fn remove_directory(directory: &Path) {
    if let Err(error) = tokio::fs::remove_dir_all(directory).await {
        laravel::report(error);
    }
}
