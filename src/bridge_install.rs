//! Installing Proton Mail Bridge: Proton's official package, signature checked in Rust
//! before anything is installed. The install command itself (sudo dnf/apt, brew,
//! winget...) runs in the user's own terminal, so they type their own password and this
//! program never sees it.

use crate::cli::InstallBridgeArgs;
use crate::net::{self, BROWSER_UA};
use crate::paths::Paths;
use crate::signature;
use crate::sys::{self, which};
use crate::ui;
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use std::path::{Path, PathBuf};

pub const FEED_URL: &str = "https://proton.me/download/current_version_linux.json";
pub const FLATPAK_ID: &str = "ch.protonmail.protonmail-bridge";
const MAC_DMG: &str = "https://proton.me/download/bridge/Bridge-Installer.dmg";
const WIN_EXE: &str = "https://proton.me/download/bridge/Bridge-Installer.exe";
const SIG_LIMIT: u64 = 64 * 1024;

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Feed {
    pub version: String,
    #[serde(default)]
    pub rpm_file: String,
    #[serde(default)]
    pub deb_file: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinuxPkg {
    Rpm,
    Deb,
}

/// How Bridge would be installed on this computer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Plan {
    /// Download Proton's .rpm/.deb, verify, then `sudo <tool> install ./file`.
    Package {
        pkg: LinuxPkg,
        tool: Vec<String>,
    },
    /// Arch: Bridge is in the official repo (`sudo pacman -S protonmail-bridge`).
    Pacman,
    /// Other Linux: community Flathub build.
    Flatpak,
    Brew,
    MacDmg,
    Winget,
    WinExe,
    /// Nothing we can do automatically.
    Manual,
}

/// Is Bridge already installed? Returns a description of where.
pub fn detect_installed() -> Option<String> {
    for name in ["protonmail-bridge", "proton-bridge"] {
        if let Some(p) = which(name) {
            return Some(p.display().to_string());
        }
    }
    if cfg!(target_os = "linux") {
        for p in [
            "/usr/bin/protonmail-bridge",
            "/usr/lib/protonmail/bridge/bridge",
        ] {
            if Path::new(p).exists() {
                return Some(p.into());
            }
        }
        if which("flatpak").is_some() && sys::output_of("flatpak", &["info", FLATPAK_ID]).is_some()
        {
            return Some(format!("Flatpak {FLATPAK_ID}"));
        }
    }
    if cfg!(target_os = "macos") {
        let app = "/Applications/Proton Mail Bridge.app";
        if Path::new(app).exists() {
            return Some(app.into());
        }
    }
    if cfg!(windows) {
        for var in ["ProgramFiles", "ProgramFiles(x86)", "LOCALAPPDATA"] {
            if let Some(base) = std::env::var_os(var) {
                let p = PathBuf::from(base)
                    .join("Proton AG")
                    .join("Proton Mail Bridge");
                if p.exists() {
                    return Some(p.display().to_string());
                }
            }
        }
    }
    None
}

/// Choose the install method for a Linux distribution.
pub fn linux_plan(id: &str, id_like: &str, has: impl Fn(&str) -> bool) -> Plan {
    let family = format!("{id} {id_like}");
    let is = |names: &[&str]| family.split_whitespace().any(|w| names.contains(&w));
    if is(&["arch", "manjaro", "endeavouros"]) && has("pacman") {
        return Plan::Pacman;
    }
    if is(&["fedora", "rhel", "centos", "nobara", "rocky", "almalinux"]) && has("dnf") {
        return Plan::Package {
            pkg: LinuxPkg::Rpm,
            tool: vec!["dnf".into(), "install".into()],
        };
    }
    if is(&[
        "opensuse",
        "suse",
        "opensuse-tumbleweed",
        "opensuse-leap",
        "sles",
    ]) && has("zypper")
    {
        return Plan::Package {
            pkg: LinuxPkg::Rpm,
            tool: vec!["zypper".into(), "install".into()],
        };
    }
    if is(&[
        "debian",
        "ubuntu",
        "linuxmint",
        "pop",
        "elementary",
        "zorin",
    ]) && has("apt")
    {
        return Plan::Package {
            pkg: LinuxPkg::Deb,
            tool: vec!["apt".into(), "install".into()],
        };
    }
    if has("flatpak") {
        return Plan::Flatpak;
    }
    Plan::Manual
}

