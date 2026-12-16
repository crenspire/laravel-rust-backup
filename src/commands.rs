//! The `backup:*` console commands.

use std::path::{Path, PathBuf};

use laravel::console::{Console, command};
use laravel::container::Inject;
use laravel::storage;
use laravel::stream::StreamExt;
use tokio::io::AsyncWriteExt;

use crate::backup::{Backup, RunOptions, file_size};
use crate::encrypt::{self, ENCRYPTED_EXTENSION};
use crate::error::BackupError;

/// The name of the command that makes a backup.
pub const RUN_COMMAND: &str = "backup:run";
/// The name of the command that lists the backups.
pub const LIST_COMMAND: &str = "backup:list";
/// The name of the command that deletes old backups.
pub const CLEAN_COMMAND: &str = "backup:clean";
/// The name of the command that checks the backups.
pub const MONITOR_COMMAND: &str = "backup:monitor";
/// The name of the command that decrypts a backup.
pub const DECRYPT_COMMAND: &str = "backup:decrypt";

/// Back up the databases and files to the backup disks.
#[command("backup:run")]
pub async fn run_backup(
    /// Back up only the databases.
    #[arg(long)]
    only_db: bool,
    /// Back up only the files.
    #[arg(long)]
    only_files: bool,
    /// Store the backup on these disks, separated by commas, instead of BACKUP_DISKS.
    #[arg(long, value_name = "DISKS")]
    disk: Option<String>,
    backup: Inject<Backup>,
    console: &mut Console,
) -> laravel::Result<u8> {
    if only_db && only_files {
        console.error("Pass --only-db or --only-files, not both.");
        return Ok(2);
    }
    let disks = disk
        .unwrap_or_default()
        .split(',')
        .map(str::trim)
        .filter(|disk| !disk.is_empty())
        .map(str::to_owned)
        .collect();

    console.info("Starting the backup...");
    let result = backup
        .run(RunOptions {
            only_databases: only_db,
            only_files,
            disks,
        })
        .await?;
    for disk in &result.stored {
        console.success(format!(
            "Stored the backup on the {disk} disk at {} ({}).",
            result.path,
            file_size(result.size)
        ));
    }
    console.success(format!(
        "The backup holds {} database dumps and {} files, and took {} ms.",
        result.databases.len(),
        result.files,
        result.duration_ms
    ));

    Ok(0)
}

/// List the backups on each backup disk.
#[command("backup:list")]
pub async fn list_backups(
    /// List every backup instead of a summary of each disk.
    #[arg(long)]
    all: bool,
    backup: Inject<Backup>,
    console: &mut Console,
) {
    let now = laravel::now().timestamp().as_second();
    let listed = backup.list().await;
    if all {
        let mut rows = Vec::new();
        for disk in &listed {
            if let Some(error) = &disk.error {
                rows.push([
                    disk.disk.clone(),
                    format!("Unreachable: {error}"),
                    String::new(),
                    String::new(),
                ]);
            }
            for file in &disk.backups {
                rows.push([
                    disk.disk.clone(),
                    file.path.clone(),
                    age(now - file.date),
                    file_size(file.size),
                ]);
            }
        }
        console.table(["Disk", "Backup", "Age", "Size"], rows);

        return;
    }

    let rows: Vec<[String; 5]> = listed
        .iter()
        .map(|disk| match &disk.error {
            Some(_) => [
                disk.disk.clone(),
                "No".to_owned(),
                String::new(),
                String::new(),
                String::new(),
            ],
            None => [
                disk.disk.clone(),
                "Yes".to_owned(),
                disk.backups.len().to_string(),
                disk.newest()
                    .map_or_else(|| "None".to_owned(), |newest| age(now - newest.date)),
                file_size(disk.size()),
            ],
        })
        .collect();
    console.table(["Disk", "Reachable", "Backups", "Newest", "Used storage"], rows);
}

