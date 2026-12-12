//! Build-time constants.

/// Application version from Cargo.toml.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// GitHub repository (`owner/name`) used for update checks and User-Agent strings.
pub const REPO: &str = "shadesofdeath/lorem";

/// Product name.
pub const NAME: &str = "Lorem";

/// User-Agent for MusicBrainz / LRCLIB (contact URL required by their policies).
pub fn user_agent_with_contact() -> String {
    format!("Lorem/{VERSION} ( https://github.com/{REPO} )")
}

/// Short User-Agent (radio-browser.info).
pub fn user_agent() -> String {
    format!("Lorem/{VERSION}")
}

/// Target architecture label used in package names.
pub fn arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "x64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86"
    }
}
