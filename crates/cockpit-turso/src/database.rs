use std::fs::{File, OpenOptions, TryLockError};
use std::marker::PhantomData;
use std::ops::Deref;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use tokio::sync::{Mutex, MutexGuard, watch};

use crate::Error;
use crate::migrations::{self, MigrationSet};

const DATABASE_SCHEMA: &str = "CREATE TABLE IF NOT EXISTS cockpit_database (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL
)";

const CAPTURE_FULL: &str = "PRAGMA capture_data_changes_conn('full')";
const CAPTURE_IDS: &str = "PRAGMA capture_data_changes_conn('id')";

/// The open state file. One per file across every process: a second `open` fails with
/// [`Error::AlreadyOpen`] until this value is dropped.
pub struct Database {
    epoch: String,
    path: PathBuf,
    /// Every write goes through this one connection, which has change capture on. The daemon
    /// is the only writer (report 04), so writers queue here instead of on SQLite's busy lock.
    writer: Mutex<turso::Connection>,
    /// Set while the writer captures ids only, after [`Database::write_without_images`]; the
    /// next [`Database::write`] turns full capture back on. Changed only by the mutex holder.
    captures_ids_only: AtomicBool,
    /// Marked after every committed write transaction; see [`Database::watch_commits`].
    commits: watch::Sender<()>,
    turso: turso::Database,
    /// Declared last so it is released after the Turso handles above are closed.
    _opener_lock: File,
}

impl Database {
    /// Opens (or creates) the state file at `path` and runs the capabilities' migrations in the
    /// given order. Refuses a file another `Database` holds or one with a newer schema.
    pub async fn open(path: &Path, migration_sets: &[MigrationSet]) -> Result<Database, Error> {
        migrations::validate_migrations(migration_sets)?;
        let opener_lock = lock_for_single_opener(path)?;
        refuse_unfinished_restore(path)?;
        let turso = open_turso(path).await?;
        let writer = turso.connect()?;
        // Full mode keeps before and after images: the change feed can drop them later, but
        // images that were never captured cannot be recovered (docs/DECISIONS.md).
        writer.execute(CAPTURE_FULL, ()).await?;
        writer.execute(migrations::LEDGER_SCHEMA, ()).await?;
        writer.execute(DATABASE_SCHEMA, ()).await?;
        migrations::apply(&writer, migration_sets).await?;
        let epoch = ensure_epoch(&writer).await?;
        Ok(Database {
            epoch,
            path: path.to_path_buf(),
            writer: Mutex::new(writer),
            captures_ids_only: AtomicBool::new(false),
            commits: watch::Sender::new(()),
            turso,
            _opener_lock: opener_lock,
        })
    }

    /// Identifies this file's history. A restore starts a new epoch, so change-feed cursors
    /// from before it are recognisably stale (report 04).
    pub fn epoch(&self) -> &str {
        &self.epoch
    }

    /// Starts the write transaction a multi-capability operation passes to each capability.
    /// Waits for the previous writer to finish. Dropping it without [`WriteTransaction::commit`]
    /// rolls it back before the next write starts.
    pub async fn write(&self) -> Result<WriteTransaction<'_>, Error> {
        self.begin_write(CAPTURE_FULL).await
    }

    /// [`Database::write`], with change capture recording each changed row's id but not its
    /// before and after images. Commits still record their revision and every changed row, so
    /// the change feed is unaffected; retention (#406) uses it so a payload it removes is not
    /// copied into the change history it is meant to leave.
    pub async fn write_without_images(&self) -> Result<WriteTransaction<'_>, Error> {
        self.begin_write(CAPTURE_IDS).await
    }

    async fn begin_write(&self, capture: &str) -> Result<WriteTransaction<'_>, Error> {
        let connection = self.writer.lock().await;
        if !connection.is_autocommit()? {
            connection.execute("ROLLBACK", ()).await?;
        }
        let wants_ids_only = capture == CAPTURE_IDS;
        if self.captures_ids_only.load(Ordering::Acquire) != wants_ids_only {
            connection.execute(capture, ()).await?;
            self.captures_ids_only
                .store(wants_ids_only, Ordering::Release);
        }
        connection.execute("BEGIN IMMEDIATE", ()).await?;
        Ok(WriteTransaction {
            connection,
            commits: &self.commits,
        })
    }

    /// Wakes after each write transaction that commits from now on, so a reader of the change
    /// feed waits for new commits instead of polling. Several commits may wake it once; it says
    /// that something committed, and the reader reads what.
    pub fn watch_commits(&self) -> watch::Receiver<()> {
        self.commits.subscribe()
    }

    /// Starts a read-only transaction on its own connection. Its snapshot is taken here, so
    /// every query and [`ReadTransaction::revision`] in it see the same commit.
    pub async fn read(&self) -> Result<ReadTransaction<'_>, Error> {
        let connection = self.turso.connect()?;
        connection.execute("PRAGMA query_only = 1", ()).await?;
        connection.execute("BEGIN", ()).await?;
        connection
            .query("SELECT count(*) FROM cockpit_database", ())
            .await?
            .next()
            .await?;
        Ok(ReadTransaction {
            connection,
            database: PhantomData,
        })
    }

    /// Folds the WAL into the main file and truncates it (`PRAGMA wal_checkpoint(TRUNCATE)`),
    /// between write transactions. Pages freed by deletions are reused by later writes; the
    /// main file never shrinks here (in-place `VACUUM` is experimental in Turso, report 04).
    pub async fn checkpoint(&self) -> Result<Checkpoint, Error> {
        let connection = self.writer.lock().await;
        if !connection.is_autocommit()? {
            connection.execute("ROLLBACK", ()).await?;
        }
        let mut rows = connection
            .query("PRAGMA wal_checkpoint(TRUNCATE)", ())
            .await?;
        let Some(row) = rows.next().await? else {
            return Err(Error::CheckpointUnreported);
        };
        Ok(Checkpoint {
            is_busy: row.get::<i64>(0)? != 0,
            wal_frames: row.get::<Option<i64>>(1)?,
            checkpointed_frames: row.get::<Option<i64>>(2)?,
        })
    }

    /// The apparent sizes of the main file and its WAL; a WAL that does not exist is 0 bytes.
    pub fn file_sizes(&self) -> Result<FileSizes, Error> {
        let main = std::fs::metadata(&self.path).map_err(Error::io(&self.path))?;
        let wal_path = sibling_path(&self.path, "-wal");
        let wal_bytes = match std::fs::metadata(&wal_path) {
            Ok(metadata) => metadata.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(source) => return Err(Error::io(&wal_path)(source)),
        };
        Ok(FileSizes {
            main_bytes: main.len(),
            wal_bytes,
        })
    }

    /// A connection for engine-level statements (backup) that need neither the writer nor a
    /// read-only snapshot.
    pub(crate) fn connect(&self) -> Result<turso::Connection, Error> {
        Ok(self.turso.connect()?)
    }
}

