//! The inverter through its stock Eybond / SmartESS Wi-Fi stick — no board,
//! no wiring. The stick normally keeps one TCP connection to the vendor's
//! cloud and listens to nothing on the LAN, but it takes an unauthenticated
//! UDP datagram `set>server=<ip>:<port>;` on port 58899 and connects there
//! instead (answer `rsp>server=2;`). The effect wears off on its own, so we
//! repeat it; if Solarbox stops, the stick drifts back to the cloud and the
//! owner's app comes back to life.
//!
//! On that connection we are the "cloud" and drive it: frames are
//! `5E <id> 00 01 <len:2> <payload>`; the stick echoes the id. Payload
//! `FF 01 <YY MM DD hh mm ss> 00 23` sets its clock and keeps the socket alive;
//! `FF 04 <PI30 command> <crc:2> 0D` is passed to the inverter as is and the
//! inverter's raw answer comes back the same way. The protocol notes come from
//! smartess-poller (MIT) by Bohdan Krokhmaliuk.
//!
//! Readings go into the same pipeline as a board's packets, under the same
//! metric names (device "inverter"); QPIRI / QFLAG / QMOD are kept here for
//! the inverter page.

use crate::{config::EybondCfg, now, AppState};
use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream, UdpSocket},
    sync::{mpsc, oneshot},
    time::{timeout, Instant},
};

const UDP_PORT: u16 = 58899;
/// How often the redirect is repeated (the stick forgets it after a while).
const REDIRECT_EVERY: Duration = Duration::from_secs(20);
/// One request → its answer, including the inverter's own serial round trip.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(8);
const KEEPALIVE_EVERY: i64 = 30;
const RATED_EVERY: i64 = 300;
const WARN_EVERY: i64 = 30;
/// QMOD costs ≈0.4 s on the stick, QPIGS ≈0.86 s: the mode is asked less often.
const MODE_EVERY: i64 = 5;

type Cmd = (String, oneshot::Sender<Result<String, String>>);

/// What the stick last told us, plus the way to send it a command.
#[derive(Default)]
pub struct Live {
    snap: Mutex<Snapshot>,
    cmd: Mutex<Option<mpsc::Sender<Cmd>>>,
    /// Bumped by every new connection; an older session sees it and leaves.
    generation: AtomicU64,
}

#[derive(Default, Clone, Debug)]
pub struct Snapshot {
    pub qpiri: Option<String>,
    pub qflag: Option<String>,
    pub mode: Option<String>,
    pub qpiws: Option<String>,
    pub model: Option<String>,
    pub serial: Option<String>,
    /// The stick's address and since when it is connected (None = not now).
    pub stick: Option<String>,
    pub since: Option<i64>,
    /// Last good QPIGS.
    pub last: Option<i64>,
    /// Last answer to the redirect datagram, or why it failed.
    pub redirect: Option<String>,
    /// Connections since Solarbox started, and why the last one ended.
    pub connects: u32,
    pub dropped: Option<(i64, String)>,
    /// When the last few QPIGS answers came (ms), for the real update rate.
    pub recent: std::collections::VecDeque<i64>,
}

impl Live {
    pub fn snapshot(&self) -> Snapshot {
        self.snap.lock().unwrap().clone()
    }
    fn update(&self, f: impl FnOnce(&mut Snapshot)) {
        f(&mut self.snap.lock().unwrap());
    }
}

fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// GET /api/eybond — the stick's state for the «Платы» page.
pub async fn api(axum::extract::State(st): axum::extract::State<AppState>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let Some(c) = st.config.get().eybond.clone() else {
        return axum::Json(serde_json::json!({ "configured": false })).into_response();
    };
    let s = st.eybond.snapshot();
    // Average gap between the last answers, only while they are fresh.
    let interval = match (s.recent.front(), s.recent.back()) {
        (Some(a), Some(b)) if s.recent.len() > 1 && now_ms() - b < 10_000 => Some((b - a) as f64 / 1000.0 / (s.recent.len() - 1) as f64),
        _ => None,
    };
    axum::Json(serde_json::json!({
        "configured": true,
        "stick": c.stick,
        "port": c.port,
        "poll": c.poll,
        "connected": s.since.is_some(),
        "stick_ip": s.stick,
        "since": s.since,
        "last": s.last,
        "interval": interval,
        "model": s.model,
        "serial": s.serial,
        "redirect": s.redirect,
        "connects": s.connects,
        "dropped": s.dropped.map(|(t, why)| serde_json::json!({ "ts": t, "why": why })),
    }))
    .into_response()
}

/// Is the inverter read through the stick on this site?
pub fn active(st: &AppState) -> bool {
    st.config.get().eybond.is_some()
}

/// Send one PI30 command (e.g. "POP02") through the connected stick and
/// return the inverter's answer ("ACK", "NAK" or data).
pub async fn command(st: &AppState, cmd: &str) -> Result<String, String> {
    let tx = st.eybond.cmd.lock().unwrap().clone().ok_or("стик инвертора сейчас не подключён")?;
    let (otx, orx) = oneshot::channel();
    tx.send((cmd.to_string(), otx)).await.map_err(|_| "стик инвертора отключился".to_string())?;
    match timeout(Duration::from_secs(30), orx).await {
        Ok(Ok(r)) => r,
        _ => Err("стик инвертора не ответил".into()),
    }
}

pub fn spawn(st: AppState) {
    let s = st.clone();
    tokio::spawn(async move { redirect_loop(s).await });
    tokio::spawn(async move { listen_loop(st).await });
}

// ---- redirect -------------------------------------------------------------

async fn redirect_loop(st: AppState) {
    let mut said = String::new();
    loop {
        if let Some(c) = st.config.get().eybond.clone() {
            let r = redirect(&c).await;
            let line = match &r {
                Ok((me, ans)) => format!("stick {} → {me}:{}: {ans}", c.stick, c.port),
                Err(e) => format!("stick {}: {e}", c.stick),
            };
            if line != said {
                eprintln!("[eybond] redirect {line}");
                said = line;
            }
            st.eybond.update(|s| s.redirect = Some(match r { Ok((_, a)) => a, Err(e) => e }));
        }
        tokio::time::sleep(REDIRECT_EVERY).await;
    }
}

/// One `set>server=…;` datagram. Returns (address sent, the stick's answer).
async fn redirect(c: &EybondCfg) -> Result<(String, String), String> {
    let target = format!("{}:{UDP_PORT}", c.stick);
    let sock = UdpSocket::bind("0.0.0.0:0").await.map_err(|e| e.to_string())?;
    sock.set_broadcast(true).map_err(|e| e.to_string())?;
    sock.connect(&target).await.map_err(|e| format!("{target}: {e}"))?;
    let me = match &c.advertise {
        Some(a) => a.clone(),
        None => sock.local_addr().map_err(|e| e.to_string())?.ip().to_string(),
    };
    sock.send(redirect_datagram(&me, c.port).as_bytes()).await.map_err(|e| e.to_string())?;
    let mut buf = [0u8; 256];
    match timeout(Duration::from_secs(2), sock.recv(&mut buf)).await {
        Ok(Ok(n)) => Ok((me, String::from_utf8_lossy(&buf[..n]).trim().to_string())),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Ok((me, "нет ответа".into())),
    }
}

fn redirect_datagram(ip: &str, port: u16) -> String {
    format!("set>server={ip}:{port};")
}

// ---- connection -----------------------------------------------------------

