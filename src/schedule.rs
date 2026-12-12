//! `schedule`: run `sort --scheduled` automatically. Linux: systemd user timer (or a
//! crontab line to paste); macOS: a LaunchAgent; Windows: a scheduled task.

use crate::config::Config;
use crate::paths::{HOME_ENV, Paths};
use crate::sys;
use crate::ui;
use anyhow::{Context, Result, bail};
use std::path::{Path, PathBuf};

pub const UNIT: &str = "sleepy-mail-sorter";
pub const LAUNCHD_LABEL: &str = "net.thesleepylabs.sleepy-mail-sorter";
pub const WINDOWS_TASK: &str = "Sleepy Mail Sorter";
pub const INTERVALS: [&str; 6] = ["off", "15m", "30m", "1h", "6h", "daily"];

/// Minutes between runs; None for "off".
pub fn minutes(interval: &str) -> Result<Option<u32>> {
    Ok(match interval {
        "off" => None,
        "15m" => Some(15),
        "30m" => Some(30),
        "1h" => Some(60),
        "6h" => Some(360),
        "daily" => Some(1440),
        other => bail!(
            "\"{other}\" isn't a choice. Use one of: {}",
            INTERVALS.join(", ")
        ),
    })
}

pub fn friendly(interval: &str) -> String {
    match interval {
        "off" => "off".into(),
        "15m" => "every 15 minutes".into(),
        "30m" => "every 30 minutes".into(),
        "1h" => "every hour".into(),
        "6h" => "every 6 hours".into(),
        "daily" => "once a day".into(),
        other => other.into(),
    }
}

fn systemd_span(mins: u32) -> String {
    match mins {
        1440 => "1d".into(),
        m if m % 60 == 0 => format!("{}h", m / 60),
        m => format!("{m}min"),
    }
}

fn systemd_escape(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%")
}

/// Quote a path for a systemd Exec line (spaces and quotes escaped).
fn systemd_quote(s: &str) -> String {
    if s.chars()
        .any(|c| c.is_whitespace() || c == '"' || c == '\\' || c == '%')
    {
        format!("\"{}\"", systemd_escape(s))
    } else {
        s.to_string()
    }
}

pub fn systemd_units(exe: &Path, mins: u32, home: Option<&Path>) -> (String, String) {
    let env = match home {
        Some(h) => format!(
            "Environment=\"{}\"\n",
            systemd_escape(&format!("{HOME_ENV}={}", h.display()))
        ),
        None => String::new(),
    };
    let service = format!(
        "[Unit]\n\
         Description=Sleepy Mail Sorter: sort the Proton Mail Inbox\n\
         Documentation=https://github.com/TheSleepyLabs/sleepy-mail-sorter\n\n\
         [Service]\n\
         Type=oneshot\n\
         {env}\
         ExecStart={} sort --scheduled\n\
         Nice=10\n\
         TimeoutStartSec=30min\n",
        systemd_quote(&exe.display().to_string())
    );
    let timer = format!(
        "[Unit]\n\
         Description=Run Sleepy Mail Sorter {}\n\n\
         [Timer]\n\
         OnBootSec=5min\n\
         OnUnitActiveSec={}\n\
         Persistent=true\n\n\
         [Install]\n\
         WantedBy=timers.target\n",
        friendly_mins(mins),
        systemd_span(mins)
    );
    (service, timer)
}

fn friendly_mins(mins: u32) -> String {
    match mins {
        1440 => "once a day".into(),
        60 => "every hour".into(),
        m if m % 60 == 0 => format!("every {} hours", m / 60),
        m => format!("every {m} minutes"),
    }
}

