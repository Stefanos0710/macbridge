//! Private child-process transport for the optional native Moonlight client.
//! Protocol v1 uses length-delimited stdout records and line-delimited stdin.

use crate::{
    backend::{Event, Session, VideoStats},
    keys,
    session::Config,
    streaming::{Codec, ConnectionMode, Settings},
};
use anyhow::{Context, Result, bail, ensure};
use std::{path::PathBuf, process::Stdio, sync::Arc, time::Duration};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, Command},
    sync::{mpsc, watch},
    task::JoinHandle,
    time::{Instant, timeout, timeout_at},
};

const HELPER: &str = "macbridge-moonlight.exe";
const VERSION: u8 = 1;
const MAX_WIDTH: u32 = 4096;
const MAX_HEIGHT: u32 = 2160;
const MAX_TEXT: usize = 1024;
const MAX_CONTROL: usize = 512;

#[derive(Debug)]
pub struct AuthenticationError(String);

impl std::fmt::Display for AuthenticationError {
    fn fmt(&self, out: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        out.write_str(&self.0)
    }
}

impl std::error::Error for AuthenticationError {}

#[derive(Clone)]
struct VideoFrame {
    w: u16,
    h: u16,
    serial: u32,
    rgba: Arc<Vec<u8>>,
}

enum Record {
    Hello,
    Frame(VideoFrame),
    Signal(Event),
}

pub struct Moonlight {
    child: Child,
    input: ChildStdin,
    reader: JoinHandle<()>,
    signals: mpsc::Receiver<Result<Event>>,
    frames: watch::Receiver<Option<VideoFrame>>,
    deadline: Option<Instant>,
    size: (u16, u16),
    modifiers: u8,
    last_frame: Option<u32>,
    coalesced_frames: u64,
}

impl Moonlight {
    pub fn spawn(config: &Config, settings: Settings, interactive: bool) -> Result<Self> {
        let helper = helper_path()?;
        let pair = interactive && settings.mode == ConnectionMode::Moonlight;
        let (w, h) = settings.resolution.dimensions();
        let codec = match settings.codec {
            Codec::H264 => "h264",
            Codec::Hevc => "hevc",
        };
        let mut command = Command::new(helper);
        command.args([
            "stream",
            &config.host,
            &settings.sunshine_port.to_string(),
            &w.to_string(),
            &h.to_string(),
            &settings.fps.to_string(),
            &(settings.bitrate_mbps * 1000).to_string(),
            codec,
            if settings.hardware_decode {
                "hardware"
            } else {
                "software"
            },
            if pair { "pair" } else { "paired-only" },
        ]);
        Self::start(command, pair)
    }

    fn start(mut command: Command, pair: bool) -> Result<Self> {
        #[cfg(windows)]
        command.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()
            .context("Could not start the Moonlight helper")?;
        let input = child
            .stdin
            .take()
            .context("Moonlight helper stdin missing")?;
        let mut output = child
            .stdout
            .take()
            .context("Moonlight helper stdout missing")?;
        let (signal_tx, signals) = mpsc::channel(8);
        let (frame_tx, frames) = watch::channel(None);
        let reader = tokio::spawn(async move {
            let result = read_output(&mut output, &signal_tx, &frame_tx).await;
            if let Err(error) = result {
                let _ = signal_tx.send(Err(error)).await;
            }
        });
        Ok(Self {
            child,
            input,
            reader,
            signals,
            frames,
            deadline: Some(Instant::now() + Duration::from_secs(if pair { 155 } else { 25 })),
            size: (0, 0),
            modifiers: 0,
            last_frame: None,
            coalesced_frames: 0,
        })
    }

    async fn receive(&mut self) -> Result<Event> {
        tokio::select! {
            biased;
            signal = self.signals.recv() => {
                let mut event = signal.context("Moonlight helper exited")??;
                if let Event::VideoStats(stats) = &mut event {
                    stats.dropped_frames += self.coalesced_frames;
                }
                Ok(event)
            }
            changed = self.frames.changed() => {
                changed.context("Moonlight video channel closed")?;
                let frame = self.frames.borrow_and_update().clone().context("Moonlight frame missing")?;
                self.deadline = None;
                self.size = (frame.w, frame.h);
                if let Some(previous) = self.last_frame.replace(frame.serial) {
                    self.coalesced_frames += u64::from(frame.serial.wrapping_sub(previous).saturating_sub(1));
                }
                Ok(Event::Frame { w: frame.w, h: frame.h, rgba: frame.rgba })
            }
        }
    }

