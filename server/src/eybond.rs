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
use axum::{
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde_json::json;
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, SocketAddr},
    sync::{
        atomic::{AtomicU32, Ordering},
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
/// Not a PI30 command: «re-read settings and mode now».
pub const REREAD: &str = "!reread";
/// How often the redirect is repeated (the stick forgets it after a while).
const REDIRECT_EVERY: Duration = Duration::from_secs(20);
/// One request → its answer, including the inverter's own serial round trip.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(8);
/// QPIGS answers in ≈0.86 s, QMOD/QPIWS faster.
const QUICK_TIMEOUT: Duration = Duration::from_millis(2500);
const KEEPALIVE_EVERY: i64 = 30;
/// Every second only QPIGS (sun, house load…): in daylight the inverter skips
/// commands, so its answers go to the readings. Settings are re-read rarely,
/// on the «Перечитать» button and once after a change.
const RATED_EVERY: i64 = 1800;
const WARN_EVERY: i64 = 600;
/// QMOD costs ≈0.4 s on the stick, QPIGS ≈0.86 s: the mode is asked less often.
const MODE_EVERY: i64 = 60;

type Cmd = (String, oneshot::Sender<Result<String, String>>);

/// What the stick last told us, plus the way to send it a command.
#[derive(Default)]
pub struct Live {
    snap: Mutex<Snapshot>,
    cmd: Mutex<Option<mpsc::Sender<Cmd>>>,
    /// Bumped by every new connection; an older session sees it and leaves.
    generation: AtomicU32,
    /// Sticks that connected but aren't ours (found by a search): ip → (serial, when).
    seen: Mutex<HashMap<String, (Option<String>, i64)>>,
    /// Link quality of the current minute (stored once a minute as device "eybond").
    link: Mutex<Link>,
}

// ---- link log ---------------------------------------------------------------

/// What one poll of the inverter gave.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Ev {
    Ok,
    Nak,
    Silent,
    Bad,
}

/// A failed poll's reason → kind: the inverter said NAK, said nothing
/// (the stick's empty answer or our timeout), or said something unusable.
fn kind(e: &str) -> Ev {
    if e.contains("NAK") {
        Ev::Nak
    } else if e.contains("нет ответа") || e.contains("пустой") {
        Ev::Silent
    } else {
        Ev::Bad
    }
}

/// Counters of one minute. `gap_ms`: the longest time without a reading seen
/// by the end of that minute (a long outage shows as a growing gap).
#[derive(Default, Clone, Debug, PartialEq)]
pub struct LinkMinute {
    pub ok: u32,
    pub nak: u32,
    pub silent: u32,
    pub bad: u32,
    pub connects: u32,
    pub gap_ms: i64,
}

#[derive(Default)]
pub struct Link {
    cur: LinkMinute,
    minute: i64,
    last_ok_ms: Option<i64>,
}

impl Link {
    fn note(&mut self, at_ms: i64, ev: Ev) {
        match ev {
            Ev::Ok => {
                if let Some(l) = self.last_ok_ms {
                    self.cur.gap_ms = self.cur.gap_ms.max(at_ms - l);
                }
                self.last_ok_ms = Some(at_ms);
                self.cur.ok += 1;
            }
            Ev::Nak => self.cur.nak += 1,
            Ev::Silent => self.cur.silent += 1,
            Ev::Bad => self.cur.bad += 1,
        }
    }
    /// Close the minute that has ended by `at_ms`: (its start, unix s; counters).
    fn roll(&mut self, at_ms: i64) -> Option<(i64, LinkMinute)> {
        let m = at_ms.div_euclid(60_000);
        if self.minute == 0 {
            self.minute = m;
            return None;
        }
        if m <= self.minute {
            return None;
        }
        let end = (self.minute + 1) * 60_000;
        let mut done = std::mem::take(&mut self.cur);
        if let Some(l) = self.last_ok_ms {
            done.gap_ms = done.gap_ms.max(end - l);
        }
        let start = self.minute * 60;
        self.minute = m;
        Some((start, done))
    }
}

