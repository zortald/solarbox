//! JK BMS read straight over the host's own Bluetooth (BlueZ over D-Bus),
//! for a Solarbox that runs on a machine with Bluetooth — no ESP board.
//! Read-only: only the 0x97 (device info) and 0x96 (cell info) requests are
//! ever sent; settings are never written.
//!
//! Every BMS holds its own link and has its own loop, several on one
//! controller at once (`adapter` in the config picks it). BMS marked `turns`
//! on the same controller share one loop instead and are read in turn —
//! connect, take one cell frame, disconnect — for controllers that hold a
//! single LE connection (the ATBM6031 in TV boxes). Readings go into the same pipeline as a board's packets,
//! under the same metric names (device "bms", "bms2", …).
//!
//! Protocol JK02_32S (fw 11.x and later); the frame layout follows
//! esphome-jk-bms. Gotchas from other projects' bug reports: requests must go
//! as Write Command (a Write Request is refused and the BMS hangs up), and a
//! lost 20-byte chunk means looking for the next frame header, not gluing.

use crate::{config::JkBleCfg, now, AppState};
use std::{collections::HashMap, sync::Mutex, time::Duration};

/// What the last rounds told about each BMS, by MAC.
#[derive(Default)]
pub struct Live {
    pub bms: Mutex<HashMap<String, Status>>,
}

#[derive(Default, Clone, Debug, serde::Serialize)]
pub struct Status {
    pub model: Option<String>,
    pub hw: Option<String>,
    pub fw: Option<String>,
    pub serial: Option<String>,
    /// Last good cell frame (unix s) and how long that read took (ms).
    pub last: Option<i64>,
    pub took_ms: Option<u64>,
    pub rssi: Option<i16>,
    /// Last failure and when.
    pub error: Option<String>,
    pub error_at: Option<i64>,
    pub ok: u64,
    pub failed: u64,
}

/// GET /api/jkble — per configured BMS, for the «Платы» page.
pub async fn api(axum::extract::State(st): axum::extract::State<AppState>) -> axum::response::Response {
    use axum::response::IntoResponse;
    let cfg = st.config.get().jk_ble.clone();
    let live = st.jkble.bms.lock().unwrap().clone();
    let list: Vec<_> = cfg
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let s = live.get(&c.mac.to_uppercase()).cloned().unwrap_or_default();
            serde_json::json!({ "mac": c.mac, "device": device_name(c, i), "status": s })
        })
        .collect();
    axum::Json(serde_json::json!({ "available": cfg!(target_has_atomic = "64"), "bms": list })).into_response()
}

pub fn device_name(c: &JkBleCfg, i: usize) -> String {
    c.device.clone().unwrap_or_else(|| if i == 0 { "bms".into() } else { format!("bms{}", i + 1) })
}

#[cfg(target_has_atomic = "64")]
pub fn spawn(st: AppState) {
    tokio::spawn(async move { bluez::run(st).await });
}

#[cfg(not(target_has_atomic = "64"))]
pub fn spawn(_st: AppState) {}

// ---- frames -----------------------------------------------------------------

pub const HEADER: [u8; 4] = [0x55, 0xAA, 0xEB, 0x90];
pub const FRAME: usize = 300;

/// A 20-byte request (`AA 55 90 EB <cmd> 00…` + sum).
pub fn request(cmd: u8) -> Vec<u8> {
    let mut f = vec![0u8; 20];
    f[..4].copy_from_slice(&[0xAA, 0x55, 0x90, 0xEB]);
    f[4] = cmd;
    f[19] = f[..19].iter().fold(0u8, |a, b| a.wrapping_add(*b));
    f
}

/// Gathers notification chunks into whole frames, resyncing on a header.
#[derive(Default)]
pub struct Assembler {
    buf: Vec<u8>,
}

