# Native client: screens and endpoints

What a non-browser Solarbox client (the tablet) needs, screen by screen in the
order of the web tabs. The server does the protocol and the arithmetic; the
client draws what it gets. Field details of the newer endpoints are in
`remote-access.md` (devices, inverter, battery). All JSON, UTF-8, HTTPS on the
Solarbox port with a self-signed certificate (check its key pin).

## Session

- Sign-in: a device token from «Доступ» → «Устройства», sent as
  `Authorization: Bearer <token>` on every request. A full token can do
  everything a logged-in browser can; a read-only one opens `/api/display*` only.
- Errors: non-2xx with `{"ok": false, "error": "<Russian text for the user>"}`;
  401 = token revoked or wrong.
- Live values: `GET /api/stream` (SSE). Every board packet as
  `data: {"device": "inverter"|"bms"|…, "ts": <unix>, "metrics": {name: number}}`,
  keep-alive comment every 15 s. Start from `GET /api/latest`
  (`{device: {metric: {v, ts}}}`), then apply packets. A device is "silent"
  when its newest `ts` is older than 90 s (the web marks it so).
- Screen off / sleep: poll `GET /api/display` instead (one ≈300 B summary).

## Потоки (main)

| What | Endpoint |
|---|---|
| Power flow: PV, grid (estimate), load, battery, inverter temperature, output V/A/% | `/api/display` (`grid.w_est`, `batt_w` already balanced the web's way) or live values |
| Today's kWh per source | `/api/display` → `today_kwh` |
| «Режим работы»: mode, output priority, charge priority + switching | `GET /api/inverter`; change `POST /api/inverter {"id":"output_priority","value":"utility\|solar\|battery"}` / `{"id":"pcp","value":"0..3"}` — answers after the inverter confirms (≤ ≈18 s), show a wait state |
| Chart (Солнце, Дом, АКБ ±, Заряд АКБ, outage background) with periods 1ч/6ч/Сегодня/24ч/7д | `GET /api/display/chart?period=…&points=…` |
| Cell tiles | `GET /api/bms` → `cells` |
| No grid / outage time | `/api/display` → `grid.up`, `grid.outage_since` |

Battery ETA on the web: discharging `(cap_ah − 0.01·fcc_ah) / |a|` hours to
1 %, charging `(fcc_ah − cap_ah) / a` to 100 %, only when `|a| > 0.3 A`.

## АКБ

| What | Endpoint |
|---|---|
| Cells (V, deviation mV, resistance, min/max), facts | `GET /api/bms` |
| BMS errors, runtime | `GET /api/bms/board` (slow, ≤ every 30 s) |
| Cell history, 24 h | `GET /api/bms/cells_chart?hours=24&points=…` |
| SOC calibration (capacity, SOC 100 %/0 % thresholds, set SOC now, re-read) | `GET /api/bms/board` → `calibration`; `POST /api/bms/calibration {"id","value"}` |

## Инвертор

`GET /api/inverter` describes everything: `settings` (each with `options` or
`min/max/step/unit`), `flags`, `output_options`, `pv_power_balance`, raw
QPIRI/QFLAG. One change: `POST /api/inverter {"id","value"}`, ≤ one at a time
(409 otherwise). Read at most every 15 s.

## Платы

- `GET /api/boards` → `boards[]`: `name`, `host`, `web_port`, `ota_port`,
  `ui` (`title`, `version` = entity path, `restart` = button path …),
  `last_push`.
- `GET /api/board/<name>/ping` → `{ok, ms}`.
- Version: `GET /api/board/<name>/entity?path=<ui.version>` → `{value}`.
- Restart: `POST /api/board/<name>/action {"path": <ui.restart>, "action": "press"}`.
- Firmware update from the library: `POST /api/board/<name>/update {}`.

## Статистика

- Bars per day: `GET /api/energy?from=YYYY-MM-DD&to=YYYY-MM-DD` (or
  `?days=N`) → `days[]` with kWh `pv, load, grid, chg, dis`, peaks `pv_max,
  load_max, soc_min, soc_max`, money `cost, saved` (+ `cost_night,
  grid_night, grid_day` with a night tariff); `currency`, `tariffs`, `today`.
- Per month (12 months): add `&group=month` → rows with `day` = `YYYY-MM`,
  `days` = number of days with data, sums and extremes.
- «День» (one day's curves): `GET /api/display/chart` takes periods relative
  to now; for an arbitrary day use `GET /api/series?device=…&metric=…&from=…&to=…&points=…`
  (`{ts:[], v:[]}`) for `inverter/pv_w`, `inverter/ac_out_w`, `bms/bms_w`, `bms/soc`.
- Outages in the range: `GET /api/outages?from=<unix>&to=<unix>`.

## Отключения

`GET /api/outages` → `current`, windows `today` / `d7` / `d30` (`count`,
`secs`, `longest`), `items[]` (`start`, `end`, `secs`, `soc_start`,
`soc_end`). Remove a wrong one: `DELETE /api/outages/<start>`.

## История

`GET /api/catalog` → every stored metric (`items[]`: device, metric, ts of
the latest value); `GET /api/series?device&metric&from&to&points`.

## Автоматизации

`GET /api/automations` → rules, journal, state; save the whole list with
`PUT /api/automations` (JSON array of rules, same shape as read); run one now
`POST /api/automations/<id>/run`. Values a rule can compare are in
`GET /api/catalog`.

## Настройки

- System (CPU, memory, database, uptime): `GET /api/system`.
- Tariffs: `GET /api/config` → `money`; save by `PUT /api/config` with the
  whole config read back (change `money` only).
- Telegram: `GET /api/telegram`; `PUT /api/telegram {"token"}` /
  `{"notify_changes": bool}` / `{"notify_access": bool}` / `{"disable": true}`;
  chats `POST /api/telegram/chats {"id"}`, `DELETE /api/telegram/chats/<id>`;
  test `POST /api/telegram/test`.

## Доступ

- `GET /api/access` → state of the router port forward, `fingerprint`, `pin`,
  `sessions[]`. Open/close/service: `POST /api/access/open|close|service
  {"user", "password"}` (router login, sent once, not stored).
- Devices: `GET /api/displays`, `POST /api/displays {"name", "full"}` →
  `{token}` (shown once), `DELETE /api/displays/<id>`.
- `POST /api/logout-all` closes browser sessions (device tokens stay).