fn note(st: &AppState, ev: Ev) {
    st.eybond.link.lock().unwrap().note(now_ms(), ev);
}

/// Once a minute: the last minute's link counters into the database.
async fn link_loop(st: AppState) {
    loop {
        let ms = now_ms();
        tokio::time::sleep(Duration::from_millis((60_000 - ms.rem_euclid(60_000) + 200) as u64)).await;
        let done = st.eybond.link.lock().unwrap().roll(now_ms());
        let Some((ts, m)) = done else { continue };
        if st.config.get().eybond.is_none() {
            continue;
        }
        let metrics = HashMap::from([
            ("link_ok".to_string(), m.ok as f64),
            ("link_nak".to_string(), m.nak as f64),
            ("link_silent".to_string(), m.silent as f64),
            ("link_bad".to_string(), m.bad as f64),
            ("link_connects".to_string(), m.connects as f64),
            ("link_gap_s".to_string(), (m.gap_ms as f64 / 1000.0).round()),
        ]);
        let mut db = st.db.lock().unwrap();
        if let Err(e) = crate::store(&st, &mut db, "eybond", ts, &metrics) {
            eprintln!("[eybond] link log: {e}");
        }
    }
}

/// GET /api/eybond/log — link quality by local hour for today and yesterday:
/// readings, NAK, silence, bad answers, reconnects, longest gap.
pub async fn log(axum::extract::State(st): axum::extract::State<AppState>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let tz = st.config.get().timezone;
    let from = now() - 2 * 86_400;
    let rows: Vec<(i64, String, f64)> = {
        let db = st.db.lock().unwrap();
        let q = db.prepare_cached(
            "SELECT p.ts, m.metric, p.v FROM points p JOIN metrics m ON m.id = p.mid
             WHERE m.device = 'eybond' AND p.ts >= ?1 ORDER BY p.ts",
        );
        match q.and_then(|mut q| q.query_map([from], |r| Ok((r.get(0)?, r.get(1)?, r.get::<_, i64>(2)? as f64 / 1000.0)))?.collect()) {
            Ok(r) => r,
            Err(e) => return (axum::http::StatusCode::INTERNAL_SERVER_ERROR, e.to_string()).into_response(),
        }
    };
    let today = tz.day(now());
    // (day, hour) → sums, longest gap, minutes seen
    let mut hours: std::collections::BTreeMap<(String, i64), HashMap<String, f64>> = Default::default();
    for (ts, metric, v) in rows {
        let h = hours.entry((tz.day(ts), tz.minute_of_day(ts) / 60)).or_default();
        let k = metric.trim_start_matches("link_").to_string();
        let e = h.entry(k.clone()).or_insert(0.0);
        if k == "gap_s" { *e = e.max(v) } else { *e += v }
        if k == "ok" {
            *h.entry("minutes".into()).or_insert(0.0) += 1.0;
        }
    }
    let list: Vec<_> = hours
        .into_iter()
        .rev()
        .map(|((day, hour), m)| {
            let g = |k: &str| m.get(k).copied().unwrap_or(0.0);
            serde_json::json!({ "day": day, "today": day == today, "hour": hour, "minutes": g("minutes"),
                "ok": g("ok"), "nak": g("nak"), "silent": g("silent"), "bad": g("bad"),
                "connects": g("connects"), "gap_s": g("gap_s") })
        })
        .collect();
    axum::Json(serde_json::json!({ "hours": list })).into_response()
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
    /// The stick's own serial (from its keepalive answer).
    pub stick_serial: Option<String>,
    /// When QPIRI/QFLAG were last read.
    pub rated_at: Option<i64>,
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
        "stick_serial": s.stick_serial,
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
    let s = st.clone();
    tokio::spawn(async move { link_loop(s).await });
    tokio::spawn(async move { listen_loop(st).await });
}

