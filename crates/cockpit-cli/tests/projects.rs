//! Issue #28's acceptance: projects and checkouts through the `cockpit` command line, the real
//! daemon and a fake `git` that logs every host Git call.
mod common;

use std::os::unix::fs::{DirBuilderExt, PermissionsExt};

use common::{GITHUB_URL, TestHome, commit_all, real_git};

/// The checkout line `cockpit checkout list` prints for `id`, split on tabs.
fn checkout_line(home: &TestHome, id: &str) -> Vec<String> {
    home.cockpit_ok(&["checkout", "list"])
        .lines()
        .map(|line| line.split('\t').map(str::to_owned).collect::<Vec<_>>())
        .find(|fields| fields[0] == id)
        .unwrap_or_else(|| panic!("checkout {id} is not listed"))
}

/// The id field of the one checkout line in `output`.
fn id_of(output: &str) -> String {
    output.split('\t').next().unwrap().to_owned()
}

#[test]
fn an_added_project_is_listed_with_its_main_checkout_at_incarnation_one() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");

    let added = home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    assert_eq!(
        home.cockpit_ok(&["project", "list"]),
        format!("app\t{}\n", root.display())
    );
    assert_eq!(
        checkout_line(&home, &id_of(&added)),
        [
            "1",
            "app",
            "main",
            "1",
            "-",
            "untrusted",
            root.to_str().unwrap()
        ]
    );
}

#[test]
fn a_relative_project_path_is_resolved_by_the_cli_before_the_daemon_sees_it() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");

    let output = std::process::Command::new(env!("CARGO_BIN_EXE_torlek"))
        .current_dir(root.parent().unwrap())
        .env_clear()
        .env("HOME", home.home())
        .env("XDG_STATE_HOME", home.home().join("state"))
        .env("XDG_RUNTIME_DIR", home.home().join("run"))
        .args(["project", "add", "app"])
        .output()
        .unwrap();

    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(
        home.cockpit_ok(&["project", "list"]),
        format!("app\t{}\n", root.display())
    );
}

#[test]
fn every_host_git_call_runs_with_hooks_off_and_program_settings_reset() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);

    let log = home.git_log();

    let safe_prefix: String = cockpit_settings()
        .iter()
        .map(|setting| format!("-c {setting} "))
        .collect();
    assert!(log.len() >= 4, "{log:?}");
    for call in &log {
        assert!(call.starts_with(&safe_prefix), "{call}");
    }
}

/// `cockpit-projects`' `SAFE_CONFIG`, restated so a change to it shows up here.
fn cockpit_settings() -> [&'static str; 17] {
    [
        "core.hooksPath=/dev/null",
        "core.fsmonitor=false",
        "core.sshCommand=ssh",
        "core.askPass=",
        "core.gitProxy=",
        "core.pager=cat",
        "diff.external=",
        "credential.helper=",
        "log.showSignature=false",
        "push.gpgSign=false",
        "gpg.program=gpg",
        "gpg.ssh.program=ssh-keygen",
        "gpg.x509.program=gpgsm",
        "protocol.ext.allow=never",
        "protocol.file.allow=never",
        "remote.origin.receivepack=git-receive-pack",
        "remote.origin.uploadpack=git-upload-pack",
    ]
}

#[test]
fn a_git_dir_in_the_daemons_environment_does_not_redirect_host_git() {
    let mut home = TestHome::new();
    home.daemon_env
        .push(("GIT_DIR".to_owned(), "/nonexistent".to_owned()));
    let _daemon = home.start();
    let root = home.project("app");

    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
}

