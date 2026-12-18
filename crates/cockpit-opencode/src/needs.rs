//! What OpenCode needs from the sandbox (#830) and where it keeps and takes its credentials
//! (#858). Seeded from Greywall's `internal/profiles/agents/opencode.go` at `a9ccc58c`,
//! Apache-2.0: see `crates/cockpit-provider-api/NOTICE-greywall`.

use std::path::Path;

use cockpit_provider_api::{CredentialHeader, Credentials, HomePath, InvalidValue, Needs};

/// The hosts OpenCode reaches: the two model APIs Greywall's profile allowed, and the model
/// catalog OpenCode fetches at start (not in Greywall's profile), since the session's cache
/// starts empty.
pub const HOSTS: [&str; 3] = ["api.openai.com", "api.anthropic.com", "models.dev"];

/// Read from the owner's home: OpenCode's install folder, its program and its packages.
pub const READ: [&str; 1] = ["~/.opencode"];

/// Written into the session's own folders: OpenCode's configuration, cache, data and state,
/// and its terminal UI's data.
pub const WRITE: [&str; 6] = [
    "~/.opencode.json",
    "~/.config/opencode",
    "~/.cache/opencode",
    "~/.local/share/opencode",
    "~/.local/share/opentui",
    "~/.local/state/opencode",
];

/// Where OpenCode stores sign-ins: its providers' keys and logins, its accounts, OpenCode 2's
/// database, which holds both, with the files SQLite keeps recent writes in, and the GitHub
/// Copilot sign-in it reads.
pub const CREDENTIAL_FILES: [&str; 6] = [
    "~/.local/share/opencode/auth.json",
    "~/.local/share/opencode/account.json",
    "~/.local/share/opencode/opencode.db",
    "~/.local/share/opencode/opencode.db-wal",
    "~/.local/share/opencode/opencode.db-shm",
    "~/.config/github-copilot",
];

/// Each provider key variable OpenCode reads, with the header and host that carry it.
pub const CREDENTIAL_BINDINGS: [(&str, CredentialHeader, &[&str]); 2] = [
    (
        "ANTHROPIC_API_KEY",
        CredentialHeader::Named("x-api-key"),
        &["api.anthropic.com"],
    ),
    (
        "OPENAI_API_KEY",
        CredentialHeader::Bearer,
        &["api.openai.com"],
    ),
];

pub fn needs() -> Result<Needs, InvalidValue> {
    Needs::new(&HOSTS, &READ, &WRITE)
}

pub fn credentials() -> Result<Credentials, InvalidValue> {
    Credentials::new(&CREDENTIAL_FILES, &CREDENTIAL_BINDINGS, &needs()?)
}

/// [`needs`], with `program` when it lies elsewhere in the owner's home: the sandbox binds
/// the program it starts, which for OpenCode 2 is Torlek's launcher.
pub(crate) fn needs_with(program: &Path) -> Result<Needs, InvalidValue> {
    let mut needs = needs()?;
    let in_home = std::env::var_os("HOME")
        .and_then(|home| program.strip_prefix(home).ok().map(Path::to_owned));
    if let Some(in_home) = in_home {
        let program = HomePath::new(format!("~/{}", in_home.display()))?;
        if !needs.read.iter().any(|read| read.covers(&program)) {
            needs.read.push(program);
        }
    }
    Ok(needs)
}
