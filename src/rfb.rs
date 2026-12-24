//! Minimal RFB (VNC) client: security None / VNC (DES) / Apple ARD (type 30),
//! encodings Raw, CopyRect, Zlib, ZRLE, DesktopSize. Pixels are delivered as RGBA.
//! Own implementation because macOS Screen Sharing needs ARD auth (user + password).

use anyhow::{Context, Result, bail, ensure};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use std::time::{Duration, Instant};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf, split};

#[derive(Clone)]
pub struct Auth {
    pub user: String,
    pub pass: String,
}

/// Fast prioritizes lower-bandwidth, lower-complexity screen updates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StreamMode {
    Fast,
    Ultra,
    #[default]
    FullColor,
}

impl StreamMode {
    fn raw_bytes(self) -> usize {
        match self { Self::Fast | Self::Ultra => 2, Self::FullColor => 4 }
    }

    fn compact_bytes(self) -> usize {
        match self { Self::Fast | Self::Ultra => 2, Self::FullColor => 3 }
    }

    fn stripe_bytes(self) -> usize {
        if self == Self::Ultra { 32 * 1024 } else { RAW_STRIPE_BYTES }
    }

    fn pixel(self, bytes: &[u8]) -> [u8; 4] {
        match self {
            Self::Fast | Self::Ultra => {
                let color = u16::from_le_bytes([bytes[0], bytes[1]]);
                let r = ((color >> 11) & 31) as u8;
                let g = ((color >> 5) & 63) as u8;
                let b = (color & 31) as u8;
                [(r << 3) | (r >> 2), (g << 2) | (g >> 4), (b << 3) | (b >> 2), 255]
            }
            Self::FullColor => [bytes[2], bytes[1], bytes[0], 255],
        }
    }

    fn decode_raw(self, mut bytes: Vec<u8>) -> Vec<u8> {
        match self {
            Self::Fast | Self::Ultra => {
                let mut rgba = Vec::with_capacity(bytes.len() * 2);
                for pixel in bytes.as_chunks::<2>().0.iter() {
                    rgba.extend(self.pixel(pixel));
                }
                rgba
            }
            Self::FullColor => {
                for pixel in bytes.as_chunks_mut::<4>().0.iter_mut() {
                    pixel.swap(0, 2);
                    pixel[3] = 255;
                }
                bytes
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpdateStats {
    pub bytes: usize,
    pub encoding: Option<&'static str>,
    pub receive_time: Duration,
}

/// Wrong user/password (do not retry in a loop, it could lock the account).
#[derive(Debug)]
pub struct AuthFailed(pub String);

impl std::fmt::Display for AuthFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "authentication failed {}", self.0)
    }
}

impl std::error::Error for AuthFailed {}

#[derive(Debug, PartialEq)]
pub enum Event {
    Resize { w: u16, h: u16 },
    Update { x: u16, y: u16, w: u16, h: u16, rgba: Vec<u8> },
    Copy { sx: u16, sy: u16, x: u16, y: u16, w: u16, h: u16 },
    UpdateComplete(UpdateStats),
}

#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub w: u16,
    pub h: u16,
    pub name: String,
}

const MAX_PIXELS: usize = 40_000_000;
const MAX_ZLIB: usize = 64 << 20;
const RAW_STRIPE_BYTES: usize = 256 * 1024;

fn random(buf: &mut [u8]) {
    use rand::Rng;
    rand::rng().fill_bytes(buf);
}

fn left_pad(v: Vec<u8>, n: usize) -> Vec<u8> {
    let mut o = vec![0u8; n.saturating_sub(v.len())];
    o.extend(v);
    o
}

async fn read_string<S: AsyncRead + Unpin>(s: &mut S) -> Result<String> {
    let n = s.read_u32().await? as usize;
    ensure!(n <= 1 << 16, "server message too long");
    let mut b = vec![0u8; n];
    s.read_exact(&mut b).await?;
    Ok(String::from_utf8_lossy(&b).into_owned())
}

/// Classic VNC auth: DES with the password's bytes bit-reversed as key.
fn vnc_response(challenge: &[u8; 16], pass: &str) -> [u8; 16] {
    use des::Des;
    use des::cipher::{BlockCipherEncrypt, KeyInit};
    let mut key = [0u8; 8];
    for (k, b) in key.iter_mut().zip(pass.bytes()) {
        *k = b.reverse_bits();
    }
    let des = Des::new(&key.into());
    let mut out = *challenge;
    for chunk in out.as_chunks_mut::<8>().0.iter_mut() {
        let mut blk = *chunk;
        des.encrypt_block((&mut blk).into());
        chunk.copy_from_slice(&blk);
    }
    out
}

/// Apple Remote Desktop auth (security type 30): DH key exchange + AES-128-ECB credentials.
async fn ard_auth<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, a: &Auth) -> Result<()> {
    use aes::Aes128;
    use aes::cipher::{BlockCipherEncrypt, KeyInit};
    let g = s.read_u16().await?;
    let klen = s.read_u16().await? as usize;
    ensure!((1..=1024).contains(&klen), "bad ARD key length");
    let mut prime = vec![0u8; klen];
    s.read_exact(&mut prime).await?;
    let mut srv_pub = vec![0u8; klen];
    s.read_exact(&mut srv_pub).await?;
    let p = BigUint::from_bytes_be(&prime);
    let mut privb = vec![0u8; klen];
    random(&mut privb);
    let x = BigUint::from_bytes_be(&privb);
    let client_pub = left_pad(BigUint::from(g).modpow(&x, &p).to_bytes_be(), klen);
    let shared = left_pad(BigUint::from_bytes_be(&srv_pub).modpow(&x, &p).to_bytes_be(), klen);
    let key: [u8; 16] = Md5::digest(&shared).into();

    let mut cred = [0u8; 128];
    random(&mut cred);
    for (off, text) in [(0usize, &a.user), (64, &a.pass)] {
        let b = text.as_bytes();
        let n = b.len().min(63);
        cred[off..off + n].copy_from_slice(&b[..n]);
        cred[off + n] = 0;
    }
    let aes = Aes128::new(&key.into());
    for chunk in cred.as_chunks_mut::<16>().0.iter_mut() {
        let mut blk = *chunk;
        aes.encrypt_block((&mut blk).into());
        chunk.copy_from_slice(&blk);
    }
    s.write_all(&cred).await?;
    s.write_all(&client_pub).await?;
    Ok(())
}

