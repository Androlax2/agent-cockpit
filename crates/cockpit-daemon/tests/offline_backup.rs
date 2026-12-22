//! `torlek-daemon backup` and `restore` (#1497), run as processes on an isolated home.

mod candidate;
mod common;

use std::path::Path;

use cockpit_protocol::{Command, Reply};
use common::{GENEROUS, TestHome};

fn path_text(path: &Path) -> &str {
    path.to_str().expect("a UTF-8 path")
}

/// The epoch and one ledger count: what a restore changes and what it must keep.
async fn epoch_and_migrations(home: &TestHome) -> (String, i64) {
    let database = home.open_state().await;
    let read = database.read().await.unwrap();
    let mut rows = read
        .query("SELECT count(*) FROM cockpit_migrations", ())
        .await
        .unwrap();
    let count = rows.next().await.unwrap().unwrap().get(0).unwrap();
    drop(rows);
    drop(read);
    (database.epoch().to_owned(), count)
}

#[tokio::test]
async fn a_restored_backup_brings_back_a_state_the_daemon_serves_under_a_new_epoch() {
    let home = TestHome::new();
    let before = epoch_and_migrations(&home).await;
    let backup = home.home().join("before.db");
    let backed_up = home.run_with(&["backup", path_text(&backup)]);
    assert!(backed_up.status.success(), "{backed_up:?}");
    // What a newer release's migration leaves behind: a schema this daemon refuses.
    let database = home.open_state().await;
    let write = database.write().await.unwrap();
    write
        .execute(
            "INSERT INTO cockpit_migrations (owner, version, sql) VALUES ('sessions', 9999, '')",
            (),
        )
        .await
        .unwrap();
    write.commit().await.unwrap();
    drop(database);
    let refused = home.run_to_exit();
    assert!(!refused.status.success(), "{refused:?}");

    let restored = home.run_with(&["restore", path_text(&backup)]);

    assert!(restored.status.success(), "{restored:?}");
    let after = epoch_and_migrations(&home).await;
    assert_ne!(after.0, before.0);
    assert_eq!(after.1, before.1);
    let _daemon = home.start();
    let connection = home.connect().await;
    assert_eq!(
        connection.request(Command::Ping, GENEROUS).await.unwrap(),
        Reply::Pong
    );
}

#[tokio::test]
async fn both_are_refused_while_the_daemon_runs() {
    let home = TestHome::new();
    let _daemon = home.start();
    let backup = home.home().join("before.db");

    for verb in ["backup", "restore"] {
        let refused = home.run_with(&[verb, path_text(&backup)]);

        assert_eq!(refused.status.code(), Some(1), "{refused:?}");
        let stderr = String::from_utf8_lossy(&refused.stderr);
        assert!(stderr.contains("already open"), "{verb}: {stderr}");
    }
    assert!(!backup.exists());
}