async fn listen_loop(st: AppState) {
    loop {
        let Some(c) = st.config.get().eybond.clone() else {
            tokio::time::sleep(Duration::from_secs(5)).await;
            continue;
        };
        let l = match TcpListener::bind(("0.0.0.0", c.port)).await {
            Ok(l) => l,
            Err(e) => {
                eprintln!("[eybond] can't listen on {}: {e}", c.port);
                tokio::time::sleep(Duration::from_secs(30)).await;
                continue;
            }
        };
        eprintln!("[eybond] listening on {} for the stick", c.port);
        // Re-check the config now and then: off or another port = rebind.
        loop {
            tokio::select! {
                a = l.accept() => match a {
                    Ok((sock, peer)) => {
                        let gen = st.eybond.generation.fetch_add(1, Ordering::SeqCst) + 1;
                        let s = st.clone();
                        tokio::spawn(async move { session(s, sock, peer, gen).await });
                    }
                    Err(e) => eprintln!("[eybond] accept: {e}"),
                },
                _ = tokio::time::sleep(Duration::from_secs(10)) => {
                    if st.config.get().eybond.as_ref().map(|x| x.port) != Some(c.port) {
                        // a running session ends with the next generation or its own error
                        st.eybond.generation.fetch_add(1, Ordering::SeqCst);
                        break;
                    }
                }
            }
        }
    }
}

struct Conn {
    sock: TcpStream,
    buf: Vec<u8>,
    id: u8,
}

impl Conn {
    /// Next complete frame: (id, payload).
    async fn frame(&mut self, deadline: Instant) -> Result<(u8, Vec<u8>), String> {
        loop {
            if let Some(f) = take_frame(&mut self.buf) {
                return Ok(f);
            }
            let mut b = [0u8; 2048];
            let n = tokio::time::timeout_at(deadline, self.sock.read(&mut b))
                .await
                .map_err(|_| "нет ответа".to_string())?
                .map_err(|e| e.to_string())?;
            if n == 0 {
                return Err("стик закрыл соединение".into());
            }
            self.buf.extend_from_slice(&b[..n]);
        }
    }

    /// Send a payload, wait for the frame that carries our id back.
    async fn request(&mut self, payload: &[u8]) -> Result<Vec<u8>, String> {
        self.id = self.id.wrapping_add(1);
        let id = self.id;
        self.sock.write_all(&frame(id, payload)).await.map_err(|e| e.to_string())?;
        let deadline = Instant::now() + ANSWER_TIMEOUT;
        loop {
            let (rid, p) = self.frame(deadline).await?;
            if rid == id && p.get(..2) == payload.get(..2) {
                return Ok(p);
            }
            // the stick's own periodic uploads and stale answers are skipped
        }
    }

    /// A PI30 command → the inverter's answer text (without "(" and CRC).
    async fn pi30(&mut self, cmd: &str) -> Result<String, String> {
        let t = Instant::now();
        let r = self.request(&pi30_payload(cmd)).await;
        if trace() {
            eprintln!("[eybond] {cmd}: {} ms", t.elapsed().as_millis());
        }
        pi30_text(&r?)
    }
}

/// `SOLARBOX_EYBOND_TRACE=1`: log how long every command takes.
fn trace() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var("SOLARBOX_EYBOND_TRACE").is_ok_and(|v| v == "1"))
}

async fn session(st: AppState, sock: TcpStream, peer: SocketAddr, gen: u64) {
    let _ = sock.set_nodelay(true);
    eprintln!("[eybond] stick connected from {peer}");
    let (tx, mut rx) = mpsc::channel::<Cmd>(4);
    *st.eybond.cmd.lock().unwrap() = Some(tx);
    st.eybond.update(|s| {
        s.stick = Some(peer.ip().to_string());
        s.since = Some(now());
        s.connects += 1;
        s.recent.clear();
    });
    let mut c = Conn { sock, buf: Vec::new(), id: 0x50 };
    let why = run(&st, &mut c, &mut rx, gen).await;
    eprintln!("[eybond] stick {peer} gone: {why}");
    if st.eybond.generation.load(Ordering::SeqCst) == gen {
        *st.eybond.cmd.lock().unwrap() = None;
        st.eybond.update(|s| {
            s.since = None;
            s.dropped = Some((now(), why.clone()));
        });
    }
}

