//! `connect` (and wizard step 2): help the user sign in to Bridge, then save Bridge's
//! IMAP username + password and trust Bridge's certificate.

use crate::bridge_install;
use crate::cli::ConnectArgs;
use crate::config::{Config, normalize_fingerprint, pretty_fingerprint};
use crate::imap::conn::{ImapConn, check_host_allowed, probe_certificate};
use crate::imap::tls::describe_cert;
use crate::paths::Paths;
use crate::secrets::{self, Store};
use crate::sys;
use crate::train::open_account;
use crate::ui;
use anyhow::{Result, anyhow, bail};
use std::io::BufRead;
use std::path::Path;

pub const PASSWORD_ENV: &str = "SLEEPY_MAIL_SORTER_BRIDGE_PASSWORD";

fn signin_help() -> Result<()> {
    ui::say(&ui::moon(
        "First, sign in to your Proton account inside Proton Mail Bridge. There are two ways:",
    ));
    let items = vec![
        "a) In the Bridge app (recommended): I'll open it for you".to_string(),
        "b) In this terminal, with Bridge's text mode".to_string(),
        "I've already signed in to Bridge".to_string(),
    ];
    let pick = ui::select(
        "How do you want to sign in?",
        &items,
        0,
        "Use --skip-signin-help.",
    )?;
    match pick {
        0 => {
            match bridge_install::gui_command() {
                Some((prog, args)) => {
                    sys::spawn_detached(&prog, &args)?;
                    ui::ok("Opening Proton Mail Bridge...");
                }
                None => ui::info("Open Proton Mail Bridge from your app menu."),
            }
            ui::blank();
            ui::say(&ui::moon("In the Bridge window:"));
            for (n, s) in [
                "Sign in with your Proton email and password (and your 2FA code if you use one).",
                "Wait until it says your account is connected (the first sync can take a while).",
                "Settings: turn on \"Open on startup\", so automatic sorting works after a restart.",
                "Click your account, then \"Mailbox details\" (or \"Configure email client\").",
                "Keep that page open: you need the IMAP Username and the Bridge Password from it.",
            ]
            .iter()
            .enumerate()
            {
                ui::say(&format!("  {} {}", ui::lilac(&format!("{}.", n + 1)), ui::moon(s)));
            }
            ui::blank();
            ui::info(
                "The Bridge password is NOT your Proton password: Bridge makes its own one for apps like this.",
            );
            ui::pause("Press Enter when you can see the IMAP username and Bridge password.")?;
        }
        1 => {
            let Some((prog, args)) = bridge_install::cli_command() else {
                ui::warn(
                    "I can't find Bridge's text mode on this computer. Use the Bridge app instead.",
                );
                return signin_help();
            };
            ui::info("Bridge's window and its text mode can't run at the same time.");
            ui::pause(
                "If the Bridge window is open, quit it fully (tray icon > Quit), then press Enter.",
            )?;
            ui::say(&ui::moon("In Bridge's text mode, type:"));
            for (cmd, what) in [
                (
                    "login",
                    "then your Proton email, password, 2FA code and (if you have one) mailbox password",
                ),
                (
                    "info",
                    "shows the IMAP username and the Bridge password: copy them",
                ),
                ("exit", "closes Bridge's text mode and comes back here"),
            ] {
                ui::say(&format!(
                    "  {} {}",
                    ui::lilac_bold(&format!("{cmd:<6}")),
                    ui::mist(what)
                ));
            }
            ui::blank();
            sys::run_in_terminal(&prog, &args)?;
            ui::info(
                "Now start the Bridge app again (and keep it running) so I can reach your mail.",
            );
            if let Some((prog, args)) = bridge_install::gui_command() {
                sys::spawn_detached(&prog, &args)?;
            }
        }
        _ => {}
    }
    Ok(())
}

fn read_password(args: &ConnectArgs) -> Result<String> {
    let pw = if args.password_stdin {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line
    } else if let Ok(p) = std::env::var(PASSWORD_ENV) {
        p
    } else {
        ui::password(
            "Bridge password (hidden while you type; paste it)",
            &format!("Pipe it in with --password-stdin, or set {PASSWORD_ENV}."),
        )?
    };
    let pw = pw.trim().to_string();
    if pw.is_empty() {
        bail!("The Bridge password is empty.");
    }
    Ok(pw)
}

