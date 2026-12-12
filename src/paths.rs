//! Where files live. `SLEEPY_MAIL_SORTER_HOME` moves everything (config, data and the
//! password fallback file) into one folder so tests never touch the real set-up.

use anyhow::{Context, Result};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

pub const APP_DIR: &str = "sleepy-mail-sorter";
pub const HOME_ENV: &str = "SLEEPY_MAIL_SORTER_HOME";

#[derive(Debug, Clone)]
pub struct Paths {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    /// Set when `SLEEPY_MAIL_SORTER_HOME` is in use (keeps keyring entries separate too).
    pub home_override: Option<PathBuf>,
}

impl Paths {
    pub fn detect() -> Result<Self> {
        if let Some(dir) = std::env::var_os(HOME_ENV).filter(|v| !v.is_empty()) {
            let dir = absolute(Path::new(&dir))?;
            return Ok(Self {
                config_dir: dir.clone(),
                data_dir: dir.clone(),
                home_override: Some(dir),
            });
        }
        let config = dirs::config_dir().context("could not find your settings folder")?;
        let data = dirs::data_dir().context("could not find your data folder")?;
        Ok(Self {
            config_dir: config.join(APP_DIR),
            data_dir: data.join(APP_DIR),
            home_override: None,
        })
    }

    #[cfg(test)]
    pub fn for_test(dir: &Path) -> Self {
        Self {
            config_dir: dir.to_path_buf(),
            data_dir: dir.to_path_buf(),
            home_override: Some(dir.to_path_buf()),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }
    pub fn secret_file(&self) -> PathBuf {
        self.config_dir.join("secret")
    }
    pub fn model_file(&self) -> PathBuf {
        self.data_dir.join("model.json")
    }
    pub fn runs_file(&self) -> PathBuf {
        self.data_dir.join("runs.jsonl")
    }
    pub fn decided_file(&self) -> PathBuf {
        self.data_dir.join("decided.json")
    }
    /// Folder moves the local AI suggested, waiting for a yes.
    pub fn suggestions_file(&self) -> PathBuf {
        self.data_dir.join("suggestions.json")
    }
    /// The last problem a scheduled run notified about (so it isn't repeated every run).
    pub fn alert_file(&self) -> PathBuf {
        self.data_dir.join("last-alert")
    }
    pub fn lock_file(&self) -> PathBuf {
        self.data_dir.join("lock")
    }
    pub fn log_file(&self) -> PathBuf {
        self.data_dir.join("sorter.log")
    }
    pub fn ollama_dir(&self) -> PathBuf {
        self.data_dir.join("ollama")
    }
    pub fn ollama_bin(&self) -> PathBuf {
        let name = if cfg!(windows) {
            "ollama.exe"
        } else {
            "ollama"
        };
        self.ollama_dir().join("bin").join(name)
    }
    pub fn models_dir(&self) -> PathBuf {
        self.data_dir.join("models")
    }
    pub fn ollama_log(&self) -> PathBuf {
        self.data_dir.join("ollama-serve.log")
    }

    pub fn ensure_dirs(&self) -> Result<()> {
        make_private_dir(&self.config_dir)?;
        make_private_dir(&self.data_dir)?;
        Ok(())
    }
}

fn absolute(p: &Path) -> Result<PathBuf> {
    if p.is_absolute() {
        Ok(p.to_path_buf())
    } else {
        Ok(std::env::current_dir()?.join(p))
    }
}

/// Create a folder only this user can open (0700 on Unix).
pub fn make_private_dir(dir: &Path) -> Result<()> {
    fs::create_dir_all(dir).with_context(|| format!("could not create {}", dir.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

/// Write a file atomically (temp file + rename) and readable only by this user, so a
/// crash never leaves a half-written config or model behind.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        make_private_dir(parent)?;
    }
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    {
        let mut f = open_private(&tmp, true)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path).with_context(|| format!("could not save {}", path.display()))?;
    Ok(())
}

/// Open (create) a file with mode 0600 on Unix. `truncate` false = append.
pub fn open_private(path: &Path, truncate: bool) -> Result<fs::File> {
    let mut opts = fs::OpenOptions::new();
    opts.create(true).write(true);
    if truncate {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let f = opts
        .open(path)
        .with_context(|| format!("could not open {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = f.set_permissions(fs::Permissions::from_mode(0o600));
    }
    Ok(f)
}

/// Append one line to a log file and keep only the last `max_lines` lines.
pub fn append_log(path: &Path, line: &str, max_lines: usize) -> Result<()> {
    {
        let mut f = open_private(path, false)?;
        writeln!(f, "{line}")?;
    }
    let text = fs::read_to_string(path).unwrap_or_default();
    let count = text.lines().count();
    if count > max_lines {
        let kept: Vec<&str> = text.lines().skip(count - max_lines).collect();
        write_private(path, (kept.join("\n") + "\n").as_bytes())?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn home_override_puts_everything_in_one_folder() {
        let dir = std::env::temp_dir().join("sms-paths-test");
        let p = Paths::for_test(&dir);
        assert!(p.config_file().starts_with(&dir));
        assert!(p.secret_file().starts_with(&dir));
        assert!(p.model_file().starts_with(&dir));
        assert!(p.runs_file().starts_with(&dir));
    }

    #[test]
    fn log_is_trimmed() {
        let dir = crate::testutil::temp_dir("log-trim");
        let log = dir.join("x.log");
        for i in 0..30 {
            append_log(&log, &format!("line {i}"), 10).unwrap();
        }
        let text = fs::read_to_string(&log).unwrap();
        assert_eq!(text.lines().count(), 10);
        assert!(text.starts_with("line 20"));
    }

    #[cfg(unix)]
    #[test]
    fn private_files_are_0600() {
        use std::os::unix::fs::PermissionsExt;
        let dir = crate::testutil::temp_dir("perm");
        let f = dir.join("s");
        write_private(&f, b"x").unwrap();
        let mode = fs::metadata(&f).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
    }
}
