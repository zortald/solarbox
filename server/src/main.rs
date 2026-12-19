//! solarbox — a tiny push-based telemetry server.
//!
//! Boards POST their readings to `/api/ingest`; nothing is polled. Readings go
//! into SQLite; the embedded dashboard reads them back via `/api/latest`,
//! `/api/series` and `/api/catalog`. The whole thing is one static binary with
//! the UI baked in, meant to sit in a container on the site's router.

mod access;
mod auth;
mod automations;
mod boards;
mod bms;
mod changes;
mod config;
mod db;
mod discovery;
mod displays;
mod energy;
mod eybond;
mod jkble;
mod money;
mod files;
mod inverter;
mod ota;
mod outages;
mod router;
mod sysinfo;
mod telegram;
mod tls;
mod library;
mod tz;
mod usb;
mod wizard;

use axum::{
    extract::{DefaultBodyLimit, Json, Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
    Router,
};
use rusqlite::Connection;
use rust_embed::RustEmbed;
use serde::Deserialize;
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc, Mutex},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

#[derive(Clone)]
struct AppState {
    db: Arc<Mutex<Connection>>,
    /// Optional shared secret; when set, ingest requires header `X-Token`.
    token: Option<String>,
    /// Age→resolution tiers for downsampling, sorted by age.
    tiers: Arc<Vec<db::Tier>>,
    /// Lookback (secs) for the open-ended oldest tier.
    tail: i64,
    /// Hot-reloaded config.json: boards, control rules, UI metadata.
    config: Arc<config::Store>,
    /// Live UI overrides (served before the embedded files).
    static_dir: PathBuf,
    /// Login, sessions, emergency password.
    auth: Arc<auth::Auth>,
    /// Router service user, port forward, public IP.
    access: Arc<access::Access>,
    /// Our certificate's fingerprint and key pin.
    tls: tls::Info,
    ota_busy: Arc<AtomicBool>,
    /// CPU sampler + process start time for /api/system.
    sys: Arc<sysinfo::Sampler>,
    db_path: String,
    retention_days: i64,
    /// Every ingested packet is re-broadcast to open dashboards (SSE).
    bus: tokio::sync::broadcast::Sender<String>,
    /// Automation rules + their runtime state and journal.
    autom: Arc<automations::Engine>,
    tg: Arc<telegram::Store>,
    /// Power outage detector (grid voltage on inverter packets).
    outages: Arc<outages::Detector>,
    /// Daily energy integrator.
    energy: Arc<energy::Energy>,
    /// Boards that announced themselves (setup wizard).
    discovery: Arc<discovery::Discovery>,
    /// Setup wizard draft and state.
    wizard: Arc<wizard::Store>,
    /// Boards in the router's USB (identify, first flash).
    usb: Arc<usb::Usb>,
    /// The inverter through its stock Wi-Fi stick, when configured.
    eybond: Arc<eybond::Live>,
    /// JK BMS over this machine's Bluetooth, when configured.
    jkble: Arc<jkble::Live>,
}

#[derive(RustEmbed)]
#[folder = "static/"]
struct Assets;