pub fn cron_line(exe: &Path, mins: u32, home: Option<&Path>) -> String {
    let when = match mins {
        1440 => "0 9 * * *".to_string(),
        60 => "0 * * * *".to_string(),
        m if m % 60 == 0 => format!("0 */{} * * *", m / 60),
        m => format!("*/{m} * * * *"),
    };
    let env = home
        .map(|h| format!("{HOME_ENV}='{}' ", h.display()))
        .unwrap_or_default();
    format!(
        "{when} {env}'{}' sort --scheduled >/dev/null 2>&1",
        exe.display()
    )
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

pub fn launchd_plist(exe: &Path, mins: u32, home: Option<&Path>) -> String {
    let env = match home {
        Some(h) => format!(
            "  <key>EnvironmentVariables</key>\n  <dict>\n    <key>{HOME_ENV}</key>\n    <string>{}</string>\n  </dict>\n",
            xml_escape(&h.display().to_string())
        ),
        None => String::new(),
    };
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
<plist version=\"1.0\">\n<dict>\n\
  <key>Label</key>\n  <string>{LAUNCHD_LABEL}</string>\n\
  <key>ProgramArguments</key>\n  <array>\n    <string>{}</string>\n    <string>sort</string>\n    <string>--scheduled</string>\n  </array>\n\
{env}\
  <key>StartInterval</key>\n  <integer>{}</integer>\n\
  <key>RunAtLoad</key>\n  <false/>\n\
</dict>\n</plist>\n",
        xml_escape(&exe.display().to_string()),
        mins * 60
    )
}

pub fn schtasks_args(exe: &Path, mins: u32) -> Vec<String> {
    let (sc, mo) = match mins {
        1440 => ("DAILY", 1),
        m if m >= 60 => ("HOURLY", m / 60),
        m => ("MINUTE", m),
    };
    vec![
        "/Create".into(),
        "/F".into(),
        "/SC".into(),
        sc.into(),
        "/MO".into(),
        mo.to_string(),
        "/TN".into(),
        WINDOWS_TASK.into(),
        "/TR".into(),
        schtasks_command(exe),
    ]
}

/// The task's command line. `conhost.exe --headless` (Windows 10 21H2+ and 11, no admin
/// needed) runs it without a console window flashing up every time. schtasks only takes
/// 261 characters, so a very long install path falls back to running it directly.
pub fn schtasks_command(exe: &Path) -> String {
    let hidden = format!(
        "conhost.exe --headless \"{}\" sort --scheduled",
        exe.display()
    );
    if hidden.chars().count() <= 261 {
        hidden
    } else {
        format!("\"{}\" sort --scheduled", exe.display())
    }
}

fn systemd_user_dir() -> Option<PathBuf> {
    dirs::config_dir().map(|d| d.join("systemd").join("user"))
}

fn has_systemd() -> bool {
    Path::new("/run/systemd/system").exists() && sys::which("systemctl").is_some()
}

fn launchd_plist_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| {
        h.join("Library/LaunchAgents")
            .join(format!("{LAUNCHD_LABEL}.plist"))
    })
}

fn this_exe() -> Result<PathBuf> {
    let exe = std::env::current_exe().context("can't find this program's own path")?;
    Ok(exe.canonicalize().unwrap_or(exe))
}

