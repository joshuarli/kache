/// Build version: CI sets KACHE_VERSION from the git tag, local builds use
/// Cargo.toml. Only the leading 'v' is stripped, so a prerelease suffix flows
/// through verbatim (release-candidates publish to crates.io, so the tag — and
/// thus --version — carries the full version, e.g. "v0.5.0-rc.4" -> "0.5.0-rc.4").
pub(crate) const VERSION: &str = strip_leading_v(match option_env!("KACHE_VERSION") {
    Some(v) => v,
    None => env!("CARGO_PKG_VERSION"),
});

/// The version and the sources this binary was built from, as `1.2.3+0f3a…`.
/// A client and a daemon that say the same thing run the same code. The two
/// versions compare as equal, so this alone replaces no daemon.
pub(crate) fn build() -> &'static str {
    static BUILD: std::sync::LazyLock<String> = std::sync::LazyLock::new(|| identity(VERSION, kache_build::SOURCES));
    &BUILD
}

fn identity(version: &str, sources: &str) -> String {
    match sources {
        "" => version.to_string(),
        _ if version.contains('+') => format!("{version}.{sources}"),
        _ => format!("{version}+{sources}"),
    }
}

const fn strip_leading_v(raw: &str) -> &str {
    if raw.len() > 1 && raw.as_bytes()[0] == b'v' {
        raw.split_at(1).1
    } else {
        raw
    }
}

#[cfg(test)]
mod tests {
    use super::{identity, strip_leading_v};

    #[test]
    fn a_build_names_its_version_and_its_sources() {
        assert_eq!(identity("1.2.3-rc.1", "0f"), "1.2.3-rc.1+0f");
        assert_eq!(identity("1.2.3+ci", "0f"), "1.2.3+ci.0f");
        assert_eq!(identity("1.2.3", ""), "1.2.3");
    }

    #[test]
    fn only_one_leading_v_is_stripped_and_the_rest_flows_through() {
        for (raw, stripped) in [
            ("v0.5.0-rc.4", "0.5.0-rc.4"),
            ("0.5.0-rc.4", "0.5.0-rc.4"),
            ("vv1", "v1"),
            ("v", "v"),
            ("", ""),
        ] {
            assert_eq!(strip_leading_v(raw), stripped, "{raw:?}");
        }
    }
}