pub(crate) fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let db_path = env("SOLARBOX_DB", "solarbox.db");
    let addr = env("SOLARBOX_ADDR", "0.0.0.0:8080");
    // Hard delete is off by default — tiered compaction is the size control.
    let retention_days: i64 = env("SOLARBOX_RETENTION_DAYS", "0").parse().unwrap_or(0);
    let token = std::env::var("SOLARBOX_TOKEN").ok().filter(|s| !s.is_empty());
    let tiers: Vec<db::Tier> = std::env::var("SOLARBOX_TIERS")
        .ok()
        .and_then(|s| parse_tiers(&s))
        .unwrap_or_else(default_tiers);
    let compact_every = parse_dur(&env("SOLARBOX_COMPACT_EVERY", "1h")).unwrap_or(3_600).max(60);
    let tail = parse_dur(&env("SOLARBOX_COMPACT_TAIL", "2d")).unwrap_or(172_800);
    // Safety net for the router's flash: oldest history goes first past this.
    let max_db: i64 = env("SOLARBOX_MAX_DB_MB", "40").parse::<i64>().unwrap_or(40).max(5) * 1_048_576;

    // New state files (sessions, TLS, router) go here; older ones have their own variables.
    let data_dir = PathBuf::from(env("SOLARBOX_DATA_DIR", "/data"));
    let (tls_cfg, tls_info) = tls::load_or_create(&data_dir).expect("TLS certificate");
    eprintln!("[tls] https on the same port, certificate SHA-256 {}", tls_info.fingerprint);
    let conn = db::open(&db_path).expect("open database");
    let outage_detector = Arc::new(outages::Detector::open(&conn).expect("outages"));
    let db = Arc::new(Mutex::new(conn));
    let tiers = Arc::new(tiers);
    let state = AppState {
        db: db.clone(),
        token: token.clone(),
        tiers: tiers.clone(),
        tail,
        config: Arc::new(config::Store::open(
            PathBuf::from(env("SOLARBOX_CONFIG", "/data/config.json")),
            config::Config::default_with(&env("SOLARBOX_BOARDS", "")),
        )),
        static_dir: PathBuf::from(env("SOLARBOX_STATIC_DIR", "/data/static")),
        auth: Arc::new(auth::Auth::open(&data_dir)),
        access: Arc::new(access::Access::open(&data_dir)),
        tls: tls_info,
        ota_busy: Arc::new(AtomicBool::new(false)),
        sys: Arc::new(sysinfo::Sampler::new()),
        db_path: db_path.clone(),
        retention_days,
        bus: tokio::sync::broadcast::channel(64).0,
        autom: Arc::new(automations::Engine::open(PathBuf::from(env("SOLARBOX_AUTOMATIONS", "/data/automations.json")))),
        tg: Arc::new(telegram::Store::open(PathBuf::from(env("SOLARBOX_SECRETS", "/data/secrets.json")))),
        outages: outage_detector,
        energy: Arc::new(energy::Energy::new()),
        discovery: Arc::new(discovery::Discovery::default()),
        wizard: Arc::new(wizard::Store::open(&data_dir)),
        usb: Arc::new(usb::Usb::default()),
        eybond: Arc::new(eybond::Live::default()),
        jkble: Arc::new(jkble::Live::default()),
    };
    {
        let c = db.lock().unwrap();
        let tz = state.config.get().timezone;
        let _ = energy::init(&c);
        match energy::backfill_ext(&c, &tz) {
            Ok(n) if n > 0 => eprintln!("[energy] rebuilt daily peaks from history ({n} records)"),
            Ok(_) => {}
            Err(e) => eprintln!("[energy] backfill peaks: {e}"),
        }
        match energy::backfill(&c, &tz) {
            Ok(n) if n > 0 => eprintln!("[energy] rebuilt daily totals from history ({n} steps)"),
            Ok(_) => {}
            Err(e) => eprintln!("[energy] backfill: {e}"),
        }
        // after the daily rebuild, which fills the hourly table itself on a fresh install
        match energy::backfill_hourly(&c, &tz) {
            Ok(n) if n > 0 => eprintln!("[energy] rebuilt hourly grid/load from history ({n} steps)"),
            Ok(_) => {}
            Err(e) => eprintln!("[energy] backfill hourly: {e}"),
        }
        let today = energy::day_totals(&c, &tz.day(now()));
        for k in energy::KEYS {
            state.autom.set_value("energy", &format!("{k}_today"), today.get(k).copied().unwrap_or(0.0), now());
        }
    }
    state.autom.attach_db(db.clone());
    // A fresh Solarbox: a one-time link for whoever just installed it (the
    // installer reads it from the router's log).
    if state.wizard.get().state == "new" && state.config.get().boards.is_empty() && state.config.get().eybond.is_none() {
        eprintln!("[setup] first-run link (one use, 1 h): /start?t={}", state.auth.arm_setup());
    }
    telegram::spawn_bot(state.clone());
    eybond::spawn(state.clone());
    jkble::spawn(state.clone());
    access::spawn_watch(state.clone());
    {
        // Hold times / staleness need a clock even without new packets.
        let st = state.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_secs(1)).await;
                for (rule, clear) in st.autom.tick(&st.config.get().timezone) {
                    tokio::spawn(automations::execute(st.clone(), rule, clear));
                }
            }
        });
    }
    {
        let sys = state.sys.clone();
        tokio::spawn(async move {
            loop {
                sys.sample();
                tokio::time::sleep(Duration::from_secs(5)).await;
            }
        });
    }
    let control = format!("{} board(s), ui overrides in {}, router {}", state.config.get().boards.len(),
        state.static_dir.display(),
        router::base().unwrap_or_else(|| "unknown".into()));

    // Background maintenance: tiered downsampling, then optional hard retention.
    {
        let mdb = db.clone();
        let mtiers = tiers.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(10)).await; // let startup settle
            loop {
                {
                    let mut c = mdb.lock().unwrap();
                    match db::compact(&mut c, &mtiers, now(), tail) {
                        Ok(n) if n > 0 => eprintln!("[compact] rewrote {n} rows"),
                        Ok(_) => {}
                        Err(e) => eprintln!("[compact] {e}"),
                    }
                    match db::enforce_cap(&c, max_db) {
                        Ok(n) if n > 0 => eprintln!("[cap] database over limit, dropped {n} oldest points"),
                        Ok(_) => {}
                        Err(e) => eprintln!("[cap] {e}"),
                    }
                    if retention_days > 0 {
                        let cutoff = now() - retention_days * 86_400;
                        if let Ok(n) = db::prune(&c, cutoff) {
                            if n > 0 {
                                eprintln!("[retention] removed {n} rows");
                            }
                        }
                    }
                }
                tokio::time::sleep(Duration::from_secs(compact_every as u64)).await;
            }
        });
    }

    // Plain HTTP: board pushes only; browsers are sent to https.
    let plain = Router::new()
        .route("/api/ingest", post(ingest))
        .route("/healthz", get(|| async { "ok" }))
        .fallback(tls::to_https)
        .with_state(state.clone());
    let app = Router::new()
        .route("/api/ingest", post(ingest))
        .route("/api/latest", get(latest))
        .route("/api/series", get(series))
        .route("/api/stream", get(stream))
        .route("/api/outages", get(outages::list))
        .route("/api/energy", get(energy::api))
        .route("/api/outages/import", post(outages_import))
        .route("/api/outages/:start", axum::routing::delete(outages_delete))
        .route("/api/catalog", get(catalog))
        .route("/api/compact", post(compact_now))
        .route("/api/boards", get(boards::list))
        .route("/api/eybond", get(eybond::api))
        .route("/api/eybond/log", get(eybond::log))
        .route("/api/eybond/search", post(eybond::search))
        .route("/api/eybond/use", post(eybond::use_stick))
        .route("/api/jkble", get(jkble::api))
        .route("/api/discovered", get(discovery::api))
        .route("/api/usb", get(usb::list))
        .route("/api/usb/identify", post(usb::identify_api))
        .route("/api/usb/flash", post(usb::flash_api))
        .route("/api/usb/restart", post(usb::restart))
        .route("/api/usb/wifi", post(usb::wifi_api))
        .route("/api/usb/scan", post(usb::scan_api))
        .route("/api/wizard", get(wizard::get).put(wizard::put))
        .route("/api/wizard/skip", post(wizard::skip))
        .route("/api/wizard/plan", get(wizard::plan_api))
        .route("/api/wizard/apply", post(wizard::apply))
        .route("/api/wizard/emergency", get(wizard::emergency))
        .route("/api/board/:name/ping", get(boards::ping))
        .route("/api/board/:name/entity", get(boards::entity))
        .route("/api/board/:name/action", post(boards::action))
        .route("/api/board/:name/update", post(library::update))
        .route(
            "/api/board/:name/ota",
            post(boards::flash).layer(DefaultBodyLimit::max(8 * 1024 * 1024)),
        )
        .route("/api/admin/check", post(boards::admin_check))
        .route("/api/login", get(auth::login_info).post(auth::login))
        .route("/api/logout", post(auth::logout))
        .route("/start", get(auth::start))
        .route("/api/logout-all", post(auth::logout_all))
        .route("/api/me", get(auth::me))
        .route("/api/inverter", get(inverter::get).post(inverter::set))
        .route("/api/inverter/reread", post(inverter::reread))
        .route("/api/bms", get(bms::get))
        .route("/api/bms/board", get(bms::board))
        .route("/api/bms/calibration", axum::routing::post(bms::set))
        .route("/api/bms/cells_chart", get(bms::cells_chart))
        .route("/api/display", get(displays::api))
        .route("/api/hello", get(displays::hello))
        .route("/api/display/chart", get(displays::chart))
        .route("/api/displays", get(displays::list).post(displays::add))
        .route("/api/displays/:id", axum::routing::delete(displays::remove))
        .route("/api/access", get(access::get))
        .route("/api/access/open", post(access::open))
        .route("/api/access/close", post(access::close))
        .route("/api/access/service", post(access::service))
        .route("/api/config", get(files::get_config).put(files::put_config))
        .route("/api/files", get(files::list))
        .route("/api/system", get(sysinfo::system))
        .route("/api/automations", get(autom_get).put(autom_put))
        .route("/api/automations/:id/run", post(autom_run))
        .route("/api/telegram", get(tg_get).put(tg_put))
        .route("/api/telegram/test", post(tg_test))
        .route("/api/telegram/chats", post(tg_chat_add))
        .route("/api/telegram/chats/:id", axum::routing::delete(tg_chat_del))
        .route("/api/files/:name", axum::routing::put(files::put).delete(files::delete))
        .route("/healthz", get(|| async { "ok" }))
        .route("/", get(|State(st): State<AppState>, h: HeaderMap| async move { files::serve(&st, "index.html", &h) }))
        .route("/*path", get(asset))
        .layer(axum::middleware::from_fn_with_state(state.clone(), auth::gate))
        // gzip for pages and JSON (the live stream is left alone by the default predicate)
        .layer(tower_http::compression::CompressionLayer::new())
        .layer(axum::middleware::from_fn(timing))
        .with_state(state);

    let listener = tokio::net::TcpListener::bind(&addr)
        .await
        .expect("bind address");
    eprintln!(
        "solarbox on {addr}  db={db_path}  retention={retention_days}d  auth={}  {control}",
        if token.is_some() { "token" } else { "open" }
    );
    tls::serve(listener, tls_cfg, app, plain, shutdown()).await;
}

