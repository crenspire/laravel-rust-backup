//! The package's settings.

use std::time::Duration;

use laravel::config::{Config, Section};

use crate::encrypt::{self, Key};
use crate::retention::Retention;

/// Names the application's default database connection in `BACKUP_DATABASES`.
pub const DEFAULT_CONNECTION: &str = "default";

/// The package's settings, read from the environment. Change them in `with_config` with
/// `config.section_mut::<BackupConfig>()`.
#[derive(Debug, Clone, Section)]
pub struct BackupConfig {
    /// The directory the backups are stored in on each disk. `APP_NAME` unless set.
    #[env("BACKUP_NAME")]
    pub name: Option<String>,
    /// The storage disks that each backup is copied to.
    #[env("BACKUP_DISKS", separator = ",", default = vec!["local".to_owned()])]
    pub disks: Vec<String>,
    /// The connections to dump: `default` for the default connection, or connection names.
    /// Unless set, `default` when the application has a default connection.
    #[env("BACKUP_DATABASES", separator = ",")]
    pub databases: Option<Vec<String>>,
    /// Files, directories, and globs to back up, relative to the base path or absolute.
    #[env("BACKUP_PATHS", separator = ",")]
    pub paths: Vec<String>,
    /// Globs of files and directories to leave out.
    #[env("BACKUP_EXCLUDE", separator = ",")]
    pub exclude: Vec<String>,
    /// Where the archive and dumps are written before they are uploaded, absolute or relative
    /// to the base path. The system's temporary directory unless set.
    #[env("BACKUP_TEMP_DIR")]
    pub temp_dir: Option<String>,
    /// The time limit of each database dump. Zero removes the limit.
    #[env("BACKUP_DUMP_TIMEOUT", seconds, default = 3600)]
    pub dump_timeout: Duration,
    /// Encrypts each backup with AES-256-GCM: 32 characters, or `base64:` and the base64 of 32
    /// bytes.
    #[env("BACKUP_ENCRYPTION_KEY")]
    pub encryption_key: Option<String>,

    /// Keep every backup for this many days.
    #[env("BACKUP_KEEP_ALL_DAYS", default = 7)]
    pub keep_all_days: u32,
    /// Then the newest backup of each day for this many days.
    #[env("BACKUP_KEEP_DAILY_DAYS", default = 16)]
    pub keep_daily_days: u32,
    /// Then the newest backup of each week for this many weeks.
    #[env("BACKUP_KEEP_WEEKLY_WEEKS", default = 8)]
    pub keep_weekly_weeks: u32,
    /// Then the newest backup of each month for this many months.
    #[env("BACKUP_KEEP_MONTHLY_MONTHS", default = 4)]
    pub keep_monthly_months: u32,
    /// Then delete the oldest backups while they use more megabytes. Zero turns it off.
    #[env("BACKUP_MAX_STORAGE_MB", default = 5000)]
    pub max_storage_mb: u64,

    /// `backup:monitor` fails when the newest backup is older than this many days.
    #[env("BACKUP_MONITOR_MAX_AGE_DAYS", default = 1)]
    pub monitor_max_age_days: u32,
    /// `backup:monitor` fails when the backups use more megabytes. Zero turns it off.
    #[env("BACKUP_MONITOR_MAX_STORAGE_MB", default = 5000)]
    pub monitor_max_storage_mb: u64,

    /// Addresses told about failed backups, failed cleanups, and unhealthy disks.
    #[env("BACKUP_NOTIFY_MAIL", separator = ",")]
    pub notify_mail: Vec<String>,
    /// A Slack incoming webhook told about the same events.
    #[env("BACKUP_NOTIFY_SLACK_WEBHOOK")]
    pub notify_slack_webhook: Option<String>,
    /// Also notify about successful backups and cleanups.
    #[env("BACKUP_NOTIFY_SUCCESS", default = false)]
    pub notify_success: bool,

    /// Run `backup:run` daily at `run_at` (UTC).
    #[env("BACKUP_SCHEDULE_RUN", default = false)]
    pub schedule_run: bool,
    /// The time of the scheduled `backup:run`.
    #[env("BACKUP_RUN_AT", default = "01:30")]
    pub run_at: String,
    /// Run `backup:clean` daily at `clean_at` (UTC).
    #[env("BACKUP_SCHEDULE_CLEAN", default = false)]
    pub schedule_clean: bool,
    /// The time of the scheduled `backup:clean`.
    #[env("BACKUP_CLEAN_AT", default = "01:00")]
    pub clean_at: String,
    /// Run `backup:monitor` daily at `monitor_at` (UTC).
    #[env("BACKUP_SCHEDULE_MONITOR", default = false)]
    pub schedule_monitor: bool,
    /// The time of the scheduled `backup:monitor`.
    #[env("BACKUP_MONITOR_AT", default = "03:00")]
    pub monitor_at: String,
}

