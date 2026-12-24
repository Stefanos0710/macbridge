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

#[derive(Clone)]
struct Login {
    host: String,
    user: String,
    pass: String,
    revision: u64,
}

struct CachedConnection {
    revision: u64,
    handle: Handle<Hnd>,
}

pub struct Ssh {
    creds: std::sync::Mutex<Login>,
    conn: Mutex<Option<CachedConnection>>,
}

impl Ssh {
    pub fn new(cfg: &Config) -> Arc<Ssh> {
        Arc::new(Ssh { creds: std::sync::Mutex::new(Self::creds_of(cfg, 0)), conn: Mutex::new(None) })
    }

    /// Pin a power action to the selected Mac, even if the viewer later switches hosts.
    pub(crate) fn power_connection(&self, host: &str, user: &str) -> Option<Arc<Ssh>> {
        let creds = self.creds.lock().unwrap();
        if creds.host != host || creds.user != user {
            return None;
        }
        Some(Arc::new(Ssh { creds: std::sync::Mutex::new(creds.clone()), conn: Mutex::new(None) }))
    }

    pub(crate) fn matches_power_target(&self, host: &str, user: &str) -> bool {
        let creds = self.creds.lock().unwrap();
        creds.host == host && creds.user == user
    }

    fn creds_of(cfg: &Config, revision: u64) -> Login {
        Login { host: cfg.host.clone(), user: cfg.auth.user.clone(), pass: cfg.auth.pass.clone(), revision }
    }

    /// Change the target synchronously; cached SSH sessions are tagged with this login revision.
    pub fn update(&self, cfg: &Config) {
        let mut current = self.creds.lock().unwrap();
        let revision = current.revision.wrapping_add(1);
        *current = Self::creds_of(cfg, revision);
    }

    fn ensure_current(&self, revision: u64) -> Result<()> {
        if self.creds.lock().unwrap().revision != revision {
            bail!("The selected Mac changed during the SSH connection");
        }
        Ok(())
    }

    async fn connect_to(host: &str, user: &str, pass: &str) -> Result<Handle<Hnd>> {
        if pass.is_empty() {
            bail!("SSH requires a saved Mac password. Open Connections to add it.");
        }
        let cfg = Arc::new(client::Config::default());
        let mut h = timeout(Duration::from_secs(10), client::connect(cfg, (host, 22), Hnd))
            .await
            .context("SSH connect timed out")?
            .with_context(|| format!("cannot reach SSH on {host}"))?;
        let auth = h.authenticate_password(user.to_owned(), pass.to_owned()).await?;
        if !auth.success() {
            bail!("SSH login failed for {user} (is Remote Login enabled on the Mac?)");
        }
        Ok(h)
    }

    async fn open(&self) -> Result<russh::Channel<client::Msg>> {
        let mut g = self.conn.lock().await;
        let login = self.creds.lock().unwrap().clone();
        if g.as_ref().is_some_and(|cached| cached.revision != login.revision) {
            *g = None;
        }
        if let Some(cached) = g.as_ref()
            && let Ok(c) = cached.handle.channel_open_session().await {
            self.ensure_current(login.revision)?;
            return Ok(c);
        }
        let h = Self::connect_to(&login.host, &login.user, &login.pass).await?;
        let c = h.channel_open_session().await?;
        self.ensure_current(login.revision)?;
        *g = Some(CachedConnection { revision: login.revision, handle: h });
        Ok(c)
    }

