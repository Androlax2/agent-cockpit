//! The runtime probe of an OpenCode version not on `tested-versions.txt` (#732).

use std::path::Path;
use std::time::Duration;

use cockpit_provider_api::{
    Capability, Missing, Probe, ProbeError, command_output, documents_flag, names_missing_from_file,
};

use crate::{
    COMPACTION_BUFFER_SETTING, COMPACTION_RESERVED_SETTING, Generation, LAUNCH_FLAGS,
    OPENCODE_VARIABLES, OPENCODE_VARIABLES_TWO, SERVE_FLAGS_TWO, TUI_FLAGS_TWO,
};

/// How long `opencode --help` may take.
const HELP_DEADLINE: Duration = Duration::from_secs(5);

/// The words that print a help page, and the flags it must document.
type HelpPage = (&'static [&'static str], &'static [&'static str]);

/// What the OpenCode at `program`, running `version`, lacks of what the adapter relies on:
/// each launch flag in `opencode --help` (and, for OpenCode 2's server, in
/// `opencode serve --help`), each environment variable the adapter sets and the
/// compaction reserve setting's name in the program itself. The flags and variables are used
/// by every launch, so a missing one takes away every capability; the setting is used only by
/// a launch with a compaction threshold, so its loss takes away that capability alone (#783).
/// An error when OpenCode cannot be asked or read, which says nothing about the version.
pub fn probe(program: &Path, version: &str) -> Result<Probe, ProbeError> {
    let (helps, variables, setting): (&[HelpPage], &[&str], &str) =
        match Generation::of(Some(version)) {
            Generation::One => (
                &[(&["--help"], &LAUNCH_FLAGS)],
                &OPENCODE_VARIABLES,
                COMPACTION_RESERVED_SETTING,
            ),
            Generation::Two => (
                &[
                    (&["--help"], &TUI_FLAGS_TWO),
                    (&["serve", "--help"], &SERVE_FLAGS_TWO),
                ],
                &OPENCODE_VARIABLES_TWO,
                COMPACTION_BUFFER_SETTING,
            ),
        };
    let mut missing: Vec<Missing> = Vec::new();
    for (arguments, flags) in helps {
        let help = command_output(program, arguments, HELP_DEADLINE)?;
        for flag in *flags {
            if !documents_flag(&help, flag) {
                missing.push(Missing {
                    requirement: format!("flag {flag} in `opencode {}`", arguments.join(" ")),
                    blocks: Capability::ALL.to_vec(),
                });
            }
        }
    }
    let names: Vec<&str> = variables.iter().copied().chain([setting]).collect();
    for name in names_missing_from_file(program, &names)? {
        let (what, blocks) = if name == setting {
            ("setting", vec![Capability::CompactionThreshold])
        } else {
            ("variable", Capability::ALL.to_vec())
        };
        missing.push(Missing {
            requirement: format!("{what} `{name}` in the opencode program"),
            blocks,
        });
    }
    Ok(Probe::new(version, missing))
}
