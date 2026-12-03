//! Device tokens for Solarbox's own clients that are not browsers (a tablet
//! with a native client). A read-only token opens `/api/display*` and nothing
//! else; a full token is a login of its own (everything a session can do),
//! seen as «устройство «name»». Shown once when created, only its SHA-256 is
//! kept (`displays.json` on the data volume). Created and revoked on the
//! «Доступ» page by a logged-in user; sent as `Authorization: Bearer <token>`.

use crate::{auth, now, AppState};
use axum::{
    extract::{ConnectInfo, Json, Path, Query, State},
    http::{header, HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde::{Deserialize, Serialize};
use std::{net::SocketAddr, path::PathBuf, sync::Mutex};

/// `seen` is written to flash at most this often per display.
const SEEN_SAVE: i64 = 3_600;
/// Readings older than this are left out of the summary (the board is silent).
const STALE_S: i64 = 300;

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Display {
    pub id: String,
    pub name: String,
    /// Hex SHA-256 of the token.
    hash: String,
    pub created: i64,
    /// Full rights (a login of its own); otherwise read-only.
    #[serde(default)]
    pub full: bool,
    /// Last request with this token (0 = never).
    #[serde(default)]
    pub seen: i64,
    #[serde(default)]
    pub ip: String,
    #[serde(skip)]
    saved_seen: i64,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    displays: Vec<Display>,
}

pub struct Displays {
    path: PathBuf,
    list: Mutex<Vec<Display>>,
}

impl Displays {
    pub fn open(dir: &std::path::Path) -> Self {
        let path = dir.join("displays.json");
        let mut list = std::fs::read_to_string(&path)
            .ok()
            .and_then(|s| serde_json::from_str::<File>(&s).ok())
            .unwrap_or_default()
            .displays;
        for d in &mut list {
            d.saved_seen = d.seen;
        }
        Displays { path, list: Mutex::new(list) }
    }

    fn save(&self, list: &[Display]) {
        let tmp = self.path.with_extension("json.tmp");
        let body = serde_json::to_string_pretty(&File { displays: list.to_vec() }).unwrap();
        if let Err(e) = std::fs::write(&tmp, body).and_then(|_| std::fs::rename(&tmp, &self.path)) {
            eprintln!("[displays] save: {e}");
        }
    }

    /// New display; returns (id, token). The token is not kept.
    pub fn add(&self, name: &str, full: bool) -> (String, String) {
        let token = auth::random_hex(16);
        let id = self.insert(name, full, auth::sha256_hex(token.as_bytes()));
        (id, token)
    }

    /// Pairing from the device's QR: it made the token itself and shows only
    /// its SHA-256 (64 hex), so the token never leaves the device.
    pub fn add_hash(&self, name: &str, full: bool, hash: &str) -> Result<String, &'static str> {
        let hash = hash.trim().to_ascii_lowercase();
        if hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("неверный код устройства");
        }
        if self.list.lock().unwrap().iter().any(|d| d.hash == hash) {
            return Err("это устройство уже добавлено");
        }
        Ok(self.insert(name, full, hash))
    }

    fn insert(&self, name: &str, full: bool, hash: String) -> String {
        let id = auth::random_hex(4);
        let mut list = self.list.lock().unwrap();
        list.push(Display {
            id: id.clone(),
            name: name.to_string(),
            hash,
            created: now(),
            full,
            seen: 0,
            ip: String::new(),
            saved_seen: 0,
        });
        self.save(&list);
        id
    }

    /// Revoke; returns the display's name.
    pub fn remove(&self, id: &str) -> Option<String> {
        let mut list = self.list.lock().unwrap();
        let i = list.iter().position(|d| d.id == id)?;
        let d = list.remove(i);
        self.save(&list);
        Some(d.name)
    }

    pub fn list(&self) -> Vec<Display> {
        self.list.lock().unwrap().clone()
    }

    /// (name, full rights) if `Authorization: Bearer <token>` is one of ours;
    /// `ip` (when known) is remembered for the «Доступ» page.
    pub fn check(&self, h: &HeaderMap, ip: Option<&str>) -> Option<(String, bool)> {
        let tok = h.get(header::AUTHORIZATION)?.to_str().ok()?.strip_prefix("Bearer ")?.trim();
        if tok.is_empty() {
            return None;
        }
        let hash = auth::sha256_hex(tok.as_bytes());
        let t = now();
        let mut list = self.list.lock().unwrap();
        let d = list.iter_mut().find(|d| auth::ct_eq(d.hash.as_bytes(), hash.as_bytes()))?;
        d.seen = t;
        let found = (d.name.clone(), d.full);
        let moved = ip.is_some_and(|ip| d.ip != ip);
        if let Some(ip) = ip {
            d.ip = ip.to_string();
        }
        if moved || t - d.saved_seen >= SEEN_SAVE {
            d.saved_seen = t;
            let snapshot = list.clone();
            drop(list);
            self.save(&snapshot);
        }
        Some(found)
    }
}

