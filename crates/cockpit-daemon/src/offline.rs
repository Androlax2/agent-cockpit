//! `torlek-daemon backup` and `restore` (#1497): the profile's state database copied while no
//! daemon has it open. The database's single-opener lock refuses both while one does.

use std::path::Path;

use cockpit_config::{Environment, Profile, Sourced};

use crate::{Options, StartError};

/// Copies the closed state database to `destination`, which must not exist. The schema is
/// copied as it is: no migration runs.
pub fn back_up_state(profile: Sourced<Profile>, destination: &Path) -> Result<(), StartError> {
    let database = Options::from_environment(&Environment::from_process(profile))?.database_path();
    runtime()?
        .block_on(cockpit_turso::backup_closed(&database, destination))
        .map_err(StartError::Database)
}

/// Puts `backup` in place of the closed state database, under a new database epoch, so
/// clients read everything again.
pub fn restore_state(profile: Sourced<Profile>, backup: &Path) -> Result<(), StartError> {
    let database = Options::from_environment(&Environment::from_process(profile))?.database_path();
    runtime()?
        .block_on(cockpit_turso::restore(backup, &database))
        .map_err(StartError::Database)
}

fn runtime() -> Result<tokio::runtime::Runtime, StartError> {
    tokio::runtime::Runtime::new().map_err(StartError::Runtime)
}
