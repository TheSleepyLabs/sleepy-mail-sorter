//! The real IMAP connection to Bridge (the `imap` crate over rustls).
//!
//! STARTTLS is done by hand: plain TCP -> greeting -> `STARTTLS` -> wrap the same socket
//! in rustls with our fingerprint-pinning verifier -> new IMAP client -> LOGIN. (The
//! crate's own builder can't take a custom certificate verifier.)

use super::mailbox::{MailboxInfo, classify};
use super::store::{FetchedMail, MailStore, uid_set};
use super::tls::{BridgeVerifier, CERT_CHANGED, client_config};
use super::utf7;
use crate::config::ImapConfig;
use crate::ui;
use anyhow::{Context, Result, anyhow, bail};
use rustls::pki_types::ServerName;
use rustls::{ClientConnection, StreamOwned};
use std::io::{Read, Write};
use std::net::{IpAddr, TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::time::Duration;

type TlsStream = StreamOwned<ClientConnection, TcpStream>;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const IO_TIMEOUT: Duration = Duration::from_secs(90);

/// Bridge isn't running / nothing listens on the port. Scheduled runs skip quietly on this.
#[derive(Debug)]
pub struct BridgeDown(pub String);
impl std::fmt::Display for BridgeDown {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}
impl std::error::Error for BridgeDown {}

/// The certificate is not the one we trust.
#[derive(Debug)]
pub struct CertMismatch;
impl std::fmt::Display for CertMismatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{CERT_CHANGED}, so I stopped (something else might be pretending to be Bridge). \
             If you reinstalled or reset Bridge, that's expected: run \
             `sleepy-mail-sorter connect` to check and trust the new certificate."
        )
    }
}
impl std::error::Error for CertMismatch {}

/// Wrong username or Bridge password.
#[derive(Debug)]
pub struct LoginFailed(pub String);
impl std::fmt::Display for LoginFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "Bridge didn't accept the username or Bridge password ({}). Use the IMAP username \
             and password shown in Bridge's mailbox details (not your Proton password), then \
             run `sleepy-mail-sorter connect` again.",
            self.0
        )
    }
}
impl std::error::Error for LoginFailed {}

/// Is this host this computer? Bridge only listens locally, so anything else is suspicious.
pub fn is_loopback_host(host: &str) -> bool {
    let h = host.trim().trim_start_matches('[').trim_end_matches(']');
    if h.eq_ignore_ascii_case("localhost") {
        return true;
    }
    h.parse::<IpAddr>()
        .map(|ip| ip.is_loopback())
        .unwrap_or(false)
}

pub fn check_host_allowed(cfg: &ImapConfig) -> Result<()> {
    if cfg.allow_remote || is_loopback_host(&cfg.host) {
        Ok(())
    } else {
        Err(anyhow!(
            "\"{}\" is not this computer. Bridge runs on this computer (127.0.0.1). If you \
             really mean another machine, set allow_remote = true in config.toml.",
            cfg.host
        ))
    }
}

fn tcp_connect(host: &str, port: u16) -> Result<TcpStream> {
    let addrs: Vec<_> = (host, port)
        .to_socket_addrs()
        .with_context(|| format!("could not look up {host}"))?
        .collect();
    let mut last = None;
    for addr in addrs {
        match TcpStream::connect_timeout(&addr, CONNECT_TIMEOUT) {
            Ok(s) => {
                s.set_read_timeout(Some(IO_TIMEOUT))?;
                s.set_write_timeout(Some(IO_TIMEOUT))?;
                return Ok(s);
            }
            Err(e) => last = Some(e),
        }
    }
    Err(BridgeDown(format!(
        "Nothing answered on {host}:{port}{}. Is Proton Mail Bridge running and signed in? \
         Open it, wait until it says it's connected, then try again.",
        last.map(|e| format!(" ({e})")).unwrap_or_default()
    ))
    .into())
}

fn server_name(host: &str) -> Result<ServerName<'static>> {
    let h = host.trim_start_matches('[').trim_end_matches(']');
    if let Ok(ip) = h.parse::<IpAddr>() {
        return Ok(ServerName::IpAddress(ip.into()));
    }
    ServerName::try_from(h.to_string()).map_err(|e| anyhow!("bad host name {h}: {e}"))
}