// ---- redirect -------------------------------------------------------------

async fn redirect_loop(st: AppState) {
    let mut said = String::new();
    loop {
        if let Some(c) = st.config.get().eybond.clone().filter(|c| c.redirect) {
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
                    Ok((sock, peer)) if !st.config.get().eybond.as_ref().is_some_and(|now| ours(now, peer.ip())) => {
                        // Another stick (a search reached it): note who it is, let it go.
                        let s = st.clone();
                        tokio::spawn(async move { identify(s, sock, peer).await });
                    }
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

    /// Send a payload, wait (up to `wait`) for the frame that carries our id back.
    async fn request_within(&mut self, payload: &[u8], wait: Duration) -> Result<Vec<u8>, String> {
        self.id = self.id.wrapping_add(1);
        let id = self.id;
        self.sock.write_all(&frame(id, payload)).await.map_err(|e| e.to_string())?;
        let deadline = Instant::now() + wait;
        loop {
            let r = self.frame(deadline).await;
            let (rid, p) = match r {
                Ok(f) => f,
                Err(e) => return Err(e),
            };
            if rid == id && p.get(..2) == payload.get(..2) {
                if trace() {
                    eprintln!("[eybond] frame id {rid:02x} ← ours ({} B): {}", p.len(), show(&p));
                }
                return Ok(p);
            }
            if trace() {
                eprintln!("[eybond] frame id {rid:02x} NOT OURS (waiting for {id:02x}, {} B): {}", p.len(), show(&p));
            }
            // the stick's own periodic uploads and stale answers are skipped
        }
    }



    /// A PI30 command → the inverter's answer text (without "(" and CRC).
    async fn pi30(&mut self, cmd: &str) -> Result<String, String> {
        let t = Instant::now();
        // the frequent short answers come in < 1 s; a miss should cost little
        // the frequent short answers come in < 1 s; a miss should cost little
        let wait = if matches!(cmd, "QPIGS" | "QMOD" | "QPIWS") { QUICK_TIMEOUT } else { ANSWER_TIMEOUT };
        let r = self.request_within(&pi30_payload(cmd), wait).await;
        if trace() {
            eprintln!("[eybond] {cmd}: {} ms", t.elapsed().as_millis());
        }
        pi30_text(&r?)
    }
}

/// A payload for the trace log: hex head, then the ASCII it carries.
fn show(p: &[u8]) -> String {
    let hex: String = p.iter().take(6).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
    let txt: String = p.iter().skip(2).take(60).map(|b| if (32..127).contains(b) { *b as char } else { '.' }).collect();
    format!("{hex} | {txt}")
}

/// `SOLARBOX_EYBOND_TRACE=1`: log how long every command takes.
fn trace() -> bool {
    static T: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *T.get_or_init(|| std::env::var("SOLARBOX_EYBOND_TRACE").is_ok_and(|v| v == "1"))
}

async fn session(st: AppState, sock: TcpStream, peer: SocketAddr, gen: u32) {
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
    st.eybond.link.lock().unwrap().cur.connects += 1;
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

async fn run(st: &AppState, c: &mut Conn, rx: &mut mpsc::Receiver<Cmd>, gen: u32) -> String {
    // Diagnostic: SOLARBOX_EYBOND_STRICT=<s> — one QPIGS at a time, wait for the
    // stick's own answer (data, NAK or its empty frame) up to 10 s, never reconnect.
    if let Some(secs) = std::env::var("SOLARBOX_EYBOND_STRICT").ok().and_then(|v| v.parse::<u64>().ok()) {
        let until = Instant::now() + Duration::from_secs(secs);
        let mut ka = Instant::now();
        while Instant::now() < until {
            if ka.elapsed() > Duration::from_secs(25) {
                let t = Instant::now();
                let r = c.request_within(&timesync(now()), Duration::from_secs(10)).await;
                eprintln!("[eybond] strict FF01 {} ms {}", t.elapsed().as_millis(), if r.is_ok() { "ok" } else { "MISS" });
                ka = Instant::now();
            }
            let t = Instant::now();
            let r = c.request_within(&pi30_payload("QPIGS"), Duration::from_secs(10)).await;
            let what = match &r {
                Ok(p) if p.len() > 100 => "data".to_string(),
                Ok(p) if p.len() <= 2 => "EMPTY".to_string(),
                Ok(p) => format!("short {}: {}", p.len(), show(p)),
                Err(e) => format!("ERR {e}"),
            };
            eprintln!("[eybond] strict QPIGS {} ms {what}", t.elapsed().as_millis());
            if matches!(&r, Err(e) if e == "стик закрыл соединение") {
                return "strict: closed".into();
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
        return "strict done".into();
    }
    // Diagnostic: SOLARBOX_EYBOND_LISTEN=<s> — say nothing, log what the stick sends by itself.
    if let Some(secs) = std::env::var("SOLARBOX_EYBOND_LISTEN").ok().and_then(|v| v.parse::<u64>().ok()) {
        let until = Instant::now() + Duration::from_secs(secs);
        eprintln!("[eybond] listening silently for {secs} s");
        loop {
            match c.frame(until).await {
                Ok((id, p)) => eprintln!("[eybond] unsolicited id {id:02x} ({} B): {}", p.len(), show(&p)),
                Err(e) => return format!("listen ended: {e}"),
            }
        }
    }
    // A reconnect must cost as little as possible (this stick needs many):
    // what is already known is not asked again, the readings come first.
    let known = st.eybond.snapshot();
    if known.stick_serial.is_none() {
        if let Ok(p) = c.request_within(&timesync(now()), QUICK_TIMEOUT).await {
            if let Some(s) = stick_serial(&p) {
                st.eybond.update(|x| x.stick_serial = Some(s));
            }
        }
    }
    for cmd in ["QMN", "QID"] {
        let have = if cmd == "QMN" { known.model.is_some() } else { known.serial.is_some() };
        if have {
            continue;
        }
        if let Ok(t) = c.pi30(cmd).await {
            st.eybond.update(|s| if cmd == "QMN" { s.model = Some(t) } else { s.serial = Some(t) });
        }
    }
    // The stick leaves some answers out (it serves its own cloud polling too):
    // settings that don't come now are asked again soon, the session stays.
    let mut keepalive = now();
    let rated_retry = |e: String| -> i64 {
        eprintln!("[eybond] settings not read yet: {e}");
        now() - RATED_EVERY + 30
    };
    let first = match known.rated_at {
        Some(t) if now() - t < RATED_EVERY && known.qpiri.is_some() => t,
        _ => match rated(st, c).await { Ok(()) => now(), Err(e) => rated_retry(e) },
    };
    let mut last_rated = first;
    let mut last_warn = 0;
    let mut last_mode = 0;
    let mut silent = 0u32;
    // diagnostics: SOLARBOX_EYBOND_DROP=n ends the session after n misses
    let drop_after = std::env::var("SOLARBOX_EYBOND_DROP").ok().and_then(|v| v.parse().ok()).unwrap_or(3u32).max(1);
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
        // A shared line: the stick polls the inverter for its cloud too, so a
        // NAK, a bad checksum or a missed answer happens: that poll is skipped.
        // Three in a row end the session; the stick reconnects with the next
        // redirect (it ignores an earlier one: it hasn't noticed the close yet).
        match poll_once(st, c, mode, warn).await {
            Ok(()) => silent = 0,
            Err(e) if e == "стик закрыл соединение" => return e,
            Err(e) => {
                note(st, kind(&e));
                silent += 1;
                if silent >= drop_after {
                    return format!("{e} ({silent} раза подряд)");
                }
                eprintln!("[eybond] skipped a poll: {e}");
            }
        }
        if now() - last_rated >= RATED_EVERY {
            last_rated = match rated(st, c).await { Ok(()) => now(), Err(e) => rated_retry(e) };
        }
        if now() - keepalive >= KEEPALIVE_EVERY {
            match c.request_within(&timesync(now()), QUICK_TIMEOUT).await {
                Err(e) if e == "стик закрыл соединение" => return e,
                Err(e) => eprintln!("[eybond] keepalive unanswered: {e}"),
                Ok(_) => {}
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
                    if cmd == REREAD {
                        // settings and mode on request (the «Перечитать» button)
                        let r = rated(st, c).await.map(|_| "ok".to_string());
                        if r.is_ok() {
                            last_rated = now();
                            if let Ok(m) = c.pi30("QMOD").await {
                                if m != "NAK" {
                                    st.eybond.update(|s| s.mode = Some(m));
                                }
                            }
                        }
                        let _ = back.send(r);
                        continue;
                    }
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
                        last_rated = match rated(st, c).await { Ok(()) => now(), Err(e) => rated_retry(e) };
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
    // the battery's rated voltage (QPIRI field 7) bounds what is believable
    let nominal = st.eybond.snapshot().qpiri.as_deref().and_then(|q| q.trim_start_matches('(').split_whitespace().nth(7)?.parse::<f64>().ok());
    match qpigs_metrics(&g).filter(|m| plausible(m, nominal)) {
        Some(m) => {
            note(st, Ev::Ok);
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
        None => return Err(format!("QPIGS не прошёл проверку: «{}»", g.chars().take(40).collect::<String>())),
    }
    if mode {
        let m = c.pi30("QMOD").await?;
        if m == "NAK" {
            return Err("инвертор ответил на QMOD «NAK»".into());
        }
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
        s.rated_at = Some(now());
    });
    Ok(())
}

// ---- search ---------------------------------------------------------------

/// Is this the stick we were set up for? A broadcast "stick" takes any.
fn ours(c: &EybondCfg, ip: IpAddr) -> bool {
    match c.stick.parse::<Ipv4Addr>() {
        Ok(a) if a.octets()[3] != 255 => ip.to_canonical() == IpAddr::V4(a),
        _ => true,
    }
}

/// `FF 01 <serial ASCII>` — the stick's keepalive answer.
fn stick_serial(p: &[u8]) -> Option<String> {
    let s: String = p.get(2..)?.iter().map(|b| *b as char).filter(|c| c.is_ascii_alphanumeric()).collect();
    (p.get(..2) == Some(&[0xFF, 0x01]) && !s.is_empty()).then_some(s)
}

/// A stick that isn't ours connected: ask its serial, then hang up — with
/// nobody to talk to it goes back to its cloud.
async fn identify(st: AppState, sock: TcpStream, peer: SocketAddr) {
    let mut c = Conn { sock, buf: Vec::new(), id: 0x30 };
    let serial = timeout(Duration::from_secs(4), c.request_within(&timesync(now()), QUICK_TIMEOUT)).await.ok().and_then(|r| r.ok()).and_then(|p| stick_serial(&p));
    eprintln!("[eybond] another stick {} ({}) — not ours, let go", peer.ip(), serial.as_deref().unwrap_or("?"));
    st.eybond.seen.lock().unwrap().insert(peer.ip().to_canonical().to_string(), (serial, now()));
}

/// Directly attached private IPv4 subnets from `/proc/net/route`: (network, prefix).
fn subnets(table: &str) -> Vec<(Ipv4Addr, u32)> {
    let mut out: Vec<(Ipv4Addr, u32)> = Vec::new();
    for l in table.lines().skip(1) {
        let f: Vec<&str> = l.split_whitespace().collect();
        if f.len() < 8 || f[2] != "00000000" || f[1] == "00000000" {
            continue;
        }
        let (Ok(d), Ok(m)) = (u32::from_str_radix(f[1], 16), u32::from_str_radix(f[7], 16)) else { continue };
        let net = Ipv4Addr::from(d.to_le_bytes());
        let prefix = u32::from_le_bytes(m.to_le_bytes()).swap_bytes().count_ones();
        if net.is_private() && (22..=30).contains(&prefix) && !out.contains(&(net, prefix)) {
            out.push((net, prefix));
        }
    }
    out
}

/// Every host and the broadcast address of a subnet.
fn hosts(net: Ipv4Addr, prefix: u32) -> Vec<Ipv4Addr> {
    let base = u32::from(net);
    let size = 1u32 << (32 - prefix);
    (1..size).map(|i| Ipv4Addr::from(base + i)).collect()
}

#[derive(serde::Deserialize, Default)]
pub struct SearchBody {
    /// Ask only this address (the stick is in another network).
    #[serde(default)]
    ip: Option<String>,
}

/// POST /api/eybond/search — who answers `set>server`. The datagram names
/// us, so the stick we already use notices nothing; another stick connects
/// for a moment, tells its serial and is let go.
pub async fn search(State(st): State<AppState>, axum::Json(b): axum::Json<SearchBody>) -> Response {
    let targets: Vec<Ipv4Addr> = match b.ip.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        Some(ip) => match ip.parse() {
            Ok(a) => vec![a],
            Err(_) => return (StatusCode::BAD_REQUEST, axum::Json(json!({ "ok": false, "error": "нужен IPv4-адрес, например 192.168.0.100" }))).into_response(),
        },
        None => std::fs::read_to_string("/proc/net/route").map(|t| subnets(&t)).unwrap_or_default().into_iter().flat_map(|(n, p)| hosts(n, p)).collect(),
    };
    if targets.is_empty() {
        return axum::Json(json!({ "ok": true, "found": [], "asked": 0, "note": "не вижу своей локальной сети — введите адрес стика вручную" })).into_response();
    }
    let cfg = st.config.get().eybond.clone();
    // Without a stick set up nobody listens: a temporary listener for the search.
    let (port, temp) = match &cfg {
        Some(c) => (c.port, None),
        None => match TcpListener::bind("0.0.0.0:0").await {
            Ok(l) => (l.local_addr().map(|a| a.port()).unwrap_or(0), Some(l)),
            Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
        },
    };
    let started = now();
    let until = Instant::now() + Duration::from_secs(7);
    if let Some(l) = temp {
        let s = st.clone();
        tokio::spawn(async move {
            while let Ok(Ok((sock, peer))) = tokio::time::timeout_at(until, l.accept()).await {
                let s2 = s.clone();
                tokio::spawn(async move { identify(s2, sock, peer).await });
            }
        });
    }
    let sock = match UdpSocket::bind("0.0.0.0:0").await {
        Ok(s) => s,
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
    };
    let _ = sock.set_broadcast(true);
    let mut me_for: HashMap<u32, String> = HashMap::new();
    for t in &targets {
        // our address as the stick's network sees it (by route to it)
        let key = u32::from(*t) & 0xFFFF_FF00;
        let me = match me_for.get(&key) {
            Some(m) => m.clone(),
            None => {
                let m = match &cfg.as_ref().and_then(|c| c.advertise.clone()) {
                    Some(a) => a.clone(),
                    None => {
                        let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok();
                        probe.and_then(|p| p.connect((*t, UDP_PORT)).ok().and(p.local_addr().ok())).map(|a| a.ip().to_string()).unwrap_or_default()
                    }
                };
                me_for.insert(key, m.clone());
                m
            }
        };
        if me.is_empty() {
            continue;
        }
        let _ = sock.send_to(redirect_datagram(&me, port).as_bytes(), (*t, UDP_PORT)).await;
    }
    let mut replies: Vec<(String, String)> = Vec::new();
    let answers_until = Instant::now() + Duration::from_secs(3);
    let mut buf = [0u8; 256];
    while let Ok(Ok((n, from))) = tokio::time::timeout_at(answers_until, sock.recv_from(&mut buf)).await {
        let text = String::from_utf8_lossy(&buf[..n]).trim().to_string();
        let ip = from.ip().to_canonical().to_string();
        if text.starts_with("rsp>server") && !replies.iter().any(|r| r.0 == ip) {
            replies.push((ip, text));
        }
    }
    // a found stick needs a moment to connect and tell its serial
    if !replies.is_empty() {
        tokio::time::sleep_until(until).await;
    }
    let snap = st.eybond.snapshot();
    let seen = st.eybond.seen.lock().unwrap().clone();
    let current = cfg.as_ref().map(|c| c.stick.clone());
    let found: Vec<_> = replies
        .iter()
        .map(|(ip, reply)| {
            let mine = current.as_deref() == Some(ip.as_str());
            let serial = if mine { snap.stick_serial.clone() } else { seen.get(ip).filter(|s| s.1 >= started).and_then(|s| s.0.clone()) };
            json!({ "ip": ip, "reply": reply, "serial": serial, "current": mine })
        })
        .collect();
    eprintln!("[eybond] search: asked {} address(es), {} stick(s) answered", targets.len(), found.len());
    axum::Json(json!({ "ok": true, "found": found, "asked": targets.len() })).into_response()
}

#[derive(serde::Deserialize)]
pub struct UseBody {
    stick: String,
}

/// POST /api/eybond/use {stick} — read the inverter through this stick.
pub async fn use_stick(State(st): State<AppState>, axum::Json(b): axum::Json<UseBody>) -> Response {
    let ip = b.stick.trim().to_string();
    if ip.parse::<Ipv4Addr>().is_err() {
        return (StatusCode::BAD_REQUEST, axum::Json(json!({ "ok": false, "error": "нужен IPv4-адрес стика" }))).into_response();
    }
    let r = st.config.update(|c| {
        let mut e = c.eybond.clone().unwrap_or_else(|| EybondCfg::new(&ip));
        e.stick = ip.clone();
        c.eybond = Some(e);
    });
    match r {
        Ok(()) => {
            eprintln!("[eybond] stick set to {ip}");
            axum::Json(json!({ "ok": true })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, axum::Json(json!({ "ok": false, "error": e }))).into_response(),
    }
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

/// A garbled frame can pass the checksum by chance (dess-monitor-local #22):
/// values a 24/48 V off-grid inverter can't have are thrown away.
fn plausible(m: &HashMap<String, f64>, nominal_batt: Option<f64>) -> bool {
    let within = |k: &str, lo: f64, hi: f64| m.get(k).is_none_or(|v| (lo..=hi).contains(v));
    let (blo, bhi) = nominal_batt.filter(|n| *n > 0.0).map_or((5.0, 70.0), |n| (n * 0.6, n * 1.4));
    within("batt_v", blo, bhi)
        && within("grid_v", 0.0, 300.0)
        && within("out_v", 0.0, 300.0)
        && within("grid_hz", 0.0, 70.0)
        && within("ac_out_w", 0.0, 20_000.0)
        && within("load_pct", 0.0, 250.0)
        && within("pv_v", 0.0, 600.0)
        && within("pv_w", 0.0, 20_000.0)
        && within("batt_chg_a", 0.0, 400.0)
        && within("batt_dis_a", 0.0, 400.0)
        && within("temp", -40.0, 120.0)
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
        ("out_hz", 3),
        ("ac_out_va", 4),
        ("ac_out_w", 5),
        ("load_pct", 6),
        ("batt_v", 8),
        ("batt_chg_a", 9),
        ("temp", 11),
        ("pv_a", 12),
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

    #[test]
    fn link_minutes_and_gaps() {
        let mut l = Link::default();
        let m0 = 1_000 * 60_000; // a minute boundary in ms
        assert_eq!(l.roll(m0 + 100), None, "first call only starts the clock");
        l.note(m0 + 1_000, Ev::Ok);
        l.note(m0 + 2_000, Ev::Ok);
        l.note(m0 + 3_000, Ev::Nak);
        l.note(m0 + 11_000, Ev::Silent);
        l.note(m0 + 12_000, Ev::Ok); // 10 s without a reading
        l.note(m0 + 13_000, Ev::Bad);
        assert_eq!(l.roll(m0 + 59_000), None, "the minute isn't over");
        let (ts, m) = l.roll(m0 + 60_100).unwrap();
        assert_eq!(ts, m0 / 1000);
        assert_eq!((m.ok, m.nak, m.silent, m.bad), (3, 1, 1, 1));
        assert_eq!(m.gap_ms, 48_000, "the open gap to the minute's end counts");
        // a silent minute: nothing came, the gap keeps growing
        let (_, m) = l.roll(m0 + 120_100).unwrap();
        assert_eq!((m.ok, m.gap_ms), (0, 108_000));
        assert_eq!(kind("QPIGS не прошёл проверку: «NAK»"), Ev::Nak);
        assert_eq!(kind("нет ответа"), Ev::Silent);
        assert_eq!(kind("пустой или странный ответ инвертора (0 байт)"), Ev::Silent);
        assert_eq!(kind("ответ инвертора с неверной контрольной суммой"), Ev::Bad);
    }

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
    fn implausible_readings_are_dropped() {
        let text = "239.5 49.9 239.5 49.9 0382 0189 006 409 26.40 000 100 0029 00.0 116.7 00.00 00000 00010110 00 00 00000 111";
        let m = qpigs_metrics(text).unwrap();
        assert!(plausible(&m, Some(24.0)));
        assert!(!plausible(&qpigs_metrics(&text.replace("26.40", "74.10")).unwrap(), Some(24.0)));
        let mut big = m.clone();
        big.insert("ac_out_w".into(), 99_999.0);
        assert!(!plausible(&big, None));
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
    fn subnets_from_route_table() {
        let t = "Iface\tDestination\tGateway\tFlags\tRefCnt\tUse\tMetric\tMask\tMTU\tWindow\tIRTT\n\
enx0\t00000000\t0100A8C0\t0003\t0\t0\t1024\t00000000\t0\t0\t0\n\
enx0\t0000A8C0\t00000000\t0001\t0\t0\t1024\t00FFFFFF\t0\t0\t0\n\
wlan0\t0000A8C0\t00000000\t0001\t0\t0\t2048\t00FFFFFF\t0\t0\t0\n\
ts0\t00004064\t00000000\t0001\t0\t0\t0\t0000C0FF\t0\t0\t0\n";
        assert_eq!(subnets(t), vec![("192.168.0.0".parse().unwrap(), 24)]);
        let h = hosts("192.168.0.0".parse().unwrap(), 24);
        assert_eq!((h.len(), h[0], h[254]), (255, "192.168.0.1".parse().unwrap(), "192.168.0.255".parse().unwrap()));
        assert_eq!(stick_serial(&hex("ff 01 51 30 30 34 35")), Some("Q0045".into()));
        let c = EybondCfg::new("192.168.0.100");
        assert!(ours(&c, "192.168.0.100".parse().unwrap()));
        assert!(!ours(&c, "192.168.0.101".parse().unwrap()));
        assert!(ours(&EybondCfg::new("192.168.0.255"), "192.168.0.7".parse().unwrap()));
    }

    #[test]
    fn timesync_is_utc_calendar() {
        // 2026-07-29 18:26:40 UTC, as in the captured frame
        assert_eq!(timesync(1_785_349_600), hex("ff 01 1a 07 1d 12 1a 28 00 23"));
        assert_eq!(redirect_datagram("192.168.0.5", 502), "set>server=192.168.0.5:502;");
    }
}
