//! The Mac screen session: one actor owns the RFB connection and the framebuffer.
//! The GUI and the MCP server share a cloneable `Handle`.

use crate::keys;
use crate::rfb::{self, Auth, AuthFailed, Event, StreamMode, UpdateStats};
use anyhow::{Context, Result, bail};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{sleep, timeout};

#[derive(Clone)]
pub struct Config {
    pub host: String,
    pub port: u16,
    pub auth: Auth,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected { w: u32, h: u32, name: String },
    /// Will retry automatically.
    Disconnected(String),
    /// Wrong credentials: waits for new ones, never retries on its own.
    AuthFailed(String),
}

/// Changed region since the last `take_patches`.
pub struct Patch {
    pub fb_size: (usize, usize),
    pub x: usize,
    pub y: usize,
    pub w: usize,
    pub h: usize,
    pub rgba: Vec<u8>,
}

pub struct Frame {
    w: usize,
    h: usize,
    px: Vec<u8>,
    dirty: Vec<[usize; 4]>,
    full: bool,
}

impl Frame {
    fn new(w: usize, h: usize) -> Self {
        Frame { w, h, px: vec![0; w * h * 4], dirty: Vec::new(), full: true }
    }

    fn resize(&mut self, w: usize, h: usize) {
        *self = Frame::new(w, h);
    }

    fn mark(&mut self, x0: usize, y0: usize, x1: usize, y1: usize) {
        if self.full || x0 == x1 || y0 == y1 {
            return;
        }
        // Keep distant cursor/text changes separate instead of uploading the screen between them.
        let mut region = [x0, y0, x1, y1];
        let mut i = 0;
        while i < self.dirty.len() {
            let [a, b, c, d] = self.dirty[i];
            let merged = [region[0].min(a), region[1].min(b), region[2].max(c), region[3].max(d)];
            let merged_area = (merged[2] - merged[0]) * (merged[3] - merged[1]);
            let separate_area = (region[2] - region[0]) * (region[3] - region[1]) + (c - a) * (d - b);
            if region[0] <= c && region[2] >= a && region[1] <= d && region[3] >= b
                && merged_area <= separate_area.saturating_mul(2)
            {
                region = merged;
                self.dirty.swap_remove(i);
                i = 0;
            } else {
                i += 1;
            }
        }
        self.dirty.push(region);
        // Bound GPU uploads while avoiding a full-screen bounding box for scattered changes.
        if self.dirty.len() > 16 {
            let mut best = (0, 1, usize::MAX);
            for i in 0..self.dirty.len() {
                for j in i + 1..self.dirty.len() {
                    let [a, b, c, d] = self.dirty[i];
                    let [x, y, w, h] = self.dirty[j];
                    let union = (c.max(w) - a.min(x)) * (d.max(h) - b.min(y));
                    let separate = (c - a) * (d - b) + (w - x) * (h - y);
                    let extra = union.saturating_sub(separate);
                    if extra < best.2 {
                        best = (i, j, extra);
                    }
                }
            }
            let [x, y, w, h] = self.dirty.swap_remove(best.1);
            let [a, b, c, d] = &mut self.dirty[best.0];
            *a = (*a).min(x);
            *b = (*b).min(y);
            *c = (*c).max(w);
            *d = (*d).max(h);
        }
    }

    fn blit(&mut self, x: usize, y: usize, w: usize, h: usize, src: &[u8]) {
        if x >= self.w || y >= self.h || src.len() < w * h * 4 {
            return;
        }
        let (cw, ch) = (w.min(self.w - x), h.min(self.h - y));
        for row in 0..ch {
            let d = ((y + row) * self.w + x) * 4;
            self.px[d..d + cw * 4].copy_from_slice(&src[row * w * 4..][..cw * 4]);
        }
        self.mark(x, y, x + cw, y + ch);
    }

    fn copy(&mut self, sx: usize, sy: usize, x: usize, y: usize, w: usize, h: usize) {
        if sx >= self.w || sy >= self.h || x >= self.w || y >= self.h {
            return;
        }
        let cw = w.min(self.w - sx).min(self.w - x);
        let ch = h.min(self.h - sy).min(self.h - y);
        // Move rows in an overlap-safe order and use memmove within each row.
        // Scrolling can copy most of the framebuffer, so avoid a second full-size allocation.
        for i in 0..ch {
            let row = if y > sy { ch - 1 - i } else { i };
            let src = ((sy + row) * self.w + sx) * 4;
            let dst = ((y + row) * self.w + x) * 4;
            self.px.copy_within(src..src + cw * 4, dst);
        }
        self.mark(x, y, x + cw, y + ch);
    }

