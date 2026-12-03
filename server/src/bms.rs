//! The battery (board "bms") in plain terms for the «АКБ» page and native
//! clients: cells and facts from the latest pushed values (no board traffic),
//! errors / runtime / SOC calibration read from the board on demand, and
//! calibration changes by id with the range checked here.

use crate::{boards, now, AppState};
use axum::{
    extract::{Json, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;

const BOARD: &str = "bms";
/// Readings older than this count as missing.
const STALE_S: i64 = 300;

struct Cal {
    id: &'static str,
    path: &'static str,
    label: &'static str,
    unit: &'static str,
    min: f64,
    max: f64,
    step: f64,
    /// A one-off action (set the SOC now), not a stored setting.
    write: bool,
}

const CAL: [Cal; 4] = [
    Cal { id: "cap", path: "number/Ёмкость АКБ Ah", label: "Ёмкость АКБ", unit: "Ah", min: 2.0, max: 2000.0, step: 1.0, write: false },
    Cal { id: "s100", path: "number/Порог SOC 100% V", label: "Порог SOC 100 % (ячейка)", unit: "В", min: 3.3, max: 3.65, step: 0.001, write: false },
    Cal { id: "s0", path: "number/Порог SOC 0% V", label: "Порог SOC 0 % (ячейка)", unit: "В", min: 2.5, max: 3.2, step: 0.001, write: false },
    Cal { id: "soc", path: "number/Установить заряд SOC", label: "Установить заряд сейчас", unit: "%", min: 0.0, max: 100.0, step: 1.0, write: true },
];

/// device "bms" metrics from the `latest` table, fresh ones only.
fn latest(st: &AppState) -> (HashMap<String, f64>, Option<i64>) {
    let rows = {
        let c = st.db.lock().unwrap();
        crate::db::catalog(&c).unwrap_or_default()
    };
    let t = now();
    let mut m = HashMap::new();
    let mut last = None;
    for (d, k, v, ts) in rows {
        if d == BOARD {
            last = last.max(Some(ts));
            if t - ts <= STALE_S && v.is_finite() {
                m.insert(k, v);
            }
        }
    }
    (m, last.map(|ts| t - ts))
}

/// Cells and facts; pure, for tests.
fn summary(m: &HashMap<String, f64>, age: Option<i64>) -> Value {
    let r = |x: f64, k: f64| (x * k).round() / k;
    let n = (1..=32).rev().find(|i| m.contains_key(&format!("c{i}"))).unwrap_or(0);
    let cells: Vec<Option<f64>> = (1..=n).map(|i| m.get(&format!("c{i}")).copied()).collect();
    let have: Vec<f64> = cells.iter().flatten().copied().collect();
    let avg = m.get("cell_avg").copied().or_else(|| (!have.is_empty()).then(|| have.iter().sum::<f64>() / have.len() as f64));
    let mx = have.iter().copied().fold(f64::NAN, f64::max);
    let mn = have.iter().copied().fold(f64::NAN, f64::min);
    let list: Vec<Value> = cells
        .iter()
        .enumerate()
        .map(|(i, c)| {
            let rr = m.get(&format!("r{}", i + 1));
            json!({
                "n": i + 1,
                "v": c.map(|c| r(c, 1000.0)),
                "dev_mv": c.zip(avg).map(|(c, a)| ((c - a) * 1000.0).round()),
                "r_mohm": rr.map(|x| (x * 1000.0).round()),
                "max": have.len() > 1 && mx > mn && *c == Some(mx),
                "min": have.len() > 1 && mx > mn && *c == Some(mn),
            })
        })
        .collect();
    let g = |k: &str, p: f64| m.get(k).map(|x| r(*x, p));
    let flag = |k: &str| m.get(k).map(|x| *x >= 0.5);
    json!({
        "age": age,
        "cells": list,
        "cell_avg": avg.map(|a| r(a, 1000.0)),
        "cell_delta_mv": m.get("cell_delta").map(|d| (d * 1000.0).round()),
        "cell_min_n": g("cell_min_i", 1.0),
        "cell_max_n": g("cell_max_i", 1.0),
        "soc": g("soc", 10.0),
        "v": g("bms_v", 100.0),
        "a": g("bms_a", 100.0),
        "w": g("bms_w", 1.0),
        "cap_ah": g("cap_ah", 10.0),
        "fcc_ah": g("fcc_ah", 1.0),
        "cycles": g("cycles", 1.0),
        "balancing": flag("bal"),
        "bal_a": g("bal_a", 100.0),
        "charge_on": flag("chg"),
        "discharge_on": flag("dsg"),
        "t1": g("t1", 10.0),
        "t2": g("t2", 10.0),
        "t_mos": g("t_mos", 10.0),
    })
}

/// GET /api/bms — cells and facts from the latest pushed values (cheap, poll freely).
pub async fn get(State(st): State<AppState>) -> Response {
    let (m, age) = latest(&st);
    Json(summary(&m, age)).into_response()
}

async fn board_state(st: &AppState) -> Value {
    let e = |p: &'static str| async move { boards::value(st, BOARD, p).await };
    let (errs, rt, c0, c1, c2, c3) = tokio::join!(
        e("text_sensor/Ошибки ERR"),
        e("text_sensor/Наработка RT"),
        e(CAL[0].path),
        e(CAL[1].path),
        e(CAL[2].path),
        e(CAL[3].path),
    );
    let vals = [c0, c1, c2, c3];
    let ok = errs.is_some() || rt.is_some() || vals.iter().any(|v| v.is_some());
    // Highest cell over the last day: the SOC 100 % threshold must be at or below it.
    let t = now();
    let peak = {
        let c = st.db.lock().unwrap();
        crate::db::series(&c, BOARD, "cell_max", t - 86_400, t, 500).ok().and_then(|(_, v)| v.into_iter().filter(|x| x.is_finite()).reduce(f64::max))
    };
    // What the inverter charges to (CV), per cell on average.
    let (m, _) = latest(st);
    let n = (1..=32).rev().find(|i| m.contains_key(&format!("c{i}"))).unwrap_or(8) as f64;
    let inv_cv = boards::value(st, "inverter", "text_sensor/inverter raw qpiri")
        .await
        .and_then(|v| v.as_str().and_then(|q| q.trim_start_matches('(').split_whitespace().nth(10).and_then(|x| x.parse::<f64>().ok())))
        .map(|cv| (cv / n * 10_000.0).round() / 10_000.0);
    let num = |v: &Option<Value>| v.as_ref().and_then(as_num);
    let s100 = num(&vals[1]);
    let cal: Vec<Value> = CAL
        .iter()
        .zip(&vals)
        .map(|(c, v)| json!({ "id": c.id, "label": c.label, "unit": c.unit, "min": c.min, "max": c.max, "step": c.step, "write": c.write, "value": if c.write { None } else { num(v) } }))
        .collect();
    json!({
        "ok": ok,
        "errors": errs.and_then(|v| v.as_str().map(|s| s.trim().to_string())),
        "runtime": rt.and_then(|v| v.as_str().map(String::from)),
        "calibration": cal,
        "cell_peak_24h": peak.map(|p| (p * 1000.0).round() / 1000.0),
        "inverter_cv_per_cell": inv_cv,
        // The SOC 100 % threshold above the day's highest cell never triggers.
        "s100_unreachable": s100.zip(peak).map(|(s, p)| s > p + 0.0005),
    })
}

/// GET /api/bms/board — errors, runtime and calibration, read from the board
/// (slow; every 30 s at most).
pub async fn board(State(st): State<AppState>) -> Response {
    Json(board_state(&st).await).into_response()
}

#[derive(Deserialize)]
pub struct SetBody {
    /// A calibration id, or "reread" (the board reads its settings from the BMS again).
    id: String,
    #[serde(default)]
    value: Option<String>,
}

fn bad(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "ok": false, "error": msg.into() }))).into_response()
}

