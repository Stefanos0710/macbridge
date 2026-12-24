//! Connection profiles and the last-used login live in %APPDATA%\macbridge\config.json.
//! Passwords are stored separately in Windows Credential Manager.

use crate::rfb::Auth;
use crate::session::Config;
use crate::streaming::{ConnectionMode, Settings};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

const SERVICE: &str = "macbridge";

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Saved {
    pub host: String,
    pub port: u16,
    pub user: String,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Profile {
    pub name: String,
    #[serde(flatten)]
    pub connection: Saved,
}

/// Keep the active connection's original top-level fields for compatibility with existing installs.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Connections {
    #[serde(flatten)]
    pub active: Saved,
    #[serde(default)]
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub streaming: Settings,
}

impl Connections {
    pub fn active_profile(&self) -> Profile {
        self.profiles.iter().find(|p| p.connection == self.active).cloned().unwrap_or_else(|| Profile {
            name: self.active.host.clone(),
            connection: self.active.clone(),
        })
    }

    fn upsert(&mut self, connection: &Saved, name: Option<&str>, activate: bool) {
        let current = self.profiles.iter_mut().find(|p| p.connection == *connection);
        let name = name.map(str::trim).filter(|name| !name.is_empty());
        if let Some(profile) = current {
            if let Some(name) = name {
                profile.name = name.to_owned();
            }
        } else {
            self.profiles.push(Profile {
                name: name.unwrap_or(&connection.host).to_owned(),
                connection: connection.clone(),
            });
        }
        if activate {
            self.active = connection.clone();
        }
    }
}

fn config_path() -> Result<PathBuf> {
    let base = std::env::var_os("APPDATA").or_else(|| std::env::var_os("HOME")).context("no APPDATA")?;
    Ok(PathBuf::from(base).join("macbridge").join("config.json"))
}

fn account(s: &Saved) -> String {
    format!("{}@{}:{}", s.user, s.host, s.port)
}

fn decode_connections(bytes: &[u8]) -> Result<Connections> {
    let mut connections: Connections = serde_json::from_slice(bytes)?;
    connections.streaming = connections.streaming.normalized();
    // Older versions saved only the active host/user/port. Include it in the profile list.
    let active = connections.active.clone();
    connections.upsert(&active, None, false);
    Ok(connections)
}