    fn region(&self, x: usize, y: usize, w: usize, h: usize) -> Vec<u8> {
        let mut o = Vec::with_capacity(w * h * 4);
        for row in y..y + h {
            o.extend_from_slice(&self.px[(row * self.w + x) * 4..][..w * 4]);
        }
        o
    }

    fn take_patches(&mut self) -> Vec<Patch> {
        let fb_size = (self.w, self.h);
        let regions = if self.full {
            self.dirty.clear();
            vec![[0, 0, self.w, self.h]]
        } else {
            std::mem::take(&mut self.dirty)
        };
        self.full = false;
        regions.into_iter().filter_map(|[x0, y0, x1, y1]| {
            let (w, h) = (x1 - x0, y1 - y0);
            (w > 0 && h > 0).then(|| Patch { fb_size, x: x0, y: y0, w, h, rgba: self.region(x0, y0, w, h) })
        }).collect()
    }
}

enum Cmd {
    Pointer { x: u16, y: u16, buttons: u8 },
    Key { sym: u32, down: bool },
    UsePassword { revision: u64, reply: oneshot::Sender<Result<()>> },
    SetConfig(Config),
    SetMode(StreamMode),
}

#[derive(Default)]
struct StreamStats {
    samples: VecDeque<(Instant, UpdateStats)>,
    encoding: Option<&'static str>,
}

pub struct StreamMetrics {
    pub updates_per_second: usize,
    pub megabits_per_second: f64,
    pub encoding: Option<&'static str>,
    pub receive_ms: Option<f64>,
}

impl StreamStats {
    fn record(&mut self, update: UpdateStats) {
        let now = Instant::now();
        while self.samples.front().is_some_and(|(time, _)| now.duration_since(*time) >= Duration::from_secs(1)) {
            self.samples.pop_front();
        }
        if update.encoding.is_some() {
            self.encoding = update.encoding;
        }
        self.samples.push_back((now, update));
    }

    fn metrics(&self) -> StreamMetrics {
        let now = Instant::now();
        let recent = self.samples.iter().filter(|(time, _)| now.duration_since(*time) < Duration::from_secs(1));
        let mut updates = 0;
        let mut bytes = 0;
        let mut seconds = 0.0;
        for (_, sample) in recent {
            if sample.encoding.is_some() {
                updates += 1;
                seconds += sample.receive_time.as_secs_f64();
            }
            bytes += sample.bytes;
        }
        StreamMetrics {
            updates_per_second: updates,
            megabits_per_second: bytes as f64 * 8.0 / 1_000_000.0,
            encoding: self.encoding,
            receive_ms: (updates > 0).then(|| seconds * 1000.0 / updates as f64),
        }
    }
}

struct Shared {
    fb: Mutex<Frame>,
    tx: mpsc::UnboundedSender<Cmd>,
    status: watch::Sender<Status>,
    connection_revision: AtomicU64,
    frame_ready: watch::Sender<bool>,
    stats: Mutex<StreamStats>,
    repaint: OnceLock<Box<dyn Fn() + Send + Sync>>,
    /// Size of the last screenshot handed out; agent coordinates are relative to it.
    shot: Mutex<Option<(u32, u32)>>,
}

impl Shared {
    fn new(tx: mpsc::UnboundedSender<Cmd>, status: watch::Sender<Status>) -> Self {
        let (frame_ready, _) = watch::channel(false);
        Shared {
            fb: Mutex::new(Frame::new(0, 0)),
            tx,
            status,
            connection_revision: AtomicU64::new(0),
            frame_ready,
            stats: Mutex::new(StreamStats::default()),
            repaint: OnceLock::new(),
            shot: Mutex::new(None),
        }
    }

    /// `send_replace`, not `send`: `send` drops the value when nobody is subscribed yet.
    fn set_status(&self, s: Status) {
        self.status.send_replace(s);
    }
}

#[derive(Clone)]
pub struct Handle(Arc<Shared>);

enum Exit {
    NewConfig(Config),
    NewMode(StreamMode),
    Closed,
}

impl Handle {
    /// Must be called inside a tokio runtime.
    pub fn spawn(cfg: Config) -> Handle {
        let (tx, rx) = mpsc::unbounded_channel();
        let (status, _) = watch::channel(Status::Connecting);
        let sh = Arc::new(Shared::new(tx, status));
        tokio::spawn(run(sh.clone(), rx, cfg));
        Handle(sh)
    }

    pub fn set_repaint(&self, f: impl Fn() + Send + Sync + 'static) {
        let _ = self.0.repaint.set(Box::new(f));
    }