pub fn plan_for_this_computer() -> Plan {
    let has = |p: &str| which(p).is_some();
    if cfg!(target_os = "linux") {
        let (id, like) = sys::os_release();
        linux_plan(&id, &like, has)
    } else if cfg!(target_os = "macos") {
        if has("brew") {
            Plan::Brew
        } else {
            Plan::MacDmg
        }
    } else if cfg!(windows) {
        if has("winget") {
            Plan::Winget
        } else {
            Plan::WinExe
        }
    } else {
        Plan::Manual
    }
}

pub fn fetch_feed() -> Result<Feed> {
    let agent = net::web_agent(BROWSER_UA);
    net::get_json(&agent, FEED_URL).context("could not read Proton's Bridge version list")
}

fn package_url(feed: &Feed, pkg: LinuxPkg) -> Result<&str> {
    let url = match pkg {
        LinuxPkg::Rpm => &feed.rpm_file,
        LinuxPkg::Deb => &feed.deb_file,
    };
    if !url.starts_with("https://proton.me/") {
        bail!("Proton's version list has an unexpected download address ({url:?}); stopping");
    }
    Ok(url)
}

fn file_name_of(url: &str) -> Result<String> {
    let name = url.rsplit('/').next().unwrap_or_default();
    if name.is_empty() || name.contains("..") || name.contains('\\') {
        bail!("unexpected file name in {url}");
    }
    Ok(name.to_string())
}

/// Download `url` and `url.sig` into `dir`, verify the signature with Proton's built-in
/// key. A file that fails the check is deleted so it can't be installed by mistake.
pub fn download_verified(url: &str, dir: &Path, what: &str) -> Result<PathBuf> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {}", dir.display()))?;
    let agent = net::web_agent(BROWSER_UA);
    let file = dir.join(file_name_of(url)?);
    ui::info(&format!("Downloading {what} from {url}"));
    let sha = net::download(&agent, url, &file, what)?;
    let size = std::fs::metadata(&file).map(|m| m.len()).unwrap_or(0);
    ui::ok(&format!(
        "Downloaded {} ({})",
        file.display(),
        ui::human_bytes(size)
    ));
    ui::debug(&format!("sha256 {sha}"));
    let sig_url = format!("{url}.sig");
    let sig =
        net::get_bytes(&agent, &sig_url, SIG_LIMIT).context("could not download the signature")?;
    std::fs::write(dir.join(format!("{}.sig", file_name_of(url)?)), &sig)?;
    ui::info(
        "Checking Proton's signature (key D51E 64D3 E63E DC3E EF78 64CE E2C7 5D68 E623 4B07)...",
    );
    if let Err(e) = signature::verify_bridge_file(&file, &sig) {
        let _ = std::fs::remove_file(&file);
        bail!(
            "{e}. The download did not match Proton's signature, so it was deleted and \
             nothing was installed. Try again later; if it keeps happening, tell The Sleepy Labs."
        );
    }
    ui::ok("Signature is good: this is Proton's genuine package.");
    Ok(file)
}

fn pick_pkg(choice: &str, plan: &Plan) -> Result<LinuxPkg> {
    match choice {
        "rpm" => Ok(LinuxPkg::Rpm),
        "deb" => Ok(LinuxPkg::Deb),
        "auto" => Ok(match plan {
            Plan::Package { pkg, .. } => *pkg,
            _ => LinuxPkg::Rpm,
        }),
        other => Err(anyhow!(
            "--package must be auto, rpm or deb (not {other:?})"
        )),
    }
}

pub fn paid_plan_note() {
    ui::info(
        "Note: Proton Mail Bridge only works with a paid Proton plan (for example Mail Plus or \
         Unlimited). Free accounts can't use it.",
    );
}

/// `install-bridge` (and wizard step 1). Returns true if Bridge is (now) installed.
pub fn run(paths: &Paths, args: &InstallBridgeArgs) -> Result<bool> {
    let plan = plan_for_this_computer();
    if let Some(dir) = &args.download_only {
        let feed = fetch_feed()?;
        let pkg = pick_pkg(&args.package, &plan)?;
        ui::info(&format!("Latest Bridge for Linux: {}", feed.version));
        let file = download_verified(package_url(&feed, pkg)?, dir, "Proton Mail Bridge")?;
        ui::ok(&format!(
            "Saved and verified: {} (nothing was installed)",
            file.display()
        ));
        return Ok(false);
    }
    if let Some(where_) = detect_installed() {
        ui::ok(&format!(
            "Proton Mail Bridge is already installed ({where_})."
        ));
        return Ok(true);
    }
    paid_plan_note();
    install(paths, &plan, args)
}