async fn run(st: &AppState, c: &mut Conn, rx: &mut mpsc::Receiver<Cmd>, gen: u64) -> String {
    let _ = c.request(&timesync(now())).await;
    for cmd in ["QMN", "QID"] {
        if let Ok(t) = c.pi30(cmd).await {
            st.eybond.update(|s| if cmd == "QMN" { s.model = Some(t) } else { s.serial = Some(t) });
        }
    }
    if let Err(e) = rated(st, c).await {
        return e;
    }
    let mut keepalive = now();
    let mut last_rated = now();
    let mut last_warn = 0;
    let mut last_mode = 0;
    loop {
        let started = Instant::now();
        if st.eybond.generation.load(Ordering::SeqCst) != gen {
            return "пришло новое соединение".into();
        }
        let poll = st.config.get().eybond.as_ref().map_or(1.0, |x| x.poll.clamp(0.5, 300.0));
        let warn = now() - last_warn >= WARN_EVERY;
        if warn {
            last_warn = now();
        }
        let mode = now() - last_mode >= MODE_EVERY;
        if mode {
            last_mode = now();
        }
        if let Err(e) = poll_once(st, c, mode, warn).await {
            return e;
        }
        if now() - last_rated >= RATED_EVERY {
            if let Err(e) = rated(st, c).await {
                return e;
            }
            last_rated = now();
        }
        if now() - keepalive >= KEEPALIVE_EVERY {
            if let Err(e) = c.request(&timesync(now())).await {
                return e;
            }
            keepalive = now();
        }
        // Commands are answered as they come; otherwise wait for the next
        // poll, counted from the start of this one.
        let until = started + Duration::from_secs_f64(poll);
        loop {
            tokio::select! {
                m = rx.recv() => {
                    let Some((cmd, back)) = m else { return "канал команд закрыт".into() };
                    let r = c.pi30(&cmd).await;
                    eprintln!("[eybond] command {cmd} → {}", match &r { Ok(t) => t.as_str(), Err(e) => e.as_str() });
                    let failed = r.as_ref().err().cloned();
                    let acked = r.as_deref() == Ok("ACK");
                    let _ = back.send(r);
                    if let Some(e) = failed {
                        return e;
                    }
                    if acked {
                        // the page waits for the new value to show up
                        if let Err(e) = rated(st, c).await {
                            return e;
                        }
                        last_rated = now();
                    }
                }
                _ = tokio::time::sleep_until(until) => break,
            }
        }
    }
}

/// QPIGS (readings) every poll; QMOD (mode) and QPIWS (warnings) when asked.
async fn poll_once(st: &AppState, c: &mut Conn, mode: bool, warn: bool) -> Result<(), String> {
    let g = c.pi30("QPIGS").await?;
    let ts = now();
    match qpigs_metrics(&g) {
        Some(m) => {
            st.eybond.update(|s| {
                s.last = Some(ts);
                s.recent.push_back(now_ms());
                while s.recent.len() > 30 {
                    s.recent.pop_front();
                }
            });
            let mut db = st.db.lock().unwrap();
            if let Err(e) = crate::store(st, &mut db, "inverter", ts, &m) {
                eprintln!("[eybond] store: {e}");
            }
        }
        None => eprintln!("[eybond] odd QPIGS answer: {g}"),
    }
    if mode {
        let m = c.pi30("QMOD").await?;
        st.eybond.update(|s| s.mode = Some(m));
    }
    if warn {
        let w = c.pi30("QPIWS").await?;
        st.eybond.update(|s| s.qpiws = Some(w));
    }
    Ok(())
}

/// Settings and flags: kept with the leading "(" like the board reports them.
async fn rated(st: &AppState, c: &mut Conn) -> Result<(), String> {
    let q = c.pi30("QPIRI").await?;
    let f = c.pi30("QFLAG").await?;
    st.eybond.update(|s| {
        s.qpiri = Some(format!("({q}"));
        s.qflag = Some(format!("({f}"));
    });
    Ok(())
}

