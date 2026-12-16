#![allow(dead_code)]

use std::io::{Cursor, Read};

use crenspire_backup::BackupServiceProvider;
use laravel::Application;
use laravel::config::database::ConnectionConfig;
use laravel::config::filesystems::LocalDisk;
use laravel::foundation::ApplicationBuilder;
use laravel::time::Timestamp;

/// A valid `BACKUP_ENCRYPTION_KEY`: base64 of 32 bytes.
pub const KEY: &str = "base64:MDEyMzQ1Njc4OWFiY2RlZjAxMjM0NTY3ODlhYmNkZWY=";

/// 2026-12-15 12:00:00 UTC, when the tests start.
pub const NOW: i64 = 1_797_336_000;

/// The test application with the package's provider.
pub fn configure() -> ApplicationBuilder {
    base().with_providers(|providers| {
        providers.add(BackupServiceProvider::new());
    })
}

/// The test application without the package's provider: an in-memory SQLite default
/// connection, the `backups` and `offsite` disks, and PostgreSQL and MySQL connections that the
/// process fake stands in for.
pub fn base() -> ApplicationBuilder {
    Application::configure()
        .for_testing(env!("CARGO_MANIFEST_DIR"))
        .with_envs([
            ("APP_NAME", "Shop"),
            ("DB_CONNECTION", "sqlite"),
            ("DATABASE_URL", "sqlite::memory:"),
            ("DB_MAX_CONNECTIONS", "1"),
            ("BACKUP_NAME", "shop"),
            ("BACKUP_DISKS", "backups,offsite"),
            ("BACKUP_DATABASES", "default"),
        ])
        .with_config(|config, _| {
            config
                .filesystems
                .disks
                .insert("backups".into(), LocalDisk::new("storage/app/backups").into());
            config
                .filesystems
                .disks
                .insert("offsite".into(), LocalDisk::new("storage/app/offsite").into());
            config.database.add_connection(
                "pg",
                ConnectionConfig::new("postgres://backup:s3cret@db.internal:5433/shop?sslmode=require"),
            );
            config.database.add_connection(
                "mysql",
                ConnectionConfig::new("mysql://root:my%40pass@mysql.internal:3307/legacy"),
            );
        })
}

pub fn create() -> Application {
    configure().create()
}

/// The test application with more environment variables.
pub fn create_with(vars: &[(&str, &str)]) -> Application {
    configure()
        .with_envs(
            vars.iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned())),
        )
        .create()
}

/// Moves the application's clock to `seconds` past the Unix epoch.
pub fn travel(app: &Application, seconds: i64) {
    app.travel_to(Timestamp::from_second(seconds).expect("a valid time"));
}

/// The name of each file in a zip archive, with its contents.
pub fn entries(archive: &[u8]) -> Vec<(String, Vec<u8>)> {
    let mut zip = zip::ZipArchive::new(Cursor::new(archive.to_vec())).expect("a zip archive");
    let mut entries = Vec::new();
    for index in 0..zip.len() {
        let mut file = zip.by_index(index).expect("an entry");
        let mut contents = Vec::new();
        file.read_to_end(&mut contents).expect("the entry's contents");
        entries.push((file.name().to_owned(), contents));
    }
    entries.sort();

    entries
}

/// Stores small fake backups on a disk.
pub async fn put(disk: &str, paths: &[&str]) {
    let disk = laravel::storage::disk(disk).expect("the disk");
    for path in paths {
        disk.put(path, "zip").await.expect("stored");
    }
}
