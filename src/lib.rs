//! Back up a Laravel Rust application's databases and files to one or more storage disks, in the
//! spirit of spatie/laravel-backup.
//!
//! Each backup is a zip archive holding a dump of every configured database and the configured
//! files, stored at `<BACKUP_NAME>/<timestamp>.zip` (or `.zip.enc` when encrypted) on every
//! configured disk. Register the provider in `src/app.rs`:
//!
//! ```no_run
//! use crenspire_backup::BackupServiceProvider;
//! use laravel::Application;
//!
//! Application::configure().with_providers(|providers| {
//!     providers.add(BackupServiceProvider::new());
//! });
//! ```
//!
//! Then run `backup:run`, `backup:list`, `backup:clean`, `backup:monitor`, and `backup:decrypt`,
//! or schedule them with `BACKUP_SCHEDULE_RUN`, `BACKUP_SCHEDULE_CLEAN`, and
//! `BACKUP_SCHEDULE_MONITOR`. Code reaches the same work through the [`Backup`] service.
//!
//! This crate targets Laravel Rust 0.3, which is in beta, and may break with framework releases.
#![deny(missing_docs)]

mod archive;
mod backup;
mod commands;
mod config;
mod date;
mod dump;
mod encrypt;
mod error;
mod events;
mod files;
mod glob;
mod list;
mod notify;
mod retention;

use std::sync::Arc;

use laravel::config::{Config, Env};
use laravel::container::{Container, Registrar};
use laravel::foundation::ServiceProvider;

pub use crate::backup::{Backup, CleanResult, Health, RunOptions, RunResult};
pub use crate::commands::{CLEAN_COMMAND, DECRYPT_COMMAND, LIST_COMMAND, MONITOR_COMMAND, RUN_COMMAND};
pub use crate::config::{BackupConfig, DEFAULT_CONNECTION};
pub use crate::encrypt::{
    CHUNK_SIZE, DecryptError, ENCRYPTED_EXTENSION, EncryptWriter, InvalidKey, Key, decrypt, parse_key,
};
pub use crate::error::BackupError;
pub use crate::events::{BackupFailed, BackupSucceeded, CleanupFailed, CleanupSucceeded, Unhealthy};
pub use crate::glob::InvalidGlob;
pub use crate::list::{BackupFile, DiskBackups};
pub use crate::notify::{BackupNotification, Recipient};
pub use crate::retention::{Retention, Strategy};

/// The package's service provider. Register it in `src/app.rs` with
/// `providers.add(BackupServiceProvider::new())`.
#[derive(Clone, Default)]
pub struct BackupServiceProvider {
    strategy: Option<Arc<dyn Strategy>>,
}

impl std::fmt::Debug for BackupServiceProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BackupServiceProvider")
            .field("custom_strategy", &self.strategy.is_some())
            .finish()
    }
}

impl BackupServiceProvider {
    /// The provider, with the default retention strategy.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Decide which old backups `backup:clean` deletes with a strategy of your own, instead of
    /// the `BACKUP_KEEP_*` settings.
    #[must_use]
    pub fn strategy(mut self, strategy: impl Strategy) -> Self {
        self.strategy = Some(Arc::new(strategy));
        self
    }
}

impl ServiceProvider for BackupServiceProvider {
    fn config(&self, config: &mut Config, env: &Env) {
        config.discover(env!("CARGO_CRATE_NAME"), env);
    }

    fn register(&self, app: &mut Registrar) {
        let strategy = self.strategy.clone();
        app.singleton(move |app: Container| {
            let strategy = strategy.clone();
            async move { Backup::new(app.config(), strategy) }
        });
        app.discover(env!("CARGO_CRATE_NAME"));

        let config = app.config().section::<BackupConfig>().clone();
        if config.schedule_clean {
            app.schedule()
                .command(CLEAN_COMMAND)
                .daily_at(&config.clean_at)
                .without_overlapping();
        }
        if config.schedule_run {
            app.schedule()
                .command(RUN_COMMAND)
                .daily_at(&config.run_at)
                .without_overlapping();
        }
        if config.schedule_monitor {
            app.schedule().command(MONITOR_COMMAND).daily_at(&config.monitor_at);
        }
    }

    async fn boot(&self, app: &Container) -> laravel::Result<()> {
        let config = app.config();
        let problems = config.section::<BackupConfig>().problems(config);
        if problems.is_empty() {
            return Ok(());
        }

        Err(laravel::abort_with(500, problems.join("\n")))
    }
}