/// POST /api/bms/calibration {id, value} — writes to the BMS through its board,
/// then answers with the board state read again ≈3 s later.
pub async fn set(State(st): State<AppState>, Json(b): Json<SetBody>) -> Response {
    let res = if b.id == "reread" {
        boards::act(&st, BOARD, "button/Прочитать настройки BMS", "press", None).await
    } else {
        let Some(c) = CAL.iter().find(|c| c.id == b.id) else { return bad(StatusCode::BAD_REQUEST, "нет такой настройки") };
        let Some(x) = b.value.as_deref().and_then(|v| v.trim().replace(',', ".").parse::<f64>().ok()) else {
            return bad(StatusCode::BAD_REQUEST, format!("{}: нужно число", c.label));
        };
        if !(x >= c.min && x <= c.max) {
            return bad(StatusCode::BAD_REQUEST, format!("{}: нужно от {} до {}", c.label, c.min, c.max));
        }
        let x = (x / c.step).round() * c.step;
        let digits = if c.step < 1.0 { 3 } else { 0 };
        boards::act(&st, BOARD, c.path, "set", Some(&format!("{x:.digits$}"))).await
    };
    if let Err(f) = res {
        return bad(StatusCode::BAD_GATEWAY, f.text());
    }
    tokio::time::sleep(std::time::Duration::from_secs(3)).await;
    Json(json!({ "ok": true, "board": board_state(&st).await })).into_response()
}