/// Run a command (or, in a dry run, just print it).
fn run(dry: bool, prog: &str, args: &[&str]) -> Result<()> {
    let line = sys::shell_words(
        prog,
        &args.iter().map(|s| s.to_string()).collect::<Vec<_>>(),
    );
    if dry {
        ui::say(&format!("  {} {}", ui::mist("would run:"), ui::moon(&line)));
        return Ok(());
    }
    ui::debug(&format!("running {line}"));
    let out = std::process::Command::new(prog)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .with_context(|| format!("couldn't run {prog}"))?;
    if !out.status.success() {
        bail!(
            "`{line}` failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(())
}

fn write_file(dry: bool, path: &Path, text: &str) -> Result<()> {
    if dry {
        ui::say(&format!(
            "  {} {}",
            ui::mist("would write:"),
            ui::lilac(&path.display().to_string())
        ));
        for line in text.lines() {
            ui::say(&format!("    {}", ui::moon(line)));
        }
        return Ok(());
    }
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(path, text).with_context(|| format!("couldn't write {}", path.display()))
}

fn remove_file(dry: bool, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    if dry {
        ui::say(&format!(
            "  {} {}",
            ui::mist("would delete:"),
            ui::lilac(&path.display().to_string())
        ));
        return Ok(());
    }
    std::fs::remove_file(path).with_context(|| format!("couldn't delete {}", path.display()))
}

/// Turn the schedule on/off/change it. Saves the choice in the config (not in a dry run).
pub fn set(paths: &Paths, cfg: &mut Config, interval: &str, dry: bool) -> Result<()> {
    let mins = minutes(interval)?;
    let exe = this_exe()?;
    let home = paths.home_override.as_deref();
    if dry {
        ui::info(&format!(
            "Dry run: this is what `schedule {interval}` would do. Nothing is changed."
        ));
    }
    if mins.is_some() && !cfg.sorting.first_run_confirmed {
        ui::warn(
            "Automatic runs won't change anything until you've run `sleepy-mail-sorter sort` once \
             and said yes to the plan.",
        );
    }
    if cfg!(unix) && !cfg!(target_os = "macos") {
        if !has_systemd() {
            match mins {
                Some(m) => {
                    ui::info(
                        "This computer doesn't use systemd. Add this line with `crontab -e` instead:",
                    );
                    ui::say(&format!("  {}", ui::moon(&cron_line(&exe, m, home))));
                }
                None => ui::info(
                    "This computer doesn't use systemd: remove the sleepy-mail-sorter line with `crontab -e`.",
                ),
            }
        } else {
            let dir = systemd_user_dir().context("can't find your config folder")?;
            let service = dir.join(format!("{UNIT}.service"));
            let timer = dir.join(format!("{UNIT}.timer"));
            match mins {
                Some(m) => {
                    let (s, t) = systemd_units(&exe, m, home);
                    write_file(dry, &service, &s)?;
                    write_file(dry, &timer, &t)?;
                    run(dry, "systemctl", &["--user", "daemon-reload"])?;
                    run(
                        dry,
                        "systemctl",
                        &["--user", "enable", "--now", &format!("{UNIT}.timer")],
                    )?;
                    // enable --now doesn't restart an already-running timer with new settings.
                    run(
                        dry,
                        "systemctl",
                        &["--user", "restart", &format!("{UNIT}.timer")],
                    )?;
                }
                None => {
                    // Nothing installed: nothing to tell systemd.
                    if timer.exists() || service.exists() {
                        let _ = run(
                            dry,
                            "systemctl",
                            &["--user", "disable", "--now", &format!("{UNIT}.timer")],
                        );
                        remove_file(dry, &timer)?;
                        remove_file(dry, &service)?;
                        run(dry, "systemctl", &["--user", "daemon-reload"])?;
                    }
                }
            }
        }
    } else if cfg!(target_os = "macos") {
        let plist = launchd_plist_path().context("can't find your home folder")?;
        let p = plist.display().to_string();
        if plist.exists() || dry {
            let _ = run(dry, "launchctl", &["unload", "-w", &p]);
        }
        match mins {
            Some(m) => {
                write_file(dry, &plist, &launchd_plist(&exe, m, home))?;
                run(dry, "launchctl", &["load", "-w", &p])?;
            }
            None => remove_file(dry, &plist)?,
        }
    } else if cfg!(windows) {
        match mins {
            Some(m) => {
                let args = schtasks_args(&exe, m);
                run(
                    dry,
                    "schtasks",
                    &args.iter().map(String::as_str).collect::<Vec<_>>(),
                )?;
            }
            None => {
                let _ = run(dry, "schtasks", &["/Delete", "/F", "/TN", WINDOWS_TASK]);
            }
        }
    } else {
        bail!("I don't know how to schedule tasks on this system.");
    }
    if dry {
        return Ok(());
    }
    cfg.schedule.interval = interval.to_string();
    cfg.save(paths)?;
    match mins {
        Some(_) => ui::ok(&format!(
            "Automatic sorting is on: {}. Runs are logged in {}.",
            friendly(interval),
            paths.log_file().display()
        )),
        None => ui::ok("Automatic sorting is off."),
    }
    Ok(())
}

pub fn status_line(cfg: &Config) -> String {
    let i = &cfg.schedule.interval;
    if i == "off" {
        return "off".into();
    }
    let how = if cfg!(target_os = "macos") {
        "LaunchAgent"
    } else if cfg!(windows) {
        "scheduled task"
    } else if has_systemd() {
        "systemd timer"
    } else {
        "cron"
    };
    format!("{} ({how})", friendly(i))
}

/// A problem with the installed schedule, if any (for `doctor`).
pub fn check(cfg: &Config) -> Option<String> {
    if cfg.schedule.interval == "off" {
        return None;
    }
    if cfg!(target_os = "linux") && has_systemd() {
        let timer = systemd_user_dir()?.join(format!("{UNIT}.timer"));
        if !timer.exists() {
            return Some("Automatic sorting is set, but its timer file is missing".into());
        }
        let state = sys::output_of(
            "systemctl",
            &["--user", "is-active", &format!("{UNIT}.timer")],
        )
        .unwrap_or_default();
        if state.trim() != "active" {
            return Some(format!(
                "The timer isn't running (systemd says \"{}\")",
                state.trim()
            ));
        }
    } else if cfg!(target_os = "macos") && !launchd_plist_path()?.exists() {
        return Some("Automatic sorting is set, but its LaunchAgent is missing".into());
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn intervals() {
        assert_eq!(minutes("off").unwrap(), None);
        assert_eq!(minutes("15m").unwrap(), Some(15));
        assert_eq!(minutes("daily").unwrap(), Some(1440));
        assert!(minutes("5m").is_err());
        assert_eq!(systemd_span(15), "15min");
        assert_eq!(systemd_span(60), "1h");
        assert_eq!(systemd_span(360), "6h");
        assert_eq!(systemd_span(1440), "1d");
    }

    #[test]
    fn unit_files() {
        let (s, t) = systemd_units(
            Path::new("/srv/a b/bin/sleepy-mail-sorter"),
            15,
            Some(Path::new("/tmp/x")),
        );
        assert!(s.contains("ExecStart=\"/srv/a b/bin/sleepy-mail-sorter\" sort --scheduled"));
        assert!(s.contains("Environment=\"SLEEPY_MAIL_SORTER_HOME=/tmp/x\""));
        assert!(
            t.contains("OnBootSec=5min")
                && t.contains("OnUnitActiveSec=15min")
                && t.contains("Persistent=true")
        );
        assert!(t.contains("WantedBy=timers.target"));
    }

    #[test]
    fn other_systems() {
        let exe = Path::new("/usr/local/bin/sleepy-mail-sorter");
        assert_eq!(
            cron_line(exe, 15, None),
            "*/15 * * * * '/usr/local/bin/sleepy-mail-sorter' sort --scheduled >/dev/null 2>&1"
        );
        assert!(cron_line(exe, 360, None).starts_with("0 */6 * * *"));
        let p = launchd_plist(exe, 30, None);
        assert!(p.contains("<integer>1800</integer>") && p.contains(LAUNCHD_LABEL));
        let w = schtasks_args(Path::new("C:\\x\\s.exe"), 15);
        assert_eq!(w[2..6], ["/SC", "MINUTE", "/MO", "15"]);
        let w = schtasks_args(Path::new("C:\\x\\s.exe"), 360);
        assert_eq!(w[2..6], ["/SC", "HOURLY", "/MO", "6"]);
        assert_eq!(
            w[9],
            "conhost.exe --headless \"C:\\x\\s.exe\" sort --scheduled"
        );
        let long = format!("C:\\{}\\s.exe", "x".repeat(260));
        assert!(schtasks_command(Path::new(&long)).starts_with('"'));
    }
}
