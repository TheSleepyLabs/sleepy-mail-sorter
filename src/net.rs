//! Small HTTP helpers (ureq + rustls with the ring crypto provider).

use crate::ui;
use anyhow::{Context, Result, bail};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};
use std::path::Path;
use std::time::Duration;

/// proton.me sits behind Cloudflare, which turns away script-like user agents.
pub const BROWSER_UA: &str =
    "Mozilla/5.0 (X11; Linux x86_64; rv:140.0) Gecko/20100101 Firefox/140.0";
pub const APP_UA: &str = concat!("sleepy-mail-sorter/", env!("CARGO_PKG_VERSION"));

/// Agent for the internet (Proton, GitHub).
pub fn web_agent(user_agent: &str) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(user_agent)
        .timeout_connect(Some(Duration::from_secs(20)))
        .timeout_recv_response(Some(Duration::from_secs(60)))
        // Downloads can be big; only give up if the connection goes silent.
        .timeout_per_read(Some(Duration::from_secs(60)))
        .max_redirects(10)
        // Every request AND every redirect must be https:// (a redirect to plain http
        // is an error), so downloads can't be swapped on the way.
        .https_only(true)
        .build()
        .into()
}

/// Agent for the local Ollama: never uses a proxy (it's on this computer).
pub fn local_agent(read_timeout: Duration) -> ureq::Agent {
    ureq::Agent::config_builder()
        .user_agent(APP_UA)
        .proxy(None)
        // Never follow a redirect away from the local Ollama.
        .max_redirects(0)
        .timeout_connect(Some(Duration::from_secs(3)))
        .timeout_per_read(Some(read_timeout))
        .http_status_as_error(false)
        .build()
        .into()
}

pub fn get_json<T: serde::de::DeserializeOwned>(agent: &ureq::Agent, url: &str) -> Result<T> {
    let mut res = agent
        .get(url)
        .call()
        .with_context(|| format!("could not fetch {url}"))?;
    res.body_mut()
        .read_json()
        .with_context(|| format!("unexpected answer from {url}"))
}

pub fn get_bytes(agent: &ureq::Agent, url: &str, limit: u64) -> Result<Vec<u8>> {
    let mut res = agent
        .get(url)
        .call()
        .with_context(|| format!("could not fetch {url}"))?;
    Ok(res.body_mut().with_config().limit(limit).read_to_vec()?)
}

/// Download to `dest` (via `dest.part`, renamed when complete) with a progress bar.
/// Returns the SHA-256 (hex) of what was written.
pub fn download(agent: &ureq::Agent, url: &str, dest: &Path, what: &str) -> Result<String> {
    let res = agent
        .get(url)
        .call()
        .with_context(|| format!("could not download {url}"))?;
    let len = res.body().content_length().unwrap_or(0);
    let mut reader = res.into_body().into_reader();
    let part = dest.with_extension(
        dest.extension()
            .map(|e| format!("{}.part", e.to_string_lossy()))
            .unwrap_or_else(|| "part".into()),
    );
    let mut out =
        std::fs::File::create(&part).with_context(|| format!("creating {}", part.display()))?;
    let bar = ui::bytes_bar(len, what);
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut total: u64 = 0;
    loop {
        let n = reader.read(&mut buf).context("download interrupted")?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        out.write_all(&buf[..n])?;
        total += n as u64;
        bar.inc(n as u64);
    }
    bar.finish_and_clear();
    out.sync_all()?;
    drop(out);
    if len > 0 && total != len {
        let _ = std::fs::remove_file(&part);
        bail!("download of {what} was cut short ({total} of {len} bytes)");
    }
    std::fs::rename(&part, dest)?;
    Ok(hex::encode(hasher.finalize()))
}

#[cfg(test)]
mod tests {
    #[test]
    fn web_downloads_are_https_only() {
        assert!(super::web_agent(super::APP_UA).config().https_only());
        assert_eq!(
            super::local_agent(std::time::Duration::from_secs(1))
                .config()
                .max_redirects(),
            0
        );
    }
}
