//! Transport-independent screen events and input. Only the actor owns a live backend.

use crate::rfb::{self, Auth, StreamMode, UpdateStats};
use anyhow::{Context, Result};
use std::{future::Future, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncWrite, WriteHalf},
    net::TcpStream,
    sync::mpsc,
    task::JoinHandle,
    time::{sleep, timeout},
};

#[derive(Clone, Debug, Default)]
pub struct VideoStats {
    pub rtt_ms: Option<u32>,
    pub decoded_fps: f64,
    pub bitrate_mbps: f64,
    pub decode_ms: Option<f64>,
    pub dropped_frames: u64,
    pub hardware: bool,
    pub poor_connection: Option<bool>,
}

pub enum Event {
    Connected {
        w: u16,
        h: u16,
        name: String,
    },
    Patch {
        x: u16,
        y: u16,
        w: u16,
        h: u16,
        rgba: Vec<u8>,
    },
    Copy {
        sx: u16,
        sy: u16,
        x: u16,
        y: u16,
        w: u16,
        h: u16,
    },
    Resize {
        w: u16,
        h: u16,
    },
    UpdateComplete {
        stats: UpdateStats,
        ready: bool,
    },
    Frame {
        w: u16,
        h: u16,
        rgba: Arc<Vec<u8>>,
    },
    VideoStats(VideoStats),
    Pairing(String),
}

/// next_event must be cancellation safe. Any network writes triggered by an
/// event happen in acknowledge, after the actor's select has chosen that event.
pub trait Session: Send {
    fn next_event(&mut self) -> impl Future<Output = Result<Event>> + Send;
    fn acknowledge(&mut self, event: &Event) -> impl Future<Output = Result<()>> + Send;
    fn pointer(&mut self, x: u16, y: u16, buttons: u8) -> impl Future<Output = Result<()>> + Send;
    fn key(&mut self, sym: u32, down: bool) -> impl Future<Output = Result<()>> + Send;
    fn text(&mut self, text: &str) -> impl Future<Output = Result<()>> + Send {
        async move {
            for c in text.chars() {
                let sym = crate::keys::char_keysym(c);
                self.key(sym, true).await?;
                sleep(Duration::from_millis(6)).await;
                self.key(sym, false).await?;
                sleep(Duration::from_millis(6)).await;
            }
            Ok(())
        }
    }
    fn close(&mut self) -> impl Future<Output = ()> + Send {
        async {}
    }
}

pub struct Vnc<S: AsyncRead + AsyncWrite + Unpin> {
    writer: rfb::Writer<WriteHalf<S>>,
    reader: JoinHandle<()>,
    events: mpsc::Receiver<Result<rfb::Event>>,
    initial: Option<rfb::ServerInfo>,
    size: (u16, u16),
    ready: bool,
    resized: bool,
    received_pixels: bool,
}

impl Vnc<TcpStream> {
    pub async fn connect(host: &str, port: u16, auth: &Auth, mode: StreamMode) -> Result<Self> {
        let stream = timeout(Duration::from_secs(10), TcpStream::connect((host, port)))
            .await
            .context("VNC connect timed out")?
            .with_context(|| format!("Cannot reach VNC on {host}:{port}"))?;
        stream.set_nodelay(true).ok();
        Self::open(stream, auth, mode).await
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Vnc<S> {
    pub async fn open(stream: S, auth: &Auth, mode: StreamMode) -> Result<Self> {
        let (mut reader, mut writer, info) =
            timeout(Duration::from_secs(20), rfb::connect(stream, auth, mode))
                .await
                .context("VNC login timed out")??;
        let size = (info.w, info.h);
        writer.request(false, 0, 0, size.0, size.1).await?;
        let (tx, events) = mpsc::channel(64);
        let reader = tokio::spawn(async move {
            loop {
                let event = reader.next_event().await;
                let failed = event.is_err();
                if tx.send(event).await.is_err() || failed {
                    break;
                }
            }
        });
        Ok(Self {
            writer,
            reader,
            events,
            initial: Some(info),
            size,
            ready: false,
            resized: false,
            received_pixels: false,
        })
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Drop for Vnc<S> {
    fn drop(&mut self) {
        self.reader.abort();
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin + Send + 'static> Session for Vnc<S> {
    async fn next_event(&mut self) -> Result<Event> {
        if let Some(info) = self.initial.take() {
            return Ok(Event::Connected {
                w: info.w,
                h: info.h,
                name: info.name,
            });
        }
        Ok(
            match self
                .events
                .recv()
                .await
                .context("VNC connection closed")??
            {
                rfb::Event::Update { x, y, w, h, rgba } => {
                    self.received_pixels = true;
                    Event::Patch { x, y, w, h, rgba }
                }
                rfb::Event::Copy { sx, sy, x, y, w, h } => Event::Copy { sx, sy, x, y, w, h },
                rfb::Event::Resize { w, h } => {
                    self.size = (w, h);
                    self.resized = true;
                    self.ready = false;
                    self.received_pixels = false;
                    Event::Resize { w, h }
                }
                rfb::Event::UpdateComplete(stats) => {
                    self.ready = !self.resized && (self.received_pixels || self.ready);
                    self.resized = false;
                    self.received_pixels = false;
                    Event::UpdateComplete {
                        stats,
                        ready: self.ready,
                    }
                }
            },
        )
    }

    async fn acknowledge(&mut self, event: &Event) -> Result<()> {
        if let Event::UpdateComplete { ready, .. } = event {
            self.writer
                .request(*ready, 0, 0, self.size.0, self.size.1)
                .await?;
        }
        Ok(())
    }

    async fn pointer(&mut self, x: u16, y: u16, buttons: u8) -> Result<()> {
        self.writer.pointer(buttons, x, y).await
    }

    async fn key(&mut self, sym: u32, down: bool) -> Result<()> {
        self.writer.key(sym, down).await
    }

    async fn close(&mut self) {
        self.reader.abort();
    }
}