fn read_connections(path: &Path) -> Result<Option<Connections>> {
    match fs::read(path) {
        Ok(bytes) => Ok(Some(decode_connections(&bytes).context("invalid saved connection settings")?)),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

pub fn connections() -> Result<Option<Connections>> {
    read_connections(&config_path()?)
}

fn write_connections(path: &Path, connections: &Connections) -> Result<()> {
    let temporary = path.with_extension(format!("{:016x}.tmp", rand::random::<u64>()));
    let mut file = OpenOptions::new().write(true).create_new(true).open(&temporary)?;
    let result = (|| -> Result<()> {
        file.write_all(&serde_json::to_vec_pretty(connections)?)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

/// Save or update a profile. No password is written unless the caller supplies one.
/// The first saved connection is the startup default; subsequent saves only change it when activated.
pub fn save_profile(s: &Saved, name: Option<&str>, pass: Option<&str>, activate: bool) -> Result<Connections> {
    save_profile_with_settings(s, name, pass, activate, None)
}

pub fn save_profile_with_settings(
    s: &Saved, name: Option<&str>, pass: Option<&str>, activate: bool, streaming: Option<Settings>,
) -> Result<Connections> {
    let path = config_path()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let lock = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(path.with_extension("lock"))?;
    lock.lock()?;
    let mut connections = read_connections(&path)?.unwrap_or_else(|| Connections {
        active: s.clone(), profiles: vec![], streaming: Settings::default(),
    });
    if let Some(settings) = streaming {
        connections.streaming = settings.normalized();
    }
    if let Some(pass) = pass {
        keyring::Entry::new(SERVICE, &account(s))?.set_password(pass)?;
    }
    connections.upsert(s, name, activate);
    write_connections(&path, &connections)?;
    Ok(connections)
}

pub fn save(s: &Saved, pass: &str) -> Result<()> {
    save_profile(s, None, Some(pass), true)?;
    Ok(())
}

pub fn profile_config(s: &Saved) -> Result<Config> {
    let pass = keyring::Entry::new(SERVICE, &account(s))?.get_password()
        .context("No saved password for this connection. Enter your Mac password.")?;
    Ok(to_config(s, &pass))
}

/// Sunshine pairing has its own identity. A profile can stream without a Mac
/// password, but SSH and authenticated VNC still require a saved login.
pub fn desktop_config(s: &Saved, settings: Settings) -> Result<Config> {
    match keyring::Entry::new(SERVICE, &account(s))?.get_password() {
        Ok(pass) => Ok(to_config(s, &pass)),
        Err(keyring::Error::NoEntry) if settings.mode != ConnectionMode::Vnc => Ok(to_config(s, "")),
        Err(error) => Err(error).context("No saved password for this connection. Enter your Mac password."),
    }
}

pub fn load_desktop() -> Result<(Config, Settings)> {
    let connections = connections()?.context("No saved connection. Run macbridge setup first.")?;
    Ok((desktop_config(&connections.active, connections.streaming)?, connections.streaming))
}

/// Saved connection settings plus password, if setup was done before.
pub fn load() -> Option<Config> {
    let s = load_saved().ok()?;
    profile_config(&s).ok()
}

fn load_saved() -> Result<Saved> {
    Ok(connections()?.context("no saved connection")?.active)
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

    fn saved(host: &str) -> Saved {
        Saved { host: host.into(), port: 5900, user: "user".into() }
    }

    #[test]
    fn saved_roundtrips_and_has_no_password_field() {
        let s = Saved { host: "100.1.2.3".into(), port: 5900, user: "u".into() };
        let j = serde_json::to_string(&s).unwrap();
        assert!(!j.contains("pass"));
        assert_eq!(serde_json::from_str::<Saved>(&j).unwrap(), s);
        assert_eq!(account(&s), "u@100.1.2.3:5900");
    }

    #[test]
    fn legacy_connection_is_available_as_a_profile() {
        let legacy = saved("100.1.2.3");
        let store = decode_connections(&serde_json::to_vec(&legacy).unwrap()).unwrap();
        assert_eq!(store.active, legacy);
        assert_eq!(store.streaming, Settings::default());
        assert_eq!(store.profiles, vec![Profile { name: legacy.host.clone(), connection: legacy }]);
    }

    #[test]
    fn saving_and_activating_profiles_preserves_other_connections() {
        let first = saved("100.1.2.3");
        let second = saved("macbook.local");
        let mut store = decode_connections(&serde_json::to_vec(&first).unwrap()).unwrap();

        store.upsert(&first, Some("Work Mac"), false);
        store.upsert(&second, Some("Personal Mac"), false);
        assert_eq!(store.active, first);
        assert_eq!(store.profiles.len(), 2);

        store.upsert(&second, None, true);
        store.streaming = Settings { mode: ConnectionMode::Moonlight, fps: 90, ..Settings::default() };
        assert_eq!(store.active_profile().name, "Personal Mac");
        assert_eq!(store.profiles[0].name, "Work Mac");
        let json = serde_json::to_vec(&store).unwrap();
        assert!(!String::from_utf8_lossy(&json).contains("password"));
        assert_eq!(decode_connections(&json).unwrap(), store);
        // The original top-level fields remain readable by older versions.
        assert_eq!(serde_json::from_slice::<Saved>(&json).unwrap(), second);
    }

    #[test]
    fn profile_file_can_be_atomically_replaced() {
        let directory = std::env::temp_dir().join(format!("macbridge-test-{:016x}", rand::random::<u64>()));
        fs::create_dir(&directory).unwrap();
        let path = directory.join("config.json");
        let first = saved("mac1.local");
        let second = saved("mac2.local");
        let mut store = decode_connections(&serde_json::to_vec(&first).unwrap()).unwrap();
        write_connections(&path, &store).unwrap();
        store.upsert(&second, Some("Second Mac"), true);
        write_connections(&path, &store).unwrap();
        assert_eq!(read_connections(&path).unwrap().unwrap(), store);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::remove_file(&path).unwrap();
        fs::remove_dir(&directory).unwrap();
    }
}
