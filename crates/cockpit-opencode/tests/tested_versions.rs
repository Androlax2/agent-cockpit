//! The OpenCode tested-versions file the adapter reads (#732).

use cockpit_opencode::{CONFORMANCE_VERSION, CONFORMANCE_VERSION_TWO, TESTED_VERSIONS};
use cockpit_provider_api::parse_tested_versions;

#[test]
fn the_tested_versions_file_is_well_formed() {
    parse_tested_versions(TESTED_VERSIONS).unwrap();
}

#[test]
fn the_fixture_versions_are_tested_versions() {
    let versions = parse_tested_versions(TESTED_VERSIONS).unwrap();

    for version in [CONFORMANCE_VERSION, CONFORMANCE_VERSION_TWO] {
        assert!(versions.contains(&version), "{versions:?}");
    }
}
