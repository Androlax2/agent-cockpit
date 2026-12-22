//! Crash injection: a process that dies mid-transaction leaves its committed work, none of the
//! open transaction, a released single-opener lock and a consistent change capture. A restore
//! killed at any moment leaves the old database whole, the backup, or a refusal to open.
mod common;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use cockpit_turso::{Database, Error, restore};
use common::{TASK_MIGRATIONS, insert_task, scratch_dir, task_titles};

const CRASH_DATABASE_VARIABLE: &str = "COCKPIT_TURSO_CRASH_DATABASE";

/// Runs only as the child of the crash tests: commits two tasks, writes a third inside an open
/// transaction, then aborts the process without unwinding, closing or committing.
#[tokio::test]
async fn crashing_child() {
    let Some(path) = std::env::var_os(CRASH_DATABASE_VARIABLE) else {
        return;
    };
    let database = Database::open(Path::new(&path), &[TASK_MIGRATIONS])
        .await
        .unwrap();
    insert_task(&database, "committed one").await;
    insert_task(&database, "committed two").await;
    let write = database.write().await.unwrap();
    write
        .execute("INSERT INTO tasks (title) VALUES ('open at the crash')", ())
        .await
        .unwrap();
    std::process::abort();
}

fn crash_child_on(path: &Path) {
    let status = Command::new(std::env::current_exe().unwrap())
        .args(["crashing_child", "--exact", "--nocapture"])
        .env(CRASH_DATABASE_VARIABLE, path)
        .status()
        .unwrap();
    assert!(!status.success(), "the child must abort, got {status}");
}

#[tokio::test]
async fn committed_work_survives_a_crash_and_the_open_transaction_does_not() {
    let path = scratch_dir("crash-committed").join("state.db");
    crash_child_on(&path);

    let recovered = Database::open(&path, &[TASK_MIGRATIONS]).await.unwrap();

    assert_eq!(
        task_titles(&recovered).await,
        ["committed one", "committed two"]
    );
}

#[tokio::test]
async fn the_recovered_file_passes_the_integrity_check() {
    let path = scratch_dir("crash-integrity").join("state.db");
    crash_child_on(&path);

    let recovered = Database::open(&path, &[TASK_MIGRATIONS]).await.unwrap();

    let read = recovered.read().await.unwrap();
    let mut rows = read.query("PRAGMA integrity_check", ()).await.unwrap();
    let report: String = rows.next().await.unwrap().unwrap().get(0).unwrap();
    assert_eq!(report, "ok");
}

#[tokio::test]
async fn change_capture_after_a_crash_holds_only_committed_transactions() {
    let path = scratch_dir("crash-changes").join("state.db");
    crash_child_on(&path);
    let recovered = Database::open(&path, &[TASK_MIGRATIONS]).await.unwrap();
    let read = recovered.read().await.unwrap();
    let revision = read.revision().await.unwrap();
    let task_commits: Vec<_> = read
        .commits_after(0, 1000)
        .await
        .unwrap()
        .into_iter()
        .filter(|commit| commit.changes.iter().any(|change| change.table == "tasks"))
        .collect();
    drop(read);

    insert_task(&recovered, "after recovery").await;

    assert_eq!(task_commits.len(), 2);
    let read = recovered.read().await.unwrap();
    let next = read.commits_after(revision, 10).await.unwrap();
    assert_eq!(next.len(), 1);
    assert!(next[0].revision > revision);
}

const RESTORE_TARGET_VARIABLE: &str = "COCKPIT_TURSO_RESTORE_TARGET";

/// Runs only as the child of the restore test: restores `backup.db` beside the target over it.
#[tokio::test]
async fn restoring_child() {
    let Some(target) = std::env::var_os(RESTORE_TARGET_VARIABLE) else {
        return;
    };
    let target = Path::new(&target);
    restore(&target.with_file_name("backup.db"), target)
        .await
        .unwrap();
}

/// Kills real restores at many moments, half of them as soon as the old WAL is set aside. The
/// test inside `src/backup.rs` stops one at that step for certain; this one holds whichever
/// step the kill lands on.
#[tokio::test]
async fn a_restore_killed_at_any_moment_never_loses_commits_silently() {
    for round in 0..24_u64 {
        let dir = scratch_dir(&format!("restore-killed-{round}"));
        let path = dir.join("state.db");
        let database = Database::open(&path, &[TASK_MIGRATIONS]).await.unwrap();
        insert_task(&database, "in the backup").await;
        database.backup_to(&dir.join("backup.db")).await.unwrap();
        insert_task(&database, "in the old file").await;
        database.checkpoint().await.unwrap();
        insert_task(&database, "in the old WAL alone").await;
        drop(database);

        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["restoring_child", "--exact"])
            .env(RESTORE_TARGET_VARIABLE, &path)
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let set_aside = dir.join("state.db-wal.replaced");
        let started = Instant::now();
        let kill_after = Duration::from_millis(round * 2);
        while child.try_wait().unwrap().is_none() {
            let is_due = if round % 2 == 0 {
                set_aside.exists()
            } else {
                started.elapsed() >= kill_after
            };
            if is_due {
                child.kill().unwrap();
                break;
            }
        }
        child.wait().unwrap();

        match Database::open(&path, &[TASK_MIGRATIONS]).await {
            Ok(database) => {
                let titles = task_titles(&database).await;
                // Two titles would be the old file without its WAL.
                assert!(
                    titles == ["in the backup"] || titles.len() == 3,
                    "round {round}: {titles:?}"
                );
            }
            Err(Error::RestoreUnfinished { .. }) => {
                restore(&dir.join("backup.db"), &path).await.unwrap();
                let restored = Database::open(&path, &[TASK_MIGRATIONS]).await.unwrap();
                assert_eq!(
                    task_titles(&restored).await,
                    ["in the backup"],
                    "round {round}"
                );
            }
            Err(other) => panic!("round {round}: {other}"),
        }
    }
}