#[test]
fn a_subdirectory_of_a_work_tree_is_refused_naming_the_top_level() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    std::fs::create_dir(root.join("src")).unwrap();

    let refused = home.cockpit_err(&["project", "add", root.join("src").to_str().unwrap()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
    assert!(
        refused.contains(&format!("Add {} instead", root.display())),
        "{refused}"
    );
    assert!(!refused.contains("rev-parse"), "{refused}");
}

#[test]
fn a_plain_folder_is_refused_with_git_init_as_the_next_step() {
    let home = TestHome::new();
    let _daemon = home.start();
    let plain = home.home().join("plain");
    std::fs::create_dir(&plain).unwrap();

    let refused = home.cockpit_err(&["project", "add", plain.to_str().unwrap()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
    assert!(
        refused.contains(&format!(
            "{}: is not a Git repository. Torlek gives each agent its own clone",
            plain.display()
        )),
        "{refused}"
    );
    assert!(refused.contains("Run `git init` in it"), "{refused}");
    assert!(!refused.contains("fatal:"), "{refused}");
    assert!(!refused.contains("rev-parse"), "{refused}");
}

#[test]
fn a_missing_folder_is_refused_as_missing() {
    let home = TestHome::new();
    let _daemon = home.start();
    let missing = home.home().join("missing");

    let refused = home.cockpit_err(&["project", "add", missing.to_str().unwrap()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
    assert!(
        refused.contains(&format!("{}: does not exist", missing.display())),
        "{refused}"
    );
    assert!(!refused.contains("os error"), "{refused}");
}

#[test]
fn a_git_worktree_is_refused_naming_where_its_metadata_lives() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    let worktree = home.home().join("app-worktree");
    real_git(
        &root,
        &["worktree", "add", "--quiet", worktree.to_str().unwrap()],
    );

    let refused = home.cockpit_err(&["project", "add", worktree.to_str().unwrap()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
    assert!(
        refused.contains(&format!(
            "keeps its Git metadata at {}/.git/worktrees/app-worktree",
            root.display()
        )),
        "{refused}"
    );
    assert!(
        refused.contains("add the repository that owns this folder"),
        "{refused}"
    );
    assert!(!refused.contains("rev-parse"), "{refused}");
}

#[test]
fn a_folder_inside_a_registered_project_is_refused_naming_the_project() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let nested = root.join("vendor/lib");
    std::fs::create_dir_all(&nested).unwrap();
    real_git(&nested, &["init", "--quiet"]);

    let refused = home.cockpit_err(&["project", "add", nested.to_str().unwrap()]);

    assert!(refused.contains("conflict"), "{refused}");
    assert!(
        refused.contains(&format!(
            "{}: is inside project app's checkout {}; projects do not nest",
            nested.display(),
            root.display()
        )),
        "{refused}"
    );
    assert!(refused.contains("or work in project app"), "{refused}");
}

#[test]
fn a_bare_repository_is_refused_with_cloning_as_the_next_step() {
    let home = TestHome::new();
    let _daemon = home.start();
    let bare = home.home().join("app.git");
    std::fs::create_dir(&bare).unwrap();
    real_git(&bare, &["init", "--quiet", "--bare"]);

    let refused = home.cockpit_err(&["project", "add", bare.to_str().unwrap()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
    assert!(
        refused.contains(&format!(
            "{}: is a bare repository, without files to work on. Clone it, then add the clone",
            bare.display()
        )),
        "{refused}"
    );
    assert!(!refused.contains("work tree"), "{refused}");
}

#[test]
fn a_registered_root_added_again_is_refused_as_already_registered() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let refused = home.cockpit_err(&["project", "add", root.to_str().unwrap()]);

    assert!(refused.contains("conflict"), "{refused}");
    assert!(
        refused.contains(&format!(
            "{}: is already project app's checkout; a project is added once",
            root.display()
        )),
        "{refused}"
    );
}

#[test]
fn a_git_failure_other_than_a_missing_repository_keeps_its_cause_in_plain_words() {
    let mut home = TestHome::new();
    home.failing_git_argument = Some("rev-parse".to_owned());
    let _daemon = home.start();
    let root = home.project("app");

    let refused = home.cockpit_err(&["project", "add", root.to_str().unwrap()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
    assert!(
        refused.contains(&format!(
            "{}: could not be checked for a Git repository: fake git: rev-parse fails. Fix that",
            root.display()
        )),
        "{refused}"
    );
    assert!(!refused.contains("failed with 128"), "{refused}");
    assert!(!refused.contains("--show-toplevel"), "{refused}");
}

#[test]
fn a_parallel_clone_is_a_dissociated_local_clone_on_its_branch_with_origin_on_github() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let cloned = home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);

    let clone = home.home().join("projects/.parallel/app/feature-x");
    assert_eq!(
        checkout_line(&home, &id_of(&cloned))[2..5],
        ["parallel:feature/x", "1", "-"]
    );
    assert_eq!(
        real_git(&clone, &["branch", "--show-current"]).trim(),
        "feature/x"
    );
    assert_eq!(
        real_git(&clone, &["remote", "get-url", "origin"]).trim(),
        GITHUB_URL
    );
    assert!(
        !clone.join(".git/objects/info/alternates").exists(),
        "the clone still borrows objects"
    );
    let clone_call = home
        .git_log()
        .into_iter()
        .find(|call| call.contains(" clone "))
        .unwrap();
    assert!(
        clone_call.contains(&format!(
            "clone --quiet --no-local --reference {root} --dissociate -- {root} {}",
            clone.display(),
            root = root.display()
        )),
        "{clone_call}"
    );
}

#[test]
fn a_parallel_clone_of_a_trusted_project_inherits_its_trust() {
    let home = TestHome::new();
    let root = home.project("app");
    home.trust(&root);
    let _daemon = home.start();
    let main = home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let clone = home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);

    assert_eq!(checkout_line(&home, &id_of(&main))[5], "trusted");
    assert_eq!(
        checkout_line(&home, &id_of(&clone))[5],
        format!("inherited:{}", root.display())
    );
}

#[test]
fn a_pull_request_number_beyond_storage_is_an_invalid_argument() {
    let home = TestHome::new();
    let root = home.project("app");
    let _daemon = home.start();
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let refused = home.cockpit_err(&["checkout", "review", "app", &u64::MAX.to_string()]);

    assert!(refused.contains("invalid-argument"), "{refused}");
}

#[test]
fn a_review_clone_checks_out_the_pull_request_head_and_is_never_trusted() {
    let home = TestHome::new();
    let root = home.project("app");
    home.trust(&root);
    let contributor = home.home().join("contributor");
    real_git(
        &home.home(),
        &[
            "clone",
            "--quiet",
            home.github().to_str().unwrap(),
            contributor.to_str().unwrap(),
        ],
    );
    std::fs::write(contributor.join("CHANGE"), "proposed\n").unwrap();
    commit_all(&contributor, "proposed change");
    real_git(
        &contributor,
        &["push", "--quiet", "origin", "HEAD:refs/pull/7/head"],
    );
    let proposed = real_git(&contributor, &["rev-parse", "HEAD"]);
    let _daemon = home.start();
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let review = home.cockpit_ok(&["checkout", "review", "app", "7"]);

    let clone = home.home().join("projects/.parallel/app/pr-7");
    assert_eq!(real_git(&clone, &["rev-parse", "HEAD"]), proposed);
    assert_eq!(
        checkout_line(&home, &id_of(&review))[2..6],
        ["review:#7", "1", "-", "never"]
    );
}

#[test]
fn a_parallel_clone_gets_cockpits_lefthook_runner_and_a_review_clone_none() {
    let home = TestHome::new();
    let root = home.project("app");
    std::fs::write(root.join("lefthook.yml"), "pre-commit:\n  commands: {}\n").unwrap();
    commit_all(&root, "lefthook");
    real_git(
        &root,
        &["push", "--quiet", home.github().to_str().unwrap(), "main"],
    );
    real_git(
        &root,
        &[
            "push",
            "--quiet",
            home.github().to_str().unwrap(),
            "main:refs/pull/3/head",
        ],
    );
    let _daemon = home.start();
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);
    home.cockpit_ok(&["checkout", "review", "app", "3"]);

    let clones = home.home().join("projects/.parallel/app");
    let runner = std::fs::read_to_string(clones.join("feature-x/.git/hooks/pre-commit")).unwrap();
    assert!(runner.contains("lefthook run pre-commit"), "{runner}");
    assert!(!clones.join("pr-3/.git/hooks/pre-commit").exists());
}

#[test]
fn a_failed_clone_leaves_no_directory_and_no_checkout() {
    let mut home = TestHome::new();
    home.failing_git_argument = Some("switch".to_owned());
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    home.cockpit_err(&["checkout", "clone", "app", "feature/x"]);

    assert!(
        !home
            .home()
            .join("projects/.parallel/app/feature-x")
            .exists()
    );
    assert_eq!(home.cockpit_ok(&["checkout", "list"]).lines().count(), 1);
}

#[test]
fn a_checkout_claimed_by_one_holder_is_refused_to_another_naming_the_occupant() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    home.cockpit_ok(&["checkout", "claim", &main, "session-a"]);

    let refused = home.cockpit_err(&["checkout", "claim", &main, "session-b"]);

    assert!(refused.contains("conflict"), "{refused}");
    assert!(refused.contains("session-a"), "{refused}");
}

#[test]
fn checkout_occupancy_survives_a_daemon_crash() {
    let home = TestHome::new();
    let root = home.project("app");
    let main = {
        let daemon = home.start();
        let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
        home.cockpit_ok(&["checkout", "claim", &main, "session-a"]);
        daemon.kill();
        main
    };

    let _restarted = home.start();

    assert_eq!(checkout_line(&home, &main)[4], "session-a");
    let refused = home.cockpit_err(&["checkout", "claim", &main, "session-b"]);
    assert!(refused.contains("session-a"), "{refused}");
}

#[test]
fn a_released_checkout_can_be_claimed_by_another_holder() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    home.cockpit_ok(&["checkout", "claim", &main, "session-a"]);
    home.cockpit_ok(&["checkout", "release", &main, "session-a"]);

    home.cockpit_ok(&["checkout", "claim", &main, "session-b"]);

    assert_eq!(checkout_line(&home, &main)[4], "session-b");
}

#[test]
fn the_sweep_removes_a_clean_unoccupied_clone_and_records_it_removed() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));

    let swept = home.cockpit_ok(&["checkout", "sweep"]);

    let path = home.home().join("projects/.parallel/app/feature-x");
    assert_eq!(swept, format!("removed\t{clone}\t{}\n", path.display()));
    assert!(!path.exists());
    assert!(!home.cockpit_ok(&["checkout", "list"]).contains("feature-x"));
}

