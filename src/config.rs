//! `config.toml`: connection details and settings. The Bridge password is NOT in here
//! (see `secrets`).

use crate::paths::{Paths, write_private};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs;

pub const DEFAULT_MODEL: &str = "qwen3:4b-instruct-2507-q4_K_M";
pub const SMALL_MODEL: &str = "qwen3:1.7b";

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Config {
    pub imap: ImapConfig,
    pub sorting: SortingConfig,
    pub ai: AiConfig,
    pub schedule: ScheduleConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ImapConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    /// "starttls" (Bridge default) or "tls" (if Bridge was switched to SSL).
    pub security: String,
    /// SHA-256 of Bridge's certificate (hex, lower case). Empty = not trusted yet.
    pub cert_sha256: String,
    /// Allow a host that is not this computer. Off by default: Bridge only listens locally.
    pub allow_remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct SortingConfig {
    /// Most emails looked at in one run (Bridge can hang on hundreds of fast moves).
    pub max_per_run: usize,
    /// Emails moved per IMAP command.
    pub batch_size: usize,
    /// Newest emails per folder/label used for learning.
    pub train_per_box: usize,
    /// Add labels as well as folders.
    pub use_labels: bool,
    /// Folder names (friendly, e.g. "Receipts") never used as a destination.
    pub exclude_folders: Vec<String>,
    /// Label names never added.
    pub exclude_labels: Vec<String>,
    /// Set once the user has said yes to a preview. Until then nothing moves on its own.
    pub first_run_confirmed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct AiConfig {
    pub enabled: bool,
    pub model: String,
    /// Use this Ollama instead of finding one (e.g. "http://127.0.0.1:11434").
    pub url: String,
    /// Let automatic runs (and `sort --yes`) move emails into folders when only the local
    /// AI picked the folder. Off: those wait as suggestions until you say yes.
    pub auto_move: bool,
    /// Allow an Ollama that is not on this computer (the text of your emails would be
    /// sent to it). Off by default.
    pub allow_remote: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct ScheduleConfig {
    /// off, 15m, 30m, 1h, 6h or daily
    pub interval: String,
}

impl Default for ImapConfig {
    fn default() -> Self {
        Self {
            host: "127.0.0.1".into(),
            port: 1143,
            username: String::new(),
            security: "starttls".into(),
            cert_sha256: String::new(),
            allow_remote: false,
        }
    }
}

impl Default for SortingConfig {
    fn default() -> Self {
        Self {
            max_per_run: 150,
            batch_size: 10,
            train_per_box: 300,
            use_labels: true,
            exclude_folders: Vec::new(),
            exclude_labels: Vec::new(),
            first_run_confirmed: false,
        }
    }
}

impl Default for AiConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            model: DEFAULT_MODEL.into(),
            url: String::new(),
            auto_move: false,
            allow_remote: false,
        }
    }
}

impl Default for ScheduleConfig {
    fn default() -> Self {
        Self {
            interval: "off".into(),
        }
    }
}

impl Config {
    /// Load the config; `Ok(None)` when there isn't one yet.
    pub fn load(paths: &Paths) -> Result<Option<Self>> {
        let file = paths.config_file();
        if !file.exists() {
            return Ok(None);
        }
        let text = fs::read_to_string(&file)
            .with_context(|| format!("could not read {}", file.display()))?;
        let cfg: Config = toml::from_str(&text).with_context(|| {
            format!(
                "{} has a mistake in it. Fix it, or delete it and run `sleepy-mail-sorter setup`",
                file.display()
            )
        })?;
        Ok(Some(cfg.sanitized()))
    }

    pub fn load_or_default(paths: &Paths) -> Result<Self> {
        Ok(Self::load(paths)?.unwrap_or_default())
    }

    pub fn save(&self, paths: &Paths) -> Result<()> {
        let body = toml::to_string_pretty(self)?;
        let text = format!(
            "# Sleepy Mail Sorter settings. The Bridge password is not stored here.\n\
             # Edit by hand if you like; `sleepy-mail-sorter doctor` checks it.\n\n{body}"
        );
        write_private(&paths.config_file(), text.as_bytes())
    }

    /// Keep numbers in a safe range even if someone edits the file by hand.
    fn sanitized(mut self) -> Self {
        let s = &mut self.sorting;
        s.max_per_run = s.max_per_run.clamp(1, 1000);
        s.batch_size = s.batch_size.clamp(1, 50);
        s.train_per_box = s.train_per_box.clamp(10, 2000);
        if self.ai.model.trim().is_empty() {
            self.ai.model = DEFAULT_MODEL.into();
        }
        self.imap.security = match self.imap.security.to_ascii_lowercase().as_str() {
            "tls" | "ssl" => "tls".into(),
            _ => "starttls".into(),
        };
        self.imap.cert_sha256 = normalize_fingerprint(&self.imap.cert_sha256).unwrap_or_default();
        self
    }

    /// Connected = we know who to log in as and which certificate to trust.
    pub fn is_connected(&self) -> bool {
        !self.imap.username.is_empty() && !self.imap.cert_sha256.is_empty()
    }
}

/// "AB:CD:..." or "abcd..." -> 64 lower-case hex chars, or None if it isn't a SHA-256.
pub fn normalize_fingerprint(s: &str) -> Option<String> {
    let hex: String = s
        .chars()
        .filter(|c| !matches!(c, ':' | ' ' | '-'))
        .collect::<String>()
        .to_ascii_lowercase();
    (hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())).then_some(hex)
}

/// 64 hex chars -> "AB:CD:EF:..." for showing to people.
pub fn pretty_fingerprint(hex: &str) -> String {
    hex.as_bytes()
        .chunks(2)
        .map(|c| String::from_utf8_lossy(c).to_ascii_uppercase())
        .collect::<Vec<_>>()
        .join(":")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_defaults() {
        let dir = crate::testutil::temp_dir("config");
        let paths = Paths::for_test(&dir);
        assert!(Config::load(&paths).unwrap().is_none());
        let mut c = Config::default();
        c.imap.username = "me@proton.me".into();
        c.imap.cert_sha256 = "ab".repeat(32);
        c.sorting.exclude_folders = vec!["Old".into()];
        c.save(&paths).unwrap();
        let back = Config::load(&paths).unwrap().unwrap();
        assert_eq!(back, c);
        assert!(back.is_connected());
    }

    #[test]
    fn partial_file_gets_defaults_and_clamps() {
        let dir = crate::testutil::temp_dir("config2");
        let paths = Paths::for_test(&dir);
        fs::write(
            paths.config_file(),
            "[sorting]\nmax_per_run = 999999\n[imap]\nsecurity = \"SSL\"\n",
        )
        .unwrap();
        let c = Config::load(&paths).unwrap().unwrap();
        assert_eq!(c.sorting.max_per_run, 1000);
        assert_eq!(c.sorting.batch_size, 10);
        assert_eq!(c.imap.port, 1143);
        assert_eq!(c.imap.security, "tls");
    }

    #[test]
    fn fingerprints() {
        let raw = "AB:".repeat(31) + "AB";
        assert_eq!(normalize_fingerprint(&raw), Some("ab".repeat(32)));
        assert_eq!(normalize_fingerprint("abc"), None);
        assert_eq!(normalize_fingerprint(&"zz".repeat(32)), None);
        assert!(pretty_fingerprint(&"0a".repeat(32)).starts_with("0A:0A:"));
    }
}