/// SetPixelFormat: little-endian RGB565 or B,G,R,X true color.
fn set_pixel_format(mode: StreamMode) -> Vec<u8> {
    let mut m = vec![0u8, 0, 0, 0]; // type + 3 padding
    let (bpp, depth, max, shifts) = match mode {
        StreamMode::Fast | StreamMode::Ultra => (16, 16, [31u16, 63, 31], [11, 5, 0]),
        StreamMode::FullColor => (32, 24, [255u16; 3], [16, 8, 0]),
    };
    m.extend([bpp, depth, 0, 1]);
    for channel in max {
        m.extend(channel.to_be_bytes());
    }
    m.extend(shifts);
    m.extend([0, 0, 0]); // padding
    m
}

pub struct Reader<R> {
    r: R,
    mode: StreamMode,
    zlib: flate2::Decompress,
    zrle: flate2::Decompress,
    remaining_rects: Option<u16>,
    raw_rect: Option<RawRect>,
    zlib_rect: Option<ZlibRect>,
    update_stats: UpdateStats,
    update_started: Option<Instant>,
}

struct RawRect {
    x: u16,
    y: u16,
    w: u16,
    h: u16,
    next_row: u16,
}

struct ZlibRect {
    rect: RawRect,
    remaining: usize,
    input: Vec<u8>,
    pos: usize,
}

pub struct Writer<W> {
    w: W,
}

/// Handshake, then split into a reader (own task) and a writer.
pub async fn connect<S>(
    mut s: S,
    auth: &Auth,
    mode: StreamMode,
) -> Result<(Reader<BufReader<ReadHalf<S>>>, Writer<WriteHalf<S>>, ServerInfo)>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut ver = [0u8; 12];
    s.read_exact(&mut ver).await.context("no RFB greeting")?;
    ensure!(&ver[..4] == b"RFB ", "not a VNC server");
    let minor: u32 = std::str::from_utf8(&ver[8..11])
        .ok()
        .and_then(|v| v.parse().ok())
        .context("bad RFB version")?;
    ensure!(minor >= 7, "RFB older than 3.7 is not supported");
    let v8 = minor >= 8;
    s.write_all(if v8 { b"RFB 003.008\n" } else { b"RFB 003.007\n" }).await?;

    let n = s.read_u8().await?;
    if n == 0 {
        bail!("server refused connection: {}", read_string(&mut s).await?);
    }
    let mut types = vec![0u8; n as usize];
    s.read_exact(&mut types).await?;
    let pick = if types.contains(&30) && !auth.user.is_empty() {
        30
    } else if types.contains(&2) {
        2
    } else if types.contains(&1) {
        1
    } else {
        bail!("no supported security type, server offers {types:?}");
    };
    if pick != 1 && auth.pass.is_empty() {
        return Err(AuthFailed("VNC requires a saved Mac password".into()).into());
    }
    s.write_u8(pick).await?;
    match pick {
        2 => {
            let mut ch = [0u8; 16];
            s.read_exact(&mut ch).await?;
            s.write_all(&vnc_response(&ch, &auth.pass)).await?;
        }
        30 => ard_auth(&mut s, auth).await?,
        _ => {}
    }
    if (pick != 1 || v8) && s.read_u32().await? != 0 {
        let why = if v8 { read_string(&mut s).await? } else { String::new() };
        return Err(AuthFailed(why).into());
    }

    s.write_u8(1).await?; // ClientInit: shared
    let (w, h) = (s.read_u16().await?, s.read_u16().await?);
    let mut pf = [0u8; 16];
    s.read_exact(&mut pf).await?;
    let name = read_string(&mut s).await?;

    s.write_all(&set_pixel_format(mode)).await?;
    // Fast prefers the simpler Zlib codec; full color keeps the original ZRLE preference.
    let encs = match mode {
        StreamMode::Fast => [6i32, 16, 1, 0, -223],
        StreamMode::Ultra => [0i32, 1, 6, 16, -223],
        StreamMode::FullColor => [16i32, 1, 0, -223, 6],
    };
    let mut m = vec![2u8, 0];
    m.extend((encs.len() as u16).to_be_bytes());
    for e in encs {
        m.extend(e.to_be_bytes());
    }
    s.write_all(&m).await?;

    let (r, w_half) = split(s);
    Ok((
        Reader {
            r: BufReader::with_capacity(64 * 1024, r),
            mode,
            zlib: flate2::Decompress::new(true),
            zrle: flate2::Decompress::new(true),
            remaining_rects: None,
            raw_rect: None,
            zlib_rect: None,
            update_stats: UpdateStats::default(),
            update_started: None,
        },
        Writer { w: w_half },
        ServerInfo { w, h, name },
    ))
}

impl<W: AsyncWrite + Unpin> Writer<W> {
    pub async fn request(&mut self, incremental: bool, x: u16, y: u16, w: u16, h: u16) -> Result<()> {
        let mut m = vec![3u8, incremental as u8];
        for v in [x, y, w, h] {
            m.extend(v.to_be_bytes());
        }
        Ok(self.w.write_all(&m).await?)
    }

    pub async fn pointer(&mut self, buttons: u8, x: u16, y: u16) -> Result<()> {
        let mut m = vec![5u8, buttons];
        m.extend(x.to_be_bytes());
        m.extend(y.to_be_bytes());
        Ok(self.w.write_all(&m).await?)
    }

    pub async fn key(&mut self, keysym: u32, down: bool) -> Result<()> {
        let mut m = vec![4u8, down as u8, 0, 0];
        m.extend(keysym.to_be_bytes());
        Ok(self.w.write_all(&m).await?)
    }
}