impl Assembler {
    /// Feed one chunk; returns a frame (type, bytes) once one is complete and valid.
    pub fn push(&mut self, chunk: &[u8]) -> Option<(u8, Vec<u8>)> {
        if chunk.starts_with(&HEADER) {
            self.buf.clear(); // a new frame: whatever was half-built is lost
        } else if self.buf.is_empty() {
            return None; // a tail without its head
        }
        self.buf.extend_from_slice(chunk);
        if self.buf.len() < FRAME {
            return None;
        }
        let f: Vec<u8> = self.buf.drain(..).take(FRAME).collect();
        let sum = f[..FRAME - 1].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        (sum == f[FRAME - 1]).then(|| (f[4], f))
    }
}

fn u16le(d: &[u8], i: usize) -> f64 {
    u16::from_le_bytes([d[i], d[i + 1]]) as f64
}
fn i16le(d: &[u8], i: usize) -> f64 {
    i16::from_le_bytes([d[i], d[i + 1]]) as f64
}
fn u32le(d: &[u8], i: usize) -> f64 {
    u32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]) as f64
}
fn i32le(d: &[u8], i: usize) -> f64 {
    i32::from_le_bytes([d[i], d[i + 1], d[i + 2], d[i + 3]]) as f64
}
fn text(d: &[u8], i: usize, n: usize) -> String {
    let s = &d[i..i + n];
    let end = s.iter().position(|b| *b == 0).unwrap_or(n);
    String::from_utf8_lossy(&s[..end]).trim().to_string()
}

/// Device info frame (0x03): model, hw, fw, serial.
pub fn info(d: &[u8]) -> (String, String, String, String) {
    (text(d, 6, 16), text(d, 22, 8), text(d, 30, 8), text(d, 86, 11))
}

/// Cell info frame (0x02, JK02_32S) → the metric names the ESP board pushes.
pub fn cells(d: &[u8]) -> Option<HashMap<String, f64>> {
    if d.len() < FRAME || d[4] != 0x02 {
        return None;
    }
    let mask = u32le(d, 70) as u32;
    let n = mask.count_ones().min(32) as usize;
    if n == 0 {
        return None;
    }
    let mut m = HashMap::new();
    let cv: Vec<f64> = (0..n).map(|i| u16le(d, 6 + 2 * i) / 1000.0).collect();
    for i in 0..n.min(16) {
        m.insert(format!("c{}", i + 1), cv[i]);
        m.insert(format!("r{}", i + 1), u16le(d, 80 + 2 * i) / 1000.0);
    }
    let (mut lo, mut hi) = (0usize, 0usize);
    for i in 0..n {
        if cv[i] < cv[lo] { lo = i; }
        if cv[i] > cv[hi] { hi = i; }
    }
    let v = u32le(d, 150) / 1000.0;
    let a = i32le(d, 158) / 1000.0;
    for (k, x) in [
        ("cell_min", cv[lo]),
        ("cell_max", cv[hi]),
        ("cell_min_i", (lo + 1) as f64),
        ("cell_max_i", (hi + 1) as f64),
        ("cell_delta", ((cv[hi] - cv[lo]) * 1000.0).round() / 1000.0),
        ("cell_avg", (cv.iter().sum::<f64>() / n as f64 * 1000.0).round() / 1000.0),
        ("bms_v", v),
        ("bms_a", a),
        ("bms_w", (v * a * 10.0).round() / 10.0),
        ("t_mos", i16le(d, 144) / 10.0),
        ("t1", i16le(d, 162) / 10.0),
        ("t2", i16le(d, 164) / 10.0),
        ("bal_a", i16le(d, 170) / 1000.0),
        ("bal", f64::from(u8::from(d[172] != 0))),
        ("soc", d[173] as f64),
        ("cap_ah", u32le(d, 174) / 1000.0),
        ("fcc_ah", u32le(d, 178) / 1000.0),
        ("cycles", u32le(d, 182)),
        ("chg", d[198] as f64),
        ("dsg", d[199] as f64),
    ] {
        m.insert(k.to_string(), x);
    }
    Some(m)
}

