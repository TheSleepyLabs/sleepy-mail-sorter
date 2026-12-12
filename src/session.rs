//! Shared start-up for commands that talk to Bridge: load the config and password, log
//! in, open the account.

use crate::config::Config;
use crate::imap::conn::ImapConn;
use crate::paths::Paths;
use crate::secrets;
use crate::train::{Account, open_account};
use anyhow::{Result, anyhow};

pub fn load_config(paths: &Paths) -> Result<Config> {
    match Config::load(paths)? {
        Some(c) if c.is_connected() => Ok(c),
        _ => Err(anyhow!(
            "I'm not connected to your mail yet. Run `sleepy-mail-sorter setup` (or `connect`) first."
        )),
    }
}

pub fn password(paths: &Paths, cfg: &Config) -> Result<String> {
    match secrets::load(paths, &cfg.imap.username)? {
        Some((p, _)) => Ok(p),
        None => Err(anyhow!(
            "I can't find the saved Bridge password. Run `sleepy-mail-sorter connect` to save it again."
        )),
    }
}

pub fn connect(paths: &Paths, cfg: &Config) -> Result<Account<ImapConn>> {
    let pw = password(paths, cfg)?;
    let conn = ImapConn::login(&cfg.imap, &pw)?;
    open_account(conn, cfg)
}