fn ask_to_run(what: &str, args: &InstallBridgeArgs) -> Result<bool> {
    if !ui::interactive() {
        // The installer needs the user's own password typed into a terminal.
        return Err(ui::NeedsInput(format!(
            "Installing Bridge needs you at the terminal ({what}). Run \
             `sleepy-mail-sorter install-bridge` in a terminal window."
        ))
        .into());
    }
    ui::confirm(
        &format!("Install Proton Mail Bridge now ({what})?"),
        true,
        args.yes,
        "",
    )
}

fn install(paths: &Paths, plan: &Plan, args: &InstallBridgeArgs) -> Result<bool> {
    let downloads = paths.data_dir.join("downloads");
    match plan {
        Plan::Package { pkg, tool } => {
            let feed = fetch_feed()?;
            ui::info(&format!(
                "I'll download Proton's official {} package (version {}), check its signature, then \
                 install it with {}. Your computer will ask for YOUR password (sudo); I never see it.",
                if *pkg == LinuxPkg::Rpm {
                    ".rpm"
                } else {
                    ".deb"
                },
                feed.version,
                tool[0]
            ));
            if !ask_to_run(&format!("sudo {}", tool.join(" ")), args)? {
                return Ok(false);
            }
            let file =
                download_verified(package_url(&feed, *pkg)?, &downloads, "Proton Mail Bridge")?;
            let mut a: Vec<String> = tool.clone();
            a.push(file.display().to_string());
            let res = sys::run_in_terminal("sudo", &a);
            let _ = std::fs::remove_file(&file);
            res?;
        }
        Plan::Pacman => {
            ui::info("On Arch, Bridge is in the official repository.");
            if !ask_to_run("sudo pacman -S protonmail-bridge", args)? {
                return Ok(false);
            }
            sys::run_in_terminal(
                "sudo",
                &["pacman".into(), "-S".into(), "protonmail-bridge".into()],
            )?;
        }
        Plan::Flatpak => {
            ui::warn(
                "Proton doesn't make a package for this Linux. There is a COMMUNITY build on \
                 Flathub (not made or supported by Proton; it repackages Proton's .deb).",
            );
            if !ask_to_run(
                "flatpak install --user flathub ch.protonmail.protonmail-bridge",
                args,
            )? {
                return Ok(false);
            }
            sys::run_in_terminal(
                "flatpak",
                &[
                    "remote-add",
                    "--user",
                    "--if-not-exists",
                    "flathub",
                    "https://dl.flathub.org/repo/flathub.flatpakrepo",
                ]
                .map(String::from),
            )?;
            sys::run_in_terminal(
                "flatpak",
                &["install", "--user", "flathub", FLATPAK_ID].map(String::from),
            )?;
        }
        Plan::Brew => {
            if !ask_to_run("brew install --cask proton-mail-bridge", args)? {
                return Ok(false);
            }
            sys::run_in_terminal(
                "brew",
                &["install", "--cask", "proton-mail-bridge"].map(String::from),
            )?;
        }
        Plan::MacDmg => {
            if !ask_to_run("download Proton's installer and open it", args)? {
                return Ok(false);
            }
            let file = download_verified(MAC_DMG, &downloads, "Bridge installer")?;
            sys::run_in_terminal("open", &[file.display().to_string()])?;
            ui::pause("Drag Proton Mail Bridge into Applications, then press Enter here.")?;
        }
        Plan::Winget => {
            if !ask_to_run("winget install Proton.ProtonMailBridge", args)? {
                return Ok(false);
            }
            sys::run_in_terminal(
                "winget",
                &["install", "-e", "--id", "Proton.ProtonMailBridge"].map(String::from),
            )?;
        }
        Plan::WinExe => {
            if !ask_to_run("download Proton's installer and run it", args)? {
                return Ok(false);
            }
            let file = download_verified(WIN_EXE, &downloads, "Bridge installer")?;
            sys::run_in_terminal(&file.display().to_string(), &[])?;
        }
        Plan::Manual => {
            ui::warn("I don't know how to install Bridge on this system automatically.");
            ui::info(
                "Download it from https://proton.me/mail/bridge and install it, then run this again.",
            );
            sys::open_url("https://proton.me/mail/bridge");
            return Ok(false);
        }
    }
    if sys::dry_install() {
        return Ok(true);
    }
    match detect_installed() {
        Some(w) => {
            ui::ok(&format!("Proton Mail Bridge is installed ({w})."));
            Ok(true)
        }
        None => {
            ui::warn(
                "The installer finished, but I can't find Bridge yet. Open it once from your app menu.",
            );
            Ok(false)
        }
    }
}