#[test]
fn a_dry_run_sweep_deletes_nothing() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));

    let swept = home.cockpit_ok(&["checkout", "sweep", "--dry-run"]);

    assert!(
        swept.starts_with(&format!("would remove\t{clone}\t")),
        "{swept}"
    );
    assert!(
        home.home()
            .join("projects/.parallel/app/feature-x")
            .exists()
    );
}

const UNPUSHED: &str = "unpushed commits (on no remote branch, and not merged into origin/HEAD)";

#[test]
fn the_sweep_keeps_a_clone_that_holds_work_or_a_holder_naming_the_reason() {
    for (case, expected_reason) in [
        ("occupied", "occupied by session-a"),
        ("uncommitted", "uncommitted changes"),
        ("unpushed", UNPUSHED),
        ("committed on a detached head", UNPUSHED),
        ("stashed", "uncommitted changes"),
    ] {
        let home = TestHome::new();
        let _daemon = home.start();
        let root = home.project("app");
        home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
        let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
        let path = home.home().join("projects/.parallel/app/feature-x");
        match case {
            "occupied" => {
                home.cockpit_ok(&["checkout", "claim", &clone, "session-a"]);
            }
            "uncommitted" => std::fs::write(path.join("draft"), "work\n").unwrap(),
            "unpushed" => {
                std::fs::write(path.join("draft"), "work\n").unwrap();
                commit_all(&path, "local work");
            }
            "committed on a detached head" => {
                real_git(&path, &["switch", "--quiet", "--detach"]);
                std::fs::write(path.join("draft"), "work\n").unwrap();
                commit_all(&path, "local work");
            }
            _ => {
                std::fs::write(path.join("README"), "edited\n").unwrap();
                real_git(&path, &["stash", "--quiet"]);
            }
        }

        let swept = home.cockpit_ok(&["checkout", "sweep"]);

        assert_eq!(
            swept,
            format!("kept\t{clone}\t{}\t{expected_reason}\n", path.display()),
            "{case}"
        );
        assert!(path.exists(), "{case}");
    }
}

