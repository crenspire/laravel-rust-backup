# Backup

<!-- crenspire:header -->
![Laravel Rust 0.3](https://img.shields.io/badge/Laravel%20Rust-0.3-ff2d20) ![Rust 1.99+](https://img.shields.io/badge/rust-1.99%2B-dea584) [![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)

Also available for Laravel Go: [crenspire/laravel-go-backup](https://github.com/crenspire/laravel-go-backup).

<!-- crenspire:docs -->
**Documentation:** [crenspire.github.io/laravel-rust-backup](https://crenspire.github.io/laravel-rust-backup/)

Back up the databases and files of your [Laravel Rust](https://laravel.com/rust) application to one or more storage disks, in the spirit of `spatie/laravel-backup`. It's the Rust counterpart of the Go package `github.com/crenspire/laravel-go-backup`: same environment variables, commands, file names, and encryption format.

> [!NOTE]
> Laravel Rust is in beta (0.x). This crate targets `laravel-rust` 0.3 and may need changes when the framework releases breaking changes.

## Installation

```shell
cargo add crenspire-backup
```

Until the crate is published on crates.io, add it from GitHub instead:

```shell
cargo add crenspire-backup --git https://github.com/crenspire/laravel-rust-backup
```

Register the provider in `src/app.rs`:

```rust
use crenspire_backup::BackupServiceProvider;

Application::configure()
    .with_providers(|providers| {
        providers.add(BackupServiceProvider::new());
    })
```

The crate has no tables and no migrations.

## Configuration

| Variable | Default | Purpose |
| --- | --- | --- |
| `BACKUP_NAME` | `APP_NAME` | Directory the backups are stored in on each disk |
| `BACKUP_DISKS` | `local` | Disks each backup is copied to, separated by commas |
| `BACKUP_DATABASES` | `default` when there is a default connection | Connections to dump: `default` (the connection `DB_CONNECTION` names) or connection names |
| `BACKUP_PATHS` | none | Files, directories, or globs to back up, relative to the base path or absolute |
| `BACKUP_EXCLUDE` | none | Globs of files and directories to leave out |
| `BACKUP_TEMP_DIR` | the system's temporary directory | Where the archive and dumps are written before upload |
| `BACKUP_DUMP_TIMEOUT` | `3600` | Time limit of each database dump in seconds (`0` for none) |
| `BACKUP_ENCRYPTION_KEY` | none | Encrypts each backup with AES-256-GCM: 32 characters, or `base64:` and the base64 of 32 bytes |
| `BACKUP_KEEP_ALL_DAYS` | `7` | Keep every backup for this many days |
| `BACKUP_KEEP_DAILY_DAYS` | `16` | Then one backup a day for this many days |
| `BACKUP_KEEP_WEEKLY_WEEKS` | `8` | Then one a week |
| `BACKUP_KEEP_MONTHLY_MONTHS` | `4` | Then one a month |
| `BACKUP_MAX_STORAGE_MB` | `5000` | Then delete the oldest while the backups use more (`0` for no limit) |
| `BACKUP_MONITOR_MAX_AGE_DAYS` | `1` | `backup:monitor` fails when the newest backup is older |
| `BACKUP_MONITOR_MAX_STORAGE_MB` | `5000` | `backup:monitor` fails when the backups use more (`0` turns it off) |
| `BACKUP_NOTIFY_MAIL` | none | Addresses told about failures, separated by commas |
| `BACKUP_NOTIFY_SLACK_WEBHOOK` | none | Slack incoming webhook told about failures |
| `BACKUP_NOTIFY_SUCCESS` | `false` | Also notify about successful backups and cleanups |
| `BACKUP_SCHEDULE_RUN` / `BACKUP_RUN_AT` | `false` / `01:30` | Run `backup:run` daily (UTC) |
| `BACKUP_SCHEDULE_CLEAN` / `BACKUP_CLEAN_AT` | `false` / `01:00` | Run `backup:clean` daily (UTC) |
| `BACKUP_SCHEDULE_MONITOR` / `BACKUP_MONITOR_AT` | `false` / `03:00` | Run `backup:monitor` daily (UTC) |

The application refuses to boot when a setting can't work, such as a disk or connection that doesn't exist, or a key that isn't 32 bytes. Change settings in code with `config.section_mut::<BackupConfig>()` in `with_config`.

## Making backups

```shell
laravel backup:run
laravel backup:run --only-db
laravel backup:run --only-files --disk=s3
```

Each backup is a zip archive stored at `<BACKUP_NAME>/<timestamp>.zip` (for example `Shop/2026-12-15-01-30-00.zip`, in UTC) on every disk. The archive is written to a temporary file on the blocking pool and streamed to each disk. From code, inject `Backup` and call `backup.run(RunOptions::default()).await`.

Database dumps go in the archive's `db-dumps` directory:

- **PostgreSQL** is dumped with `pg_dump` and **MySQL/MariaDB** with `mysqldump`, through `laravel::process`, so they must be installed on the server. The password reaches them through `PGPASSWORD` and `MYSQL_PWD`, never their arguments, and `sslmode` becomes `PGSSLMODE`. The connection's write URL is used when it has one.
- **SQLite** is copied with `VACUUM INTO`, a consistent snapshot even while other connections write.

Connections must be configured by URL; typed options (`ConnectionConfig::sqlite(..)` and friends) aren't supported yet.

In `BACKUP_PATHS`, `*` matches within a directory and `**` any number of directories (`storage/app/**/*.pdf`). In `BACKUP_EXCLUDE`, a glob without a slash, such as `*.log`, matches a name at any depth; one with a slash matches the path relative to the base path, or the absolute path when it starts with `/`. Symbolic links are skipped.

### Encryption

Zip's own encryption isn't used. With `BACKUP_ENCRYPTION_KEY` set, the whole archive is encrypted with AES-256-GCM in 64 KiB chunks and stored as `<timestamp>.zip.enc`. Generate a key with `echo "base64:$(openssl rand -base64 32)"` and keep a copy outside your backups. Decrypt a backup with:

```shell
laravel backup:decrypt ~/Downloads/2026-12-15-01-30-00.zip.enc
laravel backup:decrypt --disk=s3 Shop/2026-12-15-01-30-00.zip.enc restore.zip
```

In code, use `crenspire_backup::decrypt` and `EncryptWriter`.

## Listing, cleaning, and monitoring

```shell
laravel backup:list
laravel backup:list --all
laravel backup:clean
laravel backup:monitor
```

`backup:clean` deletes, disk by disk, the backups that the retention settings don't keep, never the newest. Use your own rules with `BackupServiceProvider::new().strategy(MyStrategy)`, where `MyStrategy` implements `Strategy`. `backup:monitor` exits with status 1 when a disk can't be read, holds no backups, its newest backup is too old, or the backups use too much storage.

## Events and notifications

The crate dispatches `BackupSucceeded` and `CleanupSucceeded` for each disk, `BackupFailed` and `CleanupFailed` when something goes wrong, and `Unhealthy` for each unhealthy disk. Listen for them with `#[listener]` as for any event. With `BACKUP_NOTIFY_MAIL` or `BACKUP_NOTIFY_SLACK_WEBHOOK` set, failures (and successes with `BACKUP_NOTIFY_SUCCESS`) also send a `BackupNotification` to each `Recipient`.

## Testing

The tests use in-memory SQLite, fake disks, and a process fake standing in for `pg_dump` and `mysqldump`:

```shell
cargo test
```

## Roadmap

- `backup:restore`.
- Connections configured with typed options, and MySQL TLS options.
- Streaming zip straight into the encryptor instead of encrypting a finished archive.
- A yearly retention period.

## More packages

This package is one of crenspire's community packages for Laravel Rust. See them all at [github.com/crenspire](https://github.com/crenspire).

## License

MIT. See [LICENSE](LICENSE).
