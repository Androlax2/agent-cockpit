use std::fs::{File, Permissions};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::database::{
    lock_for_single_opener, new_epoch, open_turso, path_text, refuse_unfinished_restore,
    replaced_wal_path, sibling_path,
};
use crate::{Database, Error};

impl Database {
    /// Writes a consistent, self-contained copy of the database to `destination` while it
    /// stays open for writes (`VACUUM INTO`, SQLite's online-backup statement). Never
    /// overwrites: an existing destination fails with [`Error::DestinationExists`].
    pub async fn backup_to(&self, destination: &Path) -> Result<(), Error> {
        copy_into(&self.connect()?, destination).await
    }

    /// Takes a backup named for `taken_at` (seconds since the Unix epoch) in `directory`,
    /// which is created private to the owner when missing. Refused like [`Database::backup_to`]
    /// when a backup of that second exists.
    pub async fn backup_into(&self, directory: &Path, taken_at: u64) -> Result<Backup, Error> {
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(directory)
            .map_err(Error::io(directory))?;
        let path = directory.join(backup_name(taken_at));
        self.backup_to(&path).await?;
        let bytes = std::fs::metadata(&path).map_err(Error::io(&path))?.len();
        Ok(Backup {
            path,
            taken_at,
            bytes,
        })
    }
}

/// [`Database::backup_to`] for a closed database: applies no migration, so any release's
/// schema is copied as it is. Refuses while a `Database` holds `source`, and a `source` that
/// does not exist.
pub async fn backup_closed(source: &Path, destination: &Path) -> Result<(), Error> {
    // Opening would create a missing database, and the lock file beside it.
    std::fs::metadata(source).map_err(Error::io(source))?;
    let _opener_lock = lock_for_single_opener(source)?;
    refuse_unfinished_restore(source)?;
    let closed = open_turso(source).await?;
    copy_into(&closed.connect()?, destination).await
}

async fn copy_into(connection: &turso::Connection, destination: &Path) -> Result<(), Error> {
    refuse_existing(destination)?;
    // The copy is written in a directory of its own and linked into place, so a half-written
    // backup never appears at `destination` and the link, not a check, refuses a file created
    // there meanwhile. Turso creates the file with the umask's mode and takes no existing one:
    // the directory keeps others out until the mode is set.
    let partial_directory = sibling_path(destination, &format!("{PARTIAL_MARK}{}", new_epoch()));
    std::fs::DirBuilder::new()
        .mode(0o700)
        .create(&partial_directory)
        .map_err(Error::io(&partial_directory))?;
    let linked = write_and_link(connection, &partial_directory.join("copy.db"), destination).await;
    std::fs::remove_dir_all(&partial_directory).map_err(Error::io(&partial_directory))?;
    linked?;
    sync_file(&parent_directory(destination))
}

async fn write_and_link(
    connection: &turso::Connection,
    partial: &Path,
    destination: &Path,
) -> Result<(), Error> {
    let quoted_partial = path_text(partial)?.replace('\'', "''");
    connection
        .execute(format!("VACUUM INTO '{quoted_partial}'"), ())
        .await?;
    refuse_unfolded_wal(partial)?;
    std::fs::set_permissions(partial, Permissions::from_mode(0o600)).map_err(Error::io(partial))?;
    sync_file(partial)?;
    link_new(partial, destination)
}

/// One backup [`Database::backup_into`] took: `state-<seconds>.db` in its directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Backup {
    pub path: PathBuf,
    /// Seconds since the Unix epoch, from the file's name.
    pub taken_at: u64,
    pub bytes: u64,
}

const BACKUP_PREFIX: &str = "state-";
const BACKUP_SUFFIX: &str = ".db";
const PARTIAL_MARK: &str = ".partial-";

fn backup_name(taken_at: u64) -> String {
    format!("{BACKUP_PREFIX}{taken_at}{BACKUP_SUFFIX}")
}

/// The `taken_at` of a file named as [`backup_name`] names one, or `None` for any other file.
fn backup_time(name: &str) -> Option<u64> {
    let digits = name
        .strip_prefix(BACKUP_PREFIX)?
        .strip_suffix(BACKUP_SUFFIX)?;
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let taken_at: u64 = digits.parse().ok()?;
    (backup_name(taken_at) == name).then_some(taken_at)
}

/// Whether `name` is the private directory of a backup that never got linked into place, what
/// a crash during [`Database::backup_to`] leaves, or the bare copy (or its WAL) that releases
/// before #1497 left.
fn is_partial_backup(name: &str) -> bool {
    name.split_once(PARTIAL_MARK)
        .is_some_and(|(backup, _)| backup_time(backup).is_some())
}

