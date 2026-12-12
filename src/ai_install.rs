//! `install-ai`: get Ollama (if there isn't one) and download the model.
//!
//! Linux: Ollama's official release archive from GitHub is downloaded to a file, checked
//! against the release's `sha256sum.txt` BEFORE anything is unpacked, then unpacked in
//! pure Rust (zstd + tar) into our own data folder. No root, nothing installed
//! system-wide; it only runs while sorting.

use crate::ai::{self, Found};
use crate::cli::InstallAiArgs;
use crate::config::{Config, DEFAULT_MODEL, SMALL_MODEL};
use crate::net::{self, APP_UA};
use crate::paths::Paths;
use crate::sys::{self, which};
use crate::ui;
use anyhow::{Context, Result, anyhow, bail};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::io::Read;
use std::path::Path;

const RELEASE_API: &str = "https://api.github.com/repos/ollama/ollama/releases/latest";

#[derive(Debug, Deserialize)]
struct Release {
    tag_name: String,
    assets: Vec<Asset>,
}

#[derive(Debug, Deserialize)]
struct Asset {
    name: String,
    browser_download_url: String,
    #[serde(default)]
    size: u64,
}

pub fn linux_asset_name() -> Result<&'static str> {
    match std::env::consts::ARCH {
        "x86_64" => Ok("ollama-linux-amd64.tar.zst"),
        "aarch64" => Ok("ollama-linux-arm64.tar.zst"),
        other => bail!("there is no Ollama build for this processor ({other})"),
    }
}

/// Find `name` in a sha256sum.txt ("<hex>  ./name").
pub fn checksum_for(sums: &str, name: &str) -> Option<String> {
    sums.lines().find_map(|l| {
        let mut parts = l.split_whitespace();
        let hex = parts.next()?;
        let file = parts.next()?.trim_start_matches('*');
        let file = file.strip_prefix("./").unwrap_or(file);
        (file == name && hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit()))
            .then(|| hex.to_lowercase())
    })
}

/// zstd archives may hold several frames back to back (e.g. made with `pzstd`); this
/// decodes all of them in turn.
struct MultiFrame<'a> {
    dec: Option<
        ruzstd::decoding::StreamingDecoder<Box<dyn Read + 'a>, ruzstd::decoding::FrameDecoder>,
    >,
}

impl<'a> MultiFrame<'a> {
    fn new(inner: Box<dyn Read + 'a>) -> std::io::Result<Self> {
        Ok(Self {
            dec: Some(
                ruzstd::decoding::StreamingDecoder::new(inner).map_err(std::io::Error::other)?,
            ),
        })
    }
}

impl Read for MultiFrame<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        loop {
            let Some(dec) = self.dec.as_mut() else {
                return Ok(0);
            };
            let n = dec.read(buf)?;
            if n > 0 || buf.is_empty() {
                return Ok(n);
            }
            // This frame is finished: is there another one?
            let mut inner = self
                .dec
                .take()
                .map(|d| d.into_inner())
                .unwrap_or_else(|| Box::new(std::io::empty()));
            let mut first = [0u8; 1];
            if inner.read(&mut first)? == 0 {
                return Ok(0);
            }
            let chained: Box<dyn Read + '_> = Box::new(std::io::Cursor::new(first).chain(inner));
            self.dec = Some(
                ruzstd::decoding::StreamingDecoder::new(chained).map_err(std::io::Error::other)?,
            );
        }
    }
}

/// SHA-256 (hex) of a file.
fn sha256_file(path: &Path) -> Result<String> {
    let mut f = std::fs::File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(hex::encode(h.finalize()))
}

/// Check the downloaded archive's SHA-256 FIRST; only if it matches, unpack it into a
/// staging folder, which then becomes the real install. On a mismatch nothing is
/// unpacked at all.
pub fn unpack_verified(archive: &Path, expected_sha: &str, dest: &Path) -> Result<()> {
    let got = sha256_file(archive)?;
    if got != expected_sha {
        bail!(
            "the Ollama download doesn't match its published checksum (got {got}); nothing was installed"
        );
    }
    let staging = dest.with_extension("partial");
    if staging.exists() {
        std::fs::remove_dir_all(&staging).ok();
    }
    std::fs::create_dir_all(&staging)?;
    let result = (|| -> Result<()> {
        let file = std::fs::File::open(archive)?;
        let zstd = MultiFrame::new(Box::new(std::io::BufReader::new(file)))
            .map_err(|e| anyhow!("the Ollama download isn't a valid zstd archive: {e}"))?;
        let mut tar = tar::Archive::new(zstd);
        for entry in tar.entries()? {
            let mut entry = entry?;
            // unpack_in refuses paths that would escape the staging folder.
            if !entry.unpack_in(&staging)? {
                bail!("the Ollama archive contains an unsafe path");
            }
        }
        Ok(())
    })();
    if let Err(e) = result {
        std::fs::remove_dir_all(&staging).ok();
        return Err(e);
    }
    if !staging.join("bin").join("ollama").exists() {
        std::fs::remove_dir_all(&staging).ok();
        bail!("the Ollama archive didn't contain bin/ollama");
    }
    if dest.exists() {
        std::fs::remove_dir_all(dest)
            .with_context(|| format!("removing old {}", dest.display()))?;
    }
    std::fs::rename(&staging, dest)?;
    Ok(())
}