    async fn send(&mut self, line: &str) -> Result<()> {
        timeout(
            Duration::from_secs(2),
            self.input.write_all(line.as_bytes()),
        )
        .await
        .context("Moonlight input timed out")?
        .context("Moonlight input pipe closed")
    }
}

fn helper_path() -> Result<PathBuf> {
    let path = match std::env::var_os("MACBRIDGE_MOONLIGHT_HELPER") {
        Some(path) => PathBuf::from(path),
        None => std::env::current_exe()?.with_file_name(HELPER),
    };
    ensure!(
        path.is_absolute(),
        "Set MACBRIDGE_MOONLIGHT_HELPER to an absolute executable path"
    );
    ensure!(
        path.is_file(),
        "Moonlight helper is unavailable; see the Sunshine setup guide"
    );
    Ok(path)
}

impl Drop for Moonlight {
    fn drop(&mut self) {
        self.reader.abort();
        // Child has kill_on_drop as a backstop for runtime shutdown.
    }
}

impl Session for Moonlight {
    async fn next_event(&mut self) -> Result<Event> {
        match self.deadline {
            Some(deadline) => timeout_at(deadline, self.receive())
                .await
                .context("Sunshine did not produce a video frame before the connection deadline")?,
            None => self.receive().await,
        }
    }

    async fn acknowledge(&mut self, _: &Event) -> Result<()> {
        Ok(())
    }

    async fn pointer(&mut self, x: u16, y: u16, buttons: u8) -> Result<()> {
        let (w, h) = self.size;
        self.send(&format!("p {x} {y} {buttons} {w} {h}\n")).await
    }

    async fn key(&mut self, sym: u32, down: bool) -> Result<()> {
        let Some((vk, modifier, shift)) = virtual_key(sym) else {
            if down && let Some(c) = unicode_keysym(sym) {
                return self.text(c.encode_utf8(&mut [0; 4])).await;
            }
            return Ok(());
        };
        if down {
            self.modifiers |= modifier & 0x0f;
        } else {
            self.modifiers &= !modifier;
        }
        let mods = self.modifiers | (modifier & 0x10) | u8::from(shift);
        self.send(&format!("k {vk} {} {mods}\n", if down { 3 } else { 4 }))
            .await
    }

    async fn text(&mut self, text: &str) -> Result<()> {
        for segment in text.split_inclusive(['\n', '\r', '\t', '\u{8}']) {
            let control = segment
                .chars()
                .last()
                .filter(|c| matches!(c, '\n' | '\r' | '\t' | '\u{8}'));
            let body = &segment[..segment.len() - usize::from(control.is_some())];
            let mut start = 0;
            while start < body.len() {
                let mut end = (start + MAX_TEXT).min(body.len());
                while !body.is_char_boundary(end) {
                    end -= 1;
                }
                let mut line = String::with_capacity(2 * (end - start) + 3);
                line.push_str("t ");
                use std::fmt::Write as _;
                for byte in body[start..end].bytes() {
                    write!(line, "{byte:02x}").expect("writing to a String");
                }
                line.push('\n');
                self.send(&line).await?;
                start = end;
            }
            if let Some(c) = control {
                let (vk, _, _) =
                    virtual_key(keys::char_keysym(c)).context("Unsupported control key")?;
                self.send(&format!("k {vk} 3 0\nk {vk} 4 0\n")).await?;
            }
        }
        Ok(())
    }

    async fn close(&mut self) {
        let _ = timeout(Duration::from_millis(100), self.input.write_all(b"q\n")).await;
        if timeout(Duration::from_millis(900), self.child.wait())
            .await
            .is_err()
        {
            let _ = self.child.kill().await;
        }
        self.reader.abort();
    }
}

fn unicode_keysym(sym: u32) -> Option<char> {
    if (0xa0..=0xff).contains(&sym) {
        char::from_u32(sym)
    } else {
        sym.checked_sub(0x0100_0000).and_then(char::from_u32)
    }
}