// ---- summary ----------------------------------------------------------------

/// Metrics passed through as they are, per device.
const INVERTER: [&str; 9] = ["pv_w", "pv_v", "ac_out_w", "out_v", "load_pct", "grid_v", "grid_hz", "batt_v", "temp"];
const BMS: [&str; 9] = ["soc", "bms_w", "bms_v", "bms_a", "cap_ah", "fcc_ah", "cell_delta", "t1", "t_mos"];

/// Everything a wall display shows, in one small object. `rows` are
/// (device, metric, value, ts) from the `latest` table; `today` is kWh per
/// energy key; `outage_start` is the open outage, if any.
pub fn summary(rows: &[(String, String, f64, i64)], today: &std::collections::HashMap<String, f64>, outage_start: Option<i64>, t: i64) -> serde_json::Value {
    use serde_json::{json, Map, Value};
    let r1 = |x: f64, k: f64| (x * k).round() / k;
    let get = |dev: &str, m: &str| rows.iter().find(|r| r.0 == dev && r.1 == m && t - r.3 <= STALE_S && r.2.is_finite()).map(|r| r.2);
    let age = |dev: &str| rows.iter().filter(|r| r.0 == dev).map(|r| r.3).max().map(|ts| t - ts);
    let pick = |dev: &str, keys: &[&str]| -> Option<Value> {
        let a = age(dev)?;
        let mut m = Map::new();
        m.insert("age".into(), json!(a));
        for k in keys {
            if let Some(x) = get(dev, k) {
                m.insert((*k).into(), json!(r1(x, 100.0)));
            }
        }
        Some(Value::Object(m))
    };
    // Same balance as the dashboard: the inverter has no grid meter.
    let pv = get("inverter", "pv_w").unwrap_or(0.0);
    let load = get("inverter", "ac_out_w").unwrap_or(0.0);
    let batt = get("bms", "bms_w").unwrap_or_else(|| {
        let bv = get("inverter", "batt_v").unwrap_or(0.0);
        bv * (get("inverter", "batt_chg_a").unwrap_or(0.0) - get("inverter", "batt_dis_a").unwrap_or(0.0))
    });
    let gv = get("inverter", "grid_v");
    let up = gv.map(|v| v > 150.0);
    let g = load + batt - pv;
    let grid_w = if up == Some(true) && g > 40.0 { g.round() } else { 0.0 };
    let mut energy = Map::new();
    for k in crate::energy::KEYS {
        energy.insert(k.into(), json!(r1(today.get(k).copied().unwrap_or(0.0), 100.0)));
    }
    json!({
        "ts": t,
        "inverter": pick("inverter", &INVERTER),
        "bms": pick("bms", &BMS),
        "grid": { "up": up, "w_est": grid_w, "outage_since": outage_start },
        "batt_w": batt.round(),
        "today_kwh": energy,
    })
}