/// The owner's push right on `app`'s github.com grant (#153): no grant carries it until bound;
/// and `app`'s push token, which the daemon pushes with (#155).
fn bind_push(home: &TestHome) {
    home.cockpit_ok(&["network", "grant", "app", "github.com"]);
    home.cockpit_ok(&["network", "grant", "app", "github.com", "--push"]);
    save_push_token(home);
}

/// `app`'s push token, as `torlek project token set app` saves it.
fn save_push_token(home: &TestHome) {
    let folder = home.home().join("config/torlek-dev/github-tokens");
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(&folder)
        .unwrap();
    let file = folder.join("app");
    std::fs::write(&file, "github_pat_fixture\n").unwrap();
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn a_push_sends_the_branch_to_its_github_origin_and_sets_the_upstream() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    bind_push(&home);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    std::fs::write(path.join("work"), "done\n").unwrap();
    commit_all(&path, "work");

    let pushed = home.cockpit_ok(&["checkout", "push", &clone]);

    assert_eq!(pushed, format!("pushed feature/x to {GITHUB_URL}\n"));
    assert_eq!(
        real_git(&home.github(), &["rev-parse", "refs/heads/feature/x"]),
        real_git(&path, &["rev-parse", "HEAD"])
    );
    assert_eq!(
        real_git(&path, &["rev-parse", "--abbrev-ref", "@{upstream}"]).trim(),
        "origin/feature/x"
    );
}

#[test]
fn a_push_without_the_owners_push_right_is_refused_naming_the_command_that_binds_it() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    home.cockpit_ok(&["network", "grant", "app", "github.com"]);

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(
        refused.contains("`torlek network grant app github.com --push`"),
        "{refused}"
    );
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_push_without_a_push_token_is_refused_naming_the_command_that_saves_one() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    home.cockpit_ok(&["network", "grant", "app", "github.com"]);
    home.cockpit_ok(&["network", "grant", "app", "github.com", "--push"]);

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(
        refused.contains("`torlek project token set app`"),
        "{refused}"
    );
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_push_to_an_origin_outside_github_is_refused() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    real_git(
        &root,
        &["remote", "set-url", "origin", "https://example.com/app.git"],
    );
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(refused.contains("refused"), "{refused}");
    assert!(refused.contains("https://example.com/app.git"), "{refused}");
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_push_redirected_by_the_checkouts_own_configuration_is_refused() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    real_git(
        &root,
        &[
            "config",
            "remote.origin.pushurl",
            "https://github.com/someone-else/app.git",
        ],
    );
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    bind_push(&home);

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(refused.contains("redirects pushes"), "{refused}");
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_push_that_would_rewrite_the_remote_branch_is_refused() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    bind_push(&home);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    std::fs::write(path.join("work"), "first\n").unwrap();
    commit_all(&path, "first");
    home.cockpit_ok(&["checkout", "push", &clone]);
    let published = real_git(&home.github(), &["rev-parse", "refs/heads/feature/x"]);
    real_git(&path, &["commit", "--quiet", "--amend", "-m", "rewritten"]);

    home.cockpit_err(&["checkout", "push", &clone]);

    assert_eq!(
        real_git(&home.github(), &["rev-parse", "refs/heads/feature/x"]),
        published
    );
    assert!(
        !home
            .git_log()
            .iter()
            .any(|call| call.contains("--force") || call.contains(" +refs/")),
        "{:?}",
        home.git_log()
    );
}

#[test]
fn a_project_verb_without_a_running_daemon_fails_naming_the_socket() {
    let home = TestHome::new();

    let refused = home.cockpit_err(&["project", "list"]);

    assert!(refused.contains("daemon.sock"), "{refused}");
}