    pub fn status(&self) -> Status {
        self.0.status.borrow().clone()
    }

    pub fn watch_status(&self) -> watch::Receiver<Status> {
        self.0.status.subscribe()
    }

    pub fn size(&self) -> (u32, u32) {
        let f = self.0.fb.lock().unwrap();
        (f.w as u32, f.h as u32)
    }

    pub fn take_patches(&self) -> Vec<Patch> {
        self.0.fb.lock().unwrap().take_patches()
    }

    pub fn reconnect(&self, cfg: Config) {
        // A newly selected profile must not expose the previous Mac's frame or shot coordinates.
        self.0.set_status(Status::Connecting);
        self.0.connection_revision.fetch_add(1, Ordering::SeqCst);
        self.0.frame_ready.send_replace(false);
        self.0.fb.lock().unwrap().resize(0, 0);
        *self.0.shot.lock().unwrap() = None;
        let _ = self.0.tx.send(Cmd::SetConfig(cfg));
    }

    pub fn set_stream_mode(&self, mode: StreamMode) {
        let _ = self.0.tx.send(Cmd::SetMode(mode));
    }

    pub fn stream_metrics(&self) -> StreamMetrics {
        self.0.stats.lock().unwrap().metrics()
    }

    pub fn pointer(&self, x: u16, y: u16, buttons: u8) {
        let _ = self.0.tx.send(Cmd::Pointer { x, y, buttons });
    }

    pub fn key(&self, sym: u32, down: bool) {
        let _ = self.0.tx.send(Cmd::Key { sym, down });
    }

    /// Wait until connected, or fail with the current status text.
    pub async fn wait_connected(&self, max: Duration) -> Result<()> {
        let mut rx = self.watch_status();
        let ok = timeout(max, async {
            loop {
                match &*rx.borrow_and_update() {
                    Status::Connected { .. } => return Ok(()),
                    Status::AuthFailed(m) => return Err(anyhow::anyhow!("Mac login failed: {m}")),
                    _ => {}
                }
                if rx.changed().await.is_err() {
                    return Err(anyhow::anyhow!("session ended"));
                }
            }
        })
        .await;
        match ok {
            Ok(r) => r,
            Err(_) => bail!("not connected to the Mac ({:?})", self.status()),
        }
    }

    /// The initial framebuffer request must finish before a complete screenshot is available.
    pub async fn wait_frame(&self, max: Duration) -> Result<()> {
        let mut ready = self.0.frame_ready.subscribe();
        let _ = timeout(max, ready.wait_for(|ready| *ready)).await.context("initial framebuffer timed out")??;
        Ok(())
    }

    /// Agent coordinates (in the last screenshot's pixel space) -> framebuffer pixel.
    pub fn from_shot(&self, x: i32, y: i32) -> (u16, u16) {
        let (fw, fh) = self.size();
        let shot = *self.0.shot.lock().unwrap();
        let (sw, sh) = shot.unwrap_or((fw, fh));
        scale_point((x, y), (sw, sh), (fw, fh))
    }

    pub async fn click(&self, x: i32, y: i32, button: u8, count: u32) -> Result<()> {
        self.wait_connected(Duration::from_secs(5)).await?;
        let (x, y) = self.from_shot(x, y);
        let mask = match button {
            2 => 0x02,
            3 => 0x04,
            _ => 0x01,
        };
        self.pointer(x, y, 0);
        sleep(Duration::from_millis(30)).await;
        for _ in 0..count.max(1) {
            self.pointer(x, y, mask);
            sleep(Duration::from_millis(40)).await;
            self.pointer(x, y, 0);
            sleep(Duration::from_millis(60)).await;
        }
        Ok(())
    }

    pub async fn drag(&self, x1: i32, y1: i32, x2: i32, y2: i32) -> Result<()> {
        self.wait_connected(Duration::from_secs(5)).await?;
        let (a, b) = (self.from_shot(x1, y1), self.from_shot(x2, y2));
        self.pointer(a.0, a.1, 0);
        sleep(Duration::from_millis(40)).await;
        self.pointer(a.0, a.1, 1);
        sleep(Duration::from_millis(80)).await;
        for i in 1..=10u32 {
            let lerp = |p: u16, q: u16| (p as i32 + (q as i32 - p as i32) * i as i32 / 10) as u16;
            self.pointer(lerp(a.0, b.0), lerp(a.1, b.1), 1);
            sleep(Duration::from_millis(20)).await;
        }
        self.pointer(b.0, b.1, 0);
        Ok(())
    }