// ---- HTTP -------------------------------------------------------------------

/// GET /api/display — with a display token (the gate lets it through) or a session.
pub async fn api(State(st): State<AppState>) -> Response {
    let rows = {
        let c = st.db.lock().unwrap();
        crate::db::catalog(&c)
    };
    let rows = match rows {
        Ok(r) => r,
        Err(e) => {
            eprintln!("[display] {e}");
            return (StatusCode::INTERNAL_SERVER_ERROR, "db error").into_response();
        }
    };
    let tz = st.config.get().timezone;
    let t = now();
    let today = {
        let c = st.db.lock().unwrap();
        crate::energy::day_totals(&c, &tz.day(t))
    };
    Json(summary(&rows, &today, st.outages.current_start(), t)).into_response()
}

/// Paths a display token opens.
pub fn display_path(p: &str) -> bool {
    matches!(p, "/api/display" | "/api/display/chart")
}

#[derive(Deserialize)]
pub struct ChartQ {
    period: Option<String>,
    points: Option<i64>,
}

/// The dashboard's «Энергопоток» chart series (Солнце, Дом, АКБ ±, Заряд АКБ).
const CHART: [(&str, &str, &str); 4] = [("pv", "inverter", "pv_w"), ("load", "inverter", "ac_out_w"), ("batt", "bms", "bms_w"), ("soc", "bms", "soc")];

/// Window of a dashboard period preset; «today» = local 00:00–24:00.
fn window(period: &str, t: i64, tz: &crate::tz::Tz) -> Option<(i64, i64)> {
    Some(match period {
        "1h" => (t - 3_600, t),
        "6h" => (t - 21_600, t),
        "today" => {
            let m = t - tz.local(t).rem_euclid(86_400);
            (m, m + 86_400)
        }
        "24h" => (t - 86_400, t),
        "7d" => (t - 604_800, t),
        _ => return None,
    })
}

/// Points into `n` equal buckets over [from, to): mean per bucket (unrounded), None where empty.
pub(crate) fn buckets(ts: &[i64], v: &[f64], from: i64, to: i64, n: usize) -> Vec<Option<f64>> {
    let step = ((to - from) as f64 / n as f64).max(1.0);
    let mut sum = vec![(0.0, 0u32); n];
    for (t, x) in ts.iter().zip(v) {
        if *t < from || *t >= to || !x.is_finite() {
            continue;
        }
        let i = (((t - from) as f64 / step) as usize).min(n - 1);
        sum[i].0 += x;
        sum[i].1 += 1;
    }
    sum.into_iter().map(|(s, c)| (c > 0).then(|| s / c as f64)).collect()
}

