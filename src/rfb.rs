//! Minimal RFB (VNC) client: security None / VNC (DES) / Apple ARD (type 30),
//! encodings Raw, CopyRect, ZRLE, DesktopSize. Pixels are delivered as RGBA.
//! Own implementation because macOS Screen Sharing needs ARD auth (user + password).

use anyhow::{Context, Result, bail, ensure};
use md5::{Digest, Md5};
use num_bigint::BigUint;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader, ReadHalf, WriteHalf, split};

#[derive(Clone)]
pub struct Auth {
    pub user: String,
    pub pass: String,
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
    UpdateComplete,
}

#[derive(Debug, Clone)]
pub struct ServerInfo {
    pub w: u16,
    pub h: u16,
    pub name: String,
}

const MAX_PIXELS: usize = 40_000_000;
const MAX_ZLIB: usize = 64 << 20;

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
    for chunk in out.chunks_exact_mut(8) {
        let mut blk: [u8; 8] = chunk.try_into().unwrap();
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
    for chunk in cred.chunks_exact_mut(16) {
        let mut blk: [u8; 16] = chunk.try_into().unwrap();
        aes.encrypt_block((&mut blk).into());
        chunk.copy_from_slice(&blk);
    }
    s.write_all(&cred).await?;
    s.write_all(&client_pub).await?;
    Ok(())
}

/// SetPixelFormat: 32 bpp, little-endian true colour, R<<16 G<<8 B -> pixel bytes arrive as B,G,R,X.
fn set_pixel_format() -> Vec<u8> {
    let mut m = vec![0u8, 0, 0, 0]; // type + 3 padding
    m.extend([32, 24, 0, 1]); // bits-per-pixel, depth, big-endian, true-colour
    for _ in 0..3 {
        m.extend(255u16.to_be_bytes()); // red-max, green-max, blue-max
    }
    m.extend([16, 8, 0]); // red-shift, green-shift, blue-shift
    m.extend([0, 0, 0]); // padding
    m
}

pub struct Reader<R> {
    r: R,
    zlib: flate2::Decompress,
    remaining_rects: Option<u16>,
}

pub struct Writer<W> {
    w: W,
}