// ---- BlueZ ------------------------------------------------------------------

#[cfg(target_has_atomic = "64")]
mod bluez {
    use super::*;
    use futures_util::StreamExt;
    use tokio::time::{sleep, timeout, Instant};
    use zbus::{
        fdo::{ObjectManagerProxy, PropertiesProxy},
        zvariant::{OwnedObjectPath, Value},
        Connection, Proxy,
    };

    /// A whole round (all BMS) at most this often.
    const ROUND: Duration = Duration::from_secs(5);
    /// One BMS: connect, read, disconnect.
    const READ: Duration = Duration::from_secs(30);

    /// One loop per controller; restarted when the BMS list changes.
    pub async fn run(st: AppState) {
        let mut running: Vec<(String, Vec<(usize, JkBleCfg)>, tokio::task::JoinHandle<()>)> = Vec::new();
        loop {
            let list = st.config.get().jk_ble.clone();
            let mut groups: Vec<(String, Vec<(usize, JkBleCfg)>)> = Vec::new();
            for (i, c) in list.into_iter().enumerate() {
                // own loop per BMS; `turns` ones share their controller's loop
                let ad = c.adapter.clone().unwrap_or_default().to_uppercase();
                let key = if c.turns { format!("{ad}|turns") } else { format!("{ad}|{}", c.mac.to_uppercase()) };
                match groups.iter_mut().find(|g| g.0 == key) {
                    Some(g) => g.1.push((i, c)),
                    None => groups.push((key, vec![(i, c)])),
                }
            }
            let same = running.len() == groups.len() && running.iter().zip(&groups).all(|(r, g)| r.0 == g.0 && r.1 == g.1);
            if !same {
                for r in running.drain(..) {
                    r.2.abort();
                }
                for (key, entries) in groups {
                    let h = tokio::spawn(controller(st.clone(), key.clone(), entries.clone()));
                    running.push((key, entries, h));
                }
            }
            sleep(Duration::from_secs(5)).await;
        }
    }

    /// The D-Bus path of a controller named by address or "hciN" ("" = hci0).
    async fn adapter_path(c: &Connection, key: &str) -> Result<String, String> {
        if key.is_empty() {
            return Ok("/org/bluez/hci0".into());
        }
        if key.to_lowercase().starts_with("hci") {
            return Ok(format!("/org/bluez/{}", key.to_lowercase()));
        }
        let om = ObjectManagerProxy::builder(c)
            .destination("org.bluez").map_err(|e| e.to_string())?
            .path("/").map_err(|e| e.to_string())?
            .build().await.map_err(|e| e.to_string())?;
        for (p, ifs) in om.get_managed_objects().await.map_err(|e| e.to_string())? {
            let addr = ifs.get("org.bluez.Adapter1").and_then(|a| a.get("Address")).and_then(|v| String::try_from(v.clone()).ok());
            if addr.is_some_and(|a| a.eq_ignore_ascii_case(key)) {
                return Ok(p.to_string());
            }
        }
        Err(format!("нет Bluetooth-адаптера {key}"))
    }

