mod common;

use std::ffi::OsStr;

use crenspire_backup::{
    Backup, BackupConfig, BackupFailed, BackupNotification, BackupServiceProvider, BackupSucceeded, CleanupFailed,
    CleanupSucceeded, Unhealthy, decrypt, parse_key,
};
use laravel::process::{self, Invocation};
use laravel::testing::prelude::*;
use laravel::{event, notification, storage};

#[laravel::test]
async fn run_stores_databases_and_files_on_every_disk() {
    let files = tempfile::tempdir().expect("a directory");
    for (name, contents) in [
        ("invoices/1.pdf", "invoice 1"),
        ("invoices/notes.txt", "notes"),
        ("logs/laravel.log", "log"),
        ("avatars/taylor.png", "png"),
        ("avatars/.gitignore", "*"),
    ] {
        let path = files.path().join(name);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a directory");
        std::fs::write(path, contents).expect("a file");
    }
    let root = files.path().to_string_lossy().into_owned();
    let paths = format!("{root}/invoices,{root}/avatars,{root}/logs");
    let app = common::create_with(&[
        ("BACKUP_DATABASES", "default,pg,mysql"),
        ("BACKUP_PATHS", &paths),
        ("BACKUP_EXCLUDE", "*.log,.gitignore"),
    ]);

    app.scope(async || {
        common::travel(&app, common::NOW);
        let backups = storage::fake("backups").expect("a fake disk");
        let offsite = storage::fake("offsite").expect("a fake disk");
        let processes = process::fake()
            .with("pg_dump *", process::result().output("-- PostgreSQL dump\n"))
            .with("mysqldump *", "-- MySQL dump\n")
            .prevent_stray_processes();
        let events = event::fake();
        laravel::db::query!("CREATE TABLE notes (id INTEGER PRIMARY KEY, body TEXT)")
            .statement()
            .await
            .expect("a table");
        let body = "Remember the milk";
        laravel::db::query!("INSERT INTO notes (body) VALUES ({body})")
            .insert()
            .await
            .expect("a row");

        app.command("backup:run")
            .await
            .assert_successful()
            .assert_error_output_contains("Stored the backup on the backups disk at shop/2026-12-15-12-00-00.zip");

        let path = "shop/2026-12-15-12-00-00.zip";
        offsite.assert_exists(path).await;
        let archive = backups.get(path).await.expect("the backup");
        let entries = common::entries(&archive);
        let names: Vec<&str> = entries.iter().map(|(name, _)| name.as_str()).collect();
        let relative = root.trim_start_matches('/');
        assert_eq!(
            names,
            [
                "db-dumps/default.sqlite".to_owned(),
                "db-dumps/mysql.sql".to_owned(),
                "db-dumps/pg.sql".to_owned(),
                format!("{relative}/avatars/taylor.png"),
                format!("{relative}/invoices/1.pdf"),
                format!("{relative}/invoices/notes.txt"),
            ]
        );
        let contents = |name: &str| entries.iter().find(|(entry, _)| entry == name).map(|(_, c)| c.clone());
        assert_eq!(
            contents("db-dumps/pg.sql").as_deref(),
            Some(&b"-- PostgreSQL dump\n"[..])
        );
        let sqlite = contents("db-dumps/default.sqlite").expect("the SQLite copy");
        assert!(sqlite.starts_with(b"SQLite format 3\0"));
        assert!(sqlite.windows(body.len()).any(|window| window == body.as_bytes()));

        // Passwords go through the environment, never the arguments.
        processes
            .assert_ran("pg_dump '--dbname=shop' '--host=db.internal' '--port=5433' '--username=backup' --no-password")
            .assert_ran_where(|process: &Invocation| {
                process.program() == "pg_dump"
                    && process.env("PGPASSWORD") == Some(OsStr::new("s3cret"))
                    && process.env("PGSSLMODE") == Some(OsStr::new("require"))
            })
            .assert_ran_where(|process: &Invocation| {
                process.program() == "mysqldump"
                    && process.env("MYSQL_PWD") == Some(OsStr::new("my@pass"))
                    && !process.command().contains("my@pass")
                    && process.arguments().last().is_some_and(|database| database == "legacy")
            });

        events
            .assert_dispatched_times::<BackupSucceeded>(2)
            .assert_dispatched_where::<BackupSucceeded>(|event| event.disk == "offsite" && event.size > 0)
            .assert_not_dispatched::<BackupFailed>();
    })
    .await;
}

#[laravel::test]
async fn a_failed_dump_fails_the_backup() {
    let app = common::create_with(&[("BACKUP_DATABASES", "pg")]);

    app.scope(async || {
        let backups = storage::fake("backups").expect("a fake disk");
        let _offsite = storage::fake("offsite").expect("a fake disk");
        let _processes = process::fake().with(
            "pg_dump *",
            process::result()
                .error_output("pg_dump: error: connection refused\n")
                .exit_code(1),
        );
        let events = event::fake();

        app.command("backup:run")
            .await
            .assert_failed()
            .assert_error_output_contains("connection refused");

        events
            .assert_dispatched_where::<BackupFailed>(|event| event.disk.is_none() && event.error.contains("pg_dump"))
            .assert_not_dispatched::<BackupSucceeded>();
        let backup = laravel::resolve::<Backup>().await.expect("the service");
        assert!(backup.list_disk("backups").await.expect("listed").is_empty());
        drop(backups);
    })
    .await;
}

