// Battery / cells: per-cell bars with deviation from the average, internal
// resistance, temperatures, BMS flags and errors, and a cell-voltage history.

(() => {
  const { $, v, num, esc, page, entity, api } = SB;
  // Several packs (bms, bms2, …): one is shown, picked at the top.
  let D = 'bms';
  try { D = localStorage.getItem('sbCellsPack') || 'bms'; } catch (e) {}
  const packNo = (d) => (d === 'bms' ? 1 : +d.slice(3));
  const packs = () => Object.keys(SB.L).filter((d) => /^bms\d*$/.test(d)).sort((a, b) => packNo(a) - packNo(b));
  // cells in the pack: the highest cN it reports (8 when nothing yet)
  const count = (d) => { let n = 0; for (let i = 1; i <= 24; i++) if (v(d, 'c' + i) !== undefined) n = i; return n || 8; };
  let N = 8;
  const LO = 2.9, HI = 3.65;          // LiFePO4 bar scale, V
  const BASE = ['#4ea3ff', '#3fb950', '#e3b341', '#db61a2', '#f0883e', '#a371f7', '#56d4dd', '#f85149'];
  const col = (i) => BASE[i % 8] + (i >= 8 ? '99' : '');

  function picker() {
    const ps = packs(), el = $('#cells-pack');
    if (!ps.includes(D)) D = ps[0] || 'bms';
    N = count(D);
    el.hidden = ps.length < 2;
    if (ps.length < 2) return;
    const key = ps.join(',') + '|' + D;
    if (el.dataset.k === key) return;
    el.dataset.k = key;
    el.innerHTML = ps.map((d) => `<button class="btn${d === D ? ' on' : ''}" data-pk="${d}">АКБ ${packNo(d)} · ${num(v(d, 'soc'), 0)} %</button>`).join('');
    el.querySelectorAll('[data-pk]').forEach((b) => (b.onclick = () => {
      D = b.dataset.pk; try { localStorage.setItem('sbCellsPack', D); } catch (e) {}
      chartAt = 0; extrasAt = 0; picker(); tick();
    }));
    // the BMS board (errors, SOC calibration) belongs to the first pack only
    for (const id of ['cells-board', 'cells-cal']) { const p = document.getElementById(id); if (p) p.hidden = D !== 'bms'; }
  }
  let extrasAt = 0, chartAt = 0;

  function bars() {
    const cells = [...Array(N)].map((_, i) => v(D, 'c' + (i + 1)));
    const have = cells.filter((x) => x !== undefined);
    if (!have.length) {
      $('#cells').innerHTML = '<div class="empty">Плата BMS пока не присылает напряжения ячеек — нужна новая прошивка (вкладка «Платы»).</div>';
      return;
    }
    const avg = v(D, 'cell_avg') ?? have.reduce((a, b) => a + b, 0) / have.length;
    const mx = Math.max(...have), mn = Math.min(...have);
    $('#cells').innerHTML = cells.map((c, i) => {
      if (c === undefined) return `<div class="cell"><span class="ci">${i + 1}</span><span class="cb"></span><span class="cv">—</span></div>`;
      const w = Math.max(2, Math.min(100, ((c - LO) / (HI - LO)) * 100));
      const cls = have.length > 1 && c === mx ? 'max' : have.length > 1 && c === mn ? 'min' : '';
      const dev = (c - avg) * 1000;
      const r = v(D, 'r' + (i + 1));
      return `<div class="cell ${cls}"><span class="ci">${i + 1}</span>
        <span class="cb"><i style="width:${w.toFixed(1)}%"></i></span>
        <span class="cv">${c.toFixed(3)} В</span>
        <span class="cd">${dev >= 0 ? '+' : ''}${dev.toFixed(0)} мВ</span>
        <span class="cr">${r !== undefined ? (r * 1000).toFixed(0) + ' мОм' : ''}</span></div>`;
    }).join('');
  }

  function facts() {
    const flag = (k) => v(D, k) === undefined ? '—' : v(D, k) >= 0.5 ? 'да' : 'нет';
    const rows = [
      ['Заряд', num(v(D, 'soc'), 0) + ' %'],
      ['Напряжение', num(v(D, 'bms_v'), 2) + ' В'],
      ['Ток', num(v(D, 'bms_a'), 2) + ' А'],
      ['Мощность', num(v(D, 'bms_w'), 0) + ' Вт'],
      ['Остаток', num(v(D, 'cap_ah'), 1) + ' Ач'],
      ['Среднее ячейки', num(v(D, 'cell_avg'), 3) + ' В'],
      ['Разброс', v(D, 'cell_delta') !== undefined ? num(v(D, 'cell_delta') * 1000, 0) + ' мВ' : '—'],
      ['Мин / макс', (v(D, 'cell_min_i') ? '№' + num(v(D, 'cell_min_i'), 0) : '—') + ' / ' + (v(D, 'cell_max_i') ? '№' + num(v(D, 'cell_max_i'), 0) : '—')],
      ['Балансировка', flag('bal') + (v(D, 'bal_a') ? ' · ' + num(v(D, 'bal_a'), 2) + ' А' : '')],
      ['Заряд разрешён', flag('chg')],
      ['Разряд разрешён', flag('dsg')],
      ['Темп. 1 / 2', num(v(D, 't1'), 1) + ' / ' + num(v(D, 't2'), 1) + ' °C'],
      ['Темп. MOS', num(v(D, 't_mos'), 1) + ' °C'],
    ];
    $('#cell-facts').innerHTML = rows.map(([k, x]) => `<div><span>${k}</span><b>${x}</b></div>`).join('');
  }

  // Errors / runtime are text on the board itself — fetched on demand, at most every 30 s.
  async function extras() {
    if (Date.now() - extrasAt < 30000) return;
    extrasAt = Date.now();
    const get = async (p) => { try { return (await entity('bms', p)).value; } catch (e) { return null; } };
    const [errs, rt] = await Promise.all([get('text_sensor/Ошибки ERR'), get('text_sensor/Наработка RT')]);
    $('#bms-errors').innerHTML = errs === null ? '<span class="muted">нет связи с платой</span>'
      : errs && errs.trim() ? `<b class="bad">${esc(errs)}</b>` : '<span class="ok">ошибок нет</span>';
    $('#bms-runtime').textContent = rt || '—';
  }

  async function chart() {
    if (Date.now() - chartAt < 60000) return;
    chartAt = Date.now();
    const to = Math.floor(Date.now() / 1000), from = to - 24 * 3600;
    const series = await Promise.all([...Array(N)].map(async (_, i) => {
      try {
        const d = await api(`/api/series?device=${D}&metric=c${i + 1}&from=${from}&to=${to}&points=300`);
        return { ts: d.ts, v: d.v, color: col(i), label: 'Ячейка ' + (i + 1) };
      } catch (e) { return { ts: [], v: [] }; }
    }));
    Plot($('#cells-chart'), { series, unit: 'В', from, to });
    $('#cells-legend').innerHTML = [...Array(N)].map((_, i) => `<span><i style="background:${col(i)}"></i>${i + 1}</span>`).join('');
  }

  // Compact tile grid (min blue, max red), used on this page and on «Потоки».
  function tiles(el, dev) {
    if (!el) return;
    const D = dev || 'bms', N = count(D);
    const cells = [...Array(N)].map((_, i) => v(D, 'c' + (i + 1)));
    const have = cells.filter((x) => x !== undefined);
    const mx = Math.max(...have), mn = Math.min(...have);
    const d = v(D, 'cell_delta'), t = v(D, 't1'), bal = v(D, 'bal') >= 0.5;
    const head = `<div class="chead"><b>▯ Ячейки батареи</b><div>` +
      `<span title="разброс">↕ ${d !== undefined ? num(d * 1000, 0) + ' mV' : '—'}</span>` +
      `<span title="температура">🌡 ${t !== undefined ? num(t, 1) + ' °C' : '—'}</span>` +
      `<span title="балансировка">${bal ? '⚖ баланс' : '⚖ —'}</span></div></div>`;
    el.innerHTML = head + (have.length ? `<div class="ctiles">` + cells.map((c, i) => {
      const cls = have.length > 1 && mx !== mn ? (c === mx ? ' max' : c === mn ? ' min' : '') : '';
      return `<div class="ctile${cls}"><small>${i + 1}</small><b>${c === undefined ? '—' : c.toFixed(3)}</b></div>`;
    }).join('') + '</div>' : '<div class="empty">Нет данных по ячейкам.</div>');
  }
  SB.cellTiles = tiles;

  // ---- SOC calibration: the server reads/writes the BMS through its board ----
  function calRender(d) {
    const el = $('#bms-cal');
    if (!d?.ok) { el.innerHTML = '<div class="empty">Плата BMS не отвечает или прошивка без калибровки.</div>'; return; }
    el.innerHTML = d.calibration.map((c) => {
      const x = c.value;
      const cur = c.write ? `сейчас BMS показывает ${num(v(D, 'soc'), 0)} %` : `сейчас: ${x ?? '—'} ${c.unit}` +
        (c.id === 's100' && d.inverter_cv_per_cell ? ` · инвертор заряжает до ${d.inverter_cv_per_cell.toFixed(4)} В на ячейку (в среднем)` : '') +
        (c.id === 's100' && d.cell_peak_24h ? ` · самая высокая ячейка за сутки ${d.cell_peak_24h.toFixed(3)} В${d.s100_unreachable ? ' — <b class="bad">порог выше, 100 % не наступит</b>' : ' — порог достигается'}` : '');
      return `<div class="srow"><span class="lab">${esc(c.label)}</span><span class="cur">${cur}</span>
        <span class="ctl"><input type="number" data-cal="${c.id}" min="${c.min}" max="${c.max}" step="${c.step}" value="${c.write ? '' : esc(x ?? '')}" style="width:90px"> ${c.unit}
        <button class="btn adm" data-calap="${c.id}">${c.write ? 'Установить' : 'Применить'}</button></span></div>`;
    }).join('') +
      `<div class="facts"><div><span>Ёмкость полного заряда</span><b>${num(v(D, 'fcc_ah'), 0)} Ah</b></div><div><span>Циклы заряда</span><b>${num(v(D, 'cycles'), 0)}</b></div></div>` +
      `<div class="row"><button class="btn adm" id="cal-reread">Перечитать из BMS</button></div>`;
    const write = async (id, value, done) => {
      try { calRender((await api('/api/bms/calibration', { json: { id, value } })).board); SB.toast(done); }
      catch (e) { SB.toast('Не получилось: ' + e.message, true); }
    };
    d.calibration.forEach((c) => (document.querySelector(`[data-calap="${c.id}"]`).onclick = async () => {
      if (!SB.requireAdmin()) return;
      const val = document.querySelector(`[data-cal="${c.id}"]`).value;
      if (val === '' || +val < c.min || +val > c.max) return SB.toast(`Нужно число от ${c.min} до ${c.max}`, true);
      if (!(await SB.ask(`${c.label}: записать в BMS ${val} ${c.unit}?`))) return;
      write(c.id, val, 'Записано в BMS');
    }));
    $('#cal-reread').onclick = () => { if (SB.requireAdmin()) write('reread', null, 'Перечитано из BMS'); };
  }
  async function calib() {
    let d = null; try { d = await api('/api/bms/board'); } catch (e) {}
    calRender(d);
  }

  function tick() { picker(); tiles($('#cells-tiles'), D); bars(); facts(); if (D === 'bms') extras(); chart(); }
  page('cells', {
    show() { extrasAt = 0; chartAt = 0; calib(); },
    tick,
  });
})();