fn wrap_tls(tcp: TcpStream, host: &str, verifier: Arc<BridgeVerifier>) -> Result<TlsStream> {
    let conn = ClientConnection::new(client_config(verifier)?, server_name(host)?)?;
    Ok(StreamOwned::new(conn, tcp))
}

/// Turn TLS failures caused by our pin into a clear CertMismatch error.
fn map_tls_error(e: imap::Error) -> anyhow::Error {
    let text = e.to_string();
    if text.contains(CERT_CHANGED) {
        CertMismatch.into()
    } else {
        anyhow!("talking to Bridge failed: {text}")
    }
}

/// Read one CRLF-terminated line, one byte at a time: a buffered reader could swallow
/// the first bytes of the TLS handshake that follows STARTTLS.
fn read_line_unbuffered(tcp: &mut TcpStream) -> Result<String> {
    let mut line = Vec::new();
    let mut byte = [0u8; 1];
    while !line.ends_with(b"\n") {
        if tcp.read(&mut byte)? == 0 {
            bail!("Bridge closed the connection");
        }
        line.push(byte[0]);
        if line.len() > 64 * 1024 {
            bail!("Bridge sent an over-long line");
        }
    }
    Ok(String::from_utf8_lossy(&line).trim_end().to_string())
}

/// Plain-text part of a STARTTLS connection: greeting, then `STARTTLS`, then OK. The
/// `imap` crate has no public raw command on an unauthenticated client, so this small
/// exchange is done by hand.
fn starttls_handshake(mut tcp: TcpStream) -> Result<TcpStream> {
    let greeting = read_line_unbuffered(&mut tcp)?;
    ui::debug(&format!("S: {greeting}"));
    if !greeting.starts_with("* OK") && !greeting.starts_with("* PREAUTH") {
        bail!("Bridge didn't greet us properly: {greeting}");
    }
    ui::debug("C: a0 STARTTLS");
    tcp.write_all(b"a0 STARTTLS\r\n")?;
    loop {
        let line = read_line_unbuffered(&mut tcp)?;
        ui::debug(&format!("S: {line}"));
        if let Some(rest) = line.strip_prefix("a0 ") {
            if rest.starts_with("OK") {
                return Ok(tcp);
            }
            bail!(
                "Bridge refused STARTTLS ({rest}). If you set Bridge to SSL, use `connect --tls`."
            );
        }
    }
}

/// Open the connection up to (not including) LOGIN.
fn open_client(cfg: &ImapConfig, verifier: Arc<BridgeVerifier>) -> Result<imap::Client<TlsStream>> {
    let tcp = tcp_connect(&cfg.host, cfg.port)?;
    if cfg.security == "tls" {
        let tls = wrap_tls(tcp, &cfg.host, verifier)?;
        let mut client = imap::Client::new(tls);
        client.read_greeting().map_err(map_tls_error)?;
        return Ok(client);
    }
    let tcp = starttls_handshake(tcp)?;
    let tls = wrap_tls(tcp, &cfg.host, verifier)?;
    let mut client = imap::Client::new(tls);
    // The server sends no new greeting after STARTTLS.
    client.greeting_read = true;
    Ok(client)
}

/// First contact: complete a TLS handshake without trusting anything yet and return the
/// certificate Bridge presented (for the user to check).
pub fn probe_certificate(cfg: &ImapConfig) -> Result<Vec<u8>> {
    let verifier = BridgeVerifier::capture();
    let mut client = open_client(cfg, verifier.clone())?;
    // Any command forces the handshake to happen.
    let _ = client.capabilities().map_err(map_tls_error)?;
    // Dropping the client closes the connection; there is no session to log out of.
    drop(client);
    verifier
        .captured()
        .ok_or_else(|| anyhow!("Bridge didn't show a certificate"))
}

pub struct ImapConn {
    session: imap::Session<TlsStream>,
    /// UIDVALIDITY of the mailbox opened last.
    uid_validity: Option<u32>,
}