#[laravel::test]
async fn encrypted_backups_decrypt() {
    let app = common::create_with(&[("BACKUP_ENCRYPTION_KEY", common::KEY)]);

    app.scope(async || {
        common::travel(&app, common::NOW);
        let backups = storage::fake("backups").expect("a fake disk");
        let _offsite = storage::fake("offsite").expect("a fake disk");

        app.command("backup:run --only-db").await.assert_successful();

        let backup = laravel::resolve::<Backup>().await.expect("the service");
        let stored = backup.list_disk("backups").await.expect("listed");
        assert_eq!(stored[0].path, "shop/2026-12-15-12-00-00.zip.enc");
        assert!(stored[0].encrypted);
        let sealed = backups.get(&stored[0].path).await.expect("the backup");
        assert!(!sealed.starts_with(b"PK"));

        let key = parse_key(common::KEY).expect("a key");
        let mut opened = Vec::new();
        decrypt(&sealed[..], &mut opened, &key).expect("decrypted");
        assert!(
            common::entries(&opened)
                .iter()
                .any(|(name, _)| name == "db-dumps/default.sqlite")
        );
        let wrong = parse_key("base64:ZmVkY2JhOTg3NjU0MzIxMGZlZGNiYTk4NzY1NDMyMTA=").expect("a key");
        assert!(decrypt(&sealed[..], Vec::new(), &wrong).is_err());

        let out = tempfile::tempdir().expect("a directory");
        let destination = out.path().join("restore.zip");
        let line = format!(
            "backup:decrypt --disk=backups {} {}",
            stored[0].path,
            destination.display()
        );
        app.command(&line).await.assert_successful();
        let restored = std::fs::read(&destination).expect("the zip file");
        assert!(
            common::entries(&restored)
                .iter()
                .any(|(name, _)| name == "db-dumps/default.sqlite")
        );
        app.command(&line)
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("--force");
    })
    .await;
}

#[laravel::test]
async fn clean_deletes_what_the_retention_does_not_keep() {
    let app = common::create_with(&[
        ("BACKUP_KEEP_ALL_DAYS", "1"),
        ("BACKUP_KEEP_DAILY_DAYS", "2"),
        ("BACKUP_KEEP_WEEKLY_WEEKS", "1"),
        ("BACKUP_KEEP_MONTHLY_MONTHS", "1"),
    ]);

    app.scope(async || {
        common::travel(&app, common::NOW);
        let backups = storage::fake("backups").expect("a fake disk");
        let _offsite = storage::fake("offsite").expect("a fake disk");
        let kept = [
            "shop/2026-12-15-01-00-00.zip",
            "shop/2026-12-14-13-00-00.zip",
            "shop/2026-12-14-01-00-00.zip",
            "shop/2026-12-13-20-00-00.zip",
            "shop/2026-12-09-01-00-00.zip",
            "shop/2026-11-20-01-00-00.zip",
        ];
        let deleted = [
            "shop/2026-12-13-02-00-00.zip",
            "shop/2026-12-08-01-00-00.zip",
            "shop/2026-11-10-01-00-00.zip",
            "shop/2026-10-01-01-00-00.zip",
        ];
        common::put("backups", &kept).await;
        common::put("backups", &deleted).await;
        common::put("backups", &["shop/notes.txt", "other-app/2020-01-01-00-00-00.zip"]).await;
        let events = event::fake();

        app.command("backup:clean")
            .await
            .assert_successful()
            .assert_error_output_contains("Deleted 4 backups from the backups disk; 6 are left.")
            .assert_error_output_contains("Deleted 0 backups from the offsite disk; 0 are left.");

        for path in kept {
            backups.assert_exists(path).await;
        }
        for path in deleted {
            backups.assert_missing(path).await;
        }
        backups.assert_exists("shop/notes.txt").await;
        backups.assert_exists("other-app/2020-01-01-00-00-00.zip").await;
        events
            .assert_dispatched_where::<CleanupSucceeded>(|event| {
                event.disk == "backups" && event.deleted.len() == 4 && event.kept == 6 && event.size == 18
            })
            .assert_dispatched_times::<CleanupSucceeded>(2)
            .assert_not_dispatched::<CleanupFailed>();
    })
    .await;
}

/// A strategy that deletes every backup.
struct DeleteEverything;

impl crenspire_backup::Strategy for DeleteEverything {
    fn delete(&self, _now: i64, backups: &[crenspire_backup::BackupFile]) -> Vec<crenspire_backup::BackupFile> {
        backups.to_vec()
    }
}