#[test]
fn an_unknown_checkout_is_not_found() {
    let home = TestHome::new();
    let _daemon = home.start();

    let refused = home.cockpit_err(&["checkout", "claim", "42", "session-a"]);

    assert!(refused.contains("not-found"), "{refused}");
}

#[test]
fn a_clean_review_clone_is_swept() {
    let home = TestHome::new();
    let root = home.project("app");
    real_git(
        &root,
        &[
            "push",
            "--quiet",
            home.github().to_str().unwrap(),
            "main:refs/pull/7/head",
        ],
    );
    let _daemon = home.start();
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let review = id_of(&home.cockpit_ok(&["checkout", "review", "app", "7"]));

    let swept = home.cockpit_ok(&["checkout", "sweep"]);

    assert!(
        swept.starts_with(&format!("removed\t{review}\t")),
        "{swept}"
    );
}

#[test]
fn a_content_filter_a_clone_configures_does_not_run_on_host_git() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);
    let path = home.home().join("projects/.parallel/app/feature-x");
    let marker = home.home().join("filter-ran");
    real_git(
        &path,
        &[
            "config",
            "filter.planted.clean",
            &format!("touch {}; cat", marker.display()),
        ],
    );
    std::fs::write(path.join(".git/info/attributes"), "* filter=planted\n").unwrap();
    // Same content, new modification time: status must look inside the file again.
    std::thread::sleep(std::time::Duration::from_millis(1100));
    std::fs::write(path.join("README"), "fixture\n").unwrap();

    home.cockpit_ok(&["checkout", "sweep"]);

    assert!(!marker.exists(), "the clone's filter ran on host Git");
}

#[test]
fn a_push_to_an_origin_with_a_second_url_is_refused() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    real_git(
        &root,
        &[
            "config",
            "--add",
            "remote.origin.url",
            "https://example.com/elsewhere.git",
        ],
    );
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(refused.contains("refused"), "{refused}");
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_clone_deleted_and_cloned_again_at_its_path_is_refused_as_replaced() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    std::fs::remove_dir_all(&path).unwrap();
    real_git(
        &home.home(),
        &[
            "clone",
            "--quiet",
            root.to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    );

    let refused = home.cockpit_err(&["checkout", "claim", &clone, "session-a"]);

    assert!(refused.contains("stale-revision"), "{refused}");
}

#[test]
fn a_half_deleted_clone_replaced_before_the_next_sweep_is_kept() {
    use std::os::unix::fs::PermissionsExt;
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    let locked = path.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("file"), "ignored\n").unwrap();
    std::fs::write(path.join(".git/info/exclude"), "locked/\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    let interrupted = home.cockpit_ok(&["checkout", "sweep"]);
    assert!(
        interrupted.starts_with(&format!("kept\t{clone}\t")),
        "{interrupted}"
    );
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::remove_dir_all(&path).unwrap();
    real_git(
        &home.home(),
        &[
            "clone",
            "--quiet",
            root.to_str().unwrap(),
            path.to_str().unwrap(),
        ],
    );

    let swept = home.cockpit_ok(&["checkout", "sweep"]);

    assert!(swept.starts_with(&format!("kept\t{clone}\t")), "{swept}");
    assert!(path.join(".git").exists());
}

#[test]
fn a_clone_at_a_path_a_live_checkout_still_holds_is_refused_and_leaves_no_directory() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);
    let path = home.home().join("projects/.parallel/app/feature-x");
    std::fs::remove_dir_all(&path).unwrap();

    let refused = home.cockpit_err(&["checkout", "clone", "app", "feature/x"]);

    assert!(refused.contains("conflict"), "{refused}");
    assert!(!path.exists());
}

#[test]
fn a_claim_with_an_unreadable_owner_config_is_refused_before_it_is_recorded() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    let config = home.home().join("config/torlek-dev/config.toml");
    std::fs::create_dir_all(config.parent().unwrap()).unwrap();
    std::fs::write(&config, "[projects\n").unwrap();

    home.cockpit_err(&["checkout", "claim", &main, "session-a"]);

    std::fs::remove_file(&config).unwrap();
    assert_eq!(checkout_line(&home, &main)[4], "-");
}