    /// `clicks` > 0 scrolls down, < 0 up (wheel buttons 5 / 4).
    pub async fn scroll(&self, x: i32, y: i32, clicks: i32) -> Result<()> {
        self.wait_connected(Duration::from_secs(5)).await?;
        let (x, y) = self.from_shot(x, y);
        self.pointer(x, y, 0);
        let mask = if clicks > 0 { 0x10 } else { 0x08 };
        for _ in 0..clicks.unsigned_abs().min(100) {
            self.pointer(x, y, mask);
            sleep(Duration::from_millis(15)).await;
            self.pointer(x, y, 0);
            sleep(Duration::from_millis(15)).await;
        }
        Ok(())
    }

    pub async fn type_text(&self, text: &str) -> Result<()> {
        self.wait_connected(Duration::from_secs(5)).await?;
        for c in text.chars() {
            let sym = keys::char_keysym(c);
            self.key(sym, true);
            sleep(Duration::from_millis(6)).await;
            self.key(sym, false);
            sleep(Duration::from_millis(6)).await;
        }
        Ok(())
    }

    /// Ask the connected session to type its own login password directly.
    pub async fn use_password(&self) -> Result<()> {
        let revision = self.0.connection_revision.load(Ordering::SeqCst);
        if !matches!(self.status(), Status::Connected { .. }) {
            bail!("The Mac must be connected before entering its password");
        }
        let (reply, result) = oneshot::channel();
        self.0.tx.send(Cmd::UsePassword { revision, reply }).map_err(|_| anyhow::anyhow!("Screen session ended"))?;
        timeout(Duration::from_secs(10), result).await
            .context("Password entry timed out; check the password field before retrying")?
            .context("The screen connection changed; check the password field before retrying")?
    }

    pub async fn press(&self, combo: &str) -> Result<()> {
        let syms = keys::parse_combo(combo)?;
        self.wait_connected(Duration::from_secs(5)).await?;
        for &s in &syms {
            self.key(s, true);
            sleep(Duration::from_millis(15)).await;
        }
        sleep(Duration::from_millis(30)).await;
        for &s in syms.iter().rev() {
            self.key(s, false);
            sleep(Duration::from_millis(15)).await;
        }
        Ok(())
    }

    /// PNG of the whole screen, at most `max_w` wide. Returns (png, (width, height)).
    pub async fn screenshot_png(&self, max_w: u32) -> Result<(Vec<u8>, (u32, u32))> {
        self.wait_connected(Duration::from_secs(5)).await?;
        self.wait_frame(Duration::from_secs(5)).await?;
        let (w, h, px) = {
            let f = self.0.fb.lock().unwrap();
            (f.w as u32, f.h as u32, f.px.clone())
        };
        if w == 0 || h == 0 {
            bail!("no screen data yet");
        }
        let (nw, nh) = shot_size(w, h, max_w);
        let png = tokio::task::spawn_blocking(move || -> Result<Vec<u8>> {
            let img = image::RgbaImage::from_raw(w, h, px).context("bad frame")?;
            let img = if (nw, nh) != (w, h) {
                image::imageops::resize(&img, nw, nh, image::imageops::FilterType::Triangle)
            } else {
                img
            };
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img).write_to(&mut out, image::ImageFormat::Png)?;
            Ok(out.into_inner())
        })
        .await??;
        *self.0.shot.lock().unwrap() = Some((nw, nh));
        Ok((png, (nw, nh)))
    }
}

pub fn shot_size(w: u32, h: u32, max_w: u32) -> (u32, u32) {
    if max_w == 0 || w <= max_w {
        (w, h)
    } else {
        (max_w, ((h as u64 * max_w as u64) / w as u64).max(1) as u32)
    }
}

pub fn scale_point(p: (i32, i32), from: (u32, u32), to: (u32, u32)) -> (u16, u16) {
    let f = |v: i32, a: u32, b: u32| -> u16 {
        if a == 0 || b == 0 {
            return 0;
        }
        let v = v.clamp(0, a as i32 - 1) as i64;
        (((2 * v + 1) * b as i64 / (2 * a as i64)).min(b as i64 - 1)) as u16
    };
    (f(p.0, from.0, to.0), f(p.1, from.1, to.1))
}