/// GET /api/display/chart?period=today|1h|6h|24h|7d&points=240 — the four
/// series in equal time buckets (null = no data) plus outage bands.
pub async fn chart(State(st): State<AppState>, Query(q): Query<ChartQ>) -> Response {
    let t = now();
    let tz = st.config.get().timezone;
    let period = q.period.as_deref().unwrap_or("today");
    let Some((from, to)) = window(period, t, &tz) else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "period: today, 1h, 6h, 24h или 7d" }))).into_response();
    };
    let n = q.points.unwrap_or(240).clamp(24, 720) as usize;
    let mut out = serde_json::Map::new();
    out.insert("period".into(), serde_json::json!(period));
    out.insert("from".into(), serde_json::json!(from));
    out.insert("to".into(), serde_json::json!(to));
    out.insert("step".into(), serde_json::json!((to - from) as f64 / n as f64));
    let c = st.db.lock().unwrap();
    for (k, dev, m) in CHART {
        let (ts, v) = crate::db::series(&c, dev, m, from, to.min(t), n as i64 * 2).unwrap_or_default();
        let b: Vec<Option<f64>> = buckets(&ts, &v, from, to, n).into_iter().map(|x| x.map(|x| (x * 10.0).round() / 10.0)).collect();
        out.insert(k.into(), serde_json::json!(b));
    }
    let bands: Vec<(i64, Option<i64>)> = c
        .prepare_cached("SELECT start, end FROM outages WHERE start <= ?2 AND (end IS NULL OR end >= ?1) ORDER BY start")
        .and_then(|mut s| s.query_map(rusqlite::params![from, to], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
        .unwrap_or_default();
    drop(c);
    out.insert("outages".into(), serde_json::json!(bands.iter().map(|(s, e)| [*s, e.unwrap_or(t)]).collect::<Vec<_>>()));
    Json(serde_json::Value::Object(out)).into_response()
}

/// GET /api/hello (open) — lets a device scanning the LAN recognise a Solarbox.
pub async fn hello(State(st): State<AppState>) -> Response {
    Json(serde_json::json!({ "app": "solarbox", "name": st.config.get().site_name })).into_response()
}

/// How a full device appears as a user (sessions, Telegram).
pub fn user_name(name: &str) -> String {
    format!("устройство «{name}»")
}

pub async fn list(State(st): State<AppState>) -> Response {
    let v: Vec<_> = st.auth.displays.list().iter().map(|d| serde_json::json!({
        "id": d.id, "name": d.name, "full": d.full, "created": d.created, "seen": d.seen, "ip": d.ip,
    })).collect();
    Json(serde_json::json!({ "displays": v })).into_response()
}

#[derive(Deserialize)]
pub struct AddBody {
    name: String,
    #[serde(default)]
    full: bool,
    /// SHA-256 (hex) of a token the device made itself (QR pairing).
    #[serde(default)]
    hash: Option<String>,
}

pub async fn add(State(st): State<AppState>, ConnectInfo(addr): ConnectInfo<SocketAddr>, Json(b): Json<AddBody>) -> Response {
    let name: String = b.name.trim().chars().filter(|c| !c.is_control()).take(40).collect();
    if name.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "нужно название" }))).into_response();
    }
    let (id, token) = match b.hash.as_deref() {
        Some(h) => match st.auth.displays.add_hash(&name, b.full, h) {
            Ok(id) => (id, None),
            Err(e) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
        },
        None => {
            let (id, t) = st.auth.displays.add(&name, b.full);
            (id, Some(t))
        }
    };
    let ip = addr.ip().to_canonical();
    eprintln!("[displays] added «{name}» ({}) from {ip}", if b.full { "full" } else { "read-only" });
    crate::access::notify(&st, if b.full {
        format!("🔑 solarbox: создан ключ устройства «{name}» с полным управлением\nIP {ip}")
    } else {
        format!("📟 solarbox: создан ключ табло «{name}» (только чтение)\nIP {ip}")
    });
    let mut out = serde_json::json!({ "ok": true, "id": id });
    if let Some(t) = token {
        out["token"] = t.into();
    }
    Json(out).into_response()
}

