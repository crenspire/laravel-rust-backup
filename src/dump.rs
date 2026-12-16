//! Database dumps: `pg_dump` and `mysqldump` through Laravel's process runner, with the password
//! in `PGPASSWORD` or `MYSQL_PWD` rather than the arguments, and `VACUUM INTO` for SQLite.

use std::path::{Path, PathBuf};
use std::time::Duration;

use laravel::config::database::{ConnectionConfig, Host, Source};
use laravel::process::{OutputKind, Process};
use laravel::stream::StreamExt;
use laravel::time::ToSpan;
use tokio::io::AsyncWriteExt;
use url::Url;

use crate::config::DEFAULT_CONNECTION;
use crate::error::BackupError;

/// A database dump in a temporary file.
#[derive(Debug, Clone)]
pub(crate) struct Dump {
    /// Its name in the archive, such as `db-dumps/default.sql`.
    pub entry: String,
    /// The temporary file.
    pub path: PathBuf,
}

/// The program, its arguments, and the environment variables that dump one database.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Command {
    pub program: &'static str,
    pub arguments: Vec<String>,
    pub env: Vec<(&'static str, String)>,
}

fn connection_error(connection: &str, reason: impl Into<String>) -> BackupError {
    BackupError::Connection {
        connection: connection.to_owned(),
        reason: reason.into(),
    }
}

/// Dumps the database that the connection `name` names into a file in `directory`.
pub(crate) async fn dump(name: &str, directory: &Path, timeout: Duration) -> laravel::Result<Dump> {
    let config = laravel::config();
    let connection_name = if name == DEFAULT_CONNECTION {
        config.database.default.clone()
    } else {
        name.to_owned()
    };
    let connection = config
        .database
        .connections
        .get(&connection_name)
        .ok_or_else(|| connection_error(name, "isn't in config.database.connections"))?
        .clone();
    let url = writer_url(name, &connection)?;
    let file = safe_file_name(name);
    let scheme = url.split(':').next().unwrap_or_default().to_ascii_lowercase();

    if scheme == "sqlite" {
        let path = directory.join(format!("{file}.sqlite"));
        vacuum_into(name, &connection_name, &path).await?;
        return Ok(Dump {
            entry: format!("db-dumps/{file}.sqlite"),
            path,
        });
    }

    let parsed = Url::parse(&url).map_err(|_| connection_error(name, "has a URL that isn't valid"))?;
    let (user, password) = credentials(&parsed);
    let command = match scheme.as_str() {
        "postgres" | "postgresql" => {
            let host = parsed.host_str().unwrap_or("localhost").to_owned();
            let password = resolve_password(&connection, &host, parsed.port().unwrap_or(5432), &user, password).await?;
            postgres_command(&parsed, &user, password.as_deref())
        }
        "mysql" | "mariadb" => {
            let host = parsed.host_str().unwrap_or("127.0.0.1").to_owned();
            let password = resolve_password(&connection, &host, parsed.port().unwrap_or(3306), &user, password).await?;
            mysql_command(&parsed, &user, password.as_deref())
                .ok_or_else(|| connection_error(name, "names no database"))?
        }
        other => {
            return Err(connection_error(
                name,
                format!("uses {other}, which backup can't dump: it dumps PostgreSQL, MySQL, MariaDB, and SQLite"),
            )
            .into());
        }
    };
    let path = directory.join(format!("{file}.sql"));
    run(&command, &path, timeout).await?;

    Ok(Dump {
        entry: format!("db-dumps/{file}.sql"),
        path,
    })
}

/// The URL that writes go to: the connection's write URL, or its source.
#[allow(clippy::let_and_return, reason = "an attribute can't go on a match expression")]
fn writer_url(name: &str, connection: &ConnectionConfig) -> Result<String, BackupError> {
    if let Some(write) = &connection.write
        && let Some(Host::Url(url)) = write.hosts.first()
    {
        return Ok(url.clone());
    }
    #[allow(
        unreachable_patterns,
        reason = "the other sources exist only with their driver features"
    )]
    let url = match &connection.source {
        Source::Url(url) if !url.is_empty() => Ok(url.clone()),
        Source::Url(_) => Err(connection_error(name, "has no URL")),
        _ => Err(connection_error(
            name,
            "is configured with typed options; backup reads connection URLs only",
        )),
    };

    url
}

/// The password for the connection. Laravel Rust 0.3 connections have no password provider, so
/// this is the password from the connection's URL or options; it's kept as a function so a
/// provider can be asked here once the framework has one.
#[allow(clippy::unused_async)]
async fn resolve_password(
    _connection: &ConnectionConfig,
    _host: &str,
    _port: u16,
    _user: &str,
    password: Option<String>,
) -> laravel::Result<Option<String>> {
    Ok(password)
}

/// The URL's user and password, decoded, from its user info or its `user` and `password` query
/// parameters.
fn credentials(url: &Url) -> (String, Option<String>) {
    let query = |key: &str| {
        url.query_pairs()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
    };
    let user = if url.username().is_empty() {
        query("user").unwrap_or_default()
    } else {
        decode(url.username())
    };
    let password = url.password().map(decode).or_else(|| query("password"));

    (user, password)
}