// ---- wire format ----------------------------------------------------------

fn frame(id: u8, payload: &[u8]) -> Vec<u8> {
    let mut v = vec![0x5E, id, 0x00, 0x01];
    v.extend_from_slice(&(payload.len() as u16).to_be_bytes());
    v.extend_from_slice(payload);
    v
}

/// Cut one frame off the front of `buf` (resyncing to a start byte).
fn take_frame(buf: &mut Vec<u8>) -> Option<(u8, Vec<u8>)> {
    let start = buf.iter().position(|b| *b == 0x5E || *b == 0x3D);
    match start {
        Some(i) => {
            buf.drain(..i);
        }
        None => {
            buf.clear();
            return None;
        }
    }
    if buf.len() < 6 {
        return None;
    }
    let len = u16::from_be_bytes([buf[4], buf[5]]) as usize;
    if buf.len() < 6 + len {
        return None;
    }
    let f: Vec<u8> = buf.drain(..6 + len).collect();
    Some((f[1], f[6..].to_vec()))
}

/// Keepalive that also sets the stick's clock (UTC).
fn timesync(ts: i64) -> Vec<u8> {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    let (y, m, d) = civil(days);
    vec![0xFF, 0x01, (y % 100) as u8, m as u8, d as u8, (secs / 3600) as u8, (secs / 60 % 60) as u8, (secs % 60) as u8, 0x00, 0x23]
}

/// Days since 1970-01-01 → (year, month, day).
fn civil(days: i64) -> (i64, i64, i64) {
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + i64::from(m <= 2), m, d)
}

/// Voltronic CRC-16 (XMODEM), with bytes that would read as "(", CR or LF bumped by one.
fn crc(data: &[u8]) -> [u8; 2] {
    let mut c: u16 = 0;
    for b in data {
        c ^= (*b as u16) << 8;
        for _ in 0..8 {
            c = if c & 0x8000 != 0 { (c << 1) ^ 0x1021 } else { c << 1 };
        }
    }
    let mut o = c.to_be_bytes();
    for x in o.iter_mut() {
        if matches!(*x, 0x28 | 0x0D | 0x0A) {
            *x += 1;
        }
    }
    o
}

fn pi30_payload(cmd: &str) -> Vec<u8> {
    let mut v = vec![0xFF, 0x04];
    v.extend_from_slice(cmd.as_bytes());
    v.extend_from_slice(&crc(cmd.as_bytes()));
    v.push(0x0D);
    v
}

/// `FF 04 ( <text> <crc:2> 0D` → text, CRC checked.
fn pi30_text(p: &[u8]) -> Result<String, String> {
    if p.get(..2) != Some(&[0xFF, 0x04]) {
        return Err("не PI30-ответ".into());
    }
    let mut b = &p[2..];
    if b.last() == Some(&0x0D) {
        b = &b[..b.len() - 1];
    }
    if b.len() < 3 || b[0] != b'(' {
        return Err(format!("пустой или странный ответ инвертора ({} байт)", b.len()));
    }
    let (body, sum) = b.split_at(b.len() - 2);
    if crc(body) != [sum[0], sum[1]] {
        return Err("ответ инвертора с неверной контрольной суммой".into());
    }
    Ok(String::from_utf8_lossy(&body[1..]).trim().to_string())
}

