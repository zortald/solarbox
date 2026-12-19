//! The inverter (PI30 protocol, board "inverter") in plain terms: its mode,
//! priorities, settings and flags, parsed from the board's raw QPIRI / QFLAG,
//! and changes by setting id — the command is built and checked here, then
//! sent through the board's whitelisted entities, and the answer waits until
//! the inverter itself reports the new value. One place for the web page and
//! native clients alike.

use crate::{boards, eybond, AppState};
use axum::{
    extract::{Json, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

const BOARD: &str = "inverter";
const P: &str = "inverter ";

/// Device mode letter → (text, kind for colour).
const MODES: [(&str, &str, &str); 6] = [
    ("P", "Включение", ""),
    ("S", "Ожидание", ""),
    ("L", "От сети", "grid"),
    ("B", "От батареи", "batt"),
    ("F", "Авария", "bad"),
    ("H", "Энергосбережение", ""),
];
/// Output source priority: (value, switch, text).
const OUT: [(&str, &str, &str); 3] = [
    ("utility", "output_source_priority_utility", "Сеть"),
    ("solar", "output_source_priority_solar", "Солнце"),
    ("battery", "output_source_priority_battery", "Батарея (SBU)"),
];
/// Settable QFLAG flags.
const FLAGS: [(char, &str); 8] = [
    ('a', "Звуковой сигнал"),
    ('b', "Байпас при перегрузке"),
    ('k', "Возврат экрана через 1 мин"),
    ('u', "Авторестарт после перегрузки"),
    ('v', "Авторестарт после перегрева"),
    ('x', "Подсветка экрана"),
    ('y', "Сигнал при пропадании сети"),
    ('z', "Запись кодов ошибок"),
];

enum Kind {
    /// (value, text)
    Pick(Vec<(String, String)>),
    /// min, max, step, unit
    Num(f64, f64, f64, &'static str),
}

struct Setting {
    id: &'static str,
    label: &'static str,
    /// QPIRI field index.
    field: usize,
    kind: Kind,
}

fn pick(xs: &[(&str, &str)]) -> Kind {
    Kind::Pick(xs.iter().map(|(v, t)| (v.to_string(), t.to_string())).collect())
}
fn amps(xs: &[u32]) -> Kind {
    Kind::Pick(xs.iter().map(|a| (a.to_string(), format!("{a} А"))).collect())
}

fn settings() -> Vec<Setting> {
    vec![
        Setting { id: "pcp", label: "Приоритет заряда", field: 17, kind: pick(&[("0", "Сначала сеть"), ("1", "Сначала солнце"), ("2", "Солнце + сеть"), ("3", "Только солнце")]) },
        Setting { id: "pgr", label: "Диапазон входа", field: 15, kind: pick(&[("0", "Бытовой (90–280 В)"), ("1", "ИБП (170–280 В)")]) },
        Setting {
            id: "pbt",
            label: "Тип батареи",
            field: 12,
            kind: pick(&[("0", "AGM"), ("1", "Заливная"), ("2", "Пользовательская"), ("3", "Pylontech"), ("4", "Shinheung"), ("5", "Weco"), ("6", "Soltaro"), ("7", "BAK"), ("8", "Lib"), ("9", "Lic")]),
        },
        Setting { id: "much", label: "Макс. ток заряда от сети", field: 13, kind: amps(&[2, 10, 20, 30, 40, 50, 60, 70, 80]) },
        Setting { id: "mch", label: "Макс. общий ток заряда", field: 14, kind: amps(&[10, 20, 30, 40, 50, 60, 70, 80, 90, 100, 110, 120]) },
        Setting { id: "pbcv", label: "Возврат на сеть", field: 8, kind: Kind::Num(22.0, 25.5, 0.5, "В") },
        Setting { id: "pbdv", label: "Возврат на батарею (0 = полный заряд)", field: 22, kind: Kind::Num(0.0, 29.0, 0.5, "В") },
        Setting { id: "psdv", label: "Отсечка батареи", field: 9, kind: Kind::Num(20.0, 24.0, 0.1, "В") },
        Setting { id: "pcvv", label: "Напряжение заряда (bulk/CV)", field: 10, kind: Kind::Num(24.0, 29.2, 0.1, "В") },
        Setting { id: "pbft", label: "Напряжение поддержки (float)", field: 11, kind: Kind::Num(24.0, 29.2, 0.1, "В") },
        Setting { id: "freq", label: "Выходная частота", field: 3, kind: pick(&[("50", "50 Гц"), ("60", "60 Гц")]) },
    ]
}

/// QPIRI fields ("(230.0 21.7 …" → ["230.0", "21.7", …]).
fn fields(qpiri: &str) -> Vec<&str> {
    qpiri.trim_start_matches('(').split_whitespace().collect()
}

/// Current value of a setting as its option value / number text.
fn current(s: &Setting, q: &[&str]) -> Option<String> {
    let raw = *q.get(s.field)?;
    Some(match (&s.kind, s.id) {
        (_, "freq") => format!("{}", raw.parse::<f64>().ok()?.round()),
        (Kind::Pick(_), _) => raw.parse::<u32>().ok()?.to_string(),
        (Kind::Num(..), _) => raw.to_string(),
    })
}

/// QFLAG "(EakxyzDbjuv" → flag → on.
fn flags(qflag: &str) -> Vec<(char, bool)> {
    let f: Vec<char> = qflag.trim_start_matches('(').chars().collect();
    let e = f.iter().position(|c| *c == 'E');
    let d = f.iter().position(|c| *c == 'D');
    f.iter()
        .enumerate()
        .filter(|(_, c)| **c != 'E' && **c != 'D')
        .map(|(i, c)| (*c, e.is_some_and(|e| i > e && d.map_or(true, |d| d < e || i < d))))
        .collect()
}

fn same(a: &str, b: &str) -> bool {
    match (a.parse::<f64>(), b.parse::<f64>()) {
        (Ok(x), Ok(y)) => (x - y).abs() < 0.05,
        _ => a == b,
    }
}

/// PI30 command(s) for a setting value, checked against its options/range.
/// Several commands = alternatives for different firmware, tried in order.
fn commands(s: &Setting, v: &str) -> Result<Vec<String>, String> {
    match &s.kind {
        Kind::Pick(opts) => {
            if !opts.iter().any(|(o, _)| o == v) {
                return Err(format!("{}: нет такого варианта «{v}»", s.label));
            }
            let n: u32 = v.parse().map_err(|_| "bad value".to_string())?;
            Ok(match s.id {
                "pcp" => vec![format!("PCP{n:02}")],
                "pgr" => vec![format!("PGR{n:02}")],
                "pbt" => vec![format!("PBT{n:02}")],
                "much" => vec![format!("MUCHGC0{n:02}")],
                "mch" => vec![format!("MNCHGC0{n:03}"), format!("MCHGC{n:03}")],
                "freq" => vec![format!("F{n}")],
                _ => unreachable!(),
            })
        }
        Kind::Num(min, max, step, _) => {
            let x: f64 = v.trim().replace(',', ".").parse().map_err(|_| format!("{}: нужно число", s.label))?;
            if !(x >= *min - 1e-9 && x <= *max + 1e-9) {
                return Err(format!("{}: нужно от {min} до {max}", s.label));
            }
            let x = (x / step).round() * step;
            Ok(vec![match s.id {
                "pbdv" => format!("PBDV{:04.1}", x),
                id => format!("{}{x:.1}", id.to_uppercase()),
            }])
        }
    }
}

fn text(s: &Setting, v: &str) -> String {
    match &s.kind {
        Kind::Pick(o) => o.iter().find(|(x, _)| x == v).map(|(_, t)| t.clone()).unwrap_or_else(|| v.to_string()),
        Kind::Num(.., unit) => format!("{v} {unit}"),
    }
}

/// What the board reports, raw.
#[derive(Default, Clone)]
struct Raw {
    /// When the settings were read (stick only; a board is read live).
    read_at: Option<i64>,
    qpiri: Option<String>,
    qflag: Option<String>,
    mode: Option<String>,
    out: [Option<bool>; 3],
    pv_balance: Option<bool>,
}

/// `brief`: only what the main page's «Режим работы» shows (mode, QPIRI,
/// output priority) — the same five reads it always made.
async fn read(st: &AppState, brief: bool) -> Raw {
    if eybond::active(st) {
        return from_stick(&st.eybond.snapshot());
    }
    let s = |v: Option<Value>| v.and_then(|v| v.as_str().map(String::from));
    let b = |v: Option<Value>| v.and_then(|v| v.as_bool());
    let e = |p: String| async move { boards::value(st, BOARD, &p).await };
    let opt = |p: String| async move { if brief { None } else { e(p).await } };
    let (qpiri, qflag, mode, o0, o1, o2, pvb) = tokio::join!(
        e(format!("text_sensor/{P}raw qpiri")),
        opt(format!("text_sensor/{P}raw qflag")),
        e(format!("text_sensor/{P}device_mode")),
        e(format!("switch/{P}{}", OUT[0].1)),
        e(format!("switch/{P}{}", OUT[1].1)),
        e(format!("switch/{P}{}", OUT[2].1)),
        opt(format!("switch/{P}pv_power_balance")),
    );
    Raw { qpiri: s(qpiri), qflag: s(qflag), mode: s(mode), out: [b(o0), b(o1), b(o2)], pv_balance: b(pvb), read_at: Some(crate::now()) }
}

/// The same picture from the stick's last QPIRI / QFLAG / QMOD. Output
/// priority is QPIRI field 16 (0 utility, 1 solar, 2 SBU), as the board's
/// switches show it; PV power balance isn't read this way.
fn from_stick(s: &eybond::Snapshot) -> Raw {
    // The stick drops and comes back (up to ~30 s): what it last said holds
    // for two minutes, so the page doesn't flicker to «no link» meanwhile.
    let live = s.since.is_some() || s.last.is_some_and(|t| crate::now() - t < 120);
    let pick = |v: &Option<String>| if live { v.clone() } else { None };
    let qpiri = pick(&s.qpiri);
    let pop = qpiri.as_deref().map(fields).and_then(|q| q.get(16).and_then(|x| x.parse::<usize>().ok()));
    let out = std::array::from_fn(|i| pop.map(|p| p == i));
    Raw { qpiri, qflag: pick(&s.qflag), mode: pick(&s.mode), out, pv_balance: None, read_at: s.rated_at }
}

fn state(r: &Raw) -> Value {
    let q = r.qpiri.as_deref().map(fields).unwrap_or_default();
    let have_q = q.len() >= 20;
    let mode = MODES.iter().find(|m| Some(m.0) == r.mode.as_deref());
    let out = OUT.iter().zip(&r.out).find(|(_, on)| **on == Some(true)).map(|(o, _)| o.0);
    let set: Vec<Value> = settings()
        .iter()
        .map(|s| {
            let cur = if have_q { current(s, &q) } else { None };
            let mut o = json!({ "id": s.id, "label": s.label, "value": cur, "text": cur.as_deref().map(|c| text(s, c)) });
            match &s.kind {
                Kind::Pick(opts) => o["options"] = json!(opts.iter().map(|(v, t)| [v, t]).collect::<Vec<_>>()),
                Kind::Num(min, max, step, unit) => {
                    o["min"] = json!(min);
                    o["max"] = json!(max);
                    o["step"] = json!(step);
                    o["unit"] = json!(unit);
                }
            }
            o
        })
        .collect();
    let fl = r.qflag.as_deref().map(flags).unwrap_or_default();
    json!({
        "ok": r.mode.is_some(),
        "mode": r.mode,
        "mode_text": mode.map(|m| m.1).or(r.mode.as_deref()),
        "mode_kind": mode.map(|m| m.2).unwrap_or(""),
        "output_priority": out,
        "output_options": OUT.iter().map(|o| [o.0, o.2]).collect::<Vec<_>>(),
        "settings": if have_q { json!(set) } else { json!([]) },
        "flags": FLAGS.iter().map(|(c, l)| json!({ "id": c.to_string(), "label": l, "on": fl.iter().find(|f| f.0 == *c).map(|f| f.1) })).collect::<Vec<_>>(),
        "pv_power_balance": r.pv_balance,
        "raw": { "qpiri": r.qpiri, "qflag": r.qflag },
        "read_at": r.read_at,
    })
}

#[derive(Deserialize)]
pub struct GetQ {
    #[serde(default)]
    brief: Option<String>,
}

/// GET /api/inverter[?brief=1] — read from the board on request, as the page always did.
pub async fn get(State(st): State<AppState>, axum::extract::Query(q): axum::extract::Query<GetQ>) -> Response {
    Json(state(&read(&st, q.brief.is_some()).await)).into_response()
}

/// POST /api/inverter/reread — read settings and mode now (the stick
/// otherwise re-reads them every 30 minutes; a board is always read live).
pub async fn reread(State(st): State<AppState>) -> Response {
    if eybond::active(&st) {
        if let Err(e) = eybond::command(&st, eybond::REREAD).await {
            return bad(StatusCode::BAD_GATEWAY, e);
        }
    }
    Json(json!({ "ok": true, "state": state(&read(&st, false).await) })).into_response()
}

#[derive(Deserialize)]
pub struct SetBody {
    /// A setting id, "output_priority", "pv_power_balance" or "flag_<letter>".
    id: String,
    /// Option value / number; "on"/"off" for flags and pv_power_balance.
    value: String,
}

static BUSY: AtomicBool = AtomicBool::new(false);

fn bad(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "ok": false, "error": msg.into() }))).into_response()
}