fn env(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

// ---- ingest ---------------------------------------------------------------

#[derive(Deserialize)]
struct Ingest {
    device: String,
    ts: Option<i64>,
    metrics: HashMap<String, f64>,
    /// Self-description of the sending board (type, fw, mac, ip, …).
    #[serde(default)]
    board: Option<serde_json::Value>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum IngestBody {
    One(Ingest),
    Many(Vec<Ingest>),
}

async fn ingest(State(st): State<AppState>, headers: HeaderMap, Json(body): Json<IngestBody>) -> Response {
    if let Some(tok) = &st.token {
        let ok = headers
            .get("x-token")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == tok)
            .unwrap_or(false);
        if !ok {
            return (StatusCode::UNAUTHORIZED, "bad token").into_response();
        }
    }

    let items = match body {
        IngestBody::One(x) => vec![x],
        IngestBody::Many(v) => v,
    };

    let mut stored = 0usize;
    {
        let mut c = st.db.lock().unwrap();
        for it in &items {
            let ts = it.ts.unwrap_or_else(now);
            if let Some(b) = &it.board {
                st.discovery.note(&it.device, b, ts);
                discovery::follow_ip(&st, b);
            }
            match store(&st, &mut c, &it.device, ts, &it.metrics) {
                Ok(n) => stored += n,
                Err(e) => {
                    eprintln!("[ingest] {e}");
                    return (StatusCode::INTERNAL_SERVER_ERROR, "db error").into_response();
                }
            }
        }
    }
    Json(serde_json::json!({ "ok": true, "stored": stored })).into_response()
}

/// One packet of readings, from a board or the Eybond stick: stored, then
/// outages, live dashboards, energy, peaks and automations see it.
pub(crate) fn store(st: &AppState, c: &mut Connection, device: &str, ts: i64, metrics: &HashMap<String, f64>) -> rusqlite::Result<usize> {
    let n = db::insert(c, device, ts, metrics)?;
    if device == "inverter" {
        if let Some(gv) = metrics.get("grid_v") {
            match st.outages.feed(c, ts, *gv, st.autom.value("bms", "soc")) {
                Ok(Some(true)) => eprintln!("[outages] grid lost"),
                Ok(Some(false)) => eprintln!("[outages] grid back"),
                Ok(None) => {}
                Err(e) => eprintln!("[outages] {e}"),
            }
        }
    }
    // Nobody listening is fine (send only fails without receivers).
    let _ = st.bus.send(serde_json::json!({ "device": device, "ts": ts, "metrics": metrics }).to_string());
    let tz = st.config.get().timezone;
    let recs = st.energy.extremes(device, ts, metrics, &tz);
    if !recs.is_empty() {
        if let Err(e) = energy::store_ext(c, &recs) {
            eprintln!("[energy] peaks: {e}");
        }
    }
    let deltas = st.energy.feed(device, ts, metrics, &tz);
    if !deltas.is_empty() {
        if let Err(e) = energy::store(c, &deltas) {
            eprintln!("[energy] {e}");
        }
        let today = energy::day_totals(c, &tz.day(now()));
        for k in energy::KEYS {
            st.autom.set_value("energy", &format!("{k}_today"), today.get(k).copied().unwrap_or(0.0), ts);
        }
    }
    for (rule, clear) in st.autom.on_packet(device, ts, metrics) {
        tokio::spawn(automations::execute(st.clone(), rule, clear));
    }
    Ok(n)
}

/// Force a compaction pass now (same work the background task does).
async fn compact_now(State(st): State<AppState>, headers: HeaderMap) -> Response {
    if let Some(tok) = &st.token {
        let ok = headers
            .get("x-token")
            .and_then(|v| v.to_str().ok())
            .map(|v| v == tok)
            .unwrap_or(false);
        if !ok {
            return (StatusCode::UNAUTHORIZED, "bad token").into_response();
        }
    }
    let res = {
        let mut c = st.db.lock().unwrap();
        db::compact(&mut c, &st.tiers, now(), st.tail)
    };
    match res {
        Ok(n) => Json(serde_json::json!({ "ok": true, "rewrote": n })).into_response(),
        Err(e) => {
            eprintln!("[compact] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "db error").into_response()
        }
    }
}

// ---- tier config parsing --------------------------------------------------

/// Parse a duration like `20`, `20s`, `5m`, `6h`, `2d` into seconds.
fn parse_dur(s: &str) -> Option<i64> {
    let s = s.trim();
    let last = s.chars().last()?;
    let (num, mul) = match last {
        's' => (&s[..s.len() - 1], 1),
        'm' => (&s[..s.len() - 1], 60),
        'h' => (&s[..s.len() - 1], 3600),
        'd' => (&s[..s.len() - 1], 86_400),
        _ => (s, 1),
    };
    num.trim().parse::<i64>().ok().map(|n| n * mul)
}

/// Default scheme: today 20s, then 1m, 5m, 10m, 15m, 20m, 25m by day, cap 30m.
fn default_tiers() -> Vec<db::Tier> {
    [
        (0, 20),
        (86_400, 60),
        (172_800, 300),
        (259_200, 600),
        (345_600, 900),
        (432_000, 1200),
        (518_400, 1500),
        (604_800, 1800),
    ]
    .iter()
    .map(|&(min_age, res)| db::Tier { min_age, res })
    .collect()
}

/// Parse `SOLARBOX_TIERS="0:20s,1d:1m,2d:5m,..."` (age:resolution, comma-sep).
fn parse_tiers(s: &str) -> Option<Vec<db::Tier>> {
    let mut v = Vec::new();
    for part in s.split(',') {
        let part = part.trim();
        if part.is_empty() {
            continue;
        }
        let (a, r) = part.split_once(':')?;
        v.push(db::Tier {
            min_age: parse_dur(a)?,
            res: parse_dur(r)?,
        });
    }
    if v.is_empty() {
        return None;
    }
    v.sort_by_key(|t| t.min_age);
    Some(v)
}

// ---- automations ----------------------------------------------------------

fn admin_header(st: &AppState, h: &HeaderMap) -> bool {
    st.auth.user(h).is_some()
}

async fn autom_get(State(st): State<AppState>, h: HeaderMap) -> Response {
    if !admin_header(&st, &h) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "error": "нужно войти" }))).into_response();
    }
    Json(st.autom.snapshot()).into_response()
}