    async fn controller(st: AppState, key: String, list: Vec<(usize, JkBleCfg)>) {
        let key = key.split('|').next().unwrap_or_default().to_string();
        let mut said = String::new();
        loop {
            let started = Instant::now();
            let conn = match Connection::system().await {
                Ok(c) => c,
                Err(e) => {
                    let m = format!("no system D-Bus / BlueZ: {e}");
                    if m != said { eprintln!("[jkble] {m}"); said = m; }
                    sleep(Duration::from_secs(30)).await;
                    continue;
                }
            };
            let ad = match adapter_path(&conn, &key).await {
                Ok(p) => p,
                Err(e) => {
                    for (i, c) in &list {
                        failed(&st, &c.mac.to_uppercase(), &device_name(c, *i), e.clone());
                    }
                    sleep(Duration::from_secs(30)).await;
                    continue;
                }
            };
            // One BMS on this controller: hold the link and take every cell frame (≈1 s).
            if list.len() == 1 {
                let (i, c) = &list[0];
                let mac = c.mac.to_uppercase();
                let dev = device_name(c, *i);
                let t = Instant::now();
                // JK sends ≈2.5 cell frames a second; keep one per `every` seconds
                let every = Duration::from_secs_f64((c.every - 0.05).clamp(0.3, 300.0));
                let mut kept: Option<Instant> = None;
                let r = read_once(&conn, &ad, &st, &mac, true, |m| {
                    if kept.is_some_and(|k| k.elapsed() < every) {
                        return;
                    }
                    kept = Some(Instant::now());
                    record(&st, &mac, &dev, &m, t.elapsed().as_millis() as u64)
                })
                .await;
                disconnect(&conn, &ad, &mac).await;
                if let Err(e) = r {
                    failed(&st, &mac, &dev, e);
                }
                sleep(Duration::from_secs(3)).await;
                continue;
            }
            // Several: in turn, one cell frame each — the controller may hold one link.
            for (i, c) in &list {
                let mac = c.mac.to_uppercase();
                let dev = device_name(c, *i);
                let t = Instant::now();
                let r = timeout(READ, read_once(&conn, &ad, &st, &mac, false, |m| record(&st, &mac, &dev, &m, t.elapsed().as_millis() as u64)))
                    .await
                    .unwrap_or_else(|_| Err("timeout".into()));
                // never leave a connection open: the next BMS needs the controller
                disconnect(&conn, &ad, &mac).await;
                if let Err(e) = r {
                    failed(&st, &mac, &dev, e);
                }
            }
            let left = ROUND.saturating_sub(started.elapsed());
            sleep(left.max(Duration::from_millis(500))).await;
        }
    }

    fn record(st: &AppState, mac: &str, dev: &str, m: &HashMap<String, f64>, ms: u64) {
        {
            let mut g = st.jkble.bms.lock().unwrap();
            let s = g.entry(mac.to_string()).or_default();
            s.ok += 1;
            s.last = Some(now());
            s.took_ms.get_or_insert(ms);
        }
        let mut db = st.db.lock().unwrap();
        if let Err(e) = crate::store(st, &mut db, dev, now(), m) {
            eprintln!("[jkble] store {dev}: {e}");
        }
    }

    fn failed(st: &AppState, mac: &str, dev: &str, e: String) {
        let mut g = st.jkble.bms.lock().unwrap();
        let s = g.entry(mac.to_string()).or_default();
        s.failed += 1;
        if s.error.as_deref() != Some(e.as_str()) {
            eprintln!("[jkble] {dev} {mac}: {e}");
        }
        s.error = Some(e);
        s.error_at = Some(now());
        s.took_ms = None;
    }

    /// Every BlueZ call gets a limit: on a weak link a call can hang for good.
    async fn within<T>(secs: u64, what: &str, f: impl std::future::Future<Output = Result<T, String>>) -> Result<T, String> {
        timeout(Duration::from_secs(secs), f).await.unwrap_or_else(|_| Err(format!("{what}: нет ответа {secs} с")))
    }

    fn dev_path(ad: &str, mac: &str) -> String {
        format!("{ad}/dev_{}", mac.replace(':', "_"))
    }