/// POST /api/inverter {id, value}: send, then wait (up to ≈18 s per command)
/// until the inverter reports the new value. Returns the fresh state.
pub async fn set(State(st): State<AppState>, Json(b): Json<SetBody>) -> Response {
    let on = |v: &str| match v {
        "on" | "true" | "1" => Some(true),
        "off" | "false" | "0" => Some(false),
        _ => None,
    };
    // (path, action, value) per alternative, and how to see it took effect.
    type Check = Box<dyn Fn(&Raw) -> bool + Send + Sync>;
    let (sends, check): (Vec<(String, &str, Option<String>)>, Check) = match b.id.as_str() {
        "output_priority" => {
            let Some(i) = OUT.iter().position(|o| o.0 == b.value) else { return bad(StatusCode::BAD_REQUEST, "output_priority: utility, solar или battery") };
            (vec![(format!("switch/{P}{}", OUT[i].1), "turn_on", Some(format!("POP{i:02}")))], Box::new(move |r: &Raw| r.out[i] == Some(true)))
        }
        "pv_power_balance" => {
            let Some(x) = on(&b.value) else { return bad(StatusCode::BAD_REQUEST, "value: on или off") };
            (vec![(format!("switch/{P}pv_power_balance"), if x { "turn_on" } else { "turn_off" }, None)], Box::new(move |r: &Raw| r.pv_balance == Some(x)))
        }
        id if id.starts_with("flag_") => {
            let c = id[5..].chars().next().unwrap_or(' ');
            if id.len() != 6 || !FLAGS.iter().any(|f| f.0 == c) {
                return bad(StatusCode::BAD_REQUEST, "нет такого флага");
            }
            let Some(x) = on(&b.value) else { return bad(StatusCode::BAD_REQUEST, "value: on или off") };
            let cmd = format!("{}{c}", if x { "PE" } else { "PD" });
            (vec![(format!("text/{P}command"), "set", Some(cmd))], Box::new(move |r: &Raw| r.qflag.as_deref().map(flags).unwrap_or_default().iter().any(|f| f.0 == c && f.1 == x)))
        }
        id => {
            let all = settings();
            let Some(s) = all.into_iter().find(|s| s.id == id) else { return bad(StatusCode::BAD_REQUEST, "нет такой настройки") };
            let cmds = match commands(&s, &b.value) {
                Ok(c) => c,
                Err(e) => return bad(StatusCode::BAD_REQUEST, e),
            };
            let want = match &s.kind {
                Kind::Pick(_) => b.value.clone(),
                Kind::Num(_, _, step, _) => {
                    let x: f64 = b.value.trim().replace(',', ".").parse().unwrap_or(0.0);
                    format!("{}", (x / step).round() * step)
                }
            };
            let sends = cmds.into_iter().map(|c| (format!("text/{P}command"), "set", Some(c))).collect();
            (sends, Box::new(move |r: &Raw| {
                let q = r.qpiri.as_deref().map(fields).unwrap_or_default();
                q.len() >= 20 && current(&s, &q).is_some_and(|c| same(&c, &want))
            }))
        }
    };
    if BUSY.swap(true, Ordering::SeqCst) {
        return bad(StatusCode::CONFLICT, "предыдущая команда инвертору ещё выполняется");
    }
    // Run detached: if the client goes away mid-wait (a phone on mobile data),
    // axum drops this handler — the command sequence still finishes, and the
    // guard frees BUSY whatever happens (drop, error or panic).
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::SeqCst);
        }
    }
    let task = tokio::spawn(async move {
        let _release = Release;
        let stick = eybond::active(&st);
        for (path, action, value) in &sends {
            if stick {
                // Through the stick the PI30 command itself goes out; the
                // switches' value slot carries it (POP0n for output priority).
                let Some(cmd) = value.as_deref() else { return Err("через стик эта настройка недоступна".to_string()) };
                if !cmd.starts_with("POP") && !st.config.get().allows(BOARD, "text", &format!("{P}command"), "set", Some(cmd)) {
                    return Err(format!("команда {cmd} не разрешена"));
                }
                match eybond::command(&st, cmd).await? {
                    a if a == "ACK" => {}
                    a if a == "NAK" => continue, // another format may be the one this firmware takes
                    a => return Err(format!("инвертор ответил «{a}»")),
                }
            } else {
                let v = if *action == "set" { value.as_deref() } else { None };
                boards::act(&st, BOARD, path, action, v).await.map_err(|f| f.text().to_string())?;
            }
            for _ in 0..12 {
                tokio::time::sleep(Duration::from_millis(1500)).await;
                let r = read(&st, false).await;
                if check(&r) {
                    return Ok(r);
                }
            }
        }
        Err("инвертор не подтвердил новое значение".to_string())
    });
    let res = task.await.unwrap_or_else(|_| Err("внутренняя ошибка при отправке команды".to_string()));
    match res {
        Ok(r) => Json(json!({ "ok": true, "state": state(&r) })).into_response(),
        Err(e) => bad(StatusCode::BAD_GATEWAY, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const QPIRI: &str = "(230.0 21.7 230.0 50.0 21.7 5000 5000 24.0 23.0 21.0 28.2 27.0 2 30 060 0 1 3 1 01 0 0 27.0 0 1";

    fn s(id: &str) -> Setting {
        settings().into_iter().find(|s| s.id == id).unwrap()
    }

    #[test]
    fn current_values() {
        let q = fields(QPIRI);
        assert_eq!(current(&s("pcp"), &q).as_deref(), Some("3"));
        assert_eq!(current(&s("much"), &q).as_deref(), Some("30"));
        assert_eq!(current(&s("mch"), &q).as_deref(), Some("60"));
        assert_eq!(current(&s("freq"), &q).as_deref(), Some("50"));
        assert_eq!(current(&s("pbcv"), &q).as_deref(), Some("23.0"));
        assert_eq!(current(&s("pbdv"), &q).as_deref(), Some("27.0"));
        assert_eq!(text(&s("pcp"), "3"), "Только солнце");
    }

    #[test]
    fn command_encoding() {
        assert_eq!(commands(&s("pcp"), "2").unwrap(), ["PCP02"]);
        assert_eq!(commands(&s("much"), "2").unwrap(), ["MUCHGC002"]);
        assert_eq!(commands(&s("much"), "30").unwrap(), ["MUCHGC030"]);
        assert_eq!(commands(&s("mch"), "60").unwrap(), ["MNCHGC0060", "MCHGC060"]);
        assert_eq!(commands(&s("pbdv"), "0").unwrap(), ["PBDV00.0"]);
        assert_eq!(commands(&s("pbdv"), "27,5").unwrap(), ["PBDV27.5"]);
        assert_eq!(commands(&s("pcvv"), "28.24").unwrap(), ["PCVV28.2"]);
        assert_eq!(commands(&s("freq"), "60").unwrap(), ["F60"]);
        assert!(commands(&s("pcp"), "7").is_err());
        assert!(commands(&s("psdv"), "30").is_err());
        assert!(commands(&s("much"), "25").is_err());
    }

    #[test]
    fn qflag() {
        let f = flags("(EakxyzDbjuv");
        assert!(f.contains(&('a', true)) && f.contains(&('z', true)));
        assert!(f.contains(&('b', false)) && f.contains(&('v', false)));
        let f = flags("(DbEa");
        assert!(f.contains(&('a', true)) && f.contains(&('b', false)));
    }

    #[test]
    fn state_shape() {
        let r = Raw { qpiri: Some(QPIRI.into()), qflag: Some("(EaDb".into()), mode: Some("B".into()), out: [Some(false), Some(false), Some(true)], pv_balance: Some(true), read_at: None };
        let v = state(&r);
        assert_eq!(v["mode_text"], "От батареи");
        assert_eq!(v["output_priority"], "battery");
        assert_eq!(v["settings"][0]["id"], "pcp");
        assert_eq!(v["settings"][0]["text"], "Только солнце");
        assert_eq!(v["flags"][0]["on"], true);
        assert_eq!(v["flags"][1]["on"], false);
        assert!(v["flags"][2]["on"].is_null());
        let empty = state(&Raw::default());
        assert_eq!(empty["ok"], false);
        assert_eq!(empty["settings"], json!([]));
    }
}