fn install_linux(paths: &Paths, assume_yes: bool) -> Result<bool> {
    let agent = net::web_agent(APP_UA);
    let release: Release =
        net::get_json(&agent, RELEASE_API).context("could not look up the latest Ollama")?;
    let name = linux_asset_name()?;
    let asset = release
        .assets
        .iter()
        .find(|a| a.name == name)
        .ok_or_else(|| anyhow!("Ollama {} has no {name}", release.tag_name))?;
    let sums_asset = release
        .assets
        .iter()
        .find(|a| a.name == "sha256sum.txt")
        .ok_or_else(|| anyhow!("Ollama {} has no checksum list", release.tag_name))?;
    for url in [
        &asset.browser_download_url,
        &sums_asset.browser_download_url,
    ] {
        if !url.starts_with("https://github.com/ollama/ollama/releases/download/") {
            bail!("unexpected Ollama download address: {url}");
        }
    }
    ui::info(&format!(
        "Ollama {} for Linux: {} download, about {} once unpacked, into {} (no admin password needed). \
         The download is kept until it's unpacked, so about {} of free space is needed meanwhile.",
        release.tag_name,
        ui::human_bytes(asset.size),
        ui::human_bytes(asset.size * 2),
        paths.ollama_dir().display(),
        ui::human_bytes(asset.size * 3)
    ));
    if !ui::confirm(
        "Download and set up Ollama now?",
        true,
        assume_yes,
        "Use --yes to agree without asking.",
    )? {
        return Ok(false);
    }
    let sums = String::from_utf8_lossy(&net::get_bytes(
        &agent,
        &sums_asset.browser_download_url,
        1 << 20,
    )?)
    .to_string();
    let expected = checksum_for(&sums, name)
        .ok_or_else(|| anyhow!("{name} is missing from the checksum list"))?;
    let downloads = paths.data_dir.join("downloads");
    std::fs::create_dir_all(&downloads)?;
    let archive = downloads.join(name);
    net::download(
        &agent,
        &asset.browser_download_url,
        &archive,
        "Downloading Ollama",
    )
    .context("could not download Ollama")?;
    let result = unpack_verified(&archive, &expected, &paths.ollama_dir());
    std::fs::remove_file(&archive).ok();
    result?;
    ui::ok(&format!(
        "Ollama {} is ready (checksum matched).",
        release.tag_name
    ));
    Ok(true)
}

fn install_other(assume_yes: bool) -> Result<bool> {
    if cfg!(target_os = "macos") && which("brew").is_some() {
        if !ui::confirm(
            "Install Ollama with Homebrew (brew install ollama)?",
            true,
            assume_yes,
            "",
        )? {
            return Ok(false);
        }
        sys::run_in_terminal("brew", &["install".into(), "ollama".into()])?;
        return Ok(true);
    }
    if cfg!(windows) && which("winget").is_some() {
        if !ui::confirm("Install Ollama with winget?", true, assume_yes, "")? {
            return Ok(false);
        }
        sys::run_in_terminal(
            "winget",
            &["install", "-e", "--id", "Ollama.Ollama"].map(String::from),
        )?;
        return Ok(true);
    }
    ui::info("Please install Ollama from https://ollama.com/download, then run this again.");
    sys::open_url("https://ollama.com/download");
    ui::pause("Press Enter when Ollama is installed...")?;
    Ok(which("ollama").is_some())
}

pub fn model_size_hint(model: &str) -> &'static str {
    match model {
        DEFAULT_MODEL => "about 2.5 GB",
        SMALL_MODEL => "about 1.4 GB",
        _ => "size unknown",
    }
}