async fn run(sh: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<Cmd>, mut cfg: Config) {
    let mut backoff = 1u64;
    let mut mode = StreamMode::default();
    loop {
        sh.frame_ready.send_replace(false);
        *sh.stats.lock().unwrap() = StreamStats::default();
        sh.set_status(Status::Connecting);
        match once(&sh, &mut rx, &cfg, mode).await {
            Ok(Exit::NewConfig(c)) => {
                cfg = c;
                backoff = 1;
            }
            Ok(Exit::NewMode(next)) => {
                mode = next;
                backoff = 1;
            }
            Ok(Exit::Closed) => return,
            Err(e) if e.downcast_ref::<AuthFailed>().is_some() => {
                sh.set_status(Status::AuthFailed(e.to_string()));
                repaint(&sh);
                // Wait for new credentials; ignore input meanwhile.
                loop {
                    match rx.recv().await {
                        Some(Cmd::SetConfig(c)) => {
                            cfg = c;
                            break;
                        }
                        Some(Cmd::SetMode(next)) => mode = next,
                        Some(_) => {}
                        None => return,
                    }
                }
            }
            Err(e) => {
                tracing::warn!("vnc: {e:#}");
                sh.set_status(Status::Disconnected(format!("{e:#}")));
                repaint(&sh);
                let mut new = None;
                let wait = sleep(Duration::from_secs(backoff));
                tokio::pin!(wait);
                loop {
                    tokio::select! {
                        _ = &mut wait => break,
                        c = rx.recv() => match c {
                            Some(Cmd::SetConfig(c)) => { new = Some(c); break; }
                            Some(Cmd::SetMode(next)) => { mode = next; new = Some(cfg.clone()); break; }
                            Some(_) => {}
                            None => return,
                        },
                    }
                }
                match new {
                    Some(c) => {
                        cfg = c;
                        backoff = 1;
                    }
                    None => backoff = (backoff * 2).min(10),
                }
            }
        }
        repaint(&sh);
    }
}

fn repaint(sh: &Shared) {
    if let Some(f) = sh.repaint.get() {
        f();
    }
}

async fn once(sh: &Arc<Shared>, rx: &mut mpsc::UnboundedReceiver<Cmd>, cfg: &Config, mode: StreamMode) -> Result<Exit> {
    let stream = timeout(Duration::from_secs(10), TcpStream::connect((cfg.host.as_str(), cfg.port)))
        .await
        .context("connect timed out")?
        .with_context(|| format!("cannot reach {}:{}", cfg.host, cfg.port))?;
    stream.set_nodelay(true).ok();
    run_stream(sh, rx, cfg, stream, mode).await
}

