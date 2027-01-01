//! Community builds use the dev channel by default. Local overrides are enabled.
//! Test signing keys are compiled only into unit tests.

/// `dev`, `test` or `stable`.
pub const CHANNEL: &str = channel(option_env!("SONATINA_CHANNEL"));

/// The build id given by the packaging script, or `local` for any other
/// build.
pub const BUILD: &str = match option_env!("SONATINA_BUILD") {
    Some(build) => build,
    None => "local",
};

const fn same(a: &str, b: &str) -> bool {
    let (a, b) = (a.as_bytes(), b.as_bytes());
    if a.len() != b.len() {
        return false;
    }
    let mut i = 0;
    while i < a.len() {
        if a[i] != b[i] {
            return false;
        }
        i += 1;
    }
    true
}

const fn channel(given: Option<&'static str>) -> &'static str {
    match given {
        None => "dev",
        Some(c) if same(c, "dev") || same(c, "test") || same(c, "stable") => c,
        // A typo must not quietly make an official build a test one.
        Some(_) => panic!("SONATINA_CHANNEL must be dev, test or stable"),
    }
}

/// The official download.
pub const fn is_stable() -> bool {
    same(CHANNEL, "stable")
}

/// Only the dedicated offline test build ships speech and lyric runtimes.
/// This decision is made at compile time. Never affects the stable channel.
pub const fn offline_trial() -> bool {
    same(CHANNEL, "test") && match option_env!("SONATINA_OFFLINE_AI") {
        Some(flag) => same(flag, "1"),
        None => false,
    }
}

/// A developer build: code-swapping overrides and PATH lookups are allowed.
pub const fn is_dev() -> bool {
    same(CHANNEL, "dev")
}

/// An environment variable that swaps code the program runs (a library, a
/// program, a script). Read only in developer builds: in a package the
/// program uses its own components, whatever the environment says.
pub fn dev_override(name: &str) -> Option<std::ffi::OsString> {
    if is_dev() {
        std::env::var_os(name)
    } else {
        None
    }
}

/// "0.1.3", "0.1.3 test 2026-12-13.a1b2c3d" … for the About text and the
/// doctor: the official build shows only its version.
pub fn describe(version: &str) -> String {
    if is_stable() {
        format!("{version} ({BUILD})")
    } else {
        format!("{version} {CHANNEL} {BUILD}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channel_is_one_of_three() {
        assert!(["dev", "test", "stable"].contains(&CHANNEL));
        assert_eq!(channel(None), "dev");
        assert_eq!(channel(Some("stable")), "stable");
        assert!(same("test", "test") && !same("test", "tes") && !same("stable", "stablE"));
    }

    #[test]
    fn overrides_are_read_only_in_developer_builds() {
        std::env::set_var("AMS_CHANNEL_PROBE", "x");
        assert_eq!(dev_override("AMS_CHANNEL_PROBE").is_some(), is_dev());
        std::env::remove_var("AMS_CHANNEL_PROBE");
    }
}