/// `install-ai` (and wizard step 4). Returns true if the AI is ready.
pub fn run(paths: &Paths, cfg: &mut Config, args: &InstallAiArgs) -> Result<bool> {
    let model = if args.small {
        SMALL_MODEL.to_string()
    } else {
        args.model.clone().unwrap_or_else(|| cfg.ai.model.clone())
    };
    match ai::find(paths, cfg) {
        Found::None => {
            if ai::configured_url(cfg).is_some() {
                bail!("the Ollama address you set isn't answering; start it or clear ai.url");
            }
            let ok = if cfg!(target_os = "linux") {
                install_linux(paths, args.yes)?
            } else {
                install_other(args.yes)?
            };
            if !ok {
                ui::info("Skipped. Sorting still works with the built-in learner alone.");
                return Ok(false);
            }
        }
        found => ui::ok(&format!("Found Ollama: {}", describe(&found))),
    }

    cfg.ai.model = model.clone();
    let Some(ollama) = ai::start(paths, cfg)? else {
        bail!("Ollama still can't be found after installing it");
    };
    if ollama.has_model(&model)? {
        ui::ok(&format!("The model {model} is already downloaded."));
    } else {
        ui::info(&format!(
            "The AI model {model} is {} to download.",
            model_size_hint(&model)
        ));
        if !ui::confirm(
            "Download it now?",
            true,
            args.yes,
            "Use --yes to agree without asking.",
        )? {
            return Ok(false);
        }
        ollama.pull(&model)?;
        ui::ok(&format!("Downloaded {model}."));
    }
    drop(ollama);
    cfg.ai.enabled = true;
    cfg.save(paths)?;
    ui::ok("Local AI is on: it helps with emails the learner isn't sure about.");
    Ok(true)
}

pub fn describe(found: &Found) -> String {
    match found {
        Found::Running { url, version } => format!("Ollama {version} running at {url}"),
        Found::OwnInstall(p) => format!("own copy at {} (started only while sorting)", p.display()),
        Found::InPath(p) => format!("{} (started only while sorting)", p.display()),
        Found::None => "not installed".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn checksum_lines() {
        let sums = "6145ff43ff5238ad5ff4ddec271f45ab87e6f068dd6be8c288b95417e78c4bc2  ./ollama-linux-amd64.tar.zst\n\
                    4bb660af9bfc4314f88ee6645860b95c261be56a1c8eaf1614cc97330dbaad1a  ./ollama-linux-arm64.tar.zst\n";
        assert_eq!(
            checksum_for(sums, "ollama-linux-arm64.tar.zst").unwrap(),
            "4bb660af9bfc4314f88ee6645860b95c261be56a1c8eaf1614cc97330dbaad1a"
        );
        assert!(checksum_for(sums, "ollama-linux-amd64-rocm.tar.zst").is_none());
        assert!(checksum_for("zz  ./x", "x").is_none());
    }

    /// A tiny tar.zst built in memory: must unpack when the checksum matches, and leave
    /// nothing behind when it doesn't.
    #[test]
    fn unpack_checks_the_hash() {
        let mut tar_bytes = Vec::new();
        {
            let mut b = tar::Builder::new(&mut tar_bytes);
            let data = b"#!/bin/sh\necho fake\n";
            let mut h = tar::Header::new_gnu();
            h.set_size(data.len() as u64);
            h.set_mode(0o755);
            h.set_cksum();
            b.append_data(&mut h, "bin/ollama", &data[..]).unwrap();
            b.finish().unwrap();
        }
        let zst = ruzstd::encoding::compress_to_vec(
            &tar_bytes[..],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let sha = hex::encode(Sha256::digest(&zst));

        let dir = crate::testutil::temp_dir("unpack");
        let dest = dir.join("ollama");
        let archive = dir.join("ollama.tar.zst");
        std::fs::write(&archive, &zst).unwrap();
        assert!(unpack_verified(&archive, &"0".repeat(64), &dest).is_err());
        assert!(
            !dest.exists() && !dir.join("ollama.partial").exists(),
            "nothing is unpacked before the checksum matches"
        );

        unpack_verified(&archive, &sha, &dest).unwrap();
        assert!(dest.join("bin/ollama").exists());

        // Two zstd frames back to back decode as one stream.
        let mut two = ruzstd::encoding::compress_to_vec(
            &tar_bytes[..512],
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        two.extend(ruzstd::encoding::compress_to_vec(
            &tar_bytes[512..],
            ruzstd::encoding::CompressionLevel::Fastest,
        ));
        let mut out = Vec::new();
        MultiFrame::new(Box::new(&two[..]))
            .unwrap()
            .read_to_end(&mut out)
            .unwrap();
        assert_eq!(out, tar_bytes);
    }
}