/// `pg_dump`'s command for the URL. The password goes in `PGPASSWORD`.
pub(crate) fn postgres_command(url: &Url, user: &str, password: Option<&str>) -> Command {
    let query = |key: &str| {
        url.query_pairs()
            .find(|(name, _)| name == key)
            .map(|(_, value)| value.into_owned())
    };
    let database = Some(url.path().trim_start_matches('/'))
        .filter(|path| !path.is_empty())
        .map(decode)
        .or_else(|| query("dbname"));
    let mut arguments: Vec<String> = [
        ("--dbname", database),
        ("--host", url.host_str().map(str::to_owned).or_else(|| query("host"))),
        (
            "--port",
            url.port().map(|port| port.to_string()).or_else(|| query("port")),
        ),
        ("--username", Some(user.to_owned()).filter(|user| !user.is_empty())),
    ]
    .into_iter()
    .filter_map(|(flag, value)| value.map(|value| format!("{flag}={value}")))
    .collect();
    arguments.push("--no-password".to_owned());

    let mut env = Vec::new();
    if let Some(password) = password.filter(|password| !password.is_empty()) {
        env.push(("PGPASSWORD", password.to_owned()));
    }
    if let Some(mode) = query("sslmode") {
        env.push(("PGSSLMODE", mode));
    }

    Command {
        program: "pg_dump",
        arguments,
        env,
    }
}

/// `mysqldump`'s command for the URL, or `None` when it names no database. The password goes
/// in `MYSQL_PWD`.
pub(crate) fn mysql_command(url: &Url, user: &str, password: Option<&str>) -> Option<Command> {
    let database = decode(url.path().trim_start_matches('/'));
    if database.is_empty() {
        return None;
    }
    let mut arguments = vec![
        "--protocol=tcp".to_owned(),
        format!("--host={}", url.host_str().unwrap_or("127.0.0.1")),
        format!("--port={}", url.port().unwrap_or(3306)),
        "--single-transaction".to_owned(),
        "--routines".to_owned(),
        "--triggers".to_owned(),
        "--no-tablespaces".to_owned(),
    ];
    if !user.is_empty() {
        arguments.push(format!("--user={user}"));
    }
    arguments.push(database);
    let env = password
        .filter(|password| !password.is_empty())
        .map(|password| vec![("MYSQL_PWD", password.to_owned())])
        .unwrap_or_default();

    Some(Command {
        program: "mysqldump",
        arguments,
        env,
    })
}

/// Runs the command and streams its standard output into `target`.
async fn run(command: &Command, target: &Path, timeout: Duration) -> laravel::Result<()> {
    let mut process =
        Process::new(std::iter::once(command.program.to_owned()).chain(command.arguments.iter().cloned()))
            .quietly()
            .envs(command.env.iter().map(|(name, value)| (*name, value.clone())));
    process = if timeout.is_zero() {
        process.forever()
    } else {
        process.timeout(i64::try_from(timeout.as_secs()).unwrap_or(i64::MAX).seconds())
    };

    let mut running = process.start()?;
    let mut chunks = running.chunks();
    let mut file = tokio::fs::File::create(target).await?;
    let mut errors = Vec::new();
    while let Some(output) = chunks.next().await {
        match output.kind() {
            OutputKind::Stdout => file.write_all(output.bytes()).await?,
            OutputKind::Stderr => errors.extend_from_slice(output.bytes()),
        }
    }
    file.flush().await?;
    drop(chunks);

    let result = running.wait().await?;
    if result.failed() {
        let output = String::from_utf8_lossy(&errors);
        let start = output.len().saturating_sub(2000);
        let start = (start..output.len())
            .find(|index| output.is_char_boundary(*index))
            .unwrap_or(output.len());

        return Err(BackupError::DumpFailed {
            program: command.program.to_owned(),
            code: result.exit_code(),
            output: output[start..].trim().to_owned(),
        }
        .into());
    }

    Ok(())
}

/// Copies a SQLite database with `VACUUM INTO`, a consistent snapshot even while other
/// connections write.
async fn vacuum_into(name: &str, connection_name: &str, target: &Path) -> laravel::Result<()> {
    // SQLite refuses VACUUM inside a transaction, and that error says so.
    let _ = name;
    let connection = laravel::db::connection(connection_name)?;
    let target = target.to_string_lossy().into_owned();
    laravel::db::query!(connection, "VACUUM INTO {target}")
        .statement()
        .await?;

    Ok(())
}

/// Decodes `%XX` escapes.
fn decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%'
            && index + 2 < bytes.len()
            && let Ok(hex) = std::str::from_utf8(&bytes[index + 1..index + 3])
            && let Ok(byte) = u8::from_str_radix(hex, 16)
        {
            decoded.push(byte);
            index += 3;
            continue;
        }
        decoded.push(bytes[index]);
        index += 1;
    }

    String::from_utf8_lossy(&decoded).into_owned()
}

/// The name with every character but letters, digits, `-`, `_`, and `.` replaced.
fn safe_file_name(name: &str) -> String {
    name.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_dump_commands_without_passwords_in_arguments() {
        let url = Url::parse("postgres://backup:s3cret@db.internal:5433/shop?sslmode=require").expect("url");
        let (user, password) = credentials(&url);
        let command = postgres_command(&url, &user, password.as_deref());
        assert_eq!(
            command.arguments,
            [
                "--dbname=shop",
                "--host=db.internal",
                "--port=5433",
                "--username=backup",
                "--no-password"
            ]
        );
        assert_eq!(
            command.env,
            [("PGPASSWORD", "s3cret".to_owned()), ("PGSSLMODE", "require".to_owned())]
        );

        let url = Url::parse("mysql://root:my%40pass@mysql.internal:3307/legacy").expect("url");
        let (user, password) = credentials(&url);
        let command = mysql_command(&url, &user, password.as_deref()).expect("command");
        assert_eq!(command.arguments.last().map(String::as_str), Some("legacy"));
        assert!(command.arguments.contains(&"--user=root".to_owned()));
        assert_eq!(command.env, [("MYSQL_PWD", "my@pass".to_owned())]);
        assert!(!command.arguments.iter().any(|argument| argument.contains("pass")));
    }
}