impl<R: AsyncRead + Unpin> Reader<R> {
    /// Next framebuffer event. Not cancel-safe: run it in its own task.
    pub async fn next_event(&mut self) -> Result<Event> {
        loop {
            if self.raw_rect.is_some() {
                return self.read_raw_stripe().await;
            }
            if self.zlib_rect.is_some() {
                return self.read_zlib_stripe().await;
            }
            if let Some(remaining) = self.remaining_rects {
                if remaining == 0 {
                    self.remaining_rects = None;
                    if let Some(started) = self.update_started.take() {
                        self.update_stats.receive_time = started.elapsed();
                    }
                    return Ok(Event::UpdateComplete(std::mem::take(&mut self.update_stats)));
                }
                self.remaining_rects = Some(remaining - 1);
                if let Some(event) = self.read_rect().await? {
                    return Ok(event);
                }
                continue;
            }
            match self.r.read_u8().await? {
                0 => {
                    self.update_started = Some(Instant::now());
                    self.r.read_u8().await?;
                    self.remaining_rects = Some(self.r.read_u16().await?);
                    self.update_stats.bytes += 4;
                }
                1 => {
                    self.r.read_u8().await?;
                    let _first = self.r.read_u16().await?;
                    let n = self.r.read_u16().await? as usize;
                    self.skip(n * 6).await?;
                }
                2 => {} // bell
                3 => {
                    self.skip(3).await?;
                    let n = self.r.read_u32().await? as usize;
                    self.skip(n).await?;
                }
                t => bail!("unknown server message {t}"),
            }
        }
    }

    async fn skip(&mut self, n: usize) -> Result<()> {
        let mut left = n;
        let mut buf = [0u8; 4096];
        while left > 0 {
            let k = left.min(buf.len());
            self.r.read_exact(&mut buf[..k]).await?;
            left -= k;
        }
        Ok(())
    }

    async fn read_rect(&mut self) -> Result<Option<Event>> {
        let (x, y) = (self.r.read_u16().await?, self.r.read_u16().await?);
        let (w, h) = (self.r.read_u16().await?, self.r.read_u16().await?);
        let enc = self.r.read_i32().await?;
        let px = w as usize * h as usize;
        ensure!(px <= MAX_PIXELS, "rect too large");
        self.update_stats.bytes += 12;
        let event = match enc {
            0 => {
                self.update_stats.encoding = Some("Raw");
                if px > 0 {
                    ensure!(u32::from(y) + u32::from(h) <= 65_536, "raw rectangle exceeds coordinate range");
                    self.raw_rect = Some(RawRect { x, y, w, h, next_row: 0 });
                    Some(self.read_raw_stripe().await?)
                } else {
                    None
                }
            }
            1 => {
                let (sx, sy) = (self.r.read_u16().await?, self.r.read_u16().await?);
                self.update_stats.bytes += 4;
                if self.update_stats.encoding.is_none() {
                    self.update_stats.encoding = Some("CopyRect");
                }
                if px > 0 {
                    Some(Event::Copy { sx, sy, x, y, w, h })
                } else {
                    None
                }
            }
            6 => {
                let len = self.r.read_u32().await? as usize;
                ensure!(len <= MAX_ZLIB, "compressed screen block too large");
                self.update_stats.bytes += 4;
                self.update_stats.encoding = Some("Zlib");
                if px > 0 {
                    ensure!(u32::from(y) + u32::from(h) <= 65_536, "Zlib rectangle exceeds coordinate range");
                    self.zlib_rect = Some(ZlibRect {
                        rect: RawRect { x, y, w, h, next_row: 0 }, remaining: len, input: Vec::new(), pos: 0,
                    });
                    Some(self.read_zlib_stripe().await?)
                } else {
                    let mut z = vec![0u8; len];
                    self.r.read_exact(&mut z).await?;
                    self.update_stats.bytes += len;
                    inflate(&mut self.zlib, &z, 0)?;
                    None
                }
            }
            16 => {
                let len = self.r.read_u32().await? as usize;
                ensure!(len <= MAX_ZLIB, "compressed screen block too large");
                let mut z = vec![0u8; len];
                self.r.read_exact(&mut z).await?;
                self.update_stats.bytes += 4 + len;
                self.update_stats.encoding = Some("ZRLE");
                let raw = inflate(&mut self.zrle, &z, px * 4 + 4096)?;
                if px > 0 {
                    let rgba = zrle_decode(&raw, w as usize, h as usize, self.mode)?;
                    Some(Event::Update { x, y, w, h, rgba })
                } else {
                    None
                }
            }
            -223 => Some(Event::Resize { w, h }),
            e => bail!("unsupported encoding {e}"),
        };
        Ok(event)
    }

    /// A large raw rectangle can arrive slowly. Display complete strips without waiting for all rows.
    async fn read_raw_stripe(&mut self) -> Result<Event> {
        let rect = self.raw_rect.as_mut().unwrap();
        let row_bytes = rect.w as usize * self.mode.raw_bytes();
        let rows = (self.mode.stripe_bytes() / row_bytes).max(1).min((rect.h - rect.next_row) as usize) as u16;
        let mut buf = vec![0; row_bytes * rows as usize];
        self.r.read_exact(&mut buf).await?;
        self.update_stats.bytes += buf.len();
        let event = Event::Update {
            x: rect.x, y: rect.y + rect.next_row, w: rect.w, h: rows, rgba: self.mode.decode_raw(buf),
        };
        rect.next_row += rows;
        if rect.next_row == rect.h {
            self.raw_rect = None;
        }
        Ok(event)
    }

    async fn read_zlib_chunk(&mut self, pending: &mut ZlibRect) -> Result<()> {
        pending.input.drain(..pending.pos);
        pending.pos = 0;
        let start = pending.input.len();
        let chunk = pending.remaining.min(32 * 1024);
        pending.input.resize(start + chunk, 0);
        let n = self.r.read(&mut pending.input[start..]).await?;
        ensure!(n > 0, "truncated Zlib rectangle");
        pending.input.truncate(start + n);
        pending.remaining -= n;
        self.update_stats.bytes += n;
        Ok(())
    }

