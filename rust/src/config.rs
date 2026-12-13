use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};

/// Keychain coordinates for the Admin API key. Shared with the TypeScript build.
const KEYCHAIN_ACCOUNT: &str = "ghosthunter";
const KEYCHAIN_SERVICE: &str = "ghosthunter-admin-key";

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Config {
    #[serde(rename = "siteUrl")]
    pub site_url: String,
}

pub fn config_dir() -> PathBuf {
    match env::var_os("GHOSTHUNTER_HOME") {
        Some(dir) => PathBuf::from(dir),
        None => {
            let home = env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
            home.join(".config").join("ghosthunter")
        }
    }
}

pub fn config_path() -> PathBuf {
    config_dir().join("config.json")
}

pub fn db_path() -> PathBuf {
    match env::var_os("GHOSTHUNTER_DB") {
        Some(p) => PathBuf::from(p),
        None => config_dir().join("index.db"),
    }
}

/// Accepts what a person would actually paste: a bare domain, a URL with a
/// trailing slash, or the admin URL they were already looking at. Keeping only
/// the origin discards `/ghost/`, hash routes, and trailing slashes in one move.
pub fn normalize_site_url(input: &str) -> Result<String> {
    let invalid = || Error::msg("That does not look like a valid site URL.");
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(invalid());
    }
    let lower = trimmed.to_ascii_lowercase();
    let with_scheme = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let url = url::Url::parse(&with_scheme).map_err(|_| invalid())?;
    match url.host_str() {
        Some(h) if !h.is_empty() && !h.contains(' ') => Ok(url.origin().ascii_serialization()),
        _ => Err(invalid()),
    }
}

fn load_config_from(path: &Path) -> Option<Config> {
    // A missing or corrupt file is recoverable by running init again.
    let text = fs::read_to_string(path).ok()?;
    serde_json::from_str(&text).ok()
}

pub fn load_config() -> Option<Config> {
    load_config_from(&config_path())
}

fn save_config_to(dir: &Path, config: &Config) -> Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("config.json");
    let body = format!("{}\n", serde_json::to_string_pretty(config).map_err(|e| Error(e.to_string()))?);

    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).mode(0o600).open(&path)?;
        f.write_all(body.as_bytes())?;
    }
    #[cfg(not(unix))]
    fs::write(&path, body)?;
    Ok(())
}

pub fn save_config(config: &Config) -> Result<()> {
    save_config_to(&config_dir(), config)
}

/// The Admin key, from the environment if set, otherwise the macOS Keychain.
pub fn get_admin_key() -> Option<String> {
    if let Ok(k) = env::var("GHOSTHUNTER_ADMIN_KEY") {
        if !k.is_empty() {
            return Some(k);
        }
    }
    if !cfg!(target_os = "macos") {
        return None;
    }
    let out = Command::new("security")
        .args(["find-generic-password", "-a", KEYCHAIN_ACCOUNT, "-s", KEYCHAIN_SERVICE, "-w"])
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let key = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!key.is_empty()).then_some(key)
}

pub fn set_admin_key(key: &str) -> Result<()> {
    if !cfg!(target_os = "macos") {
        return Err(Error::msg(
            "Storing the key requires macOS. On other platforms set GHOSTHUNTER_ADMIN_KEY instead.",
        ));
    }
    // Passed as an argument list, never through a shell.
    let status = Command::new("security")
        .args(["add-generic-password", "-a", KEYCHAIN_ACCOUNT, "-s", KEYCHAIN_SERVICE, "-w", key, "-U"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(Error::msg("Could not save the key to the Keychain."))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_strips_paths_and_adds_https() {
        let n = |s: &str| normalize_site_url(s).unwrap();
        assert_eq!(n("birchtree.me"), "https://birchtree.me");
        assert_eq!(n("https://birchtree.me/"), "https://birchtree.me");
        assert_eq!(n("https://birchtree.me/ghost/"), "https://birchtree.me");
        assert_eq!(n("https://birchtree.me/ghost/#/dashboard"), "https://birchtree.me");
        assert_eq!(n("  http://localhost:2368  "), "http://localhost:2368");
        assert_eq!(n("localhost:2368"), "https://localhost:2368");
        assert_eq!(n("http://127.0.0.1:2368/ghost/"), "http://127.0.0.1:2368");
    }

    #[test]
    fn normalize_rejects_nonsense() {
        for bad in ["", "   ", "not a url"] {
            assert!(normalize_site_url(bad).unwrap_err().0.contains("site URL"));
        }
    }

    #[test]
    fn config_round_trips_with_owner_only_permissions() {
        let dir = env::temp_dir().join(format!("ghosthunter-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("config.json");
        assert_eq!(load_config_from(&path), None);

        let c = Config { site_url: "https://birchtree.me".into() };
        save_config_to(&dir, &c).unwrap();
        assert_eq!(load_config_from(&path), Some(c));

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(fs::metadata(&path).unwrap().permissions().mode() & 0o777, 0o600);
        }

        fs::write(&path, "{not json").unwrap();
        assert_eq!(load_config_from(&path), None);
        fs::write(&path, r#"{"other": 1}"#).unwrap();
        assert_eq!(load_config_from(&path), None);
        fs::remove_dir_all(&dir).unwrap();
    }
}