#[derive(Deserialize)]
pub struct CellsQ {
    hours: Option<i64>,
    points: Option<i64>,
}

/// GET /api/bms/cells_chart?hours=24&points=240 — every cell's voltage in equal buckets.
pub async fn cells_chart(State(st): State<AppState>, Query(q): Query<CellsQ>) -> Response {
    let t = now();
    let hours = q.hours.unwrap_or(24).clamp(1, 24 * 30);
    let n = q.points.unwrap_or(240).clamp(24, 720) as usize;
    let (from, to) = (t - hours * 3600, t);
    let (m, _) = latest(&st);
    let cells = (1..=32).rev().find(|i| m.contains_key(&format!("c{i}"))).unwrap_or(0);
    let c = st.db.lock().unwrap();
    let series: Vec<Vec<Option<f64>>> = (1..=cells)
        .map(|i| {
            let (ts, v) = crate::db::series(&c, BOARD, &format!("c{i}"), from, to, n as i64 * 2).unwrap_or_default();
            crate::displays::buckets(&ts, &v, from, to, n).into_iter().map(|x| x.map(|x| (x * 1000.0).round() / 1000.0)).collect()
        })
        .collect();
    Json(json!({ "from": from, "to": to, "step": (to - from) as f64 / n as f64, "cells": series })).into_response()
}

/// A board value as a number: ESPHome gives `number` entities as JSON numbers
/// or as strings ("314", "3.450"), depending on the version.
fn as_num(v: &Value) -> Option<f64> {
    v.as_f64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<f64>().ok())).filter(|x| x.is_finite())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn board_numbers_as_strings() {
        assert_eq!(as_num(&json!("3.450")), Some(3.45));
        assert_eq!(as_num(&json!(314)), Some(314.0));
        assert_eq!(as_num(&json!("NA")), None);
        assert_eq!(as_num(&json!(null)), None);
    }

    #[test]
    fn cells_and_facts() {
        let m: HashMap<String, f64> = [("c1", 3.301), ("c2", 3.305), ("c3", 3.299), ("r2", 0.0004), ("soc", 76.44), ("bal", 1.0), ("cell_delta", 0.006)]
            .into_iter()
            .map(|(k, v)| (k.to_string(), v))
            .collect();
        let v = summary(&m, Some(4));
        assert_eq!(v["cells"].as_array().unwrap().len(), 3);
        assert_eq!(v["cells"][1]["max"], true);
        assert_eq!(v["cells"][2]["min"], true);
        assert_eq!(v["cells"][0]["dev_mv"], -1.0);
        assert_eq!(v["cells"][1]["r_mohm"], 0.0);
        assert_eq!(v["cell_delta_mv"], 6.0);
        assert_eq!(v["soc"], 76.4);
        assert_eq!(v["balancing"], true);
        assert!(v["charge_on"].is_null());
        let e = summary(&HashMap::new(), None);
        assert_eq!(e["cells"], json!([]));
    }
}