fn virtual_key(sym: u32) -> Option<(u16, u8, bool)> {
    let mapped = match sym {
        keys::SHIFT => (0xa0, 1, false),
        keys::CTRL => (0xa2, 2, false),
        keys::ALT => (0xa4, 4, false),
        // Sunshine's macOS input maps right Option to Command by default.
        keys::CMD => (0xa5, 0, false),
        0x61..=0x7a => ((sym - 0x20) as u16, 0, false),
        0x41..=0x5a => (sym as u16, 0, true),
        0x30..=0x39 | 0x20 => (sym as u16, 0, false),
        0xff08 => (0x08, 0, false),
        0xff09 => (0x09, 0, false),
        0xff0d => (0x0d, 0, false),
        0xff1b => (0x1b, 0, false),
        0xff50 => (0x24, 0x10, false),
        0xff51..=0xff54 => ((sym - 0xff51 + 0x25) as u16, 0x10, false),
        0xff55 => (0x21, 0x10, false),
        0xff56 => (0x22, 0x10, false),
        0xff57 => (0x23, 0x10, false),
        0xff63 => (0x2d, 0x10, false),
        0xffff => (0x2e, 0x10, false),
        0xffe5 => (0x14, 0, false),
        0xffbe..=0xffc9 => ((sym - 0xffbe + 0x70) as u16, 0, false),
        _ => {
            let c = char::from_u32(sym)?;
            let shifted_digits = ")!@#$%^&*(";
            if let Some(i) = shifted_digits.find(c) {
                return Some((0x30 + i as u16, 0, true));
            }
            let punctuation = [
                (';', ':', 0xba),
                ('=', '+', 0xbb),
                (',', '<', 0xbc),
                ('-', '_', 0xbd),
                ('.', '>', 0xbe),
                ('/', '?', 0xbf),
                ('`', '~', 0xc0),
                ('[', '{', 0xdb),
                ('\\', '|', 0xdc),
                (']', '}', 0xdd),
                ('\'', '"', 0xde),
            ];
            return punctuation.iter().find_map(|&(plain, shifted, vk)| {
                (c == plain || c == shifted).then_some((vk, 0, c == shifted))
            });
        }
    };
    Some(mapped)
}

async fn read_output(
    output: &mut (impl AsyncRead + Unpin),
    signals: &mpsc::Sender<Result<Event>>,
    frames: &watch::Sender<Option<VideoFrame>>,
) -> Result<()> {
    ensure!(
        matches!(read_record(output).await?, Record::Hello),
        "Moonlight helper protocol mismatch"
    );
    loop {
        match read_record(output).await? {
            Record::Hello => bail!("Unexpected duplicate Moonlight handshake"),
            Record::Frame(frame) => {
                frames.send_replace(Some(frame));
            }
            Record::Signal(event) => {
                if signals.send(Ok(event)).await.is_err() {
                    return Ok(());
                }
            }
        }
    }
}