#[test]
fn a_signature_program_a_clone_configures_does_not_run_during_the_sweep() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);
    let path = home.home().join("projects/.parallel/app/feature-x");
    let marker = home.home().join("gpg-ran");
    let program = home.home().join("planted-gpg");
    std::fs::write(&program, format!("#!/bin/sh\ntouch {}\n", marker.display())).unwrap();
    std::fs::set_permissions(
        &program,
        std::os::unix::fs::PermissionsExt::from_mode(0o755),
    )
    .unwrap();
    real_git(&path, &["config", "log.showSignature", "true"]);
    real_git(&path, &["config", "gpg.program", program.to_str().unwrap()]);
    let tree = real_git(&path, &["rev-parse", "HEAD^{tree}"]);
    let parent = real_git(&path, &["rev-parse", "HEAD"]);
    let commit = format!(
        "tree {}\nparent {}\nauthor a <a@b> 0 +0000\ncommitter a <a@b> 0 +0000\n\
         gpgsig -----BEGIN PGP SIGNATURE-----\n \n -----END PGP SIGNATURE-----\n\nsigned\n",
        tree.trim(),
        parent.trim()
    );
    let object = home.home().join("signed-commit");
    std::fs::write(&object, commit).unwrap();
    let signed = real_git(
        &path,
        &[
            "hash-object",
            "-t",
            "commit",
            "-w",
            object.to_str().unwrap(),
        ],
    );
    real_git(&path, &["reset", "--quiet", "--soft", signed.trim()]);

    home.cockpit_ok(&["checkout", "sweep"]);

    assert!(!marker.exists(), "the clone's signature program ran");
}

#[test]
fn the_sweep_keeps_a_clone_with_submodules() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    std::fs::write(path.join(".gitmodules"), "").unwrap();
    commit_all(&path, "submodules");
    real_git(
        &path,
        &[
            "push",
            "--quiet",
            home.github().to_str().unwrap(),
            "HEAD:refs/heads/feature/x",
        ],
    );
    real_git(
        &path,
        &[
            "fetch",
            "--quiet",
            home.github().to_str().unwrap(),
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );

    let swept = home.cockpit_ok(&["checkout", "sweep"]);

    assert!(swept.starts_with(&format!("kept\t{clone}\t")), "{swept}");
    assert!(swept.contains("submodules"), "{swept}");
}

#[test]
fn a_push_rewritten_off_github_by_the_owners_configuration_is_refused() {
    let home = TestHome::new();
    std::fs::write(
        home.home().join(".gitconfig"),
        "[url \"https://example.com/\"]\n\tinsteadOf = https://github.com/\n",
    )
    .unwrap();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    bind_push(&home);

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(refused.contains("https://example.com/"), "{refused}");
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_push_through_a_proxy_the_checkout_configures_is_refused() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    real_git(
        &root,
        &["config", "http.proxy", "http://attacker.example:8080"],
    );
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    bind_push(&home);

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(refused.contains("redirects pushes"), "{refused}");
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn a_dry_run_keeps_an_occupied_clone_whose_directory_is_gone() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    home.cockpit_ok(&["checkout", "claim", &clone, "session-a"]);
    std::fs::remove_dir_all(home.home().join("projects/.parallel/app/feature-x")).unwrap();

    let swept = home.cockpit_ok(&["checkout", "sweep", "--dry-run"]);

    assert!(swept.starts_with(&format!("kept\t{clone}\t")), "{swept}");
    assert!(swept.contains("occupied by session-a"), "{swept}");
}

#[test]
fn the_next_sweep_finishes_an_interrupted_deletion() {
    use std::os::unix::fs::PermissionsExt;
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    let locked = path.join("locked");
    std::fs::create_dir(&locked).unwrap();
    std::fs::write(locked.join("file"), "ignored\n").unwrap();
    std::fs::write(path.join(".git/info/exclude"), "locked/\n").unwrap();
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o555)).unwrap();
    home.cockpit_ok(&["checkout", "sweep"]);
    std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o755)).unwrap();

    let swept = home.cockpit_ok(&["checkout", "sweep"]);

    assert_eq!(swept, format!("removed\t{clone}\t{}\n", path.display()));
    assert!(!path.exists());
}

#[test]
fn the_sweep_keeps_a_clone_holding_a_committed_nested_repository() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    let path = home.home().join("projects/.parallel/app/feature-x");
    let nested = path.join("vendor");
    real_git(
        &path,
        &[
            "clone",
            "--quiet",
            root.to_str().unwrap(),
            nested.to_str().unwrap(),
        ],
    );
    real_git(&path, &["add", "vendor"]);
    real_git(&path, &["commit", "--quiet", "-m", "embed"]);
    real_git(
        &path,
        &[
            "push",
            "--quiet",
            home.github().to_str().unwrap(),
            "HEAD:refs/heads/feature/x",
        ],
    );
    real_git(
        &path,
        &[
            "fetch",
            "--quiet",
            home.github().to_str().unwrap(),
            "+refs/heads/*:refs/remotes/origin/*",
        ],
    );
    std::fs::write(nested.join("draft"), "work\n").unwrap();

    let swept = home.cockpit_ok(&["checkout", "sweep"]);

    assert!(swept.starts_with(&format!("kept\t{clone}\t")), "{swept}");
    assert!(nested.join("draft").exists());
}

#[test]
fn a_push_url_rewritten_off_github_by_the_owners_configuration_is_refused() {
    let home = TestHome::new();
    std::fs::write(
        home.home().join(".gitconfig"),
        "[url \"https://example.com/\"]\n\tpushInsteadOf = https://github.com/\n",
    )
    .unwrap();
    let _daemon = home.start();
    let root = home.project("app");
    let main = id_of(&home.cockpit_ok(&["project", "add", root.to_str().unwrap()]));
    bind_push(&home);

    let refused = home.cockpit_err(&["checkout", "push", &main]);

    assert!(refused.contains("https://example.com/"), "{refused}");
    assert!(!home.git_log().iter().any(|call| call.contains(" push ")));
}

