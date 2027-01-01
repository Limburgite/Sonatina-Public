//! The community build ships without trusted update signers.

use super::verify::{key, Key};

/// The publisher's keys: (id, uncompressed P-256 point in hex, as
/// `openssl pkey -pubin -text` prints it). Empty until the publisher has
/// made them: until then the official program shows a newer version and
/// its release page, and installs nothing by itself.
const PUBLISHER: &[(&str, &str)] = &[];

/// Public test vector for the verification suite.
#[cfg(test)]
const TEST_ONLY: &[(&str, &str)] = &[(
    "test-only-openssl",
    "0471d28b4506efd12827caec04f1c69c14dc7c9ed4bb982cb92fabe5da6dedd4c51183ccf9be4b6a63c650caa38cb8101d48a827d21642df52d2a51104fdd45e69",
)];

fn table() -> &'static [(&'static str, &'static str)] {
    #[cfg(test)]
    if !ams_core::channel::is_stable() {
        return TEST_ONLY;
    }
    PUBLISHER
}

/// The keys this build trusts.
pub fn trusted() -> Vec<Key> {
    table().iter().filter_map(|(id, hex)| key(id, hex)).collect()
}

/// The channel a version file must name for this build.
pub fn manifest_channel() -> &'static str {
    if ams_core::channel::is_stable() {
        "stable"
    } else {
        "test"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_key_reads_and_the_test_key_is_never_the_publishers() {
        for (id, hex) in PUBLISHER.iter().chain(TEST_ONLY) {
            assert!(key(id, hex).is_some(), "{id} is not a P-256 public key");
        }
        for (id, hex) in PUBLISHER {
            assert!(!id.starts_with("test"), "{id}");
            assert!(TEST_ONLY.iter().all(|(_, test)| test != hex), "{id} is the test key");
        }
        // This build is not official (tests never are): it trusts the test
        // key and reads test version files.
        assert!(!ams_core::channel::is_stable());
        assert_eq!(trusted().len(), TEST_ONLY.len());
        assert_eq!(manifest_channel(), "test");
    }
}