    async fn proxy<'a>(c: &Connection, path: String, iface: &'static str) -> Result<Proxy<'a>, String> {
        Proxy::new(c, "org.bluez", path, iface).await.map_err(|e| e.to_string())
    }

    async fn objects(c: &Connection) -> Result<Vec<(OwnedObjectPath, Vec<String>, Option<String>)>, String> {
        let om = ObjectManagerProxy::builder(c)
            .destination("org.bluez").map_err(|e| e.to_string())?
            .path("/").map_err(|e| e.to_string())?
            .build().await.map_err(|e| e.to_string())?;
        let all = om.get_managed_objects().await.map_err(|e| e.to_string())?;
        Ok(all
            .into_iter()
            .map(|(p, ifs)| {
                let uuid = ifs
                    .get("org.bluez.GattCharacteristic1")
                    .and_then(|props| props.get("UUID"))
                    .and_then(|v| String::try_from(v.clone()).ok());
                (p, ifs.keys().map(|k| k.to_string()).collect(), uuid)
            })
            .collect())
    }

    /// Make BlueZ know the device: a short LE discovery if it doesn't yet.
    async fn ensure_known(c: &Connection, ad_path: &str, mac: &str) -> Result<(), String> {
        let want = dev_path(ad_path, mac);
        if objects(c).await?.iter().any(|o| o.0.as_str() == want) {
            return Ok(());
        }
        let ad = proxy(c, ad_path.to_string(), "org.bluez.Adapter1").await?;
        let filter: HashMap<&str, Value> = HashMap::from([("Transport", Value::from("le"))]);
        let _ = ad.call_method("SetDiscoveryFilter", &(filter,)).await;
        let _ = timeout(Duration::from_secs(10), ad.call_method("StartDiscovery", &())).await;
        let mut found = false;
        for _ in 0..30 {
            sleep(Duration::from_millis(500)).await;
            if objects(c).await?.iter().any(|o| o.0.as_str() == want) {
                found = true;
                break;
            }
        }
        let _ = timeout(Duration::from_secs(10), ad.call_method("StopDiscovery", &())).await;
        if found { Ok(()) } else { Err("не виден по Bluetooth".into()) }
    }

    async fn disconnect(c: &Connection, ad: &str, mac: &str) {
        if let Ok(d) = proxy(c, dev_path(ad, mac), "org.bluez.Device1").await {
            let _ = timeout(Duration::from_secs(8), d.call_method("Disconnect", &())).await;
            for _ in 0..20 {
                match d.get_property::<bool>("Connected").await {
                    Ok(false) | Err(_) => break,
                    _ => sleep(Duration::from_millis(250)).await,
                }
            }
        }
    }

    /// One session: connect, ask, take cell frames. `hold`: keep taking them
    /// until the link goes quiet; otherwise return after the first one.
    async fn read_once(c: &Connection, ad: &str, st: &AppState, mac: &str, hold: bool, mut on_cells: impl FnMut(HashMap<String, f64>)) -> Result<(), String> {
        within(25, "поиск", ensure_known(c, ad, mac)).await?;
        let path = dev_path(ad, mac);
        let d = proxy(c, path.clone(), "org.bluez.Device1").await?;
        if let Ok(r) = d.get_property::<i16>("RSSI").await {
            st.jkble.bms.lock().unwrap().entry(mac.to_string()).or_default().rssi = Some(r);
        }
        // a just-closed link can make the first attempt abort: one more try
        let connect = || within(30, "подключение", async { d.call_method("Connect", &()).await.map(|_| ()).map_err(|e| format!("подключение: {e}")) });
        if let Err(e) = connect().await {
            sleep(Duration::from_millis(1500)).await;
            connect().await.map_err(|e2| format!("{e2} (до этого: {e})"))?;
        }
        let mut resolved = false;
        for _ in 0..60 {
            if d.get_property::<bool>("ServicesResolved").await.unwrap_or(false) {
                resolved = true;
                break;
            }
            sleep(Duration::from_millis(250)).await;
        }
        if !resolved {
            return Err("службы BMS не прочитались".into());
        }
        let ch = objects(c)
            .await?
            .into_iter()
            .find(|o| o.0.as_str().starts_with(&path) && o.2.as_deref().is_some_and(|u| u.starts_with("0000ffe1")))
            .map(|o| o.0)
            .ok_or("нет характеристики FFE1 — это не JK?")?;
        let props = PropertiesProxy::builder(c)
            .destination("org.bluez").map_err(|e| e.to_string())?
            .path(ch.clone()).map_err(|e| e.to_string())?
            .build().await.map_err(|e| e.to_string())?;
        let mut changes = props.receive_properties_changed().await.map_err(|e| e.to_string())?;
        let gatt = proxy(c, ch.to_string(), "org.bluez.GattCharacteristic1").await?;
        within(10, "уведомления", async { gatt.call_method("StartNotify", &()).await.map(|_| ()).map_err(|e| format!("уведомления: {e}")) }).await?;
        // Write Command only: a Write Request makes JK hang up.
        let opts: HashMap<&str, Value> = HashMap::from([("type", Value::from("command"))]);
        // 0x97 opens every session: without it JK ignores 0x96. The cells are
        // asked for once its info frame is in (or after a pause).
        within(10, "запрос 0x97", async { gatt.call_method("WriteValue", &(request(0x97), opts.clone())).await.map(|_| ()).map_err(|e| format!("запрос 0x97: {e}")) }).await?;
        let mut asm = Assembler::default();
        let mut asked_cells = false;
        let mut deadline = Instant::now() + Duration::from_secs(15);
        let mut nudge = Instant::now() + Duration::from_millis(2000);
        loop {
            if !asked_cells && Instant::now() >= nudge {
                within(10, "запрос 0x96", async { gatt.call_method("WriteValue", &(request(0x96), opts.clone())).await.map(|_| ()).map_err(|e| format!("запрос 0x96: {e}")) }).await?;
                asked_cells = true;
                nudge = Instant::now() + Duration::from_secs(5);
            }
            let wait = if asked_cells { deadline.saturating_duration_since(Instant::now()) } else { nudge.saturating_duration_since(Instant::now()) };
            let Ok(Some(sig)) = timeout(wait.max(Duration::from_millis(10)), changes.next()).await else {
                if asked_cells && Instant::now() >= deadline {
                    let _ = gatt.call_method("StopNotify", &()).await;
                    return Err(if hold && st.jkble.bms.lock().unwrap().get(mac).is_some_and(|s| s.last.is_some_and(|t| now() - t < 20)) {
                        "связь с BMS прервалась".into()
                    } else {
                        "BMS не прислал данные ячеек".into()
                    });
                }
                continue;
            };
            let Ok(args) = sig.args() else { continue };
            let Some(v) = args.changed_properties().get("Value") else { continue };
            let Ok(chunk) = Vec::<u8>::try_from(v.try_clone().map_err(|e| e.to_string())?) else { continue };
            if let Some((t, f)) = asm.push(&chunk) {
                match t {
                    0x03 => {
                        let (model, hw, fw, serial) = info(&f);
                        let mut g = st.jkble.bms.lock().unwrap();
                        let s = g.entry(mac.to_string()).or_default();
                        if s.model.is_none() {
                            eprintln!("[jkble] {mac}: {model} hw {hw} fw {fw}");
                        }
                        (s.model, s.hw, s.fw, s.serial) = (Some(model), Some(hw), Some(fw), Some(serial));
                        drop(g);
                        if !asked_cells {
                            nudge = Instant::now() + Duration::from_millis(300);
                        }
                    }
                    0x02 => {
                        let m = cells(&f).ok_or_else(|| "кадр ячеек не разобрался".to_string())?;
                        on_cells(m);
                        if !hold {
                            let _ = gatt.call_method("StopNotify", &()).await;
                            return Ok(());
                        }
                        deadline = Instant::now() + Duration::from_secs(10);
                    }
                    _ => {}
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn frame(t: u8, fill: impl Fn(&mut [u8])) -> Vec<u8> {
        let mut f = vec![0u8; FRAME];
        f[..4].copy_from_slice(&HEADER);
        f[4] = t;
        fill(&mut f);
        f[FRAME - 1] = f[..FRAME - 1].iter().fold(0u8, |a, b| a.wrapping_add(*b));
        f
    }

    #[test]
    fn requests_have_the_jk_checksum() {
        // the bytes JK apps and esphome-jk-bms send
        assert_eq!(request(0x97)[19], 0x11);
        assert_eq!(request(0x96)[19], 0x10);
        assert_eq!(&request(0x96)[..5], &[0xAA, 0x55, 0x90, 0xEB, 0x96]);
    }

    #[test]
    fn assembles_chunks_and_resyncs() {
        let f = frame(0x02, |_| {});
        let mut a = Assembler::default();
        // a stray tail first, then a frame whose middle chunk is lost, then a good one
        assert!(a.push(&f[40..60]).is_none());
        for c in f.chunks(20).take(5) {
            assert!(a.push(c).is_none());
        }
        let mut got = None;
        for c in f.chunks(20) {
            got = a.push(c).or(got);
        }
        assert_eq!(got.unwrap().0, 0x02);
        // a damaged frame is refused
        let mut bad = f.clone();
        bad[100] ^= 1;
        let mut a = Assembler::default();
        let mut got = None;
        for c in bad.chunks(20) {
            got = a.push(c).or(got);
        }
        assert!(got.is_none());
    }

    #[test]
    fn cell_frame_to_board_metrics() {
        let f = frame(0x02, |d| {
            let cells = [3315u16, 3312, 3313, 3312, 3312, 3311, 3311, 3312];
            for (i, c) in cells.iter().enumerate() {
                d[6 + 2 * i..8 + 2 * i].copy_from_slice(&c.to_le_bytes());
                d[80 + 2 * i..82 + 2 * i].copy_from_slice(&60u16.to_le_bytes());
            }
            d[70..74].copy_from_slice(&0xFFu32.to_le_bytes());
            d[150..154].copy_from_slice(&26503u32.to_le_bytes());
            d[158..162].copy_from_slice(&(-8643i32).to_le_bytes());
            d[144..146].copy_from_slice(&240i16.to_le_bytes());
            d[162..164].copy_from_slice(&223i16.to_le_bytes());
            d[164..166].copy_from_slice(&225i16.to_le_bytes());
            d[173] = 83;
            d[174..178].copy_from_slice(&252500u32.to_le_bytes());
            d[178..182].copy_from_slice(&304000u32.to_le_bytes());
            d[182..186].copy_from_slice(&301u32.to_le_bytes());
            d[198] = 1;
            d[199] = 1;
        });
        let m = cells(&f).unwrap();
        assert_eq!(m["c1"], 3.315);
        assert!(!m.contains_key("c9"));
        assert_eq!(m["r1"], 0.06);
        assert_eq!(m["bms_v"], 26.503);
        assert_eq!(m["bms_a"], -8.643);
        assert_eq!(m["bms_w"], -229.1);
        assert_eq!(m["soc"], 83.0);
        assert_eq!(m["cap_ah"], 252.5);
        assert_eq!(m["fcc_ah"], 304.0);
        assert_eq!(m["cycles"], 301.0);
        assert_eq!((m["t1"], m["t2"], m["t_mos"]), (22.3, 22.5, 24.0));
        assert_eq!((m["cell_max_i"], m["cell_min_i"]), (1.0, 6.0));
        assert_eq!(m["cell_delta"], 0.004);
        assert_eq!((m["chg"], m["dsg"]), (1.0, 1.0));
    }

    #[test]
    fn device_names() {
        let c = |d: Option<&str>| JkBleCfg { mac: "AA:BB:CC:DD:EE:FF".into(), device: d.map(String::from), every: 1.0, adapter: None, turns: false };
        assert_eq!(device_name(&c(None), 0), "bms");
        assert_eq!(device_name(&c(None), 1), "bms2");
        assert_eq!(device_name(&c(Some("bms3")), 0), "bms3");
    }
}
