//! Small helpers for talking to the operating system: finding programs, which Linux
//! this is, and running installer commands in the user's own terminal.

use crate::ui;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// Testing aid: with `SLEEPY_MAIL_SORTER_DRY_INSTALL=1` every install command is printed
/// instead of run, so the wizard can be tested end to end on a real computer safely.
pub const DRY_INSTALL_ENV: &str = "SLEEPY_MAIL_SORTER_DRY_INSTALL";

pub fn dry_install() -> bool {
    std::env::var_os(DRY_INSTALL_ENV).is_some_and(|v| !v.is_empty() && v != "0")
}

/// Find a program in PATH.
pub fn which(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    let exts: Vec<String> = if cfg!(windows) {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".EXE;.CMD;.BAT".into())
            .split(';')
            .map(|s| s.to_lowercase())
            .chain(std::iter::once(String::new()))
            .collect()
    } else {
        vec![String::new()]
    };
    for dir in std::env::split_paths(&path) {
        for ext in &exts {
            let p = dir.join(format!("{name}{ext}"));
            if is_executable(&p) {
                return Some(p);
            }
        }
    }
    None
}

#[cfg(unix)]
pub fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    p.metadata()
        .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
        .unwrap_or(false)
}

#[cfg(not(unix))]
pub fn is_executable(p: &Path) -> bool {
    p.is_file()
}

/// Linux distribution family from /etc/os-release: (ID, ID_LIKE).
pub fn os_release() -> (String, String) {
    let text = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    parse_os_release(&text)
}

pub fn parse_os_release(text: &str) -> (String, String) {
    let get = |key: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{key}=")))
            .map(|v| v.trim().trim_matches('"').to_lowercase())
            .unwrap_or_default()
    };
    (get("ID"), get("ID_LIKE"))
}

pub fn shell_words(program: &str, args: &[String]) -> String {
    std::iter::once(program.to_string())
        .chain(args.iter().map(|a| {
            if a.is_empty()
                || a.contains(|c: char| c.is_whitespace() || "'\"$`\\&|;<>()*?".contains(c))
            {
                format!("'{}'", a.replace('\'', "'\\''"))
            } else {
                a.clone()
            }
        }))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Run a command attached to this terminal (so `sudo` or an installer can ask the user
/// directly; we never see what they type). Prints the command first.
pub fn run_in_terminal(program: &str, args: &[String]) -> Result<()> {
    let line = shell_words(program, args);
    ui::say(&format!("{} {}", ui::mist("Running:"), ui::lilac(&line)));
    if dry_install() {
        ui::info("(test mode: not actually run)");
        return Ok(());
    }
    let status = Command::new(program)
        .args(args)
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .status()
        .with_context(|| format!("could not start {program}"))?;
    if !status.success() {
        bail!("`{line}` did not finish successfully ({status})");
    }
    Ok(())
}

/// Start a program in the background, detached from us (e.g. the Bridge window).
pub fn spawn_detached(program: &str, args: &[String]) -> Result<()> {
    if dry_install() {
        ui::info(&format!(
            "(test mode: would start {})",
            shell_words(program, args)
        ));
        return Ok(());
    }
    Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .with_context(|| format!("could not start {program}"))?;
    Ok(())
}

/// Run a command quietly and return its stdout if it succeeded.
pub fn output_of(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).to_string())
}

/// Open a web page in the default browser.
pub fn open_url(url: &str) {
    let (prog, args): (&str, Vec<String>) = if cfg!(target_os = "macos") {
        ("open", vec![url.into()])
    } else if cfg!(windows) {
        (
            "cmd",
            vec!["/C".into(), "start".into(), String::new(), url.into()],
        )
    } else {
        ("xdg-open", vec![url.into()])
    };
    if which(prog).is_none() || spawn_detached(prog, &args).is_err() {
        ui::info(&format!("Open this page in your browser: {url}"));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn os_release_parsing() {
        let t = "NAME=\"Nobara Linux\"\nID=nobara\nID_LIKE=\"rhel centos fedora\"\n";
        assert_eq!(
            parse_os_release(t),
            ("nobara".into(), "rhel centos fedora".into())
        );
    }

    #[test]
    fn quoting_for_display() {
        assert_eq!(
            shell_words(
                "sudo",
                &["dnf".into(), "install".into(), "/tmp/a b.rpm".into()]
            ),
            "sudo dnf install '/tmp/a b.rpm'"
        );
    }

    #[test]
    fn finds_sh() {
        if cfg!(unix) {
            assert!(which("sh").is_some());
            assert!(which("definitely-not-a-program-xyz").is_none());
        }
    }
}