/// Handshake, then split into a reader (own task) and a writer.
pub async fn connect<S>(
    mut s: S,
    auth: &Auth,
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
    if pick != 1 || v8 {
        if s.read_u32().await? != 0 {
            let why = if v8 { read_string(&mut s).await? } else { String::new() };
            return Err(AuthFailed(why).into());
        }
    }

    s.write_u8(1).await?; // ClientInit: shared
    let (w, h) = (s.read_u16().await?, s.read_u16().await?);
    let mut pf = [0u8; 16];
    s.read_exact(&mut pf).await?;
    let name = read_string(&mut s).await?;

    s.write_all(&set_pixel_format()).await?;
    // SetEncodings: ZRLE, CopyRect, Raw, DesktopSize
    let encs: [i32; 4] = [16, 1, 0, -223];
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
            zlib: flate2::Decompress::new(true),
            remaining_rects: None,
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
            if let Some(remaining) = self.remaining_rects {
                if remaining == 0 {
                    self.remaining_rects = None;
                    return Ok(Event::UpdateComplete);
                }
                self.remaining_rects = Some(remaining - 1);
                if let Some(event) = self.read_rect().await? {
                    return Ok(event);
                }
                continue;
            }
            match self.r.read_u8().await? {
                0 => {
                    self.r.read_u8().await?;
                    self.remaining_rects = Some(self.r.read_u16().await?);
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
        let event = match enc {
            0 => {
                let mut buf = vec![0u8; px * 4];
                self.r.read_exact(&mut buf).await?;
                for p in buf.chunks_exact_mut(4) {
                    p.swap(0, 2);
                    p[3] = 255;
                }
                if px > 0 {
                    Some(Event::Update { x, y, w, h, rgba: buf })
                } else {
                    None
                }
            }
            1 => {
                let (sx, sy) = (self.r.read_u16().await?, self.r.read_u16().await?);
                if px > 0 {
                    Some(Event::Copy { sx, sy, x, y, w, h })
                } else {
                    None
                }
            }
            16 => {
                let len = self.r.read_u32().await? as usize;
                ensure!(len <= MAX_ZLIB, "ZRLE block too large");
                let mut z = vec![0u8; len];
                self.r.read_exact(&mut z).await?;
                if px > 0 {
                    let raw = self.inflate(&z, px * 4 + 4096)?;
                    let rgba = zrle_decode(&raw, w as usize, h as usize)?;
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

    fn inflate(&mut self, data: &[u8], cap: usize) -> Result<Vec<u8>> {
        let mut out = Vec::with_capacity(cap);
        let mut inp = data;
        loop {
            let (bi, bo) = (self.zlib.total_in(), self.zlib.total_out());
            out.reserve(16 << 10);
            self.zlib.decompress_vec(inp, &mut out, flate2::FlushDecompress::Sync)?;
            inp = &inp[(self.zlib.total_in() - bi) as usize..];
            if inp.is_empty() && out.len() < out.capacity() {
                return Ok(out);
            }
            ensure!(out.len() <= cap * 2, "ZRLE output too large");
            ensure!(
                self.zlib.total_in() != bi || self.zlib.total_out() != bo,
                "zlib stream stalled"
            );
        }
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
    /// CPIXEL: 3 bytes B,G,R -> RGBA.
    fn cpixel(&mut self) -> Result<[u8; 4]> {
        let b = self.take(3)?;
        Ok([b[2], b[1], b[0], 255])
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
        for dst in tile[offset..offset + count * 4].chunks_exact_mut(4) {
            dst.copy_from_slice(&pixel);
        }
        start += count;
        len -= count;
    }
}

/// Decode one ZRLE rectangle (already inflated) into RGBA.
pub fn zrle_decode(data: &[u8], w: usize, h: usize) -> Result<Vec<u8>> {
    let mut out = vec![0u8; w * h * 4];
    let mut c = Cur { d: data, p: 0 };
    let stride = w * 4;
    for ty in (0..h).step_by(64) {
        let th = 64.min(h - ty);
        for tx in (0..w).step_by(64) {
            let tw = 64.min(w - tx);
            let n = tw * th;
            let tile = &mut out[(ty * w + tx) * 4..];
            let sub = c.u8()?;
            match sub {
                0 => {
                    let pixels = c.take(n * 3)?;
                    for (dst_row, src_row) in tile.chunks_mut(stride).take(th).zip(pixels.chunks_exact(tw * 3)) {
                        for (dst, src) in dst_row[..tw * 4].chunks_exact_mut(4).zip(src_row.chunks_exact(3)) {
                            dst.copy_from_slice(&[src[2], src[1], src[0], 255]);
                        }
                    }
                }
                1 => {
                    let p = c.cpixel()?;
                    for row in tile.chunks_mut(stride).take(th) {
                        for dst in row[..tw * 4].chunks_exact_mut(4) {
                            dst.copy_from_slice(&p);
                        }
                    }
                }
                2..=16 => {
                    let pal = (0..sub).map(|_| c.cpixel()).collect::<Result<Vec<_>>>()?;
                    let bits = match sub {
                        2 => 1,
                        3 | 4 => 2,
                        _ => 4,
                    };
                    for row in tile.chunks_mut(stride).take(th) {
                        let bytes = c.take((tw * bits).div_ceil(8))?;
                        for (col, dst) in row[..tw * 4].chunks_exact_mut(4).enumerate() {
                            let bp = col * bits;
                            let idx = (bytes[bp / 8] >> (8 - bits - bp % 8)) & ((1 << bits) - 1);
                            dst.copy_from_slice(pal.get(idx as usize).context("bad palette index")?);
                        }
                    }
                }
                128 => {
                    let mut i = 0;
                    while i < n {
                        let (p, run) = (c.cpixel()?, c.run_len()?);
                        ensure!(i + run <= n, "RLE run past tile");
                        fill_tile_run(tile, stride, tw, i, run, p);
                        i += run;
                    }
                }
                130..=255 => {
                    let pal = (0..sub - 128).map(|_| c.cpixel()).collect::<Result<Vec<_>>>()?;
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
        let (mut r, _w, info) = connect(c, &auth()).await.unwrap();
        assert_eq!((info.w, info.h, info.name.as_str()), (4, 2, "t"));
        assert_eq!(
            r.next_event().await.unwrap(),
            Event::Update { x: 1, y: 0, w: 2, h: 1, rgba: vec![30, 20, 10, 255, 60, 50, 40, 255] }
        );
        assert_eq!(r.next_event().await.unwrap(), Event::Copy { sx: 1, sy: 0, x: 0, y: 1, w: 2, h: 1 });
        assert_eq!(r.next_event().await.unwrap(), Event::Resize { w: 8, h: 4 });
        assert_eq!(r.next_event().await.unwrap(), Event::UpdateComplete);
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
        let (mut r, _w, _) = connect(c, &auth()).await.unwrap();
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
        let (mut r, _w, _) = connect(c, &auth()).await.unwrap();
        let first = tokio::time::timeout(std::time::Duration::from_secs(1), r.next_event()).await.unwrap().unwrap();
        assert_eq!(first, Event::Update { x: 0, y: 0, w: 1, h: 1, rgba: vec![30, 20, 10, 255] });
        next_tx.send(()).unwrap();
        assert_eq!(r.next_event().await.unwrap(), Event::Update { x: 1, y: 0, w: 1, h: 1, rgba: vec![60, 50, 40, 255] });
        assert_eq!(r.next_event().await.unwrap(), Event::UpdateComplete);
        assert_eq!(r.next_event().await.unwrap(), Event::UpdateComplete);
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
        let e = connect(c, &Auth { user: String::new(), pass: "x".into() }).await.err().unwrap();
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
            for ch in cred.chunks_exact_mut(16) {
                let mut blk: [u8; 16] = ch.try_into().unwrap();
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
        let (_r, _w, info) = connect(c, &auth()).await.unwrap();
        assert_eq!((info.w, info.h), (2, 2));
        t.await.unwrap();
    }

    #[test]
    fn pixel_format_layout_matches_rfb_spec() {
        let m = set_pixel_format();
        assert_eq!(m.len(), 20);
        assert_eq!(&m[4..8], &[32, 24, 0, 1]);
        assert_eq!(&m[8..14], &[0, 255, 0, 255, 0, 255]); // max values first...
        assert_eq!(&m[14..17], &[16, 8, 0]); // ...then shifts
    }

    #[test]
    fn zrle_solid_palette_rle_and_tile_boundary() {
        // 65x1 -> two tiles (64 + 1). Tile 1: solid red (B,G,R = 0,0,255). Tile 2: raw blue.
        let mut d = vec![1, 0, 0, 255];
        d.extend([0, 255, 0, 0]);
        let o = zrle_decode(&d, 65, 1).unwrap();
        assert_eq!(&o[..4], &[255, 0, 0, 255]);
        assert_eq!(&o[64 * 4..], &[0, 0, 255, 255]);

        // 4x2 packed palette (red, blue), 1 bit per pixel, rows byte-aligned.
        let d = vec![2, 0, 0, 255, 255, 0, 0, 0b0101_0000, 0b1010_0000];
        let o = zrle_decode(&d, 4, 2).unwrap();
        assert_eq!(&o[0..4], &[255, 0, 0, 255]); // idx 0
        assert_eq!(&o[4..8], &[0, 0, 255, 255]); // idx 1
        assert_eq!(&o[16..20], &[0, 0, 255, 255]); // row 2 idx 1

        // plain RLE: 8 pixels, run of 3 then 5 (length byte = run-1).
        let mut d = vec![128, 0, 0, 255, 2, 255, 0, 0, 4];
        let o = zrle_decode(&d.split_off(0), 4, 2).unwrap();
        assert_eq!(&o[8..12], &[255, 0, 0, 255]);
        assert_eq!(&o[12..16], &[0, 0, 255, 255]);

        // palette RLE: palette size 2 (130), one run of 8 with index 1.
        let d = vec![130, 0, 0, 255, 255, 0, 0, 0x81, 7];
        let o = zrle_decode(&d, 4, 2).unwrap();
        assert!(o.chunks(4).all(|p| p == [0, 0, 255, 255]));
    }

    #[test]
    fn zrle_garbage_is_an_error() {
        assert!(zrle_decode(&[200], 4, 4).is_err()); // subencoding 200 w/o palette data
        assert!(zrle_decode(&[], 4, 4).is_err());
        assert!(zrle_decode(&[128, 0, 0, 0, 200], 2, 2).is_err()); // run past tile
    }

    #[test]
    fn zrle_runs_cross_rows_without_overwriting_neighboring_tiles() {
        // A 64x2 tile with a red run crossing the first row and a blue run filling the rest.
        let mut data = vec![128, 0, 0, 255, 64, 255, 0, 0, 62];
        // A neighboring 1x2 raw tile, green on the first row and yellow on the second.
        data.extend([0, 0, 255, 0, 0, 255, 255]);
        let out = zrle_decode(&data, 65, 2).unwrap();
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
                let decoded = zrle_decode(black_box(&data), w, h).unwrap();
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
        let (mut r, _w, _) = connect(c, &auth()).await.unwrap();
        for want in [[255u8, 0, 0, 255], [0, 0, 255, 255]] {
            match r.next_event().await.unwrap() {
                Event::Update { rgba, .. } => assert!(rgba.chunks(4).all(|p| p == want)),
                e => panic!("{e:?}"),
            }
            assert_eq!(r.next_event().await.unwrap(), Event::UpdateComplete);
        }
    }
}