/// Describes an age in seconds, such as `11 hours ago`.
fn age(seconds: i64) -> String {
    let (count, unit) = match seconds.max(0) {
        s if s < 60 => return "just now".to_owned(),
        s if s < 3600 => (s / 60, "minute"),
        s if s < 86_400 => (s / 3600, "hour"),
        s => (s / 86_400, "day"),
    };

    format!("{count} {unit}{} ago", if count == 1 { "" } else { "s" })
}

/// Delete the old backups that the retention settings don't keep.
#[command("backup:clean")]
pub async fn clean_backups(backup: Inject<Backup>, console: &mut Console) -> laravel::Result<()> {
    let results = backup.clean().await?;
    for result in results {
        for deleted in &result.deleted {
            console.verbose(format!("Deleted {} from the {} disk.", deleted.path, result.disk));
        }
        console.success(format!(
            "Deleted {} backups from the {} disk; {} are left.",
            result.deleted.len(),
            result.disk,
            result.kept.len()
        ));
    }

    Ok(())
}

/// Check that the backups are recent and don't use too much storage.
#[command("backup:monitor")]
pub async fn monitor_backups(backup: Inject<Backup>, console: &mut Console) -> u8 {
    let mut unhealthy = false;
    for health in backup.monitor().await {
        if health.healthy() {
            console.success(format!("The backups on the {} disk are healthy.", health.disk));
        } else {
            unhealthy = true;
            console.error(format!(
                "The backups on the {} disk are unhealthy:\n{}",
                health.disk,
                health.problems.join("\n")
            ));
        }
    }

    u8::from(unhealthy)
}

/// Decrypt an encrypted backup into a zip file.
#[command("backup:decrypt")]
pub async fn decrypt_backup(
    /// The encrypted backup: a file, or a path on --disk.
    source: String,
    /// Where to write the zip file (the source's name without .enc unless given).
    destination: Option<PathBuf>,
    /// Read the backup from this disk instead of a local file.
    #[arg(long)]
    disk: Option<String>,
    /// Replace the destination file when it exists.
    #[arg(long)]
    force: bool,
    backup: Inject<Backup>,
    console: &mut Console,
) -> laravel::Result<u8> {
    let key = *backup.key().ok_or(BackupError::NoKey)?;
    let file_name = source.rsplit(['/', '\\']).next().unwrap_or(&source).to_owned();
    let destination = match destination {
        Some(destination) => destination,
        None => match file_name.strip_suffix(ENCRYPTED_EXTENSION) {
            Some(stem) => PathBuf::from(stem),
            None => {
                console.error(format!(
                    "{source} doesn't end in {ENCRYPTED_EXTENSION}: pass where to write the zip file."
                ));
                return Ok(2);
            }
        },
    };
    if tokio::fs::try_exists(&destination).await? && !force {
        console.error(format!("{} exists: pass --force to replace it.", destination.display()));
        return Ok(1);
    }

    let directory = destination
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let partial = directory.join(format!(".{file_name}.partial"));
    let downloaded = directory.join(format!(".{file_name}.download"));
    let input = match &disk {
        Some(disk) => {
            let mut file = storage::disk(disk)?.read_stream(&source).await?;
            let mut out = tokio::fs::File::create(&downloaded).await?;
            while let Some(chunk) = file.stream.next().await {
                out.write_all(&chunk?).await?;
            }
            out.flush().await?;
            downloaded.clone()
        }
        None => PathBuf::from(&source),
    };

    let target = partial.clone();
    let decrypted = laravel::task::spawn_blocking(move || -> Result<(), encrypt::DecryptError> {
        let reader = std::fs::File::open(&input)?;
        let writer = std::io::BufWriter::new(std::fs::File::create(&target)?);
        encrypt::decrypt(reader, writer, &key)
    })
    .await?;
    if disk.is_some() {
        let _ = tokio::fs::remove_file(&downloaded).await;
    }
    if let Err(error) = decrypted {
        let _ = tokio::fs::remove_file(&partial).await;
        return Err(error.into());
    }
    tokio::fs::rename(&partial, &destination).await?;
    console.success(format!("Decrypted {source} into {}.", destination.display()));

    Ok(0)
}
