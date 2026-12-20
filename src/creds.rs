//! Host/user live in %APPDATA%\macbridge\config.json, the password only in the
//! Windows Credential Manager. Entered once via `macbridge setup` or the GUI.

use crate::rfb::Auth;
use crate::session::Config;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const SERVICE: &str = "macbridge";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Saved {
    pub host: String,
    pub port: u16,
    pub user: String,
}

fn config_path() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME")).context("no APPDATA")?;
    Ok(PathBuf::from(base).join("macbridge").join("config.json"))
}

fn account(s: &Saved) -> String {
    format!("{}@{}:{}", s.user, s.host, s.port)
}

pub fn save(s: &Saved, pass: &str) -> Result<()> {
    keyring::Entry::new(SERVICE, &account(s))?.set_password(pass)?;
    let p = config_path()?;
    std::fs::create_dir_all(p.parent().unwrap())?;
    std::fs::write(p, serde_json::to_vec_pretty(s)?)?;
    Ok(())
}

/// Saved connection settings plus password, if setup was done before.
pub fn load() -> Option<Config> {
    let s = load_saved().ok()?;
    let pass = keyring::Entry::new(SERVICE, &account(&s)).ok()?.get_password().ok()?;
    Some(to_config(&s, &pass))
}

fn load_saved() -> Result<Saved> {
    Ok(serde_json::from_slice(&std::fs::read(config_path()?)?)?)
}

pub fn load_with_password(pass: &str) -> Result<Config> {
    Ok(to_config(&load_saved()?, pass))
}

/// Bearer token for the local MCP endpoint; created on first use, kept in the credential store.
pub fn mcp_token() -> Result<String> {
    use rand::Rng;
    let e = keyring::Entry::new(SERVICE, "mcp-token")?;
    if let Ok(t) = e.get_password() {
        return Ok(t);
    }
    let mut b = [0u8; 24];
    rand::rng().fill_bytes(&mut b);
    let t: String = b.iter().map(|x| format!("{x:02x}")).collect();
    e.set_password(&t)?;
    Ok(t)
}

pub fn to_config(s: &Saved, pass: &str) -> Config {
    Config { host: s.host.clone(), port: s.port, auth: Auth { user: s.user.clone(), pass: pass.into() } }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn saved_roundtrips_and_has_no_password_field() {
        let s = Saved { host: "100.1.2.3".into(), port: 5900, user: "u".into() };
        let j = serde_json::to_string(&s).unwrap();
        assert!(!j.contains("pass"));
        assert_eq!(serde_json::from_str::<Saved>(&j).unwrap(), s);
        assert_eq!(account(&s), "u@100.1.2.3:5900");
    }
}