async fn autom_put(State(st): State<AppState>, h: HeaderMap, body: String) -> Response {
    if !admin_header(&st, &h) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "error": "нужно войти" }))).into_response();
    }
    let before = st.autom.rules();
    match st.autom.save(&body) {
        Ok(n) => {
            let diff = changes::rules_diff(&before, &st.autom.rules());
            if !diff.is_empty() {
                changes::notify(&st, format!("Автоматизации:\n{diff}"), changes::By::Dashboard);
            }
            Json(serde_json::json!({ "ok": true, "rules": n })).into_response()
        }
        Err(e) => (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
    }
}

/// Run a rule's actions now (test button), regardless of its condition.
async fn autom_run(State(st): State<AppState>, Path(id): Path<String>, h: HeaderMap) -> Response {
    if !admin_header(&st, &h) {
        return (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "error": "нужно войти" }))).into_response();
    }
    match st.autom.rule(&id) {
        Some(r) => {
            st.autom.log(&r.name, "ручной запуск");
            tokio::spawn(automations::execute(st.clone(), r, false));
            Json(serde_json::json!({ "ok": true })).into_response()
        }
        None => (StatusCode::NOT_FOUND, Json(serde_json::json!({ "ok": false, "error": "no such rule" }))).into_response(),
    }
}