/// How to start the Bridge window, if we know.
pub fn gui_command() -> Option<(String, Vec<String>)> {
    if let Some(p) = which("protonmail-bridge") {
        return Some((p.display().to_string(), vec![]));
    }
    if cfg!(target_os = "linux")
        && which("flatpak").is_some()
        && sys::output_of("flatpak", &["info", FLATPAK_ID]).is_some()
    {
        return Some(("flatpak".into(), vec!["run".into(), FLATPAK_ID.into()]));
    }
    if cfg!(target_os = "macos") && Path::new("/Applications/Proton Mail Bridge.app").exists() {
        return Some((
            "open".into(),
            vec!["-a".into(), "Proton Mail Bridge".into()],
        ));
    }
    None
}

/// How to start Bridge's terminal interface (Linux; Bridge's own `--cli`).
pub fn cli_command() -> Option<(String, Vec<String>)> {
    let (prog, mut args) = gui_command()?;
    if prog == "open" {
        return None;
    }
    args.push("--cli".into());
    Some((prog, args))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn has_all(_: &str) -> bool {
        true
    }

    #[test]
    fn plans_per_distro() {
        assert!(matches!(
            linux_plan("nobara", "rhel centos fedora", has_all),
            Plan::Package {
                pkg: LinuxPkg::Rpm,
                ..
            }
        ));
        assert!(matches!(
            linux_plan("ubuntu", "debian", has_all),
            Plan::Package {
                pkg: LinuxPkg::Deb,
                ..
            }
        ));
        assert_eq!(linux_plan("arch", "", has_all), Plan::Pacman);
        assert_eq!(linux_plan("endeavouros", "arch", has_all), Plan::Pacman);
        assert!(matches!(
            linux_plan("opensuse-tumbleweed", "suse opensuse", has_all),
            Plan::Package { ref tool, .. } if tool[0] == "zypper"
        ));
        assert_eq!(linux_plan("gentoo", "", has_all), Plan::Flatpak);
        assert_eq!(linux_plan("gentoo", "", |_| false), Plan::Manual);
        // Fedora without dnf (odd) falls back to flatpak.
        assert_eq!(linux_plan("fedora", "", |p| p == "flatpak"), Plan::Flatpak);
    }

    #[test]
    fn feed_parsing_and_url_checks() {
        let json = r#"{"Version":"3.27.2","RpmFile":"https://proton.me/download/bridge/protonmail-bridge-3.27.2-1.x86_64.rpm",
            "DebFile":"https://proton.me/download/bridge/protonmail-bridge_3.27.2-1_amd64.deb","PkgFile":"x","Other":1}"#;
        let feed: Feed = serde_json::from_str(json).unwrap();
        assert_eq!(feed.version, "3.27.2");
        assert!(package_url(&feed, LinuxPkg::Rpm).unwrap().ends_with(".rpm"));
        assert_eq!(
            file_name_of(package_url(&feed, LinuxPkg::Deb).unwrap()).unwrap(),
            "protonmail-bridge_3.27.2-1_amd64.deb"
        );
        let evil = Feed {
            version: "1".into(),
            rpm_file: "https://evil.example/x.rpm".into(),
            deb_file: String::new(),
        };
        assert!(package_url(&evil, LinuxPkg::Rpm).is_err());
        assert!(package_url(&evil, LinuxPkg::Deb).is_err());
        assert!(file_name_of("https://proton.me/download/").is_err());
    }

    #[test]
    fn package_choice() {
        let plan = Plan::Package {
            pkg: LinuxPkg::Deb,
            tool: vec!["apt".into()],
        };
        assert_eq!(pick_pkg("auto", &plan).unwrap(), LinuxPkg::Deb);
        assert_eq!(pick_pkg("rpm", &plan).unwrap(), LinuxPkg::Rpm);
        assert_eq!(pick_pkg("auto", &Plan::Flatpak).unwrap(), LinuxPkg::Rpm);
        assert!(pick_pkg("zip", &plan).is_err());
    }
}