/// The backups in `directory`, newest first; other files are not backups and are left out.
/// A missing directory holds none.
pub fn backups(directory: &Path) -> Result<Vec<Backup>, Error> {
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(source) => return Err(Error::io(directory)(source)),
    };
    let mut found = Vec::new();
    for entry in entries {
        let entry = entry.map_err(Error::io(directory))?;
        let Some(taken_at) = entry.file_name().to_str().and_then(backup_time) else {
            continue;
        };
        let metadata = entry.metadata().map_err(Error::io(&entry.path()))?;
        if !metadata.is_file() {
            continue;
        }
        found.push(Backup {
            path: entry.path(),
            taken_at,
            bytes: metadata.len(),
        });
    }
    found.sort_by_key(|backup| std::cmp::Reverse(backup.taken_at));
    Ok(found)
}

/// Removes every backup in `directory` but the newest `keep`, and the partial copies an
/// interrupted backup left; returns the backups removed. Only names [`Database::backup_into`]
/// writes are touched. The caller takes no backup into `directory` meanwhile.
pub fn remove_backups_beyond(directory: &Path, keep: usize) -> Result<Vec<Backup>, Error> {
    let removed: Vec<Backup> = backups(directory)?.into_iter().skip(keep).collect();
    for backup in &removed {
        remove_if_present(&backup.path)?;
    }
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(removed),
        Err(source) => return Err(Error::io(directory)(source)),
    };
    for entry in entries {
        let entry = entry.map_err(Error::io(directory))?;
        if !entry.file_name().to_str().is_some_and(is_partial_backup) {
            continue;
        }
        let path = entry.path();
        let kind = entry.file_type().map_err(Error::io(&path))?;
        if kind.is_dir() {
            std::fs::remove_dir_all(&path).map_err(Error::io(&path))?;
        } else if kind.is_file() {
            remove_if_present(&path)?;
        }
    }
    if !removed.is_empty() {
        sync_file(directory)?;
    }
    Ok(removed)
}

/// Replaces the closed database at `target` with `backup`, under a new epoch.
///
/// A restore is a reconciliation, not a resume (report 13): the new epoch makes every
/// change-feed cursor from before it stale. Refuses while a `Database` holds `target`, and
/// leaves `target` untouched when `backup` fails the integrity check, still has a WAL of its
/// own, or is `target` under any name.
pub async fn restore(backup: &Path, target: &Path) -> Result<(), Error> {
    let _opener_lock = lock_for_single_opener(target)?;
    let staging = sibling_path(target, ".restoring");
    refuse_incomplete_backup(backup, target, &staging)?;
    stage(backup, &staging).await?;
    set_old_wal_aside(target)?;
    put_in_place(&staging, target)
}

/// Only the backup's own file is copied: refuses one whose last commits are in a WAL beside
/// it, and the two files the restore itself replaces or removes.
fn refuse_incomplete_backup(backup: &Path, target: &Path, staging: &Path) -> Result<(), Error> {
    let given = std::fs::metadata(backup).map_err(Error::io(backup))?;
    for replaced in [target, staging] {
        let is_same_file = match std::fs::metadata(replaced) {
            Ok(replaced) => (replaced.dev(), replaced.ino()) == (given.dev(), given.ino()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => false,
            Err(source) => return Err(Error::io(replaced)(source)),
        };
        if is_same_file {
            return Err(Error::RestoreFromItself {
                path: target.to_path_buf(),
            });
        }
    }
    // Behind a link, the WAL is beside the file it leads to.
    refuse_unfolded_wal(&backup.canonicalize().map_err(Error::io(backup))?)
}

/// A checked copy of `backup` at `staging`, on disk and under a new epoch.
async fn stage(backup: &Path, staging: &Path) -> Result<(), Error> {
    remove_if_present(staging)?;
    remove_if_present(&sibling_path(staging, "-wal"))?;
    std::fs::copy(backup, staging).map_err(Error::io(backup))?;
    // The copy takes the backup's mode, which may be read-only or open to others.
    std::fs::set_permissions(staging, Permissions::from_mode(0o600)).map_err(Error::io(staging))?;
    prepare_staged_copy(staging).await?;
    refuse_unfolded_wal(staging)?;
    remove_if_present(&sibling_path(staging, "-wal"))?;
    sync_file(staging)
}

fn set_old_wal_aside(target: &Path) -> Result<(), Error> {
    // The old WAL must not meet the new file. It moves aside rather than being deleted, so a
    // crash before the rename leaves its frames on disk; until rerunning the restore finishes
    // it, `refuse_unfinished_restore` keeps the target closed.
    rename_if_present(&sibling_path(target, "-wal"), &replaced_wal_path(target))?;
    // On disk before the new file is, or a power cut could pair that with the old WAL.
    sync_file(&parent_directory(target))
}

fn put_in_place(staging: &Path, target: &Path) -> Result<(), Error> {
    std::fs::rename(staging, target).map_err(Error::io(target))?;
    sync_file(&parent_directory(target))?;
    remove_if_present(&replaced_wal_path(target))?;
    // Or a power cut could bring the old WAL back, and a finished restore would look cut short.
    sync_file(&parent_directory(target))
}

/// Checks the copy's integrity, gives it a new epoch and folds its WAL into the main file.
async fn prepare_staged_copy(staging: &Path) -> Result<(), Error> {
    let staged = open_turso(staging).await?;
    let connection = staged.connect()?;
    let mut rows = connection.query("PRAGMA integrity_check", ()).await?;
    let mut report = Vec::new();
    while let Some(row) = rows.next().await? {
        report.push(row.get::<String>(0)?);
    }
    drop(rows);
    if report != ["ok"] {
        return Err(Error::IntegrityCheckFailed {
            path: staging.to_path_buf(),
            report: report.join("\n"),
        });
    }
    let epochs_updated = connection
        .execute(
            "UPDATE cockpit_database SET value = ?1 WHERE key = 'epoch'",
            [new_epoch()],
        )
        .await?;
    if epochs_updated != 1 {
        return Err(Error::IntegrityCheckFailed {
            path: staging.to_path_buf(),
            report: "not a Torlek database: it has no epoch".to_string(),
        });
    }
    connection
        .query("PRAGMA wal_checkpoint(TRUNCATE)", ())
        .await?
        .next()
        .await?;
    Ok(())
}

/// Fails when `database`'s WAL still holds frames: the file alone would miss them, and the
/// caller deletes the WAL next.
fn refuse_unfolded_wal(database: &Path) -> Result<(), Error> {
    let wal = sibling_path(database, "-wal");
    if std::fs::metadata(&wal).is_ok_and(|metadata| metadata.len() > 0) {
        return Err(Error::CheckpointIncomplete { path: wal });
    }
    Ok(())
}

fn refuse_existing(path: &Path) -> Result<(), Error> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Err(Error::DestinationExists {
            path: path.to_path_buf(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::io(path)(source)),
    }
}

/// Links `from` at `to`, which must not exist: the link is the atomic no-overwrite step.
fn link_new(from: &Path, to: &Path) -> Result<(), Error> {
    match std::fs::hard_link(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            Err(Error::DestinationExists {
                path: to.to_path_buf(),
            })
        }
        Err(source) => Err(Error::io(to)(source)),
    }
}

