// History: pick metrics + a range, one chart per metric (each auto-scaled).

(() => {
  const { $, api, page } = SB;
  const META = {
    // inverter
    ac_out_w: { label: 'Нагрузка', unit: 'Вт', color: '#4ea3ff' },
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
    cell_delta: { label: 'Разброс ячеек', unit: 'В', color: '#db61a2' },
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
  const state = { period: localStorage.getItem('sbHistPeriod') || 'today', selected: new Set(['inverter/pv_w', 'inverter/ac_out_w', 'bms/soc', 'bms/bms_w']), catalog: [] };
  let timer = null;

  function ranges() {
    if (!PERIODS[state.period]) state.period = 'today';
    $('#h-ranges').innerHTML = Object.entries(PERIODS).map(([k, [l]]) => `<button class="btn${k === state.period ? ' on' : ''}" data-p="${k}">${l}</button>`).join('');
    document.querySelectorAll('#h-ranges button').forEach((b) => (b.onclick = () => {
      state.period = b.dataset.p; localStorage.setItem('sbHistPeriod', state.period); ranges(); charts();
    }));
  }

  function picker() {
    const by = {};
    for (const it of state.catalog) if (!HIDDEN.has(it.metric)) (by[it.device] ||= []).push(it.metric);
    // inverter first, then the packs in order, the stick's link log last;
    // metrics in the order of META (main ones, then cells, then resistances)
    const rank = (d) => (d === 'inverter' ? 0 : /^bms\d*$/.test(d) ? 1 + (d === 'bms' ? 1 : +d.slice(3)) / 100 : d === 'eybond' ? 3 : 2);
    const order = Object.keys(META), pos = (m) => { const i = order.indexOf(m); return i < 0 ? 999 : i; };
    for (const d in by) by[d].sort((a, b) => pos(a) - pos(b));
    $('#h-metrics').innerHTML = Object.keys(by).sort((a, b) => rank(a) - rank(b) || a.localeCompare(b)).map((dev) => `<details${dev === 'inverter' ? ' open' : ''}><summary>${devName(dev)}</summary>` +
      by[dev].map((m) => { const k = dev + '/' + m; return `<label><input type="checkbox" data-k="${k}"${state.selected.has(k) ? ' checked' : ''}>${meta(m).label}</label>`; }).join('') +
      '</details>').join('');
    document.querySelectorAll('#h-metrics input').forEach((i) => (i.onchange = () => { i.checked ? state.selected.add(i.dataset.k) : state.selected.delete(i.dataset.k); charts(); }));
  }

  async function charts() {
    const host = $('#h-charts'), keys = [...state.selected];
    if (!keys.length) { host.innerHTML = '<div class="empty">Выбери показатели.</div>'; return; }
    const [from, to] = PERIODS[state.period][1]();
    host.innerHTML = keys.map((k) => { const [dev, mt] = k.split('/'), m = meta(mt), pre = /^bms\d*$/.test(dev) && many() ? devName(dev).replace(' / BMS', '') + ': ' : ''; return `<div class="chart" data-k="${k}"><div class="ch"><b>${pre}${m.label}</b><span data-cur></span></div><canvas></canvas></div>`; }).join('');
    for (const k of keys) {
      const [dev, m] = k.split('/'), mt = meta(m), el = host.querySelector(`[data-k="${CSS.escape(k)}"]`);
      try {
        const d = await api(`/api/series?device=${dev}&metric=${m}&from=${from}&to=${to}`);
        Plot(el.querySelector('canvas'), { series: [{ ts: d.ts, v: d.v, color: mt.color }], unit: mt.unit, from, to });
        if (d.v.length) el.querySelector('[data-cur]').textContent = SB.num(d.v[d.v.length - 1]) + ' ' + mt.unit;
      } catch (e) { el.querySelector('[data-cur]').textContent = 'ошибка'; }
    }
  }

  page('history', {
    async show() {
      try { state.catalog = (await api('/api/catalog')).items; } catch (e) { state.catalog = []; }
      ranges(); picker(); charts();
      timer = setInterval(charts, 60000);
    },
    hide() { clearInterval(timer); },
  });
  window.addEventListener('resize', () => { if (!$('#page-history').hidden) charts(); });
})();