async fn read_record(output: &mut (impl AsyncRead + Unpin)) -> Result<Record> {
    let kind = output
        .read_u8()
        .await
        .context("Moonlight helper closed its output")?;
    let len = output.read_u32_le().await? as usize;
    if kind == b'F' {
        ensure!(len >= 12, "Invalid Moonlight frame header");
        let w = output.read_u32_le().await?;
        let h = output.read_u32_le().await?;
        let serial = output.read_u32_le().await?;
        ensure!(
            (1..=MAX_WIDTH).contains(&w) && (1..=MAX_HEIGHT).contains(&h),
            "Invalid Moonlight dimensions"
        );
        let pixel_bytes = (w * h * 4) as usize;
        ensure!(len == 12 + pixel_bytes, "Invalid Moonlight frame length");
        let mut rgba = vec![0; pixel_bytes];
        output.read_exact(&mut rgba).await?;
        return Ok(Record::Frame(VideoFrame {
            w: w as u16,
            h: h as u16,
            serial,
            rgba: Arc::new(rgba),
        }));
    }
    ensure!(len <= MAX_CONTROL, "Oversized Moonlight control message");
    let mut payload = vec![0; len];
    output.read_exact(&mut payload).await?;
    let event = match kind {
        b'H' if payload == [VERSION] => return Ok(Record::Hello),
        b'P' if len == 4 && payload.iter().all(u8::is_ascii_digit) => {
            Event::Pairing(String::from_utf8(payload).expect("ASCII digits"))
        }
        b'E' | b'A' => {
            let message = String::from_utf8(payload).context("Invalid Moonlight error message")?;
            ensure!(
                !message.chars().any(char::is_control),
                "Invalid Moonlight error message"
            );
            if kind == b'A' {
                return Err(AuthenticationError(message).into());
            }
            bail!("{message}");
        }
        b'S' if len == 28 => {
            let [elapsed, rtt, count, bytes, decode_us, dropped, flags] =
                std::array::from_fn(|i| {
                    u32::from_le_bytes(payload[i * 4..i * 4 + 4].try_into().unwrap())
                });
            let seconds = f64::from(elapsed.max(1)) / 1000.0;
            Event::VideoStats(VideoStats {
                rtt_ms: (rtt != u32::MAX).then_some(rtt),
                decoded_fps: f64::from(count) / seconds,
                bitrate_mbps: f64::from(bytes) * 8.0 / seconds / 1_000_000.0,
                decode_ms: (count > 0).then(|| f64::from(decode_us) / f64::from(count) / 1000.0),
                dropped_frames: u64::from(dropped),
                hardware: flags & 1 != 0,
                poor_connection: (flags & 2 != 0).then_some(flags & 4 != 0),
            })
        }
        _ => bail!("Unexpected Moonlight helper record"),
    };
    Ok(Record::Signal(event))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn input_maps_command_arrows_and_shortcut_letters() {
        assert_eq!(virtual_key(keys::CMD), Some((0xa5, 0, false)));
        assert_eq!(virtual_key(0xff54), Some((0x28, 0x10, false)));
        assert_eq!(virtual_key(b'c'.into()), Some((0x43, 0, false)));
        assert_eq!(virtual_key(b'!'.into()), Some((0x31, 0, true)));
        assert_eq!(unicode_keysym(keys::char_keysym('€')), Some('€'));
    }

    #[tokio::test]
    async fn accepts_complete_frames_and_rejects_bad_dimensions_before_allocation() {
        let frame = [
            b'F', 16, 0, 0, 0, 1, 0, 0, 0, 1, 0, 0, 0, 3, 0, 0, 0, 10, 20, 30, 255,
        ];
        let Record::Frame(decoded) = read_record(&mut &frame[..]).await.unwrap() else {
            panic!("expected frame")
        };
        assert_eq!((decoded.w, decoded.h, decoded.serial), (1, 1, 3));
        assert_eq!(*decoded.rgba, [10, 20, 30, 255]);
        let mut invalid = frame;
        invalid[6] = 255;
        assert!(read_record(&mut &invalid[..]).await.is_err());
        assert!(read_record(&mut &frame[..17]).await.is_err());
    }

    #[tokio::test]
    async fn distinguishes_pairing_pin_from_authentication_error() {
        let Record::Signal(Event::Pairing(pin)) =
            read_record(&mut &b"P\x04\0\0\x001234"[..]).await.unwrap()
        else {
            panic!("expected PIN")
        };
        assert_eq!(pin, "1234");
        let error = read_record(&mut &b"A\x04\0\0\x00test"[..])
            .await
            .err()
            .unwrap();
        assert!(error.is::<AuthenticationError>());
    }

    #[tokio::test]
    async fn reader_keeps_only_the_latest_decoded_frame() {
        let mut bytes = b"H\x01\0\0\0\x01".to_vec();
        for serial in 1u32..=20 {
            bytes.extend_from_slice(b"F\x10\0\0\0\x01\0\0\0\x01\0\0\0");
            bytes.extend_from_slice(&serial.to_le_bytes());
            bytes.extend_from_slice(&[serial as u8, 0, 0, 255]);
        }
        let (signals, _rx) = mpsc::channel(8);
        let (frames, mut viewer) = watch::channel(None);
        assert!(
            read_output(&mut &bytes[..], &signals, &frames)
                .await
                .is_err()
        );
        viewer.changed().await.unwrap();
        let frame = viewer.borrow_and_update().clone().unwrap();
        assert_eq!(frame.serial, 20);
        assert_eq!(*frame.rgba, [20, 0, 0, 255]);
        assert!(!viewer.has_changed().unwrap());
    }

    #[tokio::test]
    async fn stats_preserve_unavailable_rtt_and_measure_payload_rate() {
        let mut bytes = b"S\x1c\0\0\0".to_vec();
        for field in [1000u32, u32::MAX, 60, 2_500_000, 120_000, 3, 7] {
            bytes.extend_from_slice(&field.to_le_bytes());
        }
        let Record::Signal(Event::VideoStats(stats)) = read_record(&mut &bytes[..]).await.unwrap()
        else {
            panic!("expected statistics");
        };
        assert_eq!(stats.rtt_ms, None);
        assert_eq!(stats.decode_ms, Some(2.0));
        assert_eq!(stats.decoded_fps, 60.0);
        assert_eq!(stats.bitrate_mbps, 20.0);
        assert_eq!(stats.dropped_frames, 3);
        assert_eq!(stats.poor_connection, Some(true));
        assert!(stats.hardware);
    }
}