/// The directory holding `path`; `.` for a bare file name, whose parent is the empty path.
fn parent_directory(path: &Path) -> PathBuf {
    match path.parent() {
        Some(parent) if !parent.as_os_str().is_empty() => parent.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn rename_if_present(from: &Path, to: &Path) -> Result<(), Error> {
    match std::fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::io(from)(source)),
    }
}

fn remove_if_present(path: &Path) -> Result<(), Error> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::io(path)(source)),
    }
}

fn sync_file(path: &Path) -> Result<(), Error> {
    File::open(path)
        .and_then(|file| file.sync_all())
        .map_err(Error::io(path))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Migration, MigrationSet};

    const NOTES: MigrationSet = MigrationSet {
        owner: "notes",
        migrations: &[Migration {
            version: 1,
            sql: "CREATE TABLE notes (body TEXT NOT NULL)",
        }],
    };

    async fn write_note(database: &Database, body: &str) {
        let write = database.write().await.unwrap();
        write
            .execute("INSERT INTO notes (body) VALUES (?1)", [body])
            .await
            .unwrap();
        write.commit().await.unwrap();
    }

    async fn count_notes(path: &Path) -> i64 {
        let database = Database::open(path, &[NOTES]).await.unwrap();
        let read = database.read().await.unwrap();
        let mut rows = read.query("SELECT count(*) FROM notes", ()).await.unwrap();
        rows.next().await.unwrap().unwrap().get(0).unwrap()
    }

    /// The steps of [`restore`] up to the one a crash is worst at, on a database whose last
    /// commit is in its WAL alone.
    #[tokio::test]
    async fn a_restore_stopped_with_the_old_wal_aside_refuses_to_open_and_finishes_when_rerun() {
        let directory = std::env::temp_dir().join(format!("cockpit-turso-{}", new_epoch()));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("state.db");
        let backup = directory.join("backup.db");
        let database = Database::open(&path, &[NOTES]).await.unwrap();
        write_note(&database, "in the backup").await;
        database.backup_to(&backup).await.unwrap();
        database.checkpoint().await.unwrap();
        write_note(&database, "in the old WAL alone").await;
        drop(database);
        let staging = sibling_path(&path, ".restoring");

        stage(&backup, &staging).await.unwrap();
        set_old_wal_aside(&path).unwrap();

        let opened = Database::open(&path, &[NOTES]).await;
        assert!(
            matches!(opened, Err(Error::RestoreUnfinished { .. })),
            "opened without its WAL"
        );
        restore(&backup, &path).await.unwrap();
        assert_eq!(count_notes(&path).await, 1);
        std::fs::remove_dir_all(&directory).unwrap();
    }
}