impl std::fmt::Debug for Database {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("Database")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

/// What one [`Database::checkpoint`] did. A busy checkpoint did not truncate the WAL; the next
/// one finishes it.
///
/// Turso 0.8.3 answers a checkpoint that failed (a reader held the WAL, or any pager error)
/// with `busy = 1` and `NULL` for both counts, and logs the cause at debug level only. The
/// counts are `None` then: they are unknown, not zero.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Checkpoint {
    pub is_busy: bool,
    pub wal_frames: Option<i64>,
    pub checkpointed_frames: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FileSizes {
    pub main_bytes: u64,
    pub wal_bytes: u64,
}

pub struct WriteTransaction<'database> {
    connection: MutexGuard<'database, turso::Connection>,
    commits: &'database watch::Sender<()>,
}

impl WriteTransaction<'_> {
    pub async fn commit(self) -> Result<(), Error> {
        self.connection.execute("COMMIT", ()).await?;
        self.commits.send_replace(());
        Ok(())
    }

    pub async fn rollback(self) -> Result<(), Error> {
        self.connection.execute("ROLLBACK", ()).await?;
        Ok(())
    }
}

impl Deref for WriteTransaction<'_> {
    type Target = turso::Connection;

    fn deref(&self) -> &turso::Connection {
        &self.connection
    }
}

pub struct ReadTransaction<'database> {
    connection: turso::Connection,
    /// Borrows the `Database` so no reader outlives the single-opener lock.
    database: PhantomData<&'database Database>,
}

impl Deref for ReadTransaction<'_> {
    type Target = turso::Connection;

    fn deref(&self) -> &turso::Connection {
        &self.connection
    }
}

/// Holds an exclusive lock on `<path>.lock` for as long as the returned file lives.
///
/// Turso's own lock on the database file is a process-scoped `fcntl` lock, which a second
/// opener in the same process does not see; this lock is per open file, so it refuses both.
pub(crate) fn lock_for_single_opener(path: &Path) -> Result<File, Error> {
    let lock_path = sibling_path(path, ".lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .map_err(Error::io(&lock_path))?;
    match lock_file.try_lock() {
        Ok(()) => Ok(lock_file),
        Err(TryLockError::WouldBlock) => Err(Error::AlreadyOpen {
            path: path.to_path_buf(),
        }),
        Err(TryLockError::Error(source)) => Err(Error::io(&lock_path)(source)),
    }
}

/// Where a restore over `path` keeps the old WAL until the new file is in place.
pub(crate) fn replaced_wal_path(path: &Path) -> PathBuf {
    sibling_path(path, "-wal.replaced")
}

/// Fails while the WAL a restore set aside is still there: opened without it, the old file
/// would silently miss its last commits.
pub(crate) fn refuse_unfinished_restore(path: &Path) -> Result<(), Error> {
    let replaced_wal = replaced_wal_path(path);
    match std::fs::symlink_metadata(&replaced_wal) {
        Ok(_) => Err(Error::RestoreUnfinished {
            path: path.to_path_buf(),
        }),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(Error::io(&replaced_wal)(source)),
    }
}

/// Opens a file in SQLite-compatible mode: default journal mode, no MVCC, no experimental
/// feature flags (report 04).
pub(crate) async fn open_turso(path: &Path) -> Result<turso::Database, Error> {
    Ok(turso::Builder::new_local(path_text(path)?).build().await?)
}

/// `path` as the UTF-8 text Turso's API takes.
pub(crate) fn path_text(path: &Path) -> Result<&str, Error> {
    path.to_str().ok_or_else(|| {
        Error::io(path)(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "the path is not valid UTF-8",
        ))
    })
}

/// `path` with `suffix` appended to its file name, as SQLite names `-wal` files.
pub(crate) fn sibling_path(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_os_string();
    name.push(suffix);
    PathBuf::from(name)
}

/// A value unique to this creation or restore: the time in nanoseconds and the process id.
pub(crate) fn new_epoch() -> String {
    let nanoseconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .expect("the clock is after 1970")
        .as_nanos();
    format!("{nanoseconds:x}-{:x}", std::process::id())
}

async fn ensure_epoch(writer: &turso::Connection) -> Result<String, Error> {
    writer
        .execute(
            "INSERT OR IGNORE INTO cockpit_database (key, value) VALUES ('epoch', ?1)",
            [new_epoch()],
        )
        .await?;
    let row = writer
        .prepare("SELECT value FROM cockpit_database WHERE key = 'epoch'")
        .await?
        .query_row(())
        .await?;
    Ok(row.get(0)?)
}