impl BackupConfig {
    /// The backup name: `BACKUP_NAME`, or the application's name.
    #[must_use]
    pub fn backup_name(&self, config: &Config) -> String {
        self.name.clone().unwrap_or_else(|| config.app.name.clone())
    }

    /// The connections to dump.
    #[must_use]
    pub fn database_names(&self, config: &Config) -> Vec<String> {
        match &self.databases {
            Some(databases) => databases.clone(),
            None if config.database.connections.contains_key(&config.database.default) => {
                vec![DEFAULT_CONNECTION.to_owned()]
            }
            None => Vec::new(),
        }
    }

    /// The retention settings.
    #[must_use]
    pub const fn retention(&self) -> Retention {
        Retention {
            keep_all_days: self.keep_all_days,
            keep_daily_days: self.keep_daily_days,
            keep_weekly_weeks: self.keep_weekly_weeks,
            keep_monthly_months: self.keep_monthly_months,
            max_storage_mb: self.max_storage_mb,
        }
    }

    /// The decoded encryption key, if one is set.
    ///
    /// # Errors
    ///
    /// Fails when the key isn't 32 bytes.
    pub fn key(&self) -> Result<Option<Key>, encrypt::InvalidKey> {
        self.encryption_key.as_deref().map(encrypt::parse_key).transpose()
    }

    /// Describes every setting that can't work, one sentence each.
    #[must_use]
    pub fn problems(&self, config: &Config) -> Vec<String> {
        let mut problems = Vec::new();
        let name = self.backup_name(config);
        if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\']) {
            problems.push(format!(
                "backup: the backup name `{name}` can't be a directory name: set BACKUP_NAME to a name without slashes"
            ));
        }
        if self.disks.is_empty() {
            problems.push("backup: there are no disks to store backups on: set BACKUP_DISKS".to_owned());
        }
        for disk in &self.disks {
            if !config.filesystems.disks.contains_key(disk) {
                problems.push(format!(
                    "backup: BACKUP_DISKS names the disk `{disk}`, which isn't in config.filesystems.disks"
                ));
            }
        }
        let databases = self.database_names(config);
        for database in &databases {
            let connection = if database == DEFAULT_CONNECTION {
                &config.database.default
            } else {
                database
            };
            if !config.database.connections.contains_key(connection) {
                problems.push(format!(
                    "backup: BACKUP_DATABASES names the connection `{database}`, which isn't in config.database.connections"
                ));
            }
        }
        if databases.is_empty() && self.paths.is_empty() {
            problems.push("backup: there is nothing to back up: set BACKUP_DATABASES or BACKUP_PATHS".to_owned());
        }
        for pattern in self.paths.iter().chain(&self.exclude) {
            if let Err(error) = crate::glob::check(pattern) {
                problems.push(format!("backup: the path `{pattern}` isn't a valid glob: {error}"));
            }
        }
        if let Err(error) = self.key() {
            problems.push(format!("backup: BACKUP_ENCRYPTION_KEY {error}"));
        }
        if self.monitor_max_age_days == 0 {
            problems.push(
                "backup: the newest backup must be allowed to be at least a day old: set BACKUP_MONITOR_MAX_AGE_DAYS to 1 or more"
                    .to_owned(),
            );
        }
        for (variable, at) in [
            ("BACKUP_RUN_AT", &self.run_at),
            ("BACKUP_CLEAN_AT", &self.clean_at),
            ("BACKUP_MONITOR_AT", &self.monitor_at),
        ] {
            if !is_time_of_day(at) {
                problems.push(format!(
                    "backup: {variable} is `{at}`, which isn't a time of day such as 01:30"
                ));
            }
        }

        problems
    }
}

/// Whether `value` is a 24-hour time such as `01:30`.
fn is_time_of_day(value: &str) -> bool {
    let Some((hour, minute)) = value.split_once(':') else {
        return false;
    };
    let digits = |part: &str, max: u32| {
        (1..=2).contains(&part.len())
            && part.bytes().all(|byte| byte.is_ascii_digit())
            && part.parse::<u32>().is_ok_and(|n| n <= max)
    };

    digits(hour, 23) && minute.len() == 2 && digits(minute, 59)
}
