// History: pick metrics + a range, one chart per metric (each auto-scaled).

(() => {
  const { $, api, page, esc } = SB;
  const META = {
    // inverter
    ac_out_w: { label: 'Нагрузка', unit: 'Вт', color: '#ff9eb5' },
    ac_out_va: { label: 'Нагрузка полная', unit: 'ВА', color: '#db61a2' },
    out_hz: { label: 'Частота на выходе', unit: 'Гц', color: '#9aa5b1' },
    pv_a: { label: 'Ток PV', unit: 'А', color: '#e3b341' },
    pv_w: { label: 'Солнце', unit: 'Вт', color: '#f5b041' },
    pv_v: { label: 'Напряжение PV', unit: 'В', color: '#e3b341' },
    grid_v: { label: 'Сеть', unit: 'В', color: '#9aa5b1' },
    grid_hz: { label: 'Частота сети', unit: 'Гц', color: '#9aa5b1' },
    out_v: { label: 'Выход', unit: 'В', color: '#58a6ff' },
    load_pct: { label: 'Загрузка инвертора', unit: '%', color: '#db61a2' },
    batt_v: { label: 'АКБ (инвертор)', unit: 'В', color: '#3fb950' },
    batt_chg_a: { label: 'Ток заряда (инвертор)', unit: 'А', color: '#3fb950' },
    batt_dis_a: { label: 'Ток разряда (инвертор)', unit: 'А', color: '#f85149' },
    temp: { label: 'Темп. инвертора', unit: '°C', color: '#f0883e' },
    rssi: { label: 'Wi-Fi', unit: 'дБм', color: '#8b98a8' },
    uptime: { label: 'Аптайм', unit: 'с', color: '#8b98a8' },
    // bms
    soc: { label: 'Заряд', unit: '%', color: '#3fb950' },
    bms_v: { label: 'Напряжение АКБ', unit: 'В', color: '#58a6ff' },
    bms_a: { label: 'Ток АКБ', unit: 'А', color: '#e3b341' },
    bms_w: { label: 'Мощность АКБ', unit: 'Вт', color: '#4ea3ff' },
    cap_ah: { label: 'Остаток', unit: 'Ач', color: '#3fb950' },
    t1: { label: 'Темп. 1', unit: '°C', color: '#f0883e' },
    t2: { label: 'Темп. 2', unit: '°C', color: '#f0883e' },
    t_mos: { label: 'Темп. MOS', unit: '°C', color: '#f85149' },
    cell_min: { label: 'Ячейка мин', unit: 'В', color: '#8b98a8' },
    cell_max: { label: 'Ячейка макс', unit: 'В', color: '#58a6ff' },
    cell_avg: { label: 'Ячейка средн.', unit: 'В', color: '#3fb950' },
    cell_delta: { label: 'Разброс ячеек', unit: 'мВ', scale: 1000, color: '#db61a2' },
    bal_a: { label: 'Ток балансировки', unit: 'А', color: '#a371f7' },
    fcc_ah: { label: 'Ёмкость полного заряда', unit: 'Ач', color: '#3fb950' },
    cycles: { label: 'Циклы', unit: '', color: '#8b98a8' },
  };
  // link log of the inverter's Wi-Fi stick (device "eybond", per minute)
  Object.assign(META, {
    link_ok: { label: 'Ответов инвертора за минуту', unit: '', color: '#3fb950' },
    link_nak: { label: 'NAK за минуту', unit: '', color: '#e3b341' },
    link_silent: { label: 'Молчаний за минуту', unit: '', color: '#f85149' },
    link_bad: { label: 'Битых ответов за минуту', unit: '', color: '#db61a2' },
    link_connects: { label: 'Переподключений стика за минуту', unit: '', color: '#8b98a8' },
    link_gap_s: { label: 'Самая длинная пауза', unit: 'с', color: '#f0883e' },
  });
  for (let i = 1; i <= 16; i++) META['c' + i] = { label: 'Ячейка ' + i, unit: 'В', color: '#56d4dd' };
  for (let i = 1; i <= 16; i++) META['r' + i] = { label: 'Сопр. ячейки ' + i, unit: 'Ом', color: '#a371f7' };
  const HIDDEN = new Set(['chg', 'dsg', 'bal', 'cell_min_i', 'cell_max_i', 'uptime']);
  const DEV = { inverter: 'Инвертор', eybond: 'Связь со стиком инвертора' };
  // packs of the bank: «АКБ / BMS» alone, «АКБ 1», «АКБ 2»… when there are several
  const many = () => state.catalog.some((it) => /^bms\d+$/.test(it.device));
  const devName = (dev) => /^bms\d*$/.test(dev) ? (many() ? `АКБ ${dev === 'bms' ? 1 : dev.slice(3)} / BMS` : 'АКБ / BMS') : DEV[dev] || dev;
  // config.json → ui.metrics overrides/extends these labels live.
  const meta = (m) => Object.assign({ label: m, unit: '', color: '#4ea3ff' }, META[m], SB.cfg.ui.metrics?.[m]);
  SB.metricLabel = (m) => meta(m).label;
  const load = (k, d) => { try { return JSON.parse(localStorage.getItem(k)) ?? d; } catch (e) { return d; } };
  const save = (k, v) => { try { localStorage.setItem(k, JSON.stringify(v)); } catch (e) {} };
  const state = { period: localStorage.getItem('sbHistPeriod') || 'today', view: load('sbHistView', 'main'),
    selected: new Set(load('sbHistSel', ['inverter/pv_w', 'inverter/ac_out_w'])), catalog: [] };
  let timer = null;

  function ranges() {
    if (!PERIODS[state.period]) state.period = 'today';
    $('#h-ranges').innerHTML = Object.entries(PERIODS).map(([k, [l]]) => `<button class="btn${k === state.period ? ' on' : ''}" data-p="${k}">${l}</button>`).join('');
    document.querySelectorAll('#h-ranges button').forEach((b) => (b.onclick = () => {
      state.period = b.dataset.p; localStorage.setItem('sbHistPeriod', state.period); ranges(); charts();
    }));
  }

  // ---- ready-made sets: a set is a list of charts, a chart a list of lines ----
  const PACK = ['#3fb950', '#a371f7', '#f0883e', '#56d4dd'];
  const CELL = ['#4ea3ff', '#3fb950', '#e3b341', '#db61a2', '#f0883e', '#a371f7', '#56d4dd', '#f85149'];
  const packs = () => [...new Set(state.catalog.map((c) => c.device).filter((d) => /^bms\d*$/.test(d)))]
    .sort((a, b) => (a === 'bms' ? 1 : +a.slice(3)) - (b === 'bms' ? 1 : +b.slice(3)));
  const has = (d, m) => state.catalog.some((c) => c.device === d && c.metric === m);
  const pname = (d) => (packs().length > 1 ? `АКБ ${d === 'bms' ? 1 : d.slice(3)}` : 'АКБ');
  const line = (d, m, label, color) => ({ d, m, label, color: color || meta(m).color });
  /** One chart of a metric with a line per pack. */
  const perPack = (m, title) => ({ title: title || meta(m).label, unit: meta(m).unit, lines: packs().filter((d) => has(d, m)).map((d, i) => line(d, m, pname(d), PACK[i % 4])) });
  function sets() {
    const ps = packs();
    const out = [
      ['main', 'Главное', [
        { title: 'Солнце и дом', unit: 'Вт', lines: [line('inverter', 'pv_w', 'Солнце', '#f5b041'), line('inverter', 'ac_out_w', 'Дом', '#ff9eb5')] },
        perPack('bms_w', 'Мощность АКБ (+ заряд, − разряд)'),
        perPack('soc', 'Заряд АКБ'),
      ]],
      ['batt', 'Аккумуляторы', [perPack('soc', 'Заряд'), perPack('bms_a', 'Ток'), perPack('bms_v', 'Напряжение'), perPack('cell_delta', 'Разброс ячеек'), perPack('t1', 'Температура'), perPack('cap_ah', 'Остаток')]],
    ];
    for (const d of ps) {
      const cells = []; for (let i = 1; i <= 16; i++) if (has(d, 'c' + i)) cells.push(i);
      if (cells.length) out.push(['cells-' + d, 'Ячейки ' + pname(d), [
        { title: 'Ячейки', unit: 'В', lines: cells.map((i, k) => line(d, 'c' + i, String(i), CELL[k % 8])) },
        { title: 'Разброс ячеек', unit: 'мВ', lines: [line(d, 'cell_delta', 'разброс')] },
        { title: 'Ток балансировки', unit: 'А', lines: [line(d, 'bal_a', 'баланс')] },
      ]]);
    }
    out.push(['inv', 'Инвертор', [
      { title: 'Нагрузка', unit: 'Вт', lines: [line('inverter', 'ac_out_w', 'Вт', '#ff9eb5'), ...(has('inverter', 'ac_out_va') ? [line('inverter', 'ac_out_va', 'ВА (полная)', '#db61a2')] : [])] },
      { title: 'Солнце', unit: 'Вт', lines: [line('inverter', 'pv_w', 'Солнце', '#f5b041')] },
      { title: 'Напряжение PV', unit: 'В', lines: [line('inverter', 'pv_v', 'PV')] },
      { title: 'Ток PV', unit: 'А', lines: [line('inverter', 'pv_a', 'PV')] },
      { title: 'Сеть и выход', unit: 'В', lines: [line('inverter', 'grid_v', 'Сеть', '#4ea3ff'), line('inverter', 'out_v', 'Выход', '#ff9eb5')] },
      { title: 'Загрузка инвертора', unit: '%', lines: [line('inverter', 'load_pct', 'Загрузка')] },
      { title: 'АКБ по инвертору', unit: 'В', lines: [line('inverter', 'batt_v', 'Напряжение')] },
      { title: 'Температура инвертора', unit: '°C', lines: [line('inverter', 'temp', 'Темп.')] },
    ]]);
    if (state.catalog.some((c) => c.device === 'eybond')) out.push(['link', 'Связь со стиком', [
      { title: 'Ответы инвертора за минуту', unit: '', lines: [line('eybond', 'link_ok', 'ответил'), line('eybond', 'link_silent', 'молчал'), line('eybond', 'link_nak', 'NAK'), line('eybond', 'link_bad', 'битые')] },
      { title: 'Переподключения стика за минуту', unit: '', lines: [line('eybond', 'link_connects', 'переподкл.')] },
      { title: 'Самая длинная пауза', unit: 'с', lines: [line('eybond', 'link_gap_s', 'пауза')] },
    ]]);
    out.push(['own', 'Свой набор', null]);
    return out;
  }

  function views() {
    const all = sets();
    if (!all.some((x) => x[0] === state.view)) state.view = 'main';
    $('#h-views').innerHTML = all.map(([k, l]) => `<button class="btn${k === state.view ? ' on' : ''}" data-v="${k}">${esc(l)}</button>`).join('');
    document.querySelectorAll('#h-views button').forEach((b) => (b.onclick = () => {
      state.view = b.dataset.v; save('sbHistView', state.view); views(); charts();
    }));
    $('#h-metrics').hidden = state.view !== 'own';
  }

  // «Свой набор»: groups closed, inverter first, packs in order, the link log last
  function picker() {
    const by = {};
    for (const it of state.catalog) if (!HIDDEN.has(it.metric)) (by[it.device] ||= []).push(it.metric);
    const rank = (d) => (d === 'inverter' ? 0 : /^bms\d*$/.test(d) ? 1 + (d === 'bms' ? 1 : +d.slice(3)) / 100 : d === 'eybond' ? 3 : 2);
    const order = Object.keys(META), pos = (m) => { const i = order.indexOf(m); return i < 0 ? 999 : i; };
    for (const d in by) by[d].sort((a, b) => pos(a) - pos(b));
    $('#h-metrics').innerHTML = '<p class="muted small">Отметь нужное — одинаковые показатели разных АКБ рисуются на одном графике. Выбор запоминается.</p>' +
      Object.keys(by).sort((a, b) => rank(a) - rank(b) || a.localeCompare(b)).map((dev) => {
        const n = by[dev].filter((m) => state.selected.has(dev + '/' + m)).length;
        return `<details><summary>${devName(dev)}${n ? ` · выбрано ${n}` : ''}</summary>` +
          by[dev].map((m) => { const k = dev + '/' + m; return `<label><input type="checkbox" data-k="${k}"${state.selected.has(k) ? ' checked' : ''}>${meta(m).label}</label>`; }).join('') +
          '</details>';
      }).join('');
    document.querySelectorAll('#h-metrics input').forEach((i) => (i.onchange = () => {
      i.checked ? state.selected.add(i.dataset.k) : state.selected.delete(i.dataset.k);
      save('sbHistSel', [...state.selected]); charts();
    }));
  }

  /** Own selection → charts: the same metric of several packs shares a chart. */
  function own() {
    const by = new Map(), ps = packs();
    for (const k of state.selected) {
      const [d, m] = k.split('/');
      const g = /^bms\d*$/.test(d) ? 'pack/' + m : k;
      if (!by.has(g)) by.set(g, { title: meta(m).label, unit: meta(m).unit, lines: [] });
      const i = ps.indexOf(d);
      by.get(g).lines.push(line(d, m, i >= 0 ? pname(d) : meta(m).label, i >= 0 ? PACK[i % 4] : undefined));
    }
    return [...by.values()];
  }

  async function charts() {
    const host = $('#h-charts');
    const list = (state.view === 'own' ? own() : sets().find((x) => x[0] === state.view)[2]).filter((c) => c.lines.length);
    if (!list.length) { host.innerHTML = `<div class="empty">${state.view === 'own' ? 'Отметь показатели выше.' : 'Нет данных для этого набора.'}</div>`; return; }
    const [from, to] = PERIODS[state.period][1]();
    host.innerHTML = list.map((c, i) => `<div class="chart" data-i="${i}"><div class="ch"><b>${esc(c.title)}</b><span data-cur></span></div>` +
      (c.lines.length > 1 ? `<div class="legend">${c.lines.map((l) => `<span><i style="background:${l.color}"></i>${esc(l.label)}</span>`).join('')}</div>` : '') +
      '<canvas></canvas></div>').join('');
    await Promise.all(list.map(async (c, i) => {
      const el = host.querySelector(`[data-i="${i}"]`);
      const got = await Promise.all(c.lines.map(async (l) => {
        const d = await api(`/api/series?device=${l.d}&metric=${l.m}&from=${from}&to=${to}`).catch(() => ({ ts: [], v: [] }));
        const k = meta(l.m).scale || 1;   // e.g. cell spread V → mV
        return k === 1 ? d : { ts: d.ts, v: d.v.map((x) => (x == null ? x : x * k)) };
      }));
      Plot(el.querySelector('canvas'), { series: got.map((d, j) => ({ ts: d.ts, v: d.v, color: c.lines[j].color, label: c.lines.length > 1 ? c.lines[j].label : '' })), unit: c.unit, from, to });
      const last = got.map((d) => d.v[d.v.length - 1]);
      el.querySelector('[data-cur]').textContent = c.lines.length <= 3 ? last.map((x) => (x === undefined ? '—' : SB.num(x))).join(' / ') + (c.unit ? ' ' + c.unit : '') : '';
    }));
  }

  page('history', {
    async show() {
      try { state.catalog = (await api('/api/catalog')).items; } catch (e) { state.catalog = []; }
      ranges(); views(); picker(); charts();
      timer = setInterval(charts, 60000);
    },
    hide() { clearInterval(timer); },
  });
  window.addEventListener('resize', () => { if (!$('#page-history').hidden) charts(); });
})();