impl ImapConn {
    /// Connect with the saved (pinned) certificate and log in.
    pub fn login(cfg: &ImapConfig, password: &str) -> Result<Self> {
        check_host_allowed(cfg)?;
        if cfg.cert_sha256.is_empty() {
            return Err(anyhow!(
                "Bridge's certificate isn't trusted yet: run `sleepy-mail-sorter connect`"
            ));
        }
        let client = open_client(cfg, BridgeVerifier::pinned(&cfg.cert_sha256))?;
        ui::debug(&format!("C: LOGIN {} <password redacted>", cfg.username));
        let session = client
            .login(&cfg.username, password)
            .map_err(|(e, _)| match e {
                imap::Error::No(_) | imap::Error::Bad(_) => {
                    anyhow::Error::from(LoginFailed(e.to_string()))
                }
                other => map_tls_error(other),
            })?;
        Ok(Self {
            session,
            uid_validity: None,
        })
    }
}

impl MailStore for ImapConn {
    fn capabilities(&mut self) -> Result<Vec<String>> {
        let caps = self.session.capabilities()?;
        Ok(caps
            .iter()
            .map(|c| match c {
                imap_proto::Capability::Imap4rev1 => "IMAP4REV1".to_string(),
                imap_proto::Capability::Auth(a) => format!("AUTH={}", a.to_uppercase()),
                imap_proto::Capability::Atom(a) => a.to_uppercase(),
            })
            .collect())
    }

    fn list(&mut self) -> Result<Vec<MailboxInfo>> {
        ui::debug("C: LIST \"\" *");
        let names = self.session.list(Some(""), Some("*"))?;
        Ok(names
            .iter()
            .map(|n| {
                let delim = n.delimiter().and_then(|d| d.chars().next()).unwrap_or('/');
                let name = utf7::decode(n.name());
                let noselect = n
                    .attributes()
                    .iter()
                    .any(|a| matches!(a, imap_proto::NameAttribute::NoSelect));
                MailboxInfo {
                    kind: classify(&name, delim),
                    name,
                    delim,
                    selectable: !noselect,
                }
            })
            .collect())
    }

    fn examine(&mut self, mailbox: &str) -> Result<u32> {
        ui::debug(&format!("C: EXAMINE {mailbox}"));
        let m = self
            .session
            .examine(utf7::encode(mailbox))
            .with_context(|| format!("could not open {mailbox}"))?;
        self.uid_validity = m.uid_validity;
        Ok(m.exists)
    }

    fn select(&mut self, mailbox: &str) -> Result<u32> {
        ui::debug(&format!("C: SELECT {mailbox}"));
        let m = self
            .session
            .select(utf7::encode(mailbox))
            .with_context(|| format!("could not open {mailbox}"))?;
        self.uid_validity = m.uid_validity;
        ui::debug(&format!("S: {mailbox} UIDVALIDITY {:?}", m.uid_validity));
        Ok(m.exists)
    }

    fn uid_validity(&self) -> Option<u32> {
        self.uid_validity
    }

    fn uid_search(&mut self, query: &str) -> Result<Vec<u32>> {
        ui::debug(&format!("C: UID SEARCH {query}"));
        Ok(self.session.uid_search(query)?.into_iter().collect())
    }

    fn fetch(&mut self, uids: &[u32]) -> Result<Vec<FetchedMail>> {
        let set = uid_set(uids);
        ui::debug(&format!(
            "C: UID FETCH {set} (BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.8192>)"
        ));
        let fetches = self
            .session
            .uid_fetch(&set, "(UID BODY.PEEK[HEADER] BODY.PEEK[TEXT]<0.8192>)")?;
        Ok(fetches
            .iter()
            .filter_map(|f| {
                Some(FetchedMail {
                    uid: f.uid?,
                    header: f.header().unwrap_or_default().to_vec(),
                    text: f.text().unwrap_or_default().to_vec(),
                })
            })
            .collect())
    }