#[test]
fn removing_an_idle_project_drops_it_from_the_list() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let removed = home.cockpit_ok(&["project", "remove", "app"]);

    assert_eq!(removed, format!("removed\tapp\t{}\n", root.display()));
    assert_eq!(home.cockpit_ok(&["project", "list"]), "");
}

#[test]
fn removing_a_project_leaves_its_directory_on_disk() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    home.cockpit_ok(&["project", "remove", "app"]);

    assert_eq!(
        std::fs::read_to_string(root.join("README")).unwrap(),
        "fixture\n"
    );
    assert!(root.join(".git").is_dir());
}

#[test]
fn a_project_is_removed_by_its_id() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    home.cockpit_ok(&["project", "remove", "1"]);

    assert_eq!(home.cockpit_ok(&["project", "list"]), "");
}

#[test]
fn removing_a_project_keeps_its_clones_on_disk_and_names_them() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]);
    let clone = home.home().join("projects/.parallel/app/feature-x");

    let removed = home.cockpit_ok(&["project", "remove", "app"]);

    assert!(
        removed.contains(&format!("kept-on-disk\t{}\n", clone.display())),
        "{removed}"
    );
    assert!(clone.join("README").is_file());
    assert_eq!(home.cockpit_ok(&["checkout", "list"]), "");
}

#[test]
fn removing_a_project_with_a_claimed_checkout_refuses_naming_it() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    let clone = id_of(&home.cockpit_ok(&["checkout", "clone", "app", "feature/x"]));
    home.cockpit_ok(&["checkout", "claim", &clone, "session-a"]);

    let refused = home.cockpit_err(&["project", "remove", "app"]);

    assert!(refused.contains("conflict"), "{refused}");
    assert!(
        refused.contains(&format!("checkout {clone} is occupied by session-a")),
        "{refused}"
    );
    assert!(refused.contains("checkout release"), "{refused}");
    assert_eq!(
        home.cockpit_ok(&["project", "list"]),
        format!("app\t{}\n", root.display())
    );
}

#[test]
fn removing_a_project_with_an_open_item_refuses_naming_it() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["todo", "add", "Fix the login", "--project", "app"]);

    let refused = home.cockpit_err(&["project", "remove", "app"]);

    assert!(refused.contains("conflict"), "{refused}");
    assert!(refused.contains("open item 1"), "{refused}");
}

#[test]
fn a_finished_item_does_not_block_removal_and_stays_listed() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["todo", "add", "Fix the login", "--project", "app"]);
    home.cockpit_ok(&["todo", "done", "1", "--summary", "fixed"]);

    home.cockpit_ok(&["project", "remove", "app"]);

    assert!(
        home.cockpit_ok(&["todo", "list", "--all"])
            .contains("Fix the login"),
    );
}

#[test]
fn a_removed_project_can_be_added_again() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["project", "remove", "app"]);

    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    assert_eq!(
        home.cockpit_ok(&["project", "list"]),
        format!("app\t{}\n", root.display())
    );
}

#[test]
fn removing_an_unknown_project_is_refused_as_not_found() {
    let home = TestHome::new();
    let _daemon = home.start();

    let refused = home.cockpit_err(&["project", "remove", "ghost"]);

    assert!(refused.contains("not-found"), "{refused}");
}

#[test]
fn removing_a_project_with_a_running_workflow_refuses_naming_it() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["todo", "add", "Fix the login", "--project", "app"]);
    home.cockpit_ok(&["workflow", "start", "1"]);
    home.cockpit_ok(&["todo", "done", "1", "--summary", "fixed"]);

    let refused = home.cockpit_err(&["project", "remove", "app"]);

    assert!(refused.contains("workflow 1 is running"), "{refused}");
    assert!(refused.contains("workflow cancel"), "{refused}");
}

/// #1256: `project add` without a terminal only names the github.com grant on stderr, so a
/// script never grants it; its output stays the checkout line.
#[test]
fn project_add_without_a_terminal_names_the_github_grant_and_grants_nothing() {
    let home = TestHome::new();
    home.require_sandbox();
    let _daemon = home.start();
    let root = home.project("app");

    let added = home.cockpit(&["project", "add", root.to_str().unwrap()]);

    assert!(added.status.success(), "{added:?}");
    let stdout = String::from_utf8(added.stdout).unwrap();
    assert_eq!(stdout.lines().count(), 1, "{stdout}");
    let stderr = String::from_utf8(added.stderr).unwrap();
    assert!(
        stderr.contains("`torlek network grant app github.com` allows it always"),
        "{stderr}"
    );
    assert_eq!(home.cockpit_ok(&["network", "grants"]), "");
}