pub async fn remove(State(st): State<AppState>, Path(id): Path<String>) -> Response {
    match st.auth.displays.remove(&id) {
        Some(name) => {
            eprintln!("[displays] removed «{name}»");
            crate::access::notify(&st, format!("📟 solarbox: ключ устройства «{name}» отозван"));
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "error": "нет такого табло" }))).into_response(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("sb-disp-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }
    fn bearer(t: &str) -> HeaderMap {
        let mut h = HeaderMap::new();
        h.insert(header::AUTHORIZATION, format!("Bearer {t}").parse().unwrap());
        h
    }

    #[test]
    fn pairing_by_hash() {
        let d = tmp("pair");
        let s = Displays::open(&d);
        let tok = "00112233445566778899aabbccddeeff";
        let h = auth::sha256_hex(tok.as_bytes());
        s.add_hash("Планшет", true, &h.to_uppercase()).unwrap();
        assert_eq!(s.check(&bearer(tok), None), Some(("Планшет".to_string(), true)));
        assert!(s.add_hash("again", true, &h).is_err(), "duplicate");
        assert!(s.add_hash("bad", true, "abc").is_err());
        assert!(s.add_hash("bad", true, &"z".repeat(64)).is_err());
    }

    #[test]
    fn token_roundtrip_revoke_and_restart() {
        let d = tmp("rt");
        let s = Displays::open(&d);
        let (id, tok) = s.add("Кухня", false);
        let (_, full) = s.add("Планшет", true);
        let ip = Some("10.0.0.7");
        assert_eq!(s.check(&bearer(&tok), ip), Some(("Кухня".to_string(), false)));
        assert_eq!(s.check(&bearer(&full), None), Some(("Планшет".to_string(), true)));
        assert!(s.check(&bearer("nope"), ip).is_none());
        assert!(s.check(&HeaderMap::new(), ip).is_none());
        assert!(!std::fs::read_to_string(d.join("displays.json")).unwrap().contains(&tok), "token stored in clear");
        let s2 = Displays::open(&d);
        assert_eq!(s2.check(&bearer(&tok), ip).map(|x| x.0).as_deref(), Some("Кухня"), "kept across restart");
        assert_eq!(s2.list()[0].ip, "10.0.0.7");
        assert_eq!(s2.remove(&id).as_deref(), Some("Кухня"));
        assert!(s2.check(&bearer(&tok), ip).is_none());
        assert_eq!(Displays::open(&d).list().len(), 1);
        assert!(Displays::open(&d).list()[0].full);
    }

    fn row(d: &str, m: &str, v: f64, ts: i64) -> (String, String, f64, i64) {
        (d.into(), m.into(), v, ts)
    }

    #[test]
    fn summary_balance_and_staleness() {
        let t = 10_000;
        let rows = vec![
            row("inverter", "pv_w", 300.0, t - 5),
            row("inverter", "ac_out_w", 900.0, t - 5),
            row("inverter", "grid_v", 228.0, t - 5),
            row("inverter", "temp", 41.0, t - 4000), // stale: left out
            row("bms", "soc", 76.4, t - 10),
            row("bms", "bms_w", 100.0, t - 10),
            row("other", "x", 1.0, t),
        ];
        let today = HashMap::from([("pv".to_string(), 3.456)]);
        let v = summary(&rows, &today, None, t);
        assert_eq!(v["grid"]["up"], true);
        assert_eq!(v["grid"]["w_est"], 700.0); // 900 + 100 − 300
        assert_eq!(v["inverter"]["pv_w"], 300.0);
        assert_eq!(v["inverter"]["age"], 5);
        assert!(v["inverter"].get("temp").is_none());
        assert_eq!(v["bms"]["soc"], 76.4);
        assert_eq!(v["today_kwh"]["pv"], 3.46);
        assert_eq!(v["today_kwh"]["grid"], 0.0);
        assert!(v.get("other").is_none());
    }

    #[test]
    fn chart_buckets_and_today() {
        let b = buckets(&[0, 10, 55, 99, 100, -1], &[1.0, 3.0, 5.0, 7.0, 9.0, 9.0], 0, 100, 4);
        assert_eq!(b, vec![Some(2.0), None, Some(5.0), Some(7.0)]);
        let tz = crate::tz::Tz::default();
        let (a, z) = window("today", 1_796_332_173, &tz).unwrap();
        assert_eq!(z - a, 86_400);
        assert_eq!(tz.minute_of_day(a), 0);
        assert!(a <= 1_796_332_173 && 1_796_332_173 < z);
        assert!(window("1y", 0, &tz).is_none());
    }

    #[test]
    fn summary_without_boards() {
        let v = summary(&[], &HashMap::new(), Some(123), 1000);
        assert!(v["inverter"].is_null() && v["bms"].is_null());
        assert!(v["grid"]["up"].is_null());
        assert_eq!(v["grid"]["outage_since"], 123);
    }
}
