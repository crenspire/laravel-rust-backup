//! Which old backups `backup:clean` deletes.

use std::collections::HashSet;

use crate::date;
use crate::list::BackupFile;

/// Decides which backups on one disk `backup:clean` deletes. Give the provider your own with
/// [`BackupServiceProvider::strategy`](crate::BackupServiceProvider::strategy).
pub trait Strategy: Send + Sync + 'static {
    /// The backups to delete from `backups`, one disk's backups newest first, at `now` (Unix
    /// seconds). `backup:clean` never deletes the newest backup, whatever this returns.
    fn delete(&self, now: i64, backups: &[BackupFile]) -> Vec<BackupFile>;
}

/// The default [`Strategy`], which thins out older backups as spatie/laravel-backup does.
///
/// It keeps every backup from the last `keep_all_days` days, then the newest backup of each day
/// for `keep_daily_days` days, of each ISO week for `keep_weekly_weeks` weeks, and of each month
/// for `keep_monthly_months` months, and deletes every older backup. Then, while the backups
/// left use more than `max_storage_mb` megabytes, it deletes the oldest. It never deletes the
/// newest backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Retention {
    /// `BACKUP_KEEP_ALL_DAYS`, 7 unless set.
    pub keep_all_days: u32,
    /// `BACKUP_KEEP_DAILY_DAYS`, 16 unless set.
    pub keep_daily_days: u32,
    /// `BACKUP_KEEP_WEEKLY_WEEKS`, 8 unless set.
    pub keep_weekly_weeks: u32,
    /// `BACKUP_KEEP_MONTHLY_MONTHS`, 4 unless set.
    pub keep_monthly_months: u32,
    /// `BACKUP_MAX_STORAGE_MB`, 5000 unless set. Zero turns the limit off.
    pub max_storage_mb: u64,
}

impl Strategy for Retention {
    fn delete(&self, now: i64, backups: &[BackupFile]) -> Vec<BackupFile> {
        if backups.len() <= 1 {
            return Vec::new();
        }
        let mut sorted = backups.to_vec();
        sorted.sort_by(|a, b| b.date.cmp(&a.date));

        let all_end = now - date::days(i64::from(self.keep_all_days));
        let daily_end = all_end - date::days(i64::from(self.keep_daily_days));
        let weekly_end = daily_end - date::days(7 * i64::from(self.keep_weekly_weeks));
        let monthly_end = date::add_months(weekly_end, -i64::from(self.keep_monthly_months));

        let mut kept = vec![sorted[0].clone()];
        let mut deleted = Vec::new();
        let mut periods = HashSet::new();
        for backup in sorted.into_iter().skip(1) {
            let at = backup.date;
            let period = if at > all_end {
                kept.push(backup);
                continue;
            } else if at > daily_end {
                format!("day {}", date::day_key(at))
            } else if at > weekly_end {
                format!("week {}", date::week_key(at))
            } else if at > monthly_end {
                format!("month {}", date::month_key(at))
            } else {
                deleted.push(backup);
                continue;
            };
            if periods.insert(period) {
                kept.push(backup);
            } else {
                deleted.push(backup);
            }
        }

        if self.max_storage_mb > 0 {
            let limit = self.max_storage_mb.saturating_mul(1024 * 1024);
            let mut total: u64 = kept.iter().map(|backup| backup.size).sum();
            while total > limit && kept.len() > 1 {
                if let Some(oldest) = kept.pop() {
                    total -= oldest.size;
                    deleted.push(oldest);
                }
            }
        }
        deleted.sort_by(|a, b| a.date.cmp(&b.date).then_with(|| a.path.cmp(&b.path)));

        deleted
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(name: &str, size: u64) -> BackupFile {
        BackupFile {
            disk: "backups".to_owned(),
            path: format!("shop/{name}.zip"),
            date: date::parse_name(name).unwrap_or_default(),
            size,
            encrypted: false,
        }
    }

    #[test]
    fn thins_out_older_backups() {
        let now = date::parse_name("2026-12-15-12-00-00").unwrap_or_default();
        let retention = Retention {
            keep_all_days: 1,
            keep_daily_days: 2,
            keep_weekly_weeks: 1,
            keep_monthly_months: 1,
            max_storage_mb: 0,
        };
        let backups: Vec<_> = [
            "2026-12-15-01-00-00",
            "2026-12-14-13-00-00",
            "2026-12-14-01-00-00",
            "2026-12-13-20-00-00",
            "2026-12-13-02-00-00",
            "2026-12-09-01-00-00",
            "2026-12-08-01-00-00",
            "2026-11-20-01-00-00",
            "2026-11-10-01-00-00",
            "2026-10-01-01-00-00",
        ]
        .iter()
        .map(|name| file(name, 1))
        .collect();

        let deleted: Vec<_> = retention.delete(now, &backups).into_iter().map(|b| b.path).collect();

        assert_eq!(
            deleted,
            [
                "shop/2026-10-01-01-00-00.zip",
                "shop/2026-11-10-01-00-00.zip",
                "shop/2026-12-08-01-00-00.zip",
                "shop/2026-12-13-02-00-00.zip",
            ]
        );
    }

    #[test]
    fn deletes_the_oldest_over_the_storage_limit() {
        let now = date::parse_name("2026-12-15-12-00-00").unwrap_or_default();
        let retention = Retention {
            keep_all_days: 30,
            keep_daily_days: 0,
            keep_weekly_weeks: 0,
            keep_monthly_months: 0,
            max_storage_mb: 1,
        };
        let backups = [
            file("2026-12-15-11-00-00", 600 << 10),
            file("2026-12-15-10-00-00", 600 << 10),
            file("2026-12-15-09-00-00", 600 << 10),
        ];

        let deleted: Vec<_> = retention.delete(now, &backups).into_iter().map(|b| b.path).collect();

        assert_eq!(
            deleted,
            ["shop/2026-12-15-09-00-00.zip", "shop/2026-12-15-10-00-00.zip"]
        );
        assert!(retention.delete(now, &backups[..1]).is_empty());
    }
}