// ---- telegram ---------------------------------------------------------------

fn need_admin() -> Response {
    (StatusCode::UNAUTHORIZED, Json(serde_json::json!({ "ok": false, "error": "нужно войти" }))).into_response()
}

/// Telegram status (the token itself is never returned): bot, people, pending requests.
async fn tg_get(State(st): State<AppState>, h: HeaderMap) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    let t = st.tg.get();
    Json(serde_json::json!({
        "token_set": t.is_some(),
        "bot": t.as_ref().and_then(|t| t.bot.clone()),
        "notify_changes": t.as_ref().map(|t| t.notify_changes).unwrap_or(true),
        "notify_access": t.as_ref().map(|t| t.notify_access).unwrap_or(true),
        "chats": t.map(|t| t.chats).unwrap_or_default(),
        "pending": st.tg.pending(),
    }))
    .into_response()
}

#[derive(Deserialize)]
struct TgBody { token: Option<String>, #[serde(default)] disable: bool, notify_changes: Option<bool>, notify_access: Option<bool> }

/// Save a bot token (validated via getMe, command menu registered), or
/// `{"disable": true}` to forget everything.
async fn tg_put(State(st): State<AppState>, h: HeaderMap, Json(b): Json<TgBody>) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    if b.disable {
        return match st.tg.set(None) {
            Ok(_) => Json(serde_json::json!({ "ok": true })).into_response(),
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
        };
    }
    if let (Some(on), None) = (b.notify_access, &b.token) {
        let Some(mut t) = st.tg.get() else {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "сначала токен бота" }))).into_response();
        };
        t.notify_access = on;
        return match st.tg.set(Some(t)) {
            Ok(_) => {
                changes::notify(&st, format!("Уведомления о входах и доступе {}", if on { "включены" } else { "выключены" }), changes::By::Dashboard);
                Json(serde_json::json!({ "ok": true })).into_response()
            }
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
        };
    }
    if let (Some(on), None) = (b.notify_changes, &b.token) {
        let Some(mut t) = st.tg.get() else {
            return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "сначала токен бота" }))).into_response();
        };
        // Announce switching off while it is still on, switching on once it is.
        if !on { changes::notify(&st, "Уведомления об изменениях настроек выключены".into(), changes::By::Dashboard); }
        t.notify_changes = on;
        return match st.tg.set(Some(t)) {
            Ok(_) => {
                if on { changes::notify(&st, "Уведомления об изменениях настроек включены".into(), changes::By::Dashboard); }
                Json(serde_json::json!({ "ok": true })).into_response()
            }
            Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
        };
    }
    let Some(token) = b.token.map(|t| t.trim().to_string()).filter(|t| !t.is_empty()) else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "нужен токен бота" }))).into_response();
    };
    let tk = token.clone();
    let bot = match tokio::task::spawn_blocking(move || telegram::setup_bot(&tk)).await {
        Ok(Ok(u)) => u,
        Ok(Err(e)) => return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": format!("токен не подошёл: {e}") }))).into_response(),
        Err(e) => return (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e.to_string() }))).into_response(),
    };
    let prev = st.tg.get();
    let mut tg = telegram::Tg::default();
    tg.token = token;
    tg.chats = prev.as_ref().map(|t| t.chats.clone()).unwrap_or_default();
    tg.notify_changes = prev.as_ref().map(|t| t.notify_changes).unwrap_or(true);
    tg.notify_access = prev.as_ref().map(|t| t.notify_access).unwrap_or(true);
    tg.bot = Some(bot.clone());
    match st.tg.set(Some(tg)) {
        Ok(_) => {
            changes::notify(&st, format!("Telegram: подключён бот @{bot}"), changes::By::Dashboard);
            Json(serde_json::json!({ "ok": true, "bot": bot })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
    }
}

#[derive(Deserialize)]
struct ChatAdd { id: String }

/// Allow a chat: from the pending requests, or any chat id (name looked up).
async fn tg_chat_add(State(st): State<AppState>, h: HeaderMap, Json(b): Json<ChatAdd>) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    let Some(mut t) = st.tg.get() else {
        return (StatusCode::BAD_REQUEST, Json(serde_json::json!({ "ok": false, "error": "сначала токен бота" }))).into_response();
    };
    let id = b.id.trim().to_string();
    if id.is_empty() || t.chats.iter().any(|c| c.id == id) {
        return Json(serde_json::json!({ "ok": true, "note": "уже в списке" })).into_response();
    }
    let chat = match st.tg.take_pending(&id) {
        Some(c) => c,
        None => {
            let (tk, i) = (t.token.clone(), id.clone());
            tokio::task::spawn_blocking(move || telegram::chat_info(&tk, &i)).await.ok().flatten()
                .unwrap_or(telegram::Chat { id: id.clone(), name: String::new(), username: None })
        }
    };
    t.chats.push(chat.clone());
    match st.tg.set(Some(t)) {
        Ok(_) => {
            let who = if chat.name.is_empty() { chat.id.clone() } else { chat.name.clone() };
            changes::notify(&st, format!("Telegram: добавлен получатель {who}"), changes::By::Dashboard);
            Json(serde_json::json!({ "ok": true, "chat": chat })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn tg_chat_del(State(st): State<AppState>, Path(id): Path<String>, h: HeaderMap) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    let Some(mut t) = st.tg.get() else { return Json(serde_json::json!({ "ok": true })).into_response() };
    if let Some(c) = t.chats.iter().find(|c| c.id == id) {
        // Sent before removal, so the person being removed sees it too.
        let who = if c.name.is_empty() { c.id.clone() } else { c.name.clone() };
        changes::notify(&st, format!("Telegram: удалён получатель {who}"), changes::By::Dashboard);
    }
    t.chats.retain(|c| c.id != id);
    match st.tg.set(Some(t)) {
        Ok(_) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
    }
}

async fn tg_test(State(st): State<AppState>, h: HeaderMap) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    match telegram::send(&st, "✅ solarbox на связи".into()).await {
        Ok(_) => Json(serde_json::json!({ "ok": true })).into_response(),
        Err(e) => (StatusCode::BAD_GATEWAY, Json(serde_json::json!({ "ok": false, "error": e }))).into_response(),
    }
}

/// Admin: add past outages `[[start, secs], ...]` (e.g. from the board's log).
async fn outages_import(State(st): State<AppState>, h: HeaderMap, Json(items): Json<Vec<(i64, i64)>>) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    let r = { let c = st.db.lock().unwrap(); outages::import(&c, &items) };
    match r {
        Ok(n) => {
            if n > 0 { changes::notify(&st, format!("Отключения света: добавлено {n} из журнала платы"), changes::By::Dashboard); }
            Json(serde_json::json!({ "ok": true, "added": n })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

/// Admin: remove an outage (e.g. a deliberate test) by its start timestamp.
async fn outages_delete(State(st): State<AppState>, Path(start): Path<i64>, h: HeaderMap) -> Response {
    if !admin_header(&st, &h) { return need_admin(); }
    let r = { let c = st.db.lock().unwrap(); st.outages.delete(&c, start) };
    match r {
        Ok(n) => {
            if n > 0 {
                let tz = st.config.get().timezone;
                let l = tz.local(start);
                let when = format!("{} {:02}:{:02}", tz.day(start), l.rem_euclid(86_400) / 3600, l.rem_euclid(3600) / 60);
                changes::notify(&st, format!("Отключения света: удалена запись от {when}"), changes::By::Dashboard);
            }
            Json(serde_json::json!({ "ok": true, "deleted": n })).into_response()
        }
        Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(serde_json::json!({ "ok": false, "error": e.to_string() }))).into_response(),
    }
}

// ---- live stream ----------------------------------------------------------

/// Server-sent events: one `data:` line per ingested packet, as it arrives.
async fn stream(
    State(st): State<AppState>,
) -> axum::response::sse::Sse<impl tokio_stream::Stream<Item = Result<axum::response::sse::Event, std::convert::Infallible>>> {
    use axum::response::sse::{Event, KeepAlive, Sse};
    use tokio_stream::{wrappers::BroadcastStream, StreamExt};
    let s = BroadcastStream::new(st.bus.subscribe())
        .filter_map(|m| m.ok().map(|j| Ok(Event::default().data(j))));
    Sse::new(s).keep_alive(KeepAlive::new().interval(Duration::from_secs(15)))
}

// ---- reads ----------------------------------------------------------------

async fn latest(State(st): State<AppState>) -> Response {
    let rows = {
        let c = st.db.lock().unwrap();
        db::catalog(&c)
    };
    match rows {
        Ok(rows) => {
            let mut out = serde_json::Map::new();
            for (device, metric, value, ts) in rows {
                let dev = out
                    .entry(device)
                    .or_insert_with(|| serde_json::json!({}))
                    .as_object_mut()
                    .unwrap();
                dev.insert(metric, serde_json::json!({ "v": value, "ts": ts }));
            }
            Json(serde_json::Value::Object(out)).into_response()
        }
        Err(e) => {
            eprintln!("[latest] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "db error").into_response()
        }
    }
}

async fn catalog(State(st): State<AppState>) -> Response {
    let rows = {
        let c = st.db.lock().unwrap();
        db::catalog(&c)
    };
    match rows {
        Ok(rows) => {
            let list: Vec<_> = rows
                .into_iter()
                .map(|(d, m, _v, ts)| serde_json::json!({ "device": d, "metric": m, "ts": ts }))
                .collect();
            Json(serde_json::json!({ "items": list })).into_response()
        }
        Err(e) => {
            eprintln!("[catalog] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "db error").into_response()
        }
    }
}

#[derive(Deserialize)]
struct SeriesQ {
    device: String,
    metric: String,
    from: Option<i64>,
    to: Option<i64>,
    points: Option<i64>,
}

async fn series(State(st): State<AppState>, Query(q): Query<SeriesQ>) -> Response {
    let to = q.to.unwrap_or_else(now);
    let from = q.from.unwrap_or(to - 86_400);
    let pts = q.points.unwrap_or(600).clamp(10, 5000);
    let res = {
        let c = st.db.lock().unwrap();
        db::series(&c, &q.device, &q.metric, from, to, pts)
    };
    match res {
        Ok((ts, v)) => Json(serde_json::json!({ "ts": ts, "v": v })).into_response(),
        Err(e) => {
            eprintln!("[series] {e}");
            (StatusCode::INTERNAL_SERVER_ERROR, "db error").into_response()
        }
    }
}

// ---- static dashboard (volume overrides, then embedded) -------------------

async fn asset(State(st): State<AppState>, Path(path): Path<String>, h: HeaderMap) -> Response {
    files::serve(&st, &path, &h)
}

/// Requests that are slow, and every chart-data request, go to the log with
/// their time: to see what a remote phone actually gets.
async fn timing(req: axum::extract::Request, next: axum::middleware::Next) -> Response {
    let what = format!("{} {}", req.method(), req.uri());
    let ua = req.headers().get(axum::http::header::USER_AGENT).and_then(|v| v.to_str().ok()).unwrap_or("").to_string();
    let t = std::time::Instant::now();
    let r = next.run(req).await;
    let ms = t.elapsed().as_millis();
    let phone = std::env::var("SOLARBOX_LOG_PHONE").is_ok() && (ua.contains("Android") || ua.contains("iPhone"));
    if (ms >= 300 || phone || what.contains("/api/series")) && !what.contains("/api/stream") {
        let who = if ua.contains("Android") { "android" } else if ua.contains("iPhone") { "iphone" } else if ua.contains("Mac OS") { "mac" } else { "other" };
        eprintln!("[http] {what} -> {} in {ms} ms ({who})", r.status().as_u16());
    }
    r
}

async fn shutdown() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut term = signal(SignalKind::terminate()).expect("sigterm");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = term.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
    eprintln!("shutting down");
}