/// QPIGS answer → the metric names the inverter board pushes.
fn qpigs_metrics(t: &str) -> Option<HashMap<String, f64>> {
    let f: Vec<&str> = t.split_whitespace().collect();
    if f.len() < 20 || !f[16].bytes().all(|b| b == b'0' || b == b'1') {
        return None;
    }
    let mut m = HashMap::new();
    for (k, i) in [
        ("grid_v", 0),
        ("grid_hz", 1),
        ("out_v", 2),
        ("ac_out_w", 5),
        ("load_pct", 6),
        ("batt_v", 8),
        ("batt_chg_a", 9),
        ("temp", 11),
        ("pv_v", 13),
        ("batt_dis_a", 15),
        ("pv_w", 19),
    ] {
        if let Ok(v) = f[i].parse::<f64>() {
            m.insert(k.to_string(), v);
        }
    }
    Some(m)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(s: &str) -> Vec<u8> {
        s.split_whitespace().map(|h| u8::from_str_radix(h, 16).unwrap()).collect()
    }

    #[test]
    fn commands_match_captured_bytes() {
        // captured from a real stick ↔ cloud session (smartess-poller docs)
        for (cmd, bytes) in [
            ("QPIGS", "ff 04 51 50 49 47 53 b7 a9 0d"),
            ("QMOD", "ff 04 51 4d 4f 44 49 c1 0d"),
            ("QPIWS", "ff 04 51 50 49 57 53 b4 da 0d"),
            ("QPIRI", "ff 04 51 50 49 52 49 f8 54 0d"),
            ("QID", "ff 04 51 49 44 d6 ea 0d"),
            ("QMN", "ff 04 51 4d 4e bb 64 0d"),
            ("QFLAG", "ff 04 51 46 4c 41 47 98 74 0d"),
            ("QET", "ff 04 51 45 54 81 b6 0d"),
        ] {
            assert_eq!(pi30_payload(cmd), hex(bytes), "{cmd}");
        }
    }

    #[test]
    fn frames_round_trip_and_resync() {
        let p = pi30_payload("QPIGS");
        let mut buf = vec![0x00, 0x13];
        buf.extend(frame(0x54, &p));
        buf.extend(&frame(0x55, &p)[..4]);
        assert_eq!(take_frame(&mut buf), Some((0x54, p.clone())));
        assert_eq!(take_frame(&mut buf), None);
        buf.extend(&frame(0x55, &p)[4..]);
        assert_eq!(take_frame(&mut buf), Some((0x55, p)));
        assert!(buf.is_empty());
    }

    #[test]
    fn answer_text_and_metrics() {
        let text = "239.5 49.9 239.5 49.9 0382 0189 006 409 54.20 000 100 0029 00.0 116.7 00.00 00000 00010110 00 00 00000 111";
        let mut body = b"(".to_vec();
        body.extend_from_slice(text.as_bytes());
        let mut p = vec![0xFF, 0x04];
        p.extend_from_slice(&body);
        p.extend_from_slice(&crc(&body));
        p.push(0x0D);
        assert_eq!(pi30_text(&p).unwrap(), text);
        let m = qpigs_metrics(text).unwrap();
        assert_eq!(m["grid_v"], 239.5);
        assert_eq!(m["ac_out_w"], 189.0);
        assert_eq!(m["batt_v"], 54.2);
        assert_eq!(m["pv_v"], 116.7);
        assert_eq!(m["pv_w"], 0.0);
        assert_eq!(m["temp"], 29.0);
        // a damaged answer is refused
        let n = p.len();
        p[n - 3] ^= 1;
        assert!(pi30_text(&p).is_err());
        assert!(qpigs_metrics("NAK").is_none());
    }

    #[test]
    fn live_stick_answer() {
        // a real stick: six zero bytes first, then the answer frame
        let mut buf = hex("00 00 00 00 00 00 5e 82 00 01 00 07 ff 04 28 42 e7 c9 0d");
        let (id, p) = take_frame(&mut buf).unwrap();
        assert_eq!(id, 0x82);
        assert_eq!(pi30_text(&p).unwrap(), "B");
    }

    #[test]
    fn timesync_is_utc_calendar() {
        // 2026-07-29 18:26:40 UTC, as in the captured frame
        assert_eq!(timesync(1_785_349_600), hex("ff 01 1a 07 1d 12 1a 28 00 23"));
        assert_eq!(redirect_datagram("192.168.0.5", 502), "set>server=192.168.0.5:502;");
    }
}