    fn fetch_ids(&mut self, uids: &[u32]) -> Result<Vec<(u32, Option<String>)>> {
        let set = uid_set(uids);
        ui::debug(&format!("C: UID FETCH {set} (UID ENVELOPE)"));
        let fetches = self.session.uid_fetch(&set, "(UID ENVELOPE)")?;
        Ok(fetches
            .iter()
            .filter_map(|f| {
                let id = f
                    .envelope()
                    .and_then(|e| e.message_id.as_ref())
                    .map(|m| String::from_utf8_lossy(m).trim().to_string())
                    .filter(|m| !m.is_empty());
                Some((f.uid?, id))
            })
            .collect())
    }

    fn raw_uid_move(&mut self, uids: &[u32], dest: &str) -> Result<()> {
        let set = uid_set(uids);
        ui::debug(&format!("C: UID MOVE {set} {dest}"));
        self.session
            .uid_mv(&set, utf7::encode(dest))
            .with_context(|| format!("moving to {dest} failed"))
    }

    fn raw_uid_copy(&mut self, uids: &[u32], dest: &str) -> Result<()> {
        let set = uid_set(uids);
        ui::debug(&format!("C: UID COPY {set} {dest}"));
        // The imap crate quotes the mailbox for SELECT/EXAMINE/STATUS/MOVE but not for
        // COPY, so a label with a space ("Needs Reply") would be sent as two words.
        self.session
            .uid_copy(&set, quote_mailbox(&utf7::encode(dest))?)
            .with_context(|| format!("adding the label {dest} failed"))
    }

    fn raw_uid_store_deleted(&mut self, uids: &[u32]) -> Result<()> {
        let set = uid_set(uids);
        ui::debug(&format!("C: UID STORE {set} +FLAGS.SILENT (\\Deleted)"));
        self.session.uid_store(&set, "+FLAGS.SILENT (\\Deleted)")?;
        Ok(())
    }

    fn raw_uid_expunge(&mut self, uids: &[u32]) -> Result<()> {
        let set = uid_set(uids);
        ui::debug(&format!("C: UID EXPUNGE {set}"));
        self.session.uid_expunge(&set)?;
        Ok(())
    }

    fn logout(&mut self) {
        ui::debug("C: LOGOUT");
        let _ = self.session.logout();
    }
}

/// IMAP quoted string for a mailbox name (RFC 3501 `quoted`): escape `\` and `"`,
/// refuse line breaks so a name can never end the command early.
fn quote_mailbox(name: &str) -> Result<String> {
    if name.contains(['\r', '\n']) {
        anyhow::bail!("mailbox name contains a line break");
    }
    Ok(format!(
        "\"{}\"",
        name.replace('\\', "\\\\").replace('"', "\\\"")
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mailbox_names_are_quoted() {
        assert_eq!(
            quote_mailbox("Labels/Needs Reply").unwrap(),
            "\"Labels/Needs Reply\""
        );
        assert_eq!(quote_mailbox(r#"a"b\c"#).unwrap(), r#""a\"b\\c""#);
        assert!(quote_mailbox("x\r\nA1 DELETE INBOX").is_err());
    }

    #[test]
    fn loopback_hosts() {
        for h in [
            "127.0.0.1",
            "localhost",
            "LOCALHOST",
            "::1",
            "[::1]",
            "127.0.0.5",
        ] {
            assert!(is_loopback_host(h), "{h}");
        }
        for h in ["192.168.1.2", "example.com", "10.0.0.1", "0.0.0.0", ""] {
            assert!(!is_loopback_host(h), "{h}");
        }
    }

    #[test]
    fn remote_host_needs_opt_in() {
        let mut c = ImapConfig {
            host: "192.168.1.9".into(),
            ..Default::default()
        };
        assert!(check_host_allowed(&c).is_err());
        c.allow_remote = true;
        assert!(check_host_allowed(&c).is_ok());
    }

    #[test]
    fn closed_port_is_reported_as_bridge_down() {
        // Port 9 (discard) on loopback is closed on normal machines.
        let err = tcp_connect("127.0.0.1", 9).unwrap_err();
        assert!(err.downcast_ref::<BridgeDown>().is_some());
    }
}