/// SHA-256 fingerprint (hex) of the certificate in a file: PEM (Bridge's exported
/// `cert.pem`) or DER. With several certificates in one PEM file, the first is used.
pub fn cert_file_fingerprint(path: &Path) -> Result<String> {
    let bytes = std::fs::read(path)
        .map_err(|e| anyhow!("I can't read the certificate file {}: {e}", path.display()))?;
    let text_start = bytes
        .iter()
        .position(|b| !b.is_ascii_whitespace())
        .unwrap_or(0);
    let der = if bytes[text_start..].starts_with(b"-----BEGIN") {
        let mut rest: &[u8] = &bytes;
        loop {
            match x509_parser::pem::parse_x509_pem(rest) {
                Ok((_, pem)) if pem.label == "CERTIFICATE" => break pem.contents,
                Ok((r, _)) if !r.is_empty() && r.len() < rest.len() => rest = r,
                _ => bail!(
                    "{} doesn't contain a certificate (it should start with \
                     -----BEGIN CERTIFICATE-----)",
                    path.display()
                ),
            }
        }
    } else {
        bytes
    };
    if x509_parser::parse_x509_certificate(&der).is_err() {
        bail!("{} isn't a valid certificate", path.display());
    }
    Ok(crate::imap::tls::sha256_hex(&der))
}

/// Decide whether to trust the certificate Bridge shows. Returns its fingerprint.
fn trust_certificate(cfg: &Config, args: &ConnectArgs) -> Result<String> {
    // A BridgeDown error already says to open Bridge.
    let der = probe_certificate(&cfg.imap)?;
    let info = describe_cert(&der);
    let known = match (&args.cert_sha256, &args.cert_file) {
        (Some(want), _) => Some((
            normalize_fingerprint(want)
                .ok_or_else(|| anyhow!("--cert-sha256 must be 64 hex characters"))?,
            "the fingerprint you gave with --cert-sha256".to_string(),
        )),
        (None, Some(file)) => Some((
            cert_file_fingerprint(file)?,
            format!("the certificate in {}", file.display()),
        )),
        _ => None,
    };
    if let Some((want, what)) = known {
        if want != info.sha256 {
            bail!(
                "Bridge's certificate ({}) is not {what}. Nothing was saved.",
                pretty_fingerprint(&info.sha256)
            );
        }
        ui::ok(&format!("Bridge's certificate matches {what}."));
        return Ok(info.sha256);
    }
    if !cfg.imap.cert_sha256.is_empty() && cfg.imap.cert_sha256 == info.sha256 {
        ui::ok("Bridge's certificate is the same one you trusted before.");
        return Ok(info.sha256);
    }
    ui::blank();
    if cfg.imap.cert_sha256.is_empty() {
        ui::say(&ui::moon(
            "Bridge protects the connection with its own certificate. Check it's Bridge's, then I'll \
             remember it and refuse anything else from now on:",
        ));
    } else {
        ui::warn(
            "Bridge's certificate is DIFFERENT from the one you trusted before. That's normal after \
             reinstalling or resetting Bridge; otherwise, stop here.",
        );
    }
    let row = |k: &str, v: &str| {
        ui::say(&format!(
            "  {} {}",
            ui::mist(&format!("{k:<13}")),
            ui::moon(v)
        ))
    };
    row(
        "Made by",
        if info.organization.is_empty() {
            "(not given)"
        } else {
            &info.organization
        },
    );
    row(
        "Name",
        if info.common_name.is_empty() {
            "(not given)"
        } else {
            &info.common_name
        },
    );
    row("Valid until", &info.not_after);
    row("Fingerprint", &pretty_fingerprint(&info.sha256));
    if !info.organization.contains("Proton") {
        ui::warn(
            "This certificate doesn't say \"Proton AG\". Only trust it if you're sure it's Bridge.",
        );
    }
    ui::blank();
    ui::say(&ui::mist(
        "To be sure (anyone can write \"Proton\" into a certificate): in the Bridge app open \
         Settings > Advanced settings > Export TLS certificates, save them in a folder, then run \
         `sleepy-mail-sorter connect --cert-file <that folder>/cert.pem` and I'll compare them for you.",
    ));
    let trusted = ui::confirm(
        "Trust this certificate?",
        false,
        args.trust_cert,
        "Add --trust-cert, or --cert-file <Bridge's exported cert.pem> (or --cert-sha256 <fingerprint>) \
         to trust only Bridge's own certificate.",
    )?;
    if !trusted {
        bail!("OK, I won't connect. Nothing was saved.");
    }
    Ok(info.sha256)
}