#[laravel::test]
async fn clean_never_deletes_the_newest_backup() {
    let app = common::base()
        .with_providers(|providers| {
            providers.add(BackupServiceProvider::new().strategy(DeleteEverything));
        })
        .create();

    app.scope(async || {
        let backups = storage::fake("backups").expect("a fake disk");
        let _offsite = storage::fake("offsite").expect("a fake disk");
        common::put(
            "backups",
            &["shop/2026-12-15-01-00-00.zip", "shop/2026-12-14-01-00-00.zip"],
        )
        .await;

        app.command("backup:clean").await.assert_successful();

        backups.assert_exists("shop/2026-12-15-01-00-00.zip").await;
        backups.assert_missing("shop/2026-12-14-01-00-00.zip").await;
    })
    .await;
}

#[laravel::test]
async fn monitor_reports_old_and_missing_backups() {
    let app = common::create_with(&[("BACKUP_NOTIFY_MAIL", "ops@example.com")]);

    app.scope(async || {
        common::travel(&app, common::NOW);
        let _backups = storage::fake("backups").expect("a fake disk");
        let _offsite = storage::fake("offsite").expect("a fake disk");
        common::put("backups", &["shop/2026-12-15-01-00-00.zip"]).await;
        common::put("offsite", &["shop/2026-12-10-01-00-00.zip"]).await;
        let events = event::fake();
        let notifications = notification::fake();

        app.command("backup:monitor")
            .await
            .assert_exit_code(1)
            .assert_error_output_contains("The backups on the backups disk are healthy.")
            .assert_error_output_contains("The newest backup was made 2026-12-10 01:00:00 UTC, more than 1 day ago.");

        events
            .assert_dispatched_times::<Unhealthy>(1)
            .assert_dispatched_where::<Unhealthy>(|event| event.disk == "offsite");
        notifications.assert_sent_where::<BackupNotification>(|sent| {
            sent.mail().is_some_and(|email| email.subject().contains("unhealthy"))
        });

        common::travel(&app, common::NOW + 2 * 86_400);
        let backup = laravel::resolve::<Backup>().await.expect("the service");
        assert!(backup.monitor().await.iter().all(|health| !health.healthy()));
    })
    .await;
}

#[laravel::test]
async fn list_shows_each_disk() {
    let app = common::create();

    app.scope(async || {
        common::travel(&app, common::NOW);
        let _backups = storage::fake("backups").expect("a fake disk");
        let _offsite = storage::fake("offsite").expect("a fake disk");
        common::put(
            "backups",
            &["shop/2026-12-15-01-00-00.zip", "shop/2026-12-14-01-00-00.zip"],
        )
        .await;

        app.command("backup:list")
            .await
            .assert_successful()
            .assert_output_contains("offsite")
            .assert_output_contains("11 hours ago");
        app.command("backup:list --all")
            .await
            .assert_successful()
            .assert_output_contains("shop/2026-12-14-01-00-00.zip");

        let backup = laravel::resolve::<Backup>().await.expect("the service");
        let listed = backup.list().await;
        assert_eq!(listed[0].backups.len(), 2);
        assert_eq!(listed[0].size(), 6);
        assert!(listed[1].backups.is_empty());
    })
    .await;
}

#[laravel::test]
async fn settings_come_from_the_environment() {
    let app = common::create_with(&[
        ("BACKUP_PATHS", "storage/app,public/uploads"),
        ("BACKUP_KEEP_ALL_DAYS", "3"),
        ("BACKUP_DUMP_TIMEOUT", "900"),
        ("BACKUP_NOTIFY_MAIL", "ops@example.com, cto@example.com"),
        ("BACKUP_SCHEDULE_RUN", "true"),
        ("BACKUP_RUN_AT", "02:15"),
    ]);

    app.scope(async || {
        let config = laravel::config();
        let backup = config.section::<BackupConfig>();
        assert_eq!(backup.disks, ["backups", "offsite"]);
        assert_eq!(backup.paths, ["storage/app", "public/uploads"]);
        assert_eq!(backup.keep_all_days, 3);
        assert_eq!(backup.keep_daily_days, 16);
        assert_eq!(backup.dump_timeout.as_secs(), 900);
        assert_eq!(backup.notify_mail, ["ops@example.com", "cto@example.com"]);
        assert_eq!(backup.backup_name(&config), "shop");

        app.command("schedule:list")
            .await
            .assert_successful()
            .assert_output_contains("backup:run")
            .assert_output_missing("backup:clean");
    })
    .await;
}

#[laravel::test]
async fn a_bad_setting_stops_the_application() {
    for (vars, expected) in [
        (vec![("BACKUP_DISKS", "nowhere")], "the disk `nowhere`"),
        (vec![("BACKUP_DATABASES", "reporting")], "the connection `reporting`"),
        (vec![("BACKUP_NAME", "a/b")], "without slashes"),
        (vec![("BACKUP_ENCRYPTION_KEY", "too-short")], "AES-256 needs 32"),
        (vec![("BACKUP_RUN_AT", "25:00")], "isn't a time of day"),
    ] {
        let error = common::create_with(&vars)
            .boot()
            .await
            .expect_err("booting should fail")
            .to_string();

        assert!(error.contains(expected), "{error} doesn't mention {expected}");
    }
}