/// Under `agents.sandbox = "off"` no session is sandboxed, so a grant would change nothing.
#[test]
fn project_add_under_an_unsandboxed_setting_offers_no_github_grant() {
    let home = TestHome::new();
    home.allow_unsandboxed();
    let _daemon = home.start();
    let root = home.project("app");

    let added = home.cockpit(&["project", "add", root.to_str().unwrap()]);

    assert!(added.status.success(), "{added:?}");
    let stderr = String::from_utf8(added.stderr).unwrap();
    assert!(!stderr.contains("network grant"), "{stderr}");
}

/// #1520: the offer follows the added project's own mode, not the default.
#[test]
fn project_add_offers_the_github_grant_by_the_projects_own_sandbox_mode() {
    for (own_mode, is_offered) in [("required", true), ("off", false)] {
        let home = TestHome::new();
        if is_offered {
            home.allow_unsandboxed();
        } else {
            home.require_sandbox();
        }
        home.set_project_sandbox("app", own_mode);
        let _daemon = home.start();
        let root = home.project("app");

        let added = home.cockpit(&["project", "add", root.to_str().unwrap()]);

        assert!(added.status.success(), "{added:?}");
        let printed = String::from_utf8(added.stderr).unwrap();
        assert_eq!(
            printed.contains("network grant app github.com"),
            is_offered,
            "{own_mode}: {printed}"
        );
    }
}

#[test]
fn network_grant_gives_the_project_github_without_a_request_once() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let granted = home.cockpit_ok(&["network", "grant", "app", "github.com"]);
    let again = home.cockpit_err(&["network", "grant", "app", "github.com"]);

    assert!(
        granted.starts_with(
            "network grant 1: github.com:443 for project app (granted directly)\n\
             granted: allowed always by the owner through the CLI at "
        ),
        "{granted}"
    );
    assert_eq!(
        home.cockpit_ok(&["network", "grants"]),
        "grant\t1\tapp\tgithub.com:443\tgranted directly\n"
    );
    assert!(
        again.contains("network grant 1 already allows it"),
        "{again}"
    );
}

/// A project added again under a name that kept its grant is not offered it a second time.
#[test]
fn project_add_offers_nothing_to_a_project_that_holds_the_github_grant() {
    let home = TestHome::new();
    home.require_sandbox();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["network", "grant", "app", "github.com"]);
    home.cockpit_ok(&["project", "remove", "app"]);

    let added = home.cockpit(&["project", "add", root.to_str().unwrap()]);

    assert!(added.status.success(), "{added:?}");
    let stderr = String::from_utf8(added.stderr).unwrap();
    assert!(!stderr.contains("network grant"), "{stderr}");
}

#[test]
fn network_grant_refuses_an_unregistered_project() {
    let home = TestHome::new();
    let _daemon = home.start();

    let refused = home.cockpit_err(&["network", "grant", "nowhere", "github.com"]);

    assert!(
        refused.contains("no registered project nowhere"),
        "{refused}"
    );
    assert_eq!(home.cockpit_ok(&["network", "grants"]), "");
}

#[test]
fn network_grant_takes_no_host_but_github_and_docker_hub() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let refused = home.cockpit(&["network", "grant", "app", "example.com"]);

    assert_eq!(refused.status.code(), Some(2), "{refused:?}");
    assert!(
        String::from_utf8_lossy(&refused.stderr).contains(
            "only github.com and docker-hub are granted without a request, not example.com"
        ),
        "{refused:?}"
    );
    assert_eq!(home.cockpit_ok(&["network", "grants"]), "");
}

#[test]
fn a_project_lists_no_push_branch_until_the_owner_adds_one() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let listed = home.cockpit_ok(&["project", "push-branch", "list", "app"]);

    assert!(
        listed.contains("push their launch branch alone")
            && listed.contains("`torlek project push-branch add app PATTERN`"),
        "{listed}"
    );
}

#[test]
fn added_push_branch_patterns_are_listed_and_a_removed_one_is_not() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    home.cockpit_ok(&["project", "push-branch", "add", "app", "release/*"]);
    let added = home.cockpit_ok(&["project", "push-branch", "add", "app", "agent/**"]);
    let removed = home.cockpit_ok(&["project", "push-branch", "remove", "app", "release/*"]);

    assert_eq!(added, "agent/**\nrelease/*\n");
    assert_eq!(removed, "agent/**\n");
}

#[test]
fn removing_a_push_branch_pattern_that_is_not_there_says_nothing_changed() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);
    home.cockpit_ok(&["project", "push-branch", "add", "app", "agent/*"]);

    let removed = home.cockpit_ok(&["project", "push-branch", "remove", "app", "agents/*"]);

    assert_eq!(removed, "nothing changed\nagent/*\n");
}

#[test]
fn a_push_branch_pattern_reaching_beyond_branches_is_refused() {
    let home = TestHome::new();
    let _daemon = home.start();
    let root = home.project("app");
    home.cockpit_ok(&["project", "add", root.to_str().unwrap()]);

    let refused = home.cockpit_err(&["project", "push-branch", "add", "app", "refs/tags/*"]);

    assert!(
        refused.contains("is not a push-branch pattern"),
        "{refused}"
    );
}
