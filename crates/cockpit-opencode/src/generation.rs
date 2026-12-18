//! OpenCode 1 and OpenCode 2 (#1492). They share the program's name and little else: the
//! launch flags, the server's API, the events and the plugin form all differ, so each part
//! of the adapter that depends on them matches on [`Generation`].

/// The versions the adapter supports, for the sentence that refuses any other.
pub const SUPPORTED_VERSIONS: &str = "1.19 and later 1.x, 2.2 and later 2.x";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Generation {
    One,
    Two,
}

impl Generation {
    /// The generation of `version`; OpenCode 1 when it is unknown.
    pub fn of(version: Option<&str>) -> Generation {
        match version.and_then(major_and_minor) {
            Some((major, _)) if major >= 2 => Generation::Two,
            _ => Generation::One,
        }
    }
}

/// Whether `version` is one of [`SUPPORTED_VERSIONS`]. 2.0 and 2.1 were never read or run.
pub(crate) fn is_supported(version: &str) -> bool {
    match major_and_minor(version) {
        Some((1, minor)) => minor >= 19,
        Some((2, minor)) => minor >= 2,
        _ => false,
    }
}

fn major_and_minor(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split('.').map(|part| part.parse().ok());
    Some((parts.next()??, parts.next()??))
}