    /// Decode Zlib as it arrives, preserving the compression state between strips and rectangles.
    async fn read_zlib_stripe(&mut self) -> Result<Event> {
        let mut pending = self.zlib_rect.take().unwrap();
        let row_bytes = pending.rect.w as usize * self.mode.raw_bytes();
        let rows = (self.mode.stripe_bytes() / row_bytes).max(1).min((pending.rect.h - pending.rect.next_row) as usize) as u16;
        let done = pending.rect.next_row + rows == pending.rect.h;
        let mut buf = vec![0; row_bytes * rows as usize];
        let mut produced = 0;
        loop {
            if produced == buf.len() && !done {
                break;
            }
            let draining = produced == buf.len();
            let mut trailer = [0; 1];
            let output = if draining { &mut trailer[..] } else { &mut buf[produced..] };
            let (bi, bo) = (self.zlib.total_in(), self.zlib.total_out());
            let status = self.zlib.decompress(&pending.input[pending.pos..], output, flate2::FlushDecompress::Sync)?;
            let consumed = (self.zlib.total_in() - bi) as usize;
            let written = (self.zlib.total_out() - bo) as usize;
            pending.pos += consumed;
            ensure!(!draining || written == 0, "wrong Zlib rectangle size");
            produced += written;

            if status == flate2::Status::StreamEnd {
                ensure!(done && produced == buf.len() && pending.remaining == 0 && pending.pos == pending.input.len(), "wrong Zlib rectangle size");
                self.zlib.reset(true);
                break;
            }
            if consumed == 0 && written == 0 {
                if pending.remaining > 0 {
                    self.read_zlib_chunk(&mut pending).await?;
                    continue;
                }
                ensure!(draining && pending.pos == pending.input.len(), "truncated Zlib rectangle");
                break;
            }
        }
        let event = Event::Update {
            x: pending.rect.x, y: pending.rect.y + pending.rect.next_row,
            w: pending.rect.w, h: rows, rgba: self.mode.decode_raw(buf),
        };
        if !done {
            pending.rect.next_row += rows;
            self.zlib_rect = Some(pending);
        }
        Ok(event)
    }

}

/// Zlib and ZRLE have independent compression streams, both persistent across rectangles.
fn inflate(stream: &mut flate2::Decompress, data: &[u8], limit: usize) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Ok(Vec::new());
    }
    let mut out = Vec::with_capacity(limit + 1);
    let mut inp = data;
    loop {
        let (bi, bo) = (stream.total_in(), stream.total_out());
        let status = stream.decompress_vec(inp, &mut out, flate2::FlushDecompress::Sync)?;
        inp = &inp[(stream.total_in() - bi) as usize..];
        ensure!(out.len() <= limit, "compressed rectangle output too large");
        if status == flate2::Status::StreamEnd {
            ensure!(inp.is_empty(), "trailing compressed rectangle data");
            stream.reset(true);
            return Ok(out);
        }
        if inp.is_empty() && out.len() < out.capacity() {
            return Ok(out);
        }
        ensure!(stream.total_in() != bi || stream.total_out() != bo, "zlib stream stalled");
    }
}

struct Cur<'a> {
    d: &'a [u8],
    p: usize,
}

impl<'a> Cur<'a> {
    fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        let s = self.d.get(self.p..self.p + n).context("truncated ZRLE data")?;
        self.p += n;
        Ok(s)
    }
    fn u8(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    fn cpixel(&mut self, mode: StreamMode) -> Result<[u8; 4]> {
        Ok(mode.pixel(self.take(mode.compact_bytes())?))
    }
    fn run_len(&mut self) -> Result<usize> {
        let mut n = 1;
        loop {
            let b = self.u8()?;
            n += b as usize;
            if b != 255 {
                return Ok(n);
            }
        }
    }
}

/// A run is contiguous within each tile row, but rows are separated by the framebuffer stride.
fn fill_tile_run(tile: &mut [u8], stride: usize, width: usize, mut start: usize, mut len: usize, pixel: [u8; 4]) {
    while len > 0 {
        let (row, col) = (start / width, start % width);
        let count = len.min(width - col);
        let offset = row * stride + col * 4;
        for dst in tile[offset..offset + count * 4].as_chunks_mut::<4>().0.iter_mut() {
            dst.copy_from_slice(&pixel);
        }
        start += count;
        len -= count;
    }
}