    /// Download a regular file. Progress receives the number of bytes written.
    /// The destination must not exist; incomplete transfers leave it untouched.
    /// `idle_timeout` bounds each wait for remote output, not the total duration.
    pub async fn download<F>(&self, remote: &str, destination: &std::path::Path, idle_timeout: Duration, mut progress: F) -> Result<u64>
    where F: FnMut(u64) + Send {
        use tokio::io::AsyncWriteExt;
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        if remote.is_empty() || remote.contains('\0') { bail!("Invalid remote path"); }
        if tokio::fs::try_exists(destination).await.context("Cannot check the Windows destination")? {
            bail!("The destination file already exists. Choose a new name.");
        }
        let parent = destination.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(std::path::Path::new("."));
        // create_new avoids collisions and never follows an existing temporary path.
        let (temp, file) = loop {
            let path = parent.join(format!(".macbridge-{}-{}.part", std::process::id(), NEXT.fetch_add(1, Ordering::Relaxed)));
            match tokio::fs::OpenOptions::new().write(true).create_new(true).open(&path).await {
                Ok(file) => break (path, file),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e).context("Cannot create temporary download file"),
            }
        };
        // Drop the open file before removing its temporary name, including on errors.
        struct Cleanup {
            path: std::path::PathBuf,
            file: Option<tokio::fs::File>,
        }
        impl Drop for Cleanup {
            fn drop(&mut self) {
                drop(self.file.take());
                let _ = std::fs::remove_file(&self.path);
            }
        }
        let mut cleanup = Cleanup { path: temp, file: Some(file) };
        let mut ch = self.open().await?;
        let quoted = shell_quote(remote);
        ch.exec(true, format!("test -f {quoted} && /bin/cat < {quoted}")).await?;
        let mut bytes = 0u64;
        let mut status = None;
        let mut stderr = Vec::new();
        loop {
            let msg = timeout(idle_timeout, ch.wait()).await.context("Download stalled")?;
            match msg {
                Some(ChannelMsg::Data { data }) => {
                    cleanup.file.as_mut().unwrap().write_all(&data).await.context("Cannot write download")?;
                    bytes = bytes.checked_add(data.len() as u64).context("Download size overflow")?;
                    progress(bytes);
                }
                Some(ChannelMsg::ExtendedData { data, .. }) => {
                    let room = 8192usize.saturating_sub(stderr.len());
                    stderr.extend_from_slice(&data[..data.len().min(room)]);
                }
                Some(ChannelMsg::ExitStatus { exit_status }) => status = Some(exit_status),
                Some(ChannelMsg::Close) | None => break,
                _ => {}
            }
        }
        if status != Some(0) {
            bail!("Remote download failed (exit {:?}): {}", status, String::from_utf8_lossy(&stderr));
        }
        cleanup.file.as_mut().unwrap().flush().await.context("Cannot flush download")?;
        drop(cleanup.file.take());
        // Hard-link publication is atomic and fails if the destination exists.
        tokio::fs::hard_link(&cleanup.path, destination).await.context("Cannot save download (destination may already exist or the filesystem may not support hard links)")?;
        Ok(bytes)
    }

    /// Ask Finder for its one selected item. Finder may request automation permission on the Mac.
    pub async fn selected_finder_file(&self) -> Result<String> {
        let script = "tell application \"Finder\"\nset selectedItems to selection\nif (count of selectedItems) is not 1 then error \"Select exactly one file in Finder.\"\nset chosenItem to item 1 of selectedItems as alias\nend tell\nPOSIX path of chosenItem";
        let command = format!("/usr/bin/osascript -e {}", shell_quote(script));
        let channel = self.open().await?;
        channel.exec(true, command).await?;
        let result = Self::collect(channel, Duration::from_secs(30)).await?;
        if result.timed_out || result.code != Some(0) {
            bail!("Could not read the Finder selection: {}", result.render());
        }
        if result.truncated {
            bail!("The selected path is too long to retrieve");
        }
        finder_path(&result.stdout)
    }

    /// Run `cmd` in a login shell (optionally in `cwd`). On timeout returns what arrived so far.
    pub async fn exec(&self, cmd: &str, cwd: Option<&str>, max: Duration) -> Result<ExecResult> {
        let script = match cwd {
            Some(d) => format!("cd {} && {cmd}", shell_quote(d)),
            None => cmd.to_string(),
        };
        let ch = self.open().await?;
        ch.exec(true, format!("/bin/zsh -l -c {}", shell_quote(&script))).await?;
        Self::collect(ch, max).await
    }

    /// Run only the app's power-management commands as administrator. The saved
    /// Mac password is sent through SSH stdin, never through the command line.
    pub(crate) async fn sudo_pmset(&self, args: &[&str]) -> Result<ExecResult> {
        let login = self.creds.lock().unwrap().clone();
        if login.pass.contains(['\n', '\r']) {
            bail!("The Mac password contains a newline and cannot be sent to sudo");
        }
        // The connection and sudo password must use the same credentials, even
        // if the selected Mac changes while this operation is running.
        let h = Self::connect_to(&login.host, &login.user, &login.pass).await?;
        let ch = h.channel_open_session().await?;
        let args = args.iter().map(|arg| shell_quote(arg)).collect::<Vec<_>>().join(" ");
        ch.exec(true, format!("/usr/bin/sudo -S -k -p '' -- /usr/bin/pmset {args}")).await?;
        let mut input = login.pass.into_bytes();
        input.push(b'\n');
        ch.data_bytes(input).await?;
        ch.eof().await?;
        Self::collect(ch, Duration::from_secs(10)).await
    }

    async fn collect(mut ch: russh::Channel<client::Msg>, max: Duration) -> Result<ExecResult> {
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

fn finder_path(output: &str) -> Result<String> {
    // osascript prints exactly one line terminator after the POSIX path.
    let path = output.strip_suffix('\n').unwrap_or(output);
    if !path.starts_with('/') || path.ends_with('/') || path.contains('\0') {
        bail!("Select one regular file in Finder, then try again");
    }
    Ok(path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finder_selection_keeps_spaces_and_only_removes_the_output_terminator() {
        assert_eq!(finder_path("/Users/stefanos/My files/report .pdf\n").unwrap(), "/Users/stefanos/My files/report .pdf");
        assert_eq!(finder_path("/Users/stefanos/file\n\n").unwrap(), "/Users/stefanos/file\n");
        assert!(finder_path("/Users/stefanos/folder/\n").is_err());
        assert!(finder_path("no selection\n").is_err());
        assert!(finder_path("/a\0b\n").is_err());
    }

    #[test]
    fn profile_switch_invalidates_old_ssh_login_and_keeps_power_target_pinned() {
        use crate::rfb::Auth;
        let first = Config { host: "first.local".into(), port: 5900, auth: Auth { user: "user".into(), pass: "first".into() } };
        let second = Config { host: "second.local".into(), port: 5900, auth: Auth { user: "user".into(), pass: "second".into() } };
        let ssh = Ssh::new(&first);
        let revision = ssh.creds.lock().unwrap().revision;
        let pinned = ssh.power_connection(&first.host, &first.auth.user).unwrap();
        ssh.update(&second);
        assert!(ssh.ensure_current(revision).is_err());
        assert!(ssh.matches_power_target(&second.host, &second.auth.user));
        assert!(ssh.power_connection(&first.host, &first.auth.user).is_none());
        assert!(pinned.matches_power_target(&first.host, &first.auth.user));
    }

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