async fn run_stream<S>(sh: &Arc<Shared>, rx: &mut mpsc::UnboundedReceiver<Cmd>, cfg: &Config, stream: S, mode: StreamMode) -> Result<Exit>
where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let revision = sh.connection_revision.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let (mut reader, mut writer, info) = timeout(Duration::from_secs(20), rfb::connect(stream, &cfg.auth, mode))
        .await
        .context("login timed out")??;
    tracing::info!("vnc connected to {:?} ({}x{})", info.name, info.w, info.h);
    let (mut fw, mut fh) = (info.w, info.h);
    let name = info.name;
    sh.fb.lock().unwrap().resize(fw as usize, fh as usize);
    sh.set_status(Status::Connected { w: fw as u32, h: fh as u32, name: name.clone() });
    repaint(sh);
    writer.request(false, 0, 0, fw, fh).await?;

    let (etx, mut erx) = mpsc::channel(64);
    let reader_task = tokio::spawn(async move {
        loop {
            let ev = reader.next_event().await;
            let stop = ev.is_err();
            if etx.send(ev).await.is_err() || stop {
                break;
            }
        }
    });
    let res: Result<Exit> = async {
        let mut full = false;
        let mut received_pixels = false;
        'input: loop {
            tokio::select! {
                ev = erx.recv() => {
                    let ev = ev.context("connection closed")??;
                    if let Event::UpdateComplete(stats) = ev {
                        sh.stats.lock().unwrap().record(stats);
                        let incremental = !full && (received_pixels || *sh.frame_ready.borrow());
                        sh.frame_ready.send_if_modified(|ready| {
                            let changed = *ready != incremental;
                            *ready = incremental;
                            changed
                        });
                        // One new request per completed update, including empty updates.
                        writer.request(incremental, 0, 0, fw, fh).await?;
                        full = false;
                        received_pixels = false;
                        continue;
                    }
                    {
                        let mut f = sh.fb.lock().unwrap();
                        match ev {
                            Event::Update { x, y, w, h, rgba } => {
                                f.blit(x as _, y as _, w as _, h as _, &rgba);
                                received_pixels = true;
                            }
                            Event::Copy { sx, sy, x, y, w, h } => f.copy(sx as _, sy as _, x as _, y as _, w as _, h as _),
                            Event::Resize { w, h } => {
                                f.resize(w as _, h as _);
                                (fw, fh) = (w, h);
                                full = true;
                                received_pixels = false;
                                sh.frame_ready.send_replace(false);
                                sh.set_status(Status::Connected { w: fw as u32, h: fh as u32, name: name.clone() });
                            }
                            Event::UpdateComplete(_) => unreachable!(),
                        }
                    }
                    repaint(sh);
                }
                c = rx.recv() => match c {
                    None => return Ok(Exit::Closed),
                    Some(Cmd::SetConfig(c)) => return Ok(Exit::NewConfig(c)),
                    Some(Cmd::SetMode(next)) => return Ok(Exit::NewMode(next)),
                    Some(Cmd::Pointer { x, y, buttons }) => writer.pointer(buttons, x, y).await?,
                    Some(Cmd::Key { sym, down }) => writer.key(sym, down).await?,
                    Some(Cmd::UsePassword { revision: requested, reply }) => {
                        if reply.is_closed() {
                            continue;
                        }
                        if requested != revision || requested != sh.connection_revision.load(Ordering::SeqCst) {
                            let _ = reply.send(Err(anyhow::anyhow!("The screen connection changed; focus the password field again")));
                            continue;
                        }
                        let pass = &cfg.auth.pass;
                        if pass.is_empty() || pass.chars().any(char::is_control) {
                            let _ = reply.send(Err(anyhow::anyhow!("The Mac password is empty or contains unsupported control characters")));
                            continue;
                        }
                        // Keep the entire password in this stream's input sequence, so other queued
                        // mouse and keyboard events cannot interrupt it or redirect it to another Mac.
                        for c in pass.chars() {
                            if reply.is_closed() || requested != sh.connection_revision.load(Ordering::SeqCst) {
                                let _ = reply.send(Err(anyhow::anyhow!("Password entry interrupted; check the password field before retrying")));
                                continue 'input;
                            }
                            let sym = keys::char_keysym(c);
                            writer.key(sym, true).await?;
                            sleep(Duration::from_millis(6)).await;
                            writer.key(sym, false).await?;
                            sleep(Duration::from_millis(6)).await;
                        }
                        let _ = reply.send(Ok(()));
                    }
                },
            }
        }
    }
    .await;
    reader_task.abort();
    res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn framebuffer_requests_resume_after_empty_updates_and_resize() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream, duplex};

        async fn expect_request(server: &mut DuplexStream, incremental: bool, w: u16, h: u16) {
            let mut req = [0; 10];
            server.read_exact(&mut req).await.unwrap();
            let [w1, w2] = w.to_be_bytes();
            let [h1, h2] = h.to_be_bytes();
            assert_eq!(req, [3, incremental as u8, 0, 0, 0, 0, w1, w2, h1, h2]);
        }

        fn rect(w: u16, h: u16, encoding: i32) -> Vec<u8> {
            let mut result = vec![0; 4];
            result.extend(w.to_be_bytes());
            result.extend(h.to_be_bytes());
            result.extend(encoding.to_be_bytes());
            result
        }

        async fn full_update(server: &mut DuplexStream, w: u16, h: u16) {
            let mut update = vec![0, 0, 0, 1];
            update.extend(rect(w, h, 0));
            update.extend([0, 0, 255, 0].repeat(w as usize * h as usize));
            server.write_all(&update).await.unwrap();
        }

        timeout(Duration::from_secs(3), async {
            let (client, mut server) = duplex(4096);
            let (tx, mut rx) = mpsc::unbounded_channel();
            let (status, _) = watch::channel(Status::Connecting);
            let sh = Arc::new(Shared::new(tx, status));
            let cfg = Config { host: String::new(), port: 0, auth: Auth { user: String::new(), pass: "A!é".into() } };
            let session = tokio::spawn({
                let sh = sh.clone();
                async move { run_stream(&sh, &mut rx, &cfg, client, StreamMode::FullColor).await }
            });

            server.write_all(b"RFB 003.008\n").await.unwrap();
            server.read_exact(&mut [0; 12]).await.unwrap();
            server.write_all(&[1, 1]).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 1);
            server.write_u32(0).await.unwrap();
            assert_eq!(server.read_u8().await.unwrap(), 1);
            server.write_u16(2).await.unwrap();
            server.write_u16(2).await.unwrap();
            server.write_all(&[0; 16]).await.unwrap();
            server.write_u32(1).await.unwrap();
            server.write_all(b"t").await.unwrap();
            server.read_exact(&mut [0; 20]).await.unwrap(); // SetPixelFormat
            assert_eq!(server.read_u8().await.unwrap(), 2); // SetEncodings
            server.read_u8().await.unwrap();
            let count = server.read_u16().await.unwrap() as usize;
            server.read_exact(&mut vec![0; count * 4]).await.unwrap();

            expect_request(&mut server, false, 2, 2).await;
            server.write_all(&[0, 0, 0, 0]).await.unwrap();
            expect_request(&mut server, false, 2, 2).await;
            assert!(!*sh.frame_ready.borrow());
            full_update(&mut server, 2, 2).await;
            expect_request(&mut server, true, 2, 2).await;
            assert!(*sh.frame_ready.borrow());

            let mut resize = vec![0, 0, 0, 2];
            resize.extend(rect(3, 2, -223));
            resize.extend(rect(1, 1, 0));
            resize.extend([0, 0, 255, 0]);
            server.write_all(&resize).await.unwrap();
            expect_request(&mut server, false, 3, 2).await;
            assert!(!*sh.frame_ready.borrow());
            server.write_all(&[0, 0, 0, 0]).await.unwrap();
            expect_request(&mut server, false, 3, 2).await;
            assert!(!*sh.frame_ready.borrow());

            full_update(&mut server, 3, 2).await;
            expect_request(&mut server, true, 3, 2).await;
            server.write_all(&[0, 0, 0, 0]).await.unwrap();
            expect_request(&mut server, true, 3, 2).await;
            assert!(*sh.frame_ready.borrow());
            assert_eq!(sh.fb.lock().unwrap().region(0, 0, 3, 2), [255, 0, 0, 255].repeat(6));

            let (reply, result) = oneshot::channel();
            sh.tx.send(Cmd::UsePassword { revision: 0, reply }).unwrap();
            assert!(result.await.unwrap().is_err());

            let handle = Handle(sh.clone());
            let password_entry = tokio::spawn(async move { handle.use_password().await });
            for sym in [0x41u32, 0x21, 0xe9] {
                for down in [1, 0] {
                    let mut event = [0; 8];
                    server.read_exact(&mut event).await.unwrap();
                    let [a, b, c, d] = sym.to_be_bytes();
                    assert_eq!(event, [4, down, 0, 0, a, b, c, d]);
                }
            }
            password_entry.await.unwrap().unwrap();
            drop(server);
            assert!(session.await.unwrap().is_err());
        }).await.unwrap();
    }

    #[test]
    fn blit_clips_to_framebuffer() {
        let mut f = Frame::new(4, 2);
        f.take_patches();
        f.blit(3, 1, 3, 3, &[9u8; 3 * 3 * 4]); // only 1x1 fits
        let p = f.take_patches().pop().unwrap();
        assert_eq!((p.x, p.y, p.w, p.h), (3, 1, 1, 1));
        assert_eq!(p.rgba, vec![9; 4]);
    }

    #[test]
    fn copy_handles_overlap() {
        let mut f = Frame::new(4, 1);
        f.blit(0, 0, 4, 1, &[1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255, 4, 4, 4, 255]);
        f.copy(0, 0, 1, 0, 3, 1); // shift right by one, overlapping
        assert_eq!(f.region(0, 0, 4, 1)[..], [1, 1, 1, 255, 1, 1, 1, 255, 2, 2, 2, 255, 3, 3, 3, 255]);
    }

    #[test]
    fn copy_handles_vertical_overlap_in_both_directions() {
        let mut frame = Frame::new(4, 4);
        let pixels: Vec<u8> = (0..16).flat_map(|i| [i, i, i, 255]).collect();
        frame.blit(0, 0, 4, 4, &pixels);
        frame.take_patches();
        frame.copy(0, 0, 1, 1, 4, 4); // clipped to 3x3 with overlapping rows
        let patch = frame.take_patches().pop().unwrap();
        assert_eq!((patch.x, patch.y, patch.w, patch.h), (1, 1, 3, 3));
        assert_eq!(patch.rgba, [pixels[0..12].to_vec(), pixels[16..28].to_vec(), pixels[32..44].to_vec()].concat());
        frame.copy(1, 1, 0, 0, 3, 3);
        assert_eq!(frame.region(0, 0, 3, 3), patch.rgba);
    }

    #[test]
    #[ignore = "manual framebuffer scrolling benchmark"]
    fn copyrect_benchmark() {
        use std::{hint::black_box, time::Instant};
        let mut frame = Frame::new(2560, 1600);
        frame.px.fill(127);
        let mut times = Vec::new();
        for _ in 0..30 {
            let start = Instant::now();
            frame.copy(0, 0, 0, 120, 2560, 1480);
            black_box(&frame.px);
            times.push(start.elapsed());
        }
        times.sort_unstable();
        println!("copyrect median {:?}", times[times.len() / 2]);
    }

    #[test]
    fn distant_dirty_rects_stay_separate_and_clear() {
        let mut f = Frame::new(10, 10);
        f.take_patches(); // initial full
        f.blit(1, 1, 2, 2, &[0; 16]);
        f.blit(5, 6, 1, 1, &[0; 4]);
        let patches = f.take_patches();
        assert_eq!(patches.len(), 2);
        assert_eq!((patches[0].x, patches[0].y, patches[0].w, patches[0].h), (1, 1, 2, 2));
        assert_eq!((patches[1].x, patches[1].y, patches[1].w, patches[1].h), (5, 6, 1, 1));
        assert!(f.take_patches().is_empty());
    }

    #[test]
    fn touching_dirty_rects_merge_into_one_upload() {
        let mut f = Frame::new(10, 10);
        f.take_patches();
        f.blit(1, 1, 2, 2, &[0; 16]);
        f.blit(3, 1, 1, 2, &[0; 8]);
        let patches = f.take_patches();
        assert_eq!(patches.len(), 1);
        assert_eq!((patches[0].x, patches[0].y, patches[0].w, patches[0].h), (1, 1, 3, 2));
    }

    #[test]
    fn crossing_thin_updates_do_not_upload_the_entire_bounding_box() {
        let mut frame = Frame::new(1000, 1000);
        frame.take_patches();
        frame.blit(0, 500, 1000, 1, &vec![255; 4000]);
        frame.blit(500, 0, 1, 1000, &vec![255; 4000]);
        let patches = frame.take_patches();
        assert_eq!(patches.len(), 2);
        assert_eq!(patches.iter().map(|p| p.rgba.len()).sum::<usize>(), 8000);
    }

    #[test]
    fn scattered_updates_stay_small_when_upload_count_is_bounded() {
        let mut frame = Frame::new(1000, 1000);
        frame.take_patches();
        for i in 0..17 {
            frame.blit(i * 50, i * 50, 1, 1, &[1, 2, 3, 255]);
        }
        let patches = frame.take_patches();
        assert_eq!(patches.len(), 16);
        assert!(patches.iter().map(|p| p.w * p.h).sum::<usize>() < 3_000);
        for i in 0..17 {
            assert!(patches.iter().any(|p| i * 50 >= p.x && i * 50 < p.x + p.w && i * 50 >= p.y && i * 50 < p.y + p.h));
        }
    }

    #[test]
    fn status_is_stored_even_without_subscribers() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let (status, _) = watch::channel(Status::Connecting);
        let sh = Arc::new(Shared::new(tx, status));
        sh.set_status(Status::Connected { w: 1, h: 1, name: String::new() });
        assert!(matches!(Handle(sh).status(), Status::Connected { .. }));
    }

    #[test]
    fn reconnect_invalidates_the_previous_macs_frame_and_screenshot_coordinates() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let (status, _) = watch::channel(Status::Connected { w: 2, h: 2, name: String::new() });
        let shared = Arc::new(Shared::new(tx, status));
        shared.fb.lock().unwrap().resize(2, 2);
        shared.frame_ready.send_replace(true);
        *shared.shot.lock().unwrap() = Some((1, 1));
        let h = Handle(shared.clone());
        let cfg = Config { host: "next.local".into(), port: 5900, auth: Auth { user: "user".into(), pass: String::new() } };
        h.reconnect(cfg);
        assert_eq!(h.status(), Status::Connecting);
        assert_eq!(h.size(), (0, 0));
        assert!(!*shared.frame_ready.borrow());
        assert!(shared.shot.lock().unwrap().is_none());
        assert!(matches!(rx.try_recv().unwrap(), Cmd::SetConfig(cfg) if cfg.host == "next.local"));
    }

    #[test]
    fn empty_frame_has_no_patch() {
        assert!(Frame::new(0, 0).take_patches().is_empty());
    }

    #[test]
    fn screenshot_sizes() {
        assert_eq!(shot_size(2880, 1800, 1280), (1280, 800));
        assert_eq!(shot_size(800, 600, 1280), (800, 600));
        assert_eq!(shot_size(5000, 1, 100).1, 1);
    }

    #[test]
    fn agent_coordinates_scale_to_mac_pixels() {
        // pixel centres map to pixel centres
        assert_eq!(scale_point((640, 400), (1280, 800), (2880, 1800)), (1441, 901));
        // out of range is clamped to the screen
        let (x, y) = scale_point((9999, -5), (1280, 800), (2880, 1800));
        assert!(x >= 2877 && x <= 2879 && y <= 2);
        assert_eq!(scale_point((1, 1), (0, 0), (10, 10)), (0, 0));
    }
}
