// Energy flow in the layout of the Sunsynk Power Flow card: PV on top, grid on
// the left, load on the right, battery at the bottom, inverter in the middle,
// value boxes sitting on the lines and today's energy next to each source.
// The SVG is built once; updates only change texts, colours, the battery level
// and the direction/visibility of the moving dashes (no animation restarts).
// Today's energy is integrated in the browser from the stored history.

(() => {
  const { $, v, num, fresh, page, api } = SB;
  const C = { pv: '#f5b041', load: '#ff9eb5', batt: '#3fb950', grid: '#4ea3ff' };
  // Lines run source → inverter (pv, grid, batt) or inverter → load.
  const LINKS = [
    ['pv', 'M250 102 V150'],
    ['grid', 'M84 205 H215'],
    ['load', 'M285 205 H418'],
    ['batt', 'M250 336 V245'],
  ];
  let built = false, loadColor = null, builtPacks = 0;

  // The battery bank: every pack (device bms, bms2, …) that reports. A pack
  // that went quiet drops out instead of holding its last current.
  const packNo = (d) => (d === 'bms' ? 1 : +d.slice(3));
  function packs() {
    const all = Object.keys(SB.L).filter((d) => /^bms\d*$/.test(d)).sort((a, b) => packNo(a) - packNo(b));
    const live = all.filter((d) => fresh(d));
    return live.length ? live : all;
  }
  const sum = (ps, k) => { let t, n = 0; for (const d of ps) { const x = v(d, k); if (x !== undefined) { t = (t ?? 0) + x; n++; } } return t; };
  const max = (ps, k) => { let t; for (const d of ps) { const x = v(d, k); if (x !== undefined) t = t === undefined ? x : Math.max(t, x); } return t; };
  const mean = (ps, k) => { const xs = ps.map((d) => v(d, k)).filter((x) => x !== undefined); return xs.length ? xs.reduce((a, b) => a + b, 0) / xs.length : undefined; };
  /** Bank totals: power and current add up; charge from remaining / full Ah. */
  function bank() {
    const ps = packs();
    const full1 = (d) => v(d, 'fcc_ah') ?? (v(d, 'cap_ah') !== undefined && v(d, 'soc') ? v(d, 'cap_ah') / (v(d, 'soc') / 100) : undefined);
    const fulls = ps.map(full1);
    const full = fulls.every((x) => x !== undefined) && fulls.length ? fulls.reduce((a, b) => a + b, 0) : undefined;
    const cap = sum(ps, 'cap_ah');
    const soc = ps.length > 1 && full && cap !== undefined ? (cap / full) * 100 : mean(ps, 'soc');
    return { ps, w: sum(ps, 'bms_w'), a: sum(ps, 'bms_a'), cap, full, soc, v: mean(ps, 'bms_v'),
      t1: max(ps, 't1'), tmos: max(ps, 't_mos'), delta: max(ps, 'cell_delta') };
  }

  const T = (id, x, y, cls, anchor = 'middle', txt = '') => `<text id="${id}" x="${x}" y="${y}" class="${cls}" text-anchor="${anchor}">${txt}</text>`;
  const box = (id, x, y, col) => `<rect id="fb-${id}" x="${x}" y="${y}" width="84" height="32" rx="8" class="fbox" style="stroke:${col}"/>` + T('fv-' + id, x + 42, y + 21, 'fv');

  // Simple line-art icons.
  const ICON = {
    pv: (x, y) => `<g class="ficon" style="stroke:${C.pv}" transform="translate(${x} ${y})">
      <path d="M0 18 L8 0 H34 L26 18 Z M4 9 H30 M13 0 L9 18 M22 0 L18 18"/><path d="M38 2 L32 13 H39 L34 24" class="bolt"/></g>`,
    grid: (x, y) => `<g class="ficon" id="fi-grid" style="stroke:${C.grid}" transform="translate(${x} ${y})">
      <path d="M18 0 L6 50 M18 0 L30 50 M10 34 H26 M12 24 H24 M14 14 H22 M0 12 H36 M3 22 H33 M10 34 L24 24 M26 34 L12 24"/></g>`,
    load: (x, y) => `<g class="ficon" id="fi-load" style="stroke:${C.load}" transform="translate(${x} ${y})">
      <path d="M0 22 L24 2 L48 22 M6 18 V48 H42 V18 M18 48 V32 H30 V48"/></g>`,
  };

  const levels = (x, y, id) => `<rect x="${x}" y="${y}" width="44" height="74" rx="6" class="fbat" style="stroke:${C.batt}"/>
       <rect x="${x + 13}" y="${y - 7}" width="18" height="7" rx="2" class="fbatcap" style="fill:${C.batt}"/>
       ${[0, 1, 2, 3, 4].map((i) => `<rect id="${id}-${i}" x="${x + 6}" y="${y + 59 - i * 13}" width="32" height="10" rx="2" class="blev"/>`).join('')}`;
  const packX = (n) => (n === 2 ? [190, 310] : Array.from({ length: n }, (_, i) => 130 + (240 / (n - 1)) * i));
  function battIcons(n) {
    const bank = T('fb-kwh', 284, 352, 'fs', 'start') + T('fb-soc', 284, 380, 'fsoc', 'start') +
      T('fb-eta1', 284, 398, 'flab', 'start') + T('fb-eta2', 284, 416, 'fs', 'start');
    if (n <= 1) {
      return `<g id="batt-icon">${levels(228, 346, 'bl')}</g>` +
        T('fb-temp', 222, 338, 'fs', 'end') +
        T('fl-chg', 194, 352, 'flab', 'end', 'Заряд сегодня') + T('fe-chg', 194, 373, 'fe', 'end') +
        T('fl-dis', 194, 395, 'flab', 'end', 'Разряд сегодня') + T('fe-dis', 194, 416, 'fe', 'end') + bank;
    }
    const xs = packX(n);
    // a smooth branch from the bank box down to each pack, each with its own
    // moving dashes (drawn box → pack: forward = charging)
    let g = '';
    xs.forEach((cx, i) => {
      const d = `M250 310 C250 328 ${cx} 320 ${cx} 339`;
      g += `<path d="${d}" class="fline" style="stroke:${C.batt}"/><path d="${d}" class="fdash" id="fd-pk${i}" style="stroke:${C.batt}"/>` +
        levels(cx - 22, 346, 'pl' + i) +
        T('pk-soc' + i, cx, 446, 'fsoc', 'middle') + T('pk-w' + i, cx, 464, 'fs', 'middle');
    });
    // bank totals right of the last pack, today's energy left of the first
    const rx = xs[n - 1] + 32, lx = xs[0] - 32;
    return g + T('fb-temp', 300, 300, 'fs', 'start') +
      T('fl-chg', lx, 352, 'flab', 'end', 'Заряд сегодня') + T('fe-chg', lx, 373, 'fe', 'end') +
      T('fl-dis', lx, 395, 'flab', 'end', 'Разряд сегодня') + T('fe-dis', lx, 416, 'fe', 'end') +
      T('fb-kwh', rx, 352, 'fs', 'start') + T('fb-soc', rx, 376, 'fsoc', 'start') +
      T('fl-bank', rx, 390, 'flab', 'start', 'весь банк') +
      T('fb-eta1', rx, 406, 'flab', 'start') + T('fb-eta2', rx, 422, 'fs', 'start');
  }
  const socCol = (soc) => (soc === undefined ? '#3a4552' : soc < 20 ? 'var(--bad)' : soc < 40 ? 'var(--warn)' : 'var(--ok)');
  function fill(id, soc) {
    const lvl = soc === undefined ? 0 : Math.ceil(soc / 20), col = socCol(soc);
    for (let i = 0; i < 5; i++) { const e = document.getElementById(id + '-' + i); if (e) e.style.fill = i < lvl ? col : '#2a3542'; }
  }

  function build(n = 1) {
    $('#flow-svg').innerHTML =
      // Split colours for the house when several sources feed it (hard stops).
      `<defs><linearGradient id="gl-obj" x1="0" y1="0" x2="1" y2="0"></linearGradient>
       <linearGradient id="gl-line" gradientUnits="userSpaceOnUse" x1="285" y1="0" x2="418" y2="0"></linearGradient></defs>` +
      LINKS.map(([id, d]) => `<path d="${d}" class="fline" id="fl-${id}l" style="stroke:${C[id]}"/><path d="${d}" class="fdash" id="fd-${id}" style="stroke:${C[id]}"/>`).join('') +
      // PV header + box
      // PV: two-line box — watts now, today's kWh under it; voltage to the right
      `<rect id="fb-pv" x="208" y="58" width="84" height="44" rx="8" class="fbox" style="stroke:${C.pv}"/>` +
      T('fv-pv', 250, 78, 'fv') + T('fe-pv', 250, 94, 'fsub') + T('fs-pv', 300, 84, 'fs', 'start') +
      // grid
      ICON.grid(32, 178) + `<g id="grid-x"><line x1="26" y1="176" x2="76" y2="234" class="fcross"/><line x1="76" y1="176" x2="26" y2="234" class="fcross"/></g>` +
      box('grid', 108, 189, C.grid) + T('fl-grid', 150, 242, 'flab', 'middle', 'Из сети сегодня') + T('fe-grid', 150, 264, 'fe') +
      T('fg-1', 208, 168, 'fs', 'end') + T('fg-2', 208, 183, 'fs', 'end') +
      // inverter body
      `<rect x="215" y="150" width="70" height="95" rx="6" class="finv"/>
       <rect x="229" y="162" width="42" height="26" rx="3" class="fscr"/>
       <circle id="fi-dot" cx="226" cy="257" r="4" class="fdot"/>` +
      T('fi-temp', 250, 234, 'fsm') +
      T('fo-1', 292, 160, 'fs', 'start') + T('fo-2', 292, 174, 'fs', 'start') + T('fo-3', 292, 188, 'fs', 'start') +
      // load
      box('load', 308, 189, C.load) + ICON.load(426, 178) +
      T('fl-load', 350, 242, 'flab', 'middle', 'Потребление сегодня') + T('fe-load', 350, 264, 'fe') +
      // battery: one icon, or one per pack of the bank under a split line
      box('batt', 208, 278, C.batt) + battIcons(n);
    document.getElementById('flow-svg').setAttribute('viewBox', n > 1 ? '0 50 500 420' : '0 50 500 380');
    // with branches the trunk ends at the bank box
    if (n > 1) for (const id of ['fl-battl', 'fd-batt']) document.getElementById(id).setAttribute('d', 'M250 310 V245');
    builtPacks = n;
    built = true;
    loadColor = null;
  }

  const set = (id, s) => { const e = document.getElementById(id); if (e && e.textContent !== s) e.textContent = s; };
  function dash(id, watts, reverse) {
    const e = document.getElementById('fd-' + id), on = Math.abs(watts) > 5;
    e.style.display = on ? '' : 'none';
    e.classList.toggle('rev', !!reverse);
    const sp = Math.abs(watts) > 1500 ? 'f3' : Math.abs(watts) > 400 ? 'f2' : 'f1';
    if (!e.classList.contains(sp)) { e.classList.remove('f1', 'f2', 'f3'); e.classList.add(sp); }
    document.getElementById('fb-' + id)?.classList.toggle('idle', !on);
  }
  const W = (x) => (Math.abs(x) >= 10000 ? (x / 1000).toFixed(1) + ' kW' : num(x, 0) + ' W');
  const kwh = (x) => (x === undefined ? '—' : x.toFixed(1).replace('.', ',') + ' kWh');
  function eta(hours, toward) {
    if (!isFinite(hours) || hours <= 0 || hours > 24 * 30) return ['', ''];
    const at = new Date(Date.now() + hours * 3600e3);
    const hh = String(at.getHours()).padStart(2, '0'), mm = String(at.getMinutes()).padStart(2, '0');
    const total = Math.round(hours * 60), d = Math.floor(total / 1440), h = Math.floor((total % 1440) / 60), m = total % 60;
    return [`ВРЕМЯ ДО ${toward} @${hh}:${mm}`, (d ? d + ' д ' : '') + (d || h ? h + ' ч ' : '') + m + ' мин'];
  }

  function houseColours(p) {
    const fed = { grid: p.grid, batt: Math.max(0, -p.batt) };
    fed.pv = Math.max(0, p.load - fed.grid - fed.batt);
    const total = fed.pv + fed.grid + fed.batt;
    // shares ≥ 5 %, biggest first, rounded to 5 % so the picture doesn't flicker
    let parts = p.load > 5 && total > 0
      ? Object.entries(fed).map(([k, w]) => [k, Math.round((w / total) * 20) / 20]).filter(([, f]) => f >= 0.05).sort((a, b) => b[1] - a[1])
      : [];
    const sum = parts.reduce((a, [, f]) => a + f, 0);
    parts = parts.map(([k, f]) => [k, f / sum]);
    const key = parts.map(([k, f]) => k + f.toFixed(2)).join();
    if (key === loadColor) return;
    loadColor = key;
    const ids = { obj: ['fb-load', 'fi-load'], line: ['fl-loadl', 'fd-load'] };
    if (parts.length <= 1) {
      const c = parts.length ? C[parts[0][0]] : C.load;
      for (const id of [...ids.obj, ...ids.line]) document.getElementById(id).style.stroke = c;
      return;
    }
    let at = 0, stops = '';
    for (const [k, f] of parts) {
      stops += `<stop offset="${at}" stop-color="${C[k]}"/><stop offset="${at + f}" stop-color="${C[k]}"/>`;
      at += f;
    }
    document.getElementById('gl-obj').innerHTML = stops;
    document.getElementById('gl-line').innerHTML = stops;
    for (const id of ids.obj) document.getElementById(id).style.stroke = 'url(#gl-obj)';
    for (const id of ids.line) document.getElementById(id).style.stroke = 'url(#gl-line)';
  }

  function power() {
    const pv = v('inverter', 'pv_w') ?? 0, load = v('inverter', 'ac_out_w') ?? 0;
    let batt = bank().w;
    if (batt === undefined) {
      const bv = v('inverter', 'batt_v'), c = v('inverter', 'batt_chg_a'), d = v('inverter', 'batt_dis_a');
      batt = bv !== undefined ? bv * ((c ?? 0) - (d ?? 0)) : 0;
    }
    const gv = v('inverter', 'grid_v'), gridUp = gv !== undefined && gv > 150;
    // The inverter doesn't report grid power: estimate it from the balance
    // load + battery (signed, + = charging) − PV. Discharge must count too —
    // in SBU mode the grid is present but the battery carries the load.
    // Small residuals are the inverter's own losses, not grid draw.
    const g = load + batt - pv;
    return { pv, load, batt, gv, gridUp, grid: gridUp && g > 40 ? g : 0 };
  }

  function render() {
    const np = packs().length;
    if (!built || np !== builtPacks) build(np);
    const p = power(), E = today;
    // PV
    set('fv-pv', W(p.pv));
    set('fs-pv', v('inverter', 'pv_v') !== undefined ? num(v('inverter', 'pv_v'), 0) + ' V' : '');
    set('fe-pv', E.pv === undefined ? '' : kwh(E.pv));
    // grid
    set('fv-grid', p.gridUp ? '≈ ' + W(p.grid) : 'нет');
    set('fe-grid', kwh(E.grid));
    set('fg-1', p.gridUp ? num(p.gv, 0) + ' V' : out_()?.current ? 'нет ' + span(Date.now() / 1000 - out_().current.start) : 'сети нет');
    set('fg-2', p.gridUp ? num(v('inverter', 'grid_hz'), 1) + ' Hz' : '');
    document.getElementById('grid-x').style.display = p.gridUp ? 'none' : '';
    document.getElementById('fi-grid').classList.toggle('off', !p.gridUp);
    // inverter / output
    const ov = v('inverter', 'out_v');
    set('fo-1', ov !== undefined ? num(ov, 0) + ' V' : '');
    set('fo-2', ov ? num(p.load / ov, 1) + ' A' : '');
    set('fo-3', v('inverter', 'load_pct') !== undefined ? num(v('inverter', 'load_pct'), 0) + ' %' : '');
    set('fi-temp', v('inverter', 'temp') !== undefined ? num(v('inverter', 'temp'), 0) + '°' : '');
    document.getElementById('fi-dot').classList.toggle('bad', !fresh('inverter'));
    // load — coloured by what feeds the house: one colour, or split by shares
    set('fv-load', W(p.load));
    houseColours(p);
    set('fe-load', kwh(E.load));
    // battery
    const B = bank();
    const soc = B.soc, cap = B.cap, bv = B.v ?? v('inverter', 'batt_v');
    const a = B.a;
    // full capacity straight from the BMS; from remaining/SOC only as a fallback
    const full = B.full;
    set('fv-batt', W(Math.abs(p.batt)));
    set('fb-temp', B.t1 !== undefined ? num(B.t1, 0) + '°' : '');
    set('fe-chg', kwh(E.chg));
    set('fe-dis', kwh(E.dis));
    set('fb-kwh', cap !== undefined && bv ? (cap * bv / 1000).toFixed(2) + ' kWh' : '');
    set('fb-soc', soc !== undefined ? num(soc, 0) + '%' : '—');
    let e = ['', ''];
    if (a !== undefined && cap !== undefined && full && Math.abs(a) > 0.3) {
      if (a < 0) e = eta((cap - 0.01 * full) / -a, '1%');   // remaining down to 1 % of full
      else e = eta((full - cap) / a, '100%');               // the rest up to full (CV taper makes the end slower)
    }
    set('fb-eta1', e[0]); set('fb-eta2', e[1] || (Math.abs(a ?? 0) <= 0.3 ? 'покой' : ''));
    if (B.ps.length <= 1) fill('bl', soc);
    else B.ps.forEach((d, i) => {
      fill('pl' + i, v(d, 'soc'));
      const pw = fresh(d) ? v(d, 'bms_w') ?? 0 : 0;
      dash('pk' + i, pw, pw < 0);
      set('pk-soc' + i, v(d, 'soc') !== undefined ? num(v(d, 'soc'), 0) + '%' : '—');
      const w = v(d, 'bms_w'), t = v(d, 't1');
      set('pk-w' + i, (fresh(d) ? (w !== undefined ? W(Math.abs(w)) + (w > 5 ? ' ↓' : w < -5 ? ' ↑' : '') : '') : 'нет связи') + (t !== undefined && fresh(d) ? ' · ' + num(t, 0) + '°' : ''));
    });

    dash('pv', p.pv, false);
    dash('grid', p.grid, false);
    dash('load', p.load, false);
    dash('batt', p.batt, p.batt > 0); // drawn battery→inverter; charging flows the other way
    document.getElementById('flow-svg').classList.toggle('stale', !fresh('inverter'));

    const many = B.ps.length > 1;
    const rows = [
      ['АКБ по BMS / инвертору', num(B.v, 2) + ' / ' + num(v('inverter', 'batt_v'), 2) + ' В'],
      [many ? 'Ток банка' : 'Ток АКБ', num(a, 1) + ' А'],
      ['Остаток', num(cap, 0) + (full ? ' из ' + num(full, 0) : '') + ' Ач'],
      [many ? 'Разброс ячеек (худший)' : 'Разброс ячеек', B.delta !== undefined ? num(B.delta * 1000, 0) + ' мВ' : '—'],
      ['Темп. АКБ / MOS', num(B.t1, 1) + ' / ' + num(B.tmos, 1) + ' °C'],
      ['Заряд / разряд (инв.)', num(v('inverter', 'batt_chg_a'), 0) + ' / ' + num(v('inverter', 'batt_dis_a'), 0) + ' А'],
    ];
    // one line per pack of the bank
    if (many) for (const d of B.ps) {
      const dl = v(d, 'cell_delta');
      rows.push([`АКБ ${packNo(d)}${fresh(d) ? '' : ' (нет связи)'}`,
        `${num(v(d, 'soc'), 0)} % · ${num(v(d, 'bms_v'), 2)} В · ${num(v(d, 'bms_a'), 1)} А · ${num(v(d, 'bms_w'), 0)} Вт` +
        (dl !== undefined ? ` · Δ ${num(dl * 1000, 0)} мВ` : '')]);
    }
    $('#flow-facts').innerHTML = rows.map(([k, x]) => `<div><span>${k}</span><b>${x}</b></div>`).join('');  }

  // Outage data comes from outages.js (shared with the «Отключения» page).
  const out_ = () => SB.outages?.data();
  const span = (s) => SB.outages.span(s);

  // ---- today's energy: integrated on the server per packet (refresh every minute) ----
  let today = {}, todayAt = 0;
  async function energy() {
    if (Date.now() - todayAt < 60000) return;
    todayAt = Date.now();
    try {
      const d = await api('/api/energy?days=1');
      const t = d.days.find((x) => x.day === d.today) || {};
      today = { pv: t.pv ?? 0, load: t.load ?? 0, chg: t.chg ?? 0, dis: t.dis ?? 0, grid: t.grid ?? 0 };
    } catch (e) { /* keep previous */ }
  }

  // ---- one combined chart; legend checkboxes hide series (remembered) ----
  // Battery lines per pack of the bank; one pack keeps the plain names.
  const PACK_COL = [['#3fb950', '#56d4dd'], ['#a371f7', '#d2a8ff'], ['#2ea043', '#39c5cf'], ['#8957e5', '#bc8cff']];
  let CHART = [], chartPacks = '';
  function chartList() {
    const ps = packs().length ? packs() : ['bms'];
    const key = ps.join(',');
    if (key === chartPacks) return false;
    chartPacks = key;
    const one = ps.length === 1;
    CHART = [
      { k: 'pv', d: 'inverter', m: 'pv_w', label: 'Солнце', unit: 'Вт', color: '#f5b041' },
      { k: 'load', d: 'inverter', m: 'ac_out_w', label: 'Дом', unit: 'Вт', color: '#ff9eb5' },
      ...ps.flatMap((d, i) => {
        const n = packNo(d), sfx = n === 1 ? '' : String(n), [cw, cs] = PACK_COL[i % PACK_COL.length];
        return [
          { k: 'batt' + sfx, d, m: 'bms_w', label: one ? 'АКБ ±' : `АКБ ${n} ±`, unit: 'Вт', color: cw },
          { k: 'soc' + sfx, d, m: 'soc', label: one ? 'Заряд АКБ' : `Заряд АКБ ${n}`, unit: '%', color: cs, axis: 'right', fixed: [0, 100] },
        ];
      }),
    ];
    return true;
  }
  chartList();
  const store = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch (e) {} };
  const load = (k, d) => { try { return JSON.parse(localStorage.getItem(k)) ?? d; } catch (e) { return d; } };
  let period = load('sbFlowPeriod', 'today');
  if (!PERIODS[period]) period = 'today';
  const hidden = new Set(load('sbFlowHidden', []));
  const cache = {};   // k → {ts, v} for the current period
  const OUTAGE_BG = 'rgba(248,81,73,0.22)';
  let chartsAt = 0, loading = false, fetchGen = 0;

  function controls() {
    $('#fc-ranges').innerHTML = Object.entries(PERIODS).filter(([k]) => k !== '30d')
      .map(([k, [l]]) => `<button class="btn${k === period ? ' on' : ''}" data-p="${k}">${l}</button>`).join('');
    document.querySelectorAll('#fc-ranges button').forEach((b) => (b.onclick = () => {
      period = b.dataset.p; store('sbFlowPeriod', period); controls();
      // a new period: drop the old lines and any answer still on its way
      for (const k of Object.keys(cache)) delete cache[k];
      chartsAt = 0; loading = false; fetchGen++; charts();
    }));
    $('#fc-legend').innerHTML = CHART.map((c) => `<label><input type="checkbox" data-k="${c.k}"${hidden.has(c.k) ? '' : ' checked'}>` +
      `<i style="background:${c.color}"></i>${c.label}${c.axis === 'right' ? ' (правая шкала)' : ''}</label>`).join('') +
      `<label><i style="background:${OUTAGE_BG};width:18px"></i>фон — без света</label>`;
    document.querySelectorAll('#fc-legend input').forEach((i) => (i.onchange = () => {
      i.checked ? hidden.delete(i.dataset.k) : hidden.add(i.dataset.k);
      store('sbFlowHidden', [...hidden]);
      charts(true);
    }));
  }

  async function charts(redrawOnly) {
    const [from, to] = PERIODS[period][1]();
    // One fetch at a time: on a slow link a tick must not send the same series
    // again while the previous request is still on its way.
    const missing = CHART.some((c) => !hidden.has(c.k) && !cache[c.k]);
    const due = Date.now() - chartsAt >= 60000 || missing;
    if (!loading && (redrawOnly === true ? missing : due)) {
      chartsAt = Date.now();
      loading = true;
      const gen = ++fetchGen, got = {};
      // Only fetch what's shown; hidden series aren't loaded at all.
      await Promise.all(CHART.filter((c) => !hidden.has(c.k)).map(async (c) => {
        try { got[c.k] = await api(`/api/series?device=${c.d}&metric=${c.m}&from=${from}&to=${to}&points=500`); }
        catch (e) { got[c.k] = { ts: [], v: [] }; }
      }));
      if (gen !== fetchGen) return; // the period changed meanwhile
      Object.assign(cache, got);
      for (const c of CHART) if (hidden.has(c.k)) delete cache[c.k];
      loading = false;
    }
    // Between fetches (once a minute) the lines grow from the live stream, no
    // requests: the newest packet is added when it is a step past the last point.
    const step = Math.max(1, (to - from) / 500);
    for (const c of CHART) {
      const s = cache[c.k]; if (!s || hidden.has(c.k)) continue;
      const t = SB.T[c.d], x = SB.L[c.d]?.[c.m];
      if (!t || x == null || !isFinite(x)) continue;
      if (t - (s.ts.length ? s.ts[s.ts.length - 1] : -Infinity) >= step) { s.ts.push(t); s.v.push(x); }
    }
    const outages = (out_()?.items || []).map((o) => ({ from: o.start, to: o.end ?? Math.floor(Date.now() / 1000) }));
    Plot($('#fc-chart'), {
      from, to,
      bands: outages.map((o) => ({ ...o, color: OUTAGE_BG })),
      series: CHART.filter((c) => !hidden.has(c.k) && cache[c.k]).map((c) => ({ ...cache[c.k], color: c.color, label: c.label, unit: c.unit, axis: c.axis, fixed: c.fixed })),
    });
  }

  let resized;
  window.addEventListener('resize', () => { clearTimeout(resized); resized = setTimeout(() => { if (!$('#page-flow').hidden) { chartsAt = 0; charts(); } }, 200); });

  page('flow', {
    show() { chartList(); controls(); chartsAt = 0; todayAt = 0; SB.modes.refresh(true); },
    async tick() {
      render(); SB.modes.refresh(); await energy(); await SB.outages.refresh(); render();
      if (chartList()) { controls(); chartsAt = 0; }
      charts();
    },
  });
})();
