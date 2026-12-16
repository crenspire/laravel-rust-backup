//! The files that `BACKUP_PATHS` and `BACKUP_EXCLUDE` select. This walks the file system, so run
//! it on the blocking pool.

use std::collections::HashSet;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use crate::glob;

/// A file to add to the archive.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceFile {
    /// The file's absolute path.
    pub path: PathBuf,
    /// Its name in the archive: its path relative to the base path, or its absolute path without
    /// the leading slash outside the base path.
    pub entry: String,
}

fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

/// The files that the include paths and globs select, minus the excluded ones, each once and
/// sorted by entry name. Symbolic links are skipped.
pub(crate) fn collect(base: &Path, include: &[String], exclude: &[String]) -> io::Result<Vec<SourceFile>> {
    let mut seen = HashSet::new();
    let mut files = Vec::new();

    for pattern in include {
        let pattern = pattern.replace('\\', "/");
        let absolute = if Path::new(&pattern).is_absolute() {
            pattern.clone()
        } else {
            format!(
                "{}/{}",
                slashes(base).trim_end_matches('/'),
                pattern.trim_start_matches("./")
            )
        };
        let is_glob = glob::has_meta(&pattern);
        let root = PathBuf::from(if is_glob {
            glob::static_prefix(&absolute)
        } else {
            absolute.clone()
        });

        let metadata = match fs::symlink_metadata(&root) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound && is_glob => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("backup: the path {} in BACKUP_PATHS doesn't exist", root.display()),
                ));
            }
            Err(error) => return Err(error),
        };
        if !metadata.is_dir() {
            if metadata.is_file() && !is_excluded(base, &root, exclude) && seen.insert(root.clone()) {
                files.push(SourceFile {
                    entry: entry_name(base, &root),
                    path: root,
                });
            }
            continue;
        }

        let mut pending = vec![root];
        while let Some(directory) = pending.pop() {
            for entry in fs::read_dir(&directory)? {
                let entry = entry?;
                let path = entry.path();
                let kind = entry.file_type()?;
                if kind.is_symlink() || is_excluded(base, &path, exclude) {
                    continue;
                }
                if kind.is_dir() {
                    pending.push(path);
                    continue;
                }
                if !kind.is_file() {
                    continue;
                }
                let name = slashes(&path);
                if is_glob && !glob::matches(&absolute, &name) && !inside_match(&absolute, &name) {
                    continue;
                }
                if seen.insert(path.clone()) {
                    files.push(SourceFile {
                        entry: entry_name(base, &path),
                        path,
                    });
                }
            }
        }
    }
    files.sort_by(|a, b| a.entry.cmp(&b.entry));

    Ok(files)
}

/// Whether the file is inside a directory that the pattern matches, so `storage/*` backs up
/// everything below `storage`.
fn inside_match(pattern: &str, file: &str) -> bool {
    let mut directory = file;
    while let Some((parent, _)) = directory.rsplit_once('/') {
        if parent.is_empty() {
            return false;
        }
        if glob::matches(pattern, parent) {
            return true;
        }
        directory = parent;
    }

    false
}

fn is_excluded(base: &Path, path: &Path, exclude: &[String]) -> bool {
    if exclude.is_empty() {
        return false;
    }
    let relative = path.strip_prefix(base).map(slashes).unwrap_or_default();

    glob::excluded(exclude, &relative, &slashes(path))
}

/// The name of the file at `path` in the archive.
fn entry_name(base: &Path, path: &Path) -> String {
    match path.strip_prefix(base) {
        Ok(relative) => slashes(relative),
        Err(_) => slashes(path).trim_start_matches('/').to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selects_paths_and_globs_minus_excludes() {
        let base = std::env::temp_dir().join(format!("crenspire-backup-files-{}", std::process::id()));
        for name in [
            "storage/app/a.txt",
            "storage/app/b.pdf",
            "storage/app/x/c.pdf",
            "storage/logs/l.log",
            "storage/cache/z",
            "public/i.png",
        ] {
            let path = base.join(name);
            fs::create_dir_all(path.parent().unwrap_or(&base)).expect("directory");
            fs::write(&path, name).expect("file");
        }

        let files = collect(
            &base,
            &[
                "storage".to_owned(),
                "storage/**/*.pdf".to_owned(),
                "public/*.png".to_owned(),
            ],
            &["*.log".to_owned(), "storage/cache".to_owned()],
        )
        .expect("collect");
        let entries: Vec<_> = files.iter().map(|file| file.entry.as_str()).collect();
        assert_eq!(
            entries,
            [
                "public/i.png",
                "storage/app/a.txt",
                "storage/app/b.pdf",
                "storage/app/x/c.pdf"
            ]
        );

        let missing = collect(&base, &["missing".to_owned()], &[]);
        assert!(missing.is_err());
        fs::remove_dir_all(&base).expect("cleanup");
    }
}