/// Decode one ZRLE rectangle (already inflated) into RGBA.
pub fn zrle_decode(data: &[u8], w: usize, h: usize, mode: StreamMode) -> Result<Vec<u8>> {
    let mut out = vec![0u8; w * h * 4];
    let mut c = Cur { d: data, p: 0 };
    let stride = w * 4;
    let bpp = mode.compact_bytes();
    for ty in (0..h).step_by(64) {
        let th = 64.min(h - ty);
        for tx in (0..w).step_by(64) {
            let tw = 64.min(w - tx);
            let n = tw * th;
            let tile = &mut out[(ty * w + tx) * 4..];
            let sub = c.u8()?;
            match sub {
                0 => {
                    let pixels = c.take(n * bpp)?;
                    for (dst_row, src_row) in tile.chunks_mut(stride).take(th).zip(pixels.chunks_exact(tw * bpp)) {
                        for (dst, src) in dst_row[..tw * 4].as_chunks_mut::<4>().0.iter_mut().zip(src_row.chunks_exact(bpp)) {
                            dst.copy_from_slice(&mode.pixel(src));
                        }
                    }
                }
                1 => {
                    let p = c.cpixel(mode)?;
                    for row in tile.chunks_mut(stride).take(th) {
                        for dst in row[..tw * 4].as_chunks_mut::<4>().0.iter_mut() {
                            dst.copy_from_slice(&p);
                        }
                    }
                }
                2..=16 => {
                    let pal = (0..sub).map(|_| c.cpixel(mode)).collect::<Result<Vec<_>>>()?;
                    let bits = match sub {
                        2 => 1,
                        3 | 4 => 2,
                        _ => 4,
                    };
                    for row in tile.chunks_mut(stride).take(th) {
                        let bytes = c.take((tw * bits).div_ceil(8))?;
                        for (col, dst) in row[..tw * 4].as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            let bp = col * bits;
                            let idx = (bytes[bp / 8] >> (8 - bits - bp % 8)) & ((1 << bits) - 1);
                            dst.copy_from_slice(pal.get(idx as usize).context("bad palette index")?);
                        }
                    }
                }
                128 => {
                    let mut i = 0;
                    while i < n {
                        let (p, run) = (c.cpixel(mode)?, c.run_len()?);
                        ensure!(i + run <= n, "RLE run past tile");
                        fill_tile_run(tile, stride, tw, i, run, p);
                        i += run;
                    }
                }
                130..=255 => {
                    let pal = (0..sub - 128).map(|_| c.cpixel(mode)).collect::<Result<Vec<_>>>()?;
                    let mut i = 0;
                    while i < n {
                        let b = c.u8()?;
                        let run = if b & 0x80 != 0 { c.run_len()? } else { 1 };
                        let p = *pal.get((b & 0x7f) as usize).context("bad palette index")?;
                        ensure!(i + run <= n, "RLE run past tile");
                        fill_tile_run(tile, stride, tw, i, run, p);
                        i += run;
                    }
                }
                s => bail!("bad ZRLE subencoding {s}"),
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use tokio::io::{DuplexStream, duplex};

    fn auth() -> Auth {
        Auth { user: "stefanos".into(), pass: "secret".into() }
    }

    /// Server side of a None-auth handshake; returns after ServerInit.
    async fn none_server(s: &mut DuplexStream, w: u16, h: u16) {
        s.write_all(b"RFB 003.008\n").await.unwrap();
        let mut b = [0u8; 12];
        s.read_exact(&mut b).await.unwrap();
        s.write_all(&[1, 1]).await.unwrap();
        assert_eq!(s.read_u8().await.unwrap(), 1);
        s.write_u32(0).await.unwrap();
        assert_eq!(s.read_u8().await.unwrap(), 1);
        s.write_u16(w).await.unwrap();
        s.write_u16(h).await.unwrap();
        s.write_all(&[0u8; 16]).await.unwrap();
        s.write_u32(1).await.unwrap();
        s.write_all(b"t").await.unwrap();
    }

    fn rect_hdr(x: u16, y: u16, w: u16, h: u16, enc: i32) -> Vec<u8> {
        let mut m = vec![];
        for v in [x, y, w, h] {
            m.extend(v.to_be_bytes());
        }
        m.extend(enc.to_be_bytes());
        m
    }

    #[tokio::test]
    async fn none_auth_raw_copy_resize_and_empty_rect() {
        let (c, mut srv) = duplex(1 << 20);
        let t = tokio::spawn(async move {
            none_server(&mut srv, 4, 2).await;
            let mut m = vec![0u8, 0, 0, 5]; // 5 rects
            m.extend(rect_hdr(1, 0, 2, 1, 0));
            m.extend([10, 20, 30, 0, 40, 50, 60, 0]); // BGRX x2
            m.extend(rect_hdr(0, 1, 2, 1, 1));
            m.extend([0, 1, 0, 0]); // copy from (1,0)... src x=1? see assert
            m.extend(rect_hdr(0, 0, 0, 0, 0)); // zero-size raw: ignored
            m.extend(rect_hdr(0, 0, 0, 0, 16)); // zero-size ZRLE
            m.extend(0u32.to_be_bytes());
            m.extend(rect_hdr(0, 0, 8, 4, -223));
            srv.write_all(&m).await.unwrap();
            srv
        });
        let (mut r, _w, info) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        assert_eq!((info.w, info.h, info.name.as_str()), (4, 2, "t"));
        assert_eq!(
            r.next_event().await.unwrap(),
            Event::Update { x: 1, y: 0, w: 2, h: 1, rgba: vec![30, 20, 10, 255, 60, 50, 40, 255] }
        );
        assert_eq!(r.next_event().await.unwrap(), Event::Copy { sx: 1, sy: 0, x: 0, y: 1, w: 2, h: 1 });
        assert_eq!(r.next_event().await.unwrap(), Event::Resize { w: 8, h: 4 });
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(_)));
        let _ = t.await;
    }

    #[tokio::test]
    async fn unknown_encoding_is_an_error_not_a_panic() {
        let (c, mut srv) = duplex(1 << 20);
        let _t = tokio::spawn(async move {
            none_server(&mut srv, 4, 2).await;
            let mut m = vec![0u8, 0, 0, 1];
            m.extend(rect_hdr(0, 0, 1, 1, 77));
            srv.write_all(&m).await.unwrap();
            srv
        });
        let (mut r, _w, _) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        assert!(r.next_event().await.is_err());
    }

    #[tokio::test]
    async fn first_rectangle_arrives_before_the_rest_of_the_update() {
        let (c, mut srv) = duplex(1 << 20);
        let (next_tx, next_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            none_server(&mut srv, 4, 2).await;
            let mut first = vec![0u8, 0, 0, 2];
            first.extend(rect_hdr(0, 0, 1, 1, 0));
            first.extend([10, 20, 30, 0]);
            srv.write_all(&first).await.unwrap();
            next_rx.await.unwrap();
            let mut second = rect_hdr(1, 0, 1, 1, 0);
            second.extend([40, 50, 60, 0]);
            srv.write_all(&second).await.unwrap();
            // A server can complete an incremental update with no rectangles.
            srv.write_all(&[0, 0, 0, 0]).await.unwrap();
            srv
        });
        let (mut r, _w, _) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        let first = tokio::time::timeout(std::time::Duration::from_secs(1), r.next_event()).await.unwrap().unwrap();
        assert_eq!(first, Event::Update { x: 0, y: 0, w: 1, h: 1, rgba: vec![30, 20, 10, 255] });
        next_tx.send(()).unwrap();
        assert_eq!(r.next_event().await.unwrap(), Event::Update { x: 1, y: 0, w: 1, h: 1, rgba: vec![60, 50, 40, 255] });
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(_)));
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn large_raw_rectangles_are_displayable_while_remaining_rows_are_in_flight() {
        let (c, mut srv) = duplex(1 << 20);
        let (next_tx, next_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            none_server(&mut srv, 2048, 64).await;
            let mut first = vec![0, 0, 0, 1];
            first.extend(rect_hdr(0, 0, 2048, 64, 0));
            first.extend([0, 0, 255, 0].repeat(2048 * 32));
            srv.write_all(&first).await.unwrap();
            next_rx.await.unwrap();
            srv.write_all(&[255, 0, 0, 0].repeat(2048 * 32)).await.unwrap();
            srv
        });
        let (mut r, _w, _) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        let first = tokio::time::timeout(std::time::Duration::from_secs(1), r.next_event()).await.unwrap().unwrap();
        assert_eq!(first, Event::Update { x: 0, y: 0, w: 2048, h: 32, rgba: [255, 0, 0, 255].repeat(2048 * 32) });
        next_tx.send(()).unwrap();
        assert_eq!(r.next_event().await.unwrap(), Event::Update { x: 0, y: 32, w: 2048, h: 32, rgba: [0, 0, 255, 255].repeat(2048 * 32) });
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn large_zlib_rectangles_can_display_strips_before_the_compressed_block_finishes() {
        let (c, mut srv) = duplex(1 << 20);
        let (next_tx, next_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            none_server(&mut srv, 2048, 64).await;
            let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            zlib.write_all(&[0, 0, 255, 0].repeat(2048 * 32)).unwrap();
            zlib.flush().unwrap();
            let first_len = zlib.get_ref().len();
            zlib.write_all(&[255, 0, 0, 0].repeat(2048 * 32)).unwrap();
            zlib.flush().unwrap();
            let mut first = vec![0, 0, 0, 1];
            first.extend(rect_hdr(0, 0, 2048, 64, 6));
            first.extend((zlib.get_ref().len() as u32).to_be_bytes());
            first.extend(&zlib.get_ref()[..first_len]);
            srv.write_all(&first).await.unwrap();
            next_rx.await.unwrap();
            srv.write_all(&zlib.get_ref()[first_len..]).await.unwrap();
            srv
        });
        let (mut r, _w, _) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        let first = tokio::time::timeout(std::time::Duration::from_secs(1), r.next_event()).await.unwrap().unwrap();
        assert_eq!(first, Event::Update { x: 0, y: 0, w: 2048, h: 32, rgba: [255, 0, 0, 255].repeat(2048 * 32) });
        next_tx.send(()).unwrap();
        assert_eq!(r.next_event().await.unwrap(), Event::Update { x: 0, y: 32, w: 2048, h: 32, rgba: [0, 0, 255, 255].repeat(2048 * 32) });
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn wrong_password_reports_reason() {
        let (c, mut srv) = duplex(1 << 20);
        tokio::spawn(async move {
            srv.write_all(b"RFB 003.008\n").await.unwrap();
            let mut b = [0u8; 12];
            srv.read_exact(&mut b).await.unwrap();
            srv.write_all(&[1, 2]).await.unwrap();
            srv.read_u8().await.unwrap();
            srv.write_all(&[0u8; 16]).await.unwrap();
            let mut resp = [0u8; 16];
            srv.read_exact(&mut resp).await.unwrap();
            srv.write_u32(1).await.unwrap();
            srv.write_u32(8).await.unwrap();
            srv.write_all(b"bad pass").await.unwrap();
            srv
        });
        let e = connect(c, &Auth { user: String::new(), pass: "x".into() }, StreamMode::FullColor).await.err().unwrap();
        assert!(e.to_string().contains("bad pass"), "{e}");
    }

    #[tokio::test]
    async fn ard_auth_server_decrypts_credentials() {
        use aes::Aes128;
        use aes::cipher::{BlockCipherDecrypt, KeyInit};
        let (c, mut srv) = duplex(1 << 20);
        let t = tokio::spawn(async move {
            srv.write_all(b"RFB 003.889\n").await.unwrap();
            let mut b = [0u8; 12];
            srv.read_exact(&mut b).await.unwrap();
            srv.write_all(&[2, 30, 33]).await.unwrap();
            assert_eq!(srv.read_u8().await.unwrap(), 30);
            let p = BigUint::from(0xFFFF_FFFF_FFFF_FFC5u64); // 2^64 - 59, prime
            let sk = BigUint::from(123_456_789u64);
            let spub = left_pad(BigUint::from(2u8).modpow(&sk, &p).to_bytes_be(), 8);
            srv.write_u16(2).await.unwrap();
            srv.write_u16(8).await.unwrap();
            srv.write_all(&p.to_bytes_be()).await.unwrap();
            srv.write_all(&spub).await.unwrap();
            let mut cred = [0u8; 128];
            srv.read_exact(&mut cred).await.unwrap();
            let mut cpub = [0u8; 8];
            srv.read_exact(&mut cpub).await.unwrap();
            let shared = left_pad(BigUint::from_bytes_be(&cpub).modpow(&sk, &p).to_bytes_be(), 8);
            let key: [u8; 16] = Md5::digest(&shared).into();
            let aes = Aes128::new(&key.into());
            for ch in cred.as_chunks_mut::<16>().0.iter_mut() {
                let mut blk = *ch;
                aes.decrypt_block((&mut blk).into());
                ch.copy_from_slice(&blk);
            }
            let cstr = |b: &[u8]| String::from_utf8(b.iter().take_while(|&&x| x != 0).copied().collect()).unwrap();
            assert_eq!(cstr(&cred[..64]), "stefanos");
            assert_eq!(cstr(&cred[64..]), "secret");
            srv.write_u32(0).await.unwrap();
            srv.read_u8().await.unwrap();
            srv.write_u16(2).await.unwrap();
            srv.write_u16(2).await.unwrap();
            srv.write_all(&[0u8; 16]).await.unwrap();
            srv.write_u32(0).await.unwrap();
            srv
        });
        let (_r, _w, info) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        assert_eq!((info.w, info.h), (2, 2));
        t.await.unwrap();
    }

    #[test]
    fn pixel_format_layout_matches_rfb_spec() {
        let m = set_pixel_format(StreamMode::FullColor);
        assert_eq!(m.len(), 20);
        assert_eq!(&m[4..8], &[32, 24, 0, 1]);
        assert_eq!(&m[8..14], &[0, 255, 0, 255, 0, 255]); // max values first...
        assert_eq!(&m[14..17], &[16, 8, 0]); // ...then shifts
        let fast = set_pixel_format(StreamMode::Fast);
        assert_eq!(&fast[4..8], &[16, 16, 0, 1]);
        assert_eq!(&fast[8..14], &[0, 31, 0, 63, 0, 31]);
        assert_eq!(&fast[14..17], &[11, 5, 0]);
        assert_eq!(set_pixel_format(StreamMode::Ultra), fast);
        assert_eq!(StreamMode::Ultra.stripe_bytes(), 32 * 1024);
    }

    #[tokio::test]
    async fn ultra_mode_requests_raw_encoding_before_compressed_fallbacks() {
        let (client, mut server) = duplex(1 << 20);
        let peer = tokio::spawn(async move {
            none_server(&mut server, 2, 1).await;
            let mut format = [0; 20];
            server.read_exact(&mut format).await.unwrap();
            assert_eq!(format.as_slice(), set_pixel_format(StreamMode::Ultra));
            assert_eq!(server.read_u8().await.unwrap(), 2);
            server.read_u8().await.unwrap();
            let count = server.read_u16().await.unwrap();
            let mut encodings = Vec::new();
            for _ in 0..count { encodings.push(server.read_i32().await.unwrap()); }
            assert_eq!(encodings, [0, 1, 6, 16, -223]);
            let mut update = vec![0, 0, 0, 1];
            update.extend(rect_hdr(0, 0, 2, 1, 0));
            update.extend([0x00, 0xf8, 0xe0, 0x07]);
            server.write_all(&update).await.unwrap();
            server
        });
        let (mut reader, _writer, _) = connect(client, &auth(), StreamMode::Ultra).await.unwrap();
        assert_eq!(reader.next_event().await.unwrap(), Event::Update {
            x: 0, y: 0, w: 2, h: 1, rgba: vec![255, 0, 0, 255, 0, 255, 0, 255],
        });
        assert!(matches!(reader.next_event().await.unwrap(), Event::UpdateComplete(_)));
        peer.await.unwrap();
    }

    #[tokio::test]
    async fn fast_mode_negotiates_rgb565_and_decodes_independent_compression_streams() {
        let (c, mut srv) = duplex(1 << 20);
        let server = tokio::spawn(async move {
            none_server(&mut srv, 4, 2).await;
            let mut format = [0; 20];
            srv.read_exact(&mut format).await.unwrap();
            assert_eq!(format.as_slice(), set_pixel_format(StreamMode::Fast));
            assert_eq!(srv.read_u8().await.unwrap(), 2);
            srv.read_u8().await.unwrap();
            let count = srv.read_u16().await.unwrap();
            let mut encodings = Vec::new();
            for _ in 0..count {
                encodings.push(srv.read_i32().await.unwrap());
            }
            assert_eq!(encodings, [6, 16, 1, 0, -223]);

            let mut zlib = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            zlib.write_all(&[0xe0, 0x07, 0x1f, 0x00]).unwrap(); // green, blue
            zlib.flush().unwrap();
            let sent = zlib.get_ref().len();
            let mut msg = vec![0, 0, 0, 3];
            msg.extend(rect_hdr(0, 0, 1, 1, 0));
            msg.extend([0x00, 0xf8]); // red raw
            msg.extend(rect_hdr(1, 0, 2, 1, 6));
            msg.extend((sent as u32).to_be_bytes());
            msg.extend(zlib.get_ref());
            let mut zrle = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
            zrle.write_all(&[1, 0xe0, 0xff]).unwrap(); // solid yellow tile
            zrle.flush().unwrap();
            msg.extend(rect_hdr(3, 0, 1, 1, 16));
            msg.extend((zrle.get_ref().len() as u32).to_be_bytes());
            msg.extend(zrle.get_ref());
            srv.write_all(&msg).await.unwrap();

            zlib.write_all(&[0xff, 0xff]).unwrap(); // white in the same Zlib stream
            zlib.flush().unwrap();
            let next = &zlib.get_ref()[sent..];
            let mut msg = vec![0, 0, 0, 1];
            msg.extend(rect_hdr(0, 1, 1, 1, 6));
            msg.extend((next.len() as u32).to_be_bytes());
            msg.extend(next);
            srv.write_all(&msg).await.unwrap();
            srv
        });
        let (mut r, _w, _) = connect(c, &auth(), StreamMode::Fast).await.unwrap();
        for expected in [vec![255, 0, 0, 255], vec![0, 255, 0, 255, 0, 0, 255, 255], vec![255, 255, 0, 255]] {
            match r.next_event().await.unwrap() {
                Event::Update { rgba, .. } => assert_eq!(rgba, expected),
                other => panic!("expected a rectangle, got {other:?}"),
            }
        }
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(UpdateStats { encoding: Some("ZRLE"), .. })));
        assert_eq!(r.next_event().await.unwrap(), Event::Update { x: 0, y: 1, w: 1, h: 1, rgba: vec![255; 4] });
        assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(UpdateStats { encoding: Some("Zlib"), .. })));
        server.await.unwrap();
    }

    #[test]
    fn rgb565_zrle_palette_and_runs_decode_correctly() {
        // Packed palette: red, green, red, green.
        let palette = [2, 0, 0xf8, 0xe0, 0x07, 0b0101_0000];
        let red = [255, 0, 0, 255];
        let green = [0, 255, 0, 255];
        assert_eq!(zrle_decode(&palette, 4, 1, StreamMode::Fast).unwrap(), [red, green, red, green].concat());
        let runs = [128, 0, 0xf8, 1, 0xe0, 0x07, 1];
        assert_eq!(zrle_decode(&runs, 4, 1, StreamMode::Fast).unwrap(), [red, red, green, green].concat());
    }

    #[test]
    fn zrle_solid_palette_rle_and_tile_boundary() {
        // 65x1 -> two tiles (64 + 1). Tile 1: solid red (B,G,R = 0,0,255). Tile 2: raw blue.
        let mut d = vec![1, 0, 0, 255];
        d.extend([0, 255, 0, 0]);
        let o = zrle_decode(&d, 65, 1, StreamMode::FullColor).unwrap();
        assert_eq!(&o[..4], &[255, 0, 0, 255]);
        assert_eq!(&o[64 * 4..], &[0, 0, 255, 255]);

        // 4x2 packed palette (red, blue), 1 bit per pixel, rows byte-aligned.
        let d = vec![2, 0, 0, 255, 255, 0, 0, 0b0101_0000, 0b1010_0000];
        let o = zrle_decode(&d, 4, 2, StreamMode::FullColor).unwrap();
        assert_eq!(&o[0..4], &[255, 0, 0, 255]); // idx 0
        assert_eq!(&o[4..8], &[0, 0, 255, 255]); // idx 1
        assert_eq!(&o[16..20], &[0, 0, 255, 255]); // row 2 idx 1

        // plain RLE: 8 pixels, run of 3 then 5 (length byte = run-1).
        let mut d = vec![128, 0, 0, 255, 2, 255, 0, 0, 4];
        let o = zrle_decode(&d.split_off(0), 4, 2, StreamMode::FullColor).unwrap();
        assert_eq!(&o[8..12], &[255, 0, 0, 255]);
        assert_eq!(&o[12..16], &[0, 0, 255, 255]);

        // palette RLE: palette size 2 (130), one run of 8 with index 1.
        let d = vec![130, 0, 0, 255, 255, 0, 0, 0x81, 7];
        let o = zrle_decode(&d, 4, 2, StreamMode::FullColor).unwrap();
        assert!(o.chunks(4).all(|p| p == [0, 0, 255, 255]));
    }

    #[test]
    fn zrle_garbage_is_an_error() {
        assert!(zrle_decode(&[200], 4, 4, StreamMode::FullColor).is_err()); // subencoding 200 w/o palette data
        assert!(zrle_decode(&[], 4, 4, StreamMode::FullColor).is_err());
        assert!(zrle_decode(&[128, 0, 0, 0, 200], 2, 2, StreamMode::FullColor).is_err()); // run past tile
    }

    #[test]
    fn zrle_runs_cross_rows_without_overwriting_neighboring_tiles() {
        // A 64x2 tile with a red run crossing the first row and a blue run filling the rest.
        let mut data = vec![128, 0, 0, 255, 64, 255, 0, 0, 62];
        // A neighboring 1x2 raw tile, green on the first row and yellow on the second.
        data.extend([0, 0, 255, 0, 0, 255, 255]);
        let out = zrle_decode(&data, 65, 2, StreamMode::FullColor).unwrap();
        let pixel = |x: usize, y: usize| &out[(y * 65 + x) * 4..][..4];
        assert_eq!(pixel(63, 0), &[255, 0, 0, 255]);
        assert_eq!(pixel(64, 0), &[0, 255, 0, 255]);
        assert_eq!(pixel(0, 1), &[255, 0, 0, 255]);
        assert_eq!(pixel(1, 1), &[0, 0, 255, 255]);
        assert_eq!(pixel(63, 1), &[0, 0, 255, 255]);
        assert_eq!(pixel(64, 1), &[255, 255, 0, 255]);
    }

    #[test]
    #[ignore = "manual decoding benchmark"]
    fn zrle_decode_benchmark() {
        use std::{hint::black_box, time::Instant};
        let (w, h) = (2560usize, 1600usize);
        for mode in [0u8, 1, 2, 128] {
            let mut data = Vec::new();
            for _ in 0..(w / 64) * (h / 64) {
                data.push(mode);
                match mode {
                    0 => data.extend((0..64 * 64 * 3).map(|i| (i % 251) as u8)),
                    1 => data.extend([12, 34, 56]),
                    2 => {
                        data.extend([12, 34, 56, 78, 90, 123]);
                        data.extend([0x55; 512]);
                    }
                    128 => {
                        data.extend([12, 34, 56]);
                        data.extend([255; 16]);
                        data.push(15);
                    }
                    _ => unreachable!(),
                }
            }
            let mut times = Vec::new();
            for _ in 0..15 {
                let start = Instant::now();
                let decoded = zrle_decode(black_box(&data), w, h, StreamMode::FullColor).unwrap();
                black_box(&decoded);
                times.push(start.elapsed());
            }
            times.sort_unstable();
            println!("mode {mode}, median {:?}", times[times.len() / 2]);
        }
    }

    #[tokio::test]
    async fn zrle_stream_keeps_zlib_state_across_rects() {
        let (c, mut srv) = duplex(1 << 20);
        let _t = tokio::spawn(async move {
            none_server(&mut srv, 4, 2).await;
            let mut enc = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::default());
            let mut sent = 0;
            for color in [[0u8, 0, 255], [255, 0, 0]] {
                let mut tile = vec![1u8];
                tile.extend(color);
                enc.write_all(&tile).unwrap();
                enc.flush().unwrap();
                let all = enc.get_ref().clone();
                let chunk = &all[sent..];
                sent = all.len();
                let mut m = vec![0u8, 0, 0, 1];
                m.extend(rect_hdr(0, 0, 2, 2, 16));
                m.extend((chunk.len() as u32).to_be_bytes());
                m.extend(chunk);
                srv.write_all(&m).await.unwrap();
            }
            srv
        });
        let (mut r, _w, _) = connect(c, &auth(), StreamMode::FullColor).await.unwrap();
        for want in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
            match r.next_event().await.unwrap() {
                Event::Update { rgba, .. } => assert!(rgba.chunks(4).all(|p| p == want)),
                e => panic!("{e:?}"),
            }
            assert!(matches!(r.next_event().await.unwrap(), Event::UpdateComplete(_)));
        }
    }
}