/// `connect`. Saves the config only after a successful test login.
pub fn run(paths: &Paths, args: &ConnectArgs, in_wizard: bool) -> Result<()> {
    let mut cfg = Config::load_or_default(paths)?;
    if let Some(h) = &args.host {
        cfg.imap.host = h.trim().to_string();
    }
    if let Some(p) = args.port {
        cfg.imap.port = p;
    }
    if args.tls {
        cfg.imap.security = "tls".into();
    }
    if args.allow_remote {
        cfg.imap.allow_remote = true;
    }
    check_host_allowed(&cfg.imap)?;

    let scripted = args.username.is_some()
        && (args.password_stdin || std::env::var_os(PASSWORD_ENV).is_some());
    if !args.skip_signin_help && !scripted && ui::interactive() {
        signin_help()?;
        ui::blank();
    }

    let old_user = cfg.imap.username.clone();
    let username = match &args.username {
        Some(u) => u.trim().to_string(),
        None => {
            if !in_wizard && !ui::interactive() && !old_user.is_empty() {
                old_user.clone()
            } else {
                ui::input(
                    "IMAP username (from Bridge's mailbox details; usually your Proton address)",
                    (!old_user.is_empty()).then_some(old_user.as_str()),
                    "Use --username <address>.",
                )?
            }
        }
    };
    if username.is_empty() {
        bail!("The username is empty.");
    }
    let password = read_password(args)?;
    if args.port.is_none() && ui::interactive() && !scripted {
        let port = ui::input(
            "Bridge IMAP port (press Enter for the usual one)",
            Some(&cfg.imap.port.to_string()),
            "Use --port <number>.",
        )?;
        cfg.imap.port = port
            .parse()
            .map_err(|_| anyhow!("\"{port}\" isn't a port number"))?;
    }
    cfg.imap.username = username;

    let fingerprint = trust_certificate(&cfg, args)?;
    cfg.imap.cert_sha256 = fingerprint;

    ui::info("Checking the username and password with Bridge...");
    let conn = ImapConn::login(&cfg.imap, &password)?;
    let mut acct = open_account(conn, &cfg)?;
    let (folders, labels) = (acct.boxes.folders().len(), acct.boxes.labels().len());
    let has_move = acct.mail.has_cap("MOVE");
    acct.mail.logout();
    if !has_move {
        bail!(
            "This server doesn't support moving emails (no MOVE capability), so I won't use it. Nothing was saved."
        );
    }

    if !old_user.is_empty() && old_user != cfg.imap.username {
        secrets::forget(paths, &old_user);
    }
    let store = secrets::save(paths, &cfg.imap.username, &password)?;
    cfg.save(paths)?;
    ui::ok(&format!(
        "Connected as {}: found {folders} folder(s) and {labels} label(s).",
        cfg.imap.username
    ));
    ui::info(&format!(
        "The Bridge password is saved in {}.",
        store.describe(paths)
    ));
    if store == Store::File {
        if secrets::keyring_allowed() {
            ui::info(&format!(
                "(No system keyring is available.) {}",
                secrets::keyring_help()
            ));
        } else {
            ui::info(&format!(
                "(The system keyring is turned off by {}.)",
                secrets::NO_KEYRING_ENV
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const FP: &str = "5ec4464f7a7c2d79624e5f7756a89f0899d3620ca43c38684c433ae838644513";

    #[test]
    fn cert_file_pem_and_der() {
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/data");
        assert_eq!(
            cert_file_fingerprint(&dir.join("test-cert.pem")).unwrap(),
            FP
        );
        assert_eq!(
            cert_file_fingerprint(&dir.join("test-cert.der")).unwrap(),
            FP
        );

        // A key or a non-certificate file is refused.
        let tmp = crate::testutil::temp_dir("certfile");
        let not = tmp.join("key.pem");
        std::fs::write(
            &not,
            "-----BEGIN PRIVATE KEY-----\nAAAA\n-----END PRIVATE KEY-----\n",
        )
        .unwrap();
        assert!(cert_file_fingerprint(&not).is_err());
        let junk = tmp.join("junk.der");
        std::fs::write(&junk, b"not a certificate").unwrap();
        assert!(cert_file_fingerprint(&junk).is_err());
        assert!(cert_file_fingerprint(&tmp.join("missing.pem")).is_err());
    }
}
