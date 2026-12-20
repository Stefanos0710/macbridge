//! SSH to the Mac (same user/password as the VNC login). Used by the MCP terminal
//! tool and by agent mode. Commands run in a zsh login shell so Homebrew/Xcode are on PATH.

use crate::session::Config;
use anyhow::{Context, Result, bail};
use russh::ChannelMsg;
use russh::client::{self, Handle};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Mutex;
use tokio::time::timeout;

const OUT_CAP: usize = 256 * 1024;

struct Hnd;

impl client::Handler for Hnd {
    type Error = russh::Error;

    // ponytail: accepts any host key. The Mac is only reachable over Tailscale; pin the key (TOFU) if that changes.
    async fn check_server_key(&mut self, _key: &russh::keys::PublicKeyOrCertificate) -> Result<bool, Self::Error> {
        Ok(true)
    }
}

#[derive(Debug, Default, PartialEq)]
pub struct ExecResult {
    pub stdout: String,
    pub stderr: String,
    pub code: Option<u32>,
    pub truncated: bool,
    pub timed_out: bool,
}

impl ExecResult {
    pub fn render(&self) -> String {
        let mut s = String::new();
        match (self.timed_out, self.code) {
            (true, _) => s.push_str("[timed out, command may still be running]\n"),
            (_, Some(c)) => s.push_str(&format!("[exit code {c}]\n")),
            _ => s.push_str("[no exit code]\n"),
        }
        if !self.stdout.is_empty() {
            s.push_str(&self.stdout);
            if !self.stdout.ends_with('\n') {
                s.push('\n');
            }
        }
        if !self.stderr.is_empty() {
            s.push_str("[stderr]\n");
            s.push_str(&self.stderr);
        }
        if self.truncated {
            s.push_str("\n[output truncated at 256 KiB]");
        }
        s
    }
}

/// Collects output up to a hard cap so a runaway command can't exhaust memory.
#[derive(Default)]
struct Collect {
    out: Vec<u8>,
    err: Vec<u8>,
    truncated: bool,
}

impl Collect {
    fn push(&mut self, data: &[u8], is_err: bool) {
        let buf = if is_err { &mut self.err } else { &mut self.out };
        let room = OUT_CAP.saturating_sub(buf.len());
        if data.len() > room {
            self.truncated = true;
        }
        buf.extend_from_slice(&data[..data.len().min(room)]);
    }
}

pub fn shell_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', r"'\''"))
}

pub struct Ssh {
    creds: std::sync::Mutex<(String, String, String)>, // host, user, password
    conn: Mutex<Option<Handle<Hnd>>>,
}

impl Ssh {
    pub fn new(cfg: &Config) -> Arc<Ssh> {
        Arc::new(Ssh { creds: std::sync::Mutex::new(Self::creds_of(cfg)), conn: Mutex::new(None) })
    }

    fn creds_of(cfg: &Config) -> (String, String, String) {
        (cfg.host.clone(), cfg.auth.user.clone(), cfg.auth.pass.clone())
    }

    /// New login (e.g. changed in the GUI): drops the old connection.
    pub async fn update(&self, cfg: &Config) {
        *self.creds.lock().unwrap() = Self::creds_of(cfg);
        *self.conn.lock().await = None;
    }

    async fn connect(&self) -> Result<Handle<Hnd>> {
        let (host, user, pass) = self.creds.lock().unwrap().clone();
        let cfg = Arc::new(client::Config::default());
        let mut h = timeout(Duration::from_secs(10), client::connect(cfg, (host.as_str(), 22), Hnd))
            .await
            .context("SSH connect timed out")?
            .with_context(|| format!("cannot reach SSH on {host}"))?;
        let auth = h.authenticate_password(user.clone(), pass).await?;
        if !auth.success() {
            bail!("SSH login failed for {user} (is Remote Login enabled on the Mac?)");
        }
        Ok(h)
    }

    async fn open(&self) -> Result<russh::Channel<client::Msg>> {
        let mut g = self.conn.lock().await;
        if let Some(h) = g.as_ref() {
            if let Ok(c) = h.channel_open_session().await {
                return Ok(c);
            }
        }
        let h = self.connect().await?;
        let c = h.channel_open_session().await?;
        *g = Some(h);
        Ok(c)
    }

    /// Run `cmd` in a login shell (optionally in `cwd`). On timeout returns what arrived so far.
    pub async fn exec(&self, cmd: &str, cwd: Option<&str>, max: Duration) -> Result<ExecResult> {
        let script = match cwd {
            Some(d) => format!("cd {} && {cmd}", shell_quote(d)),
            None => cmd.to_string(),
        };
        let mut ch = self.open().await?;
        ch.exec(true, format!("/bin/zsh -l -c {}", shell_quote(&script))).await?;
        let mut c = Collect::default();
        let mut code = None;
        let read = async {
            while let Some(msg) = ch.wait().await {
                match msg {
                    ChannelMsg::Data { data } => c.push(&data, false),
                    ChannelMsg::ExtendedData { data, .. } => c.push(&data, true),
                    ChannelMsg::ExitStatus { exit_status } => code = Some(exit_status),
                    ChannelMsg::Close => break,
                    _ => {}
                }
            }
        };
        let timed_out = timeout(max, read).await.is_err();
        if timed_out {
            let _ = ch.close().await;
        }
        Ok(ExecResult {
            stdout: String::from_utf8_lossy(&c.out).into_owned(),
            stderr: String::from_utf8_lossy(&c.err).into_owned(),
            code,
            truncated: c.truncated,
            timed_out,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting_survives_single_quotes() {
        assert_eq!(shell_quote("echo 'hi'"), r"'echo '\''hi'\'''");
        assert_eq!(shell_quote("plain"), "'plain'");
    }

    #[test]
    fn output_is_capped_not_unbounded() {
        let mut c = Collect::default();
        for _ in 0..10 {
            c.push(&vec![b'x'; OUT_CAP / 2], false);
        }
        assert_eq!(c.out.len(), OUT_CAP);
        assert!(c.truncated);
        c.push(b"err", true);
        assert_eq!(c.err, b"err"); // stderr has its own budget
    }

    #[test]
    fn render_shows_exit_code_and_stderr() {
        let r = ExecResult { stdout: "ok".into(), stderr: "warn\n".into(), code: Some(3), ..Default::default() };
        assert_eq!(r.render(), "[exit code 3]\nok\n[stderr]\nwarn\n");
        let t = ExecResult { timed_out: true, ..Default::default() };
        assert!(t.render().contains("timed out"));
    }
}
