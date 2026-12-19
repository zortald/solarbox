// Inverter settings. The server reads the board's raw QPIRI / QFLAG, describes
// every setting (options or range) and applies a change by id, answering when
// the inverter itself reports the new value (GET/POST /api/inverter).

(() => {
  const { $, esc, page, api, toast, requireAdmin } = SB;
  let S = null, timer = null, busy = false, built = '';

  async function read() {
    try { S = await api('/api/inverter'); } catch (e) { S = null; }
    render();
  }

  // One change by id; the answer carries the confirmed state.
  async function send(id, value, what) {
    if (busy) return toast('Подожди, предыдущая команда ещё выполняется');
    busy = true;
    toast(what + ': отправлено, жду подтверждения от инвертора…');
    try { const r = await api('/api/inverter', { json: { id, value: String(value) } }); S = r.state; toast('Применено: ' + what); }
    catch (e) { toast('Не получилось: ' + e.message, true); }
    finally { busy = false; render(); }
  }
  SB.inverterSend = send;

  function build() {
    $('#inv-settings').innerHTML = S.settings.map((d) => `<div class="srow"><span class="lab">${esc(d.label)}</span><span class="cur" data-cur="${d.id}"></span>
      <span class="ctl">${d.options ? `<select data-in="${d.id}">${d.options.map(([v, t]) => `<option value="${esc(v)}">${esc(t)}</option>`).join('')}</select>`
        : `<input type="number" data-in="${d.id}" min="${d.min}" max="${d.max}" step="${d.step}">`}
      <button class="btn adm" data-ap="${d.id}">Применить</button></span></div>`).join('');
    $('#inv-flags').innerHTML = S.flags.map((f) =>
      `<div class="srow"><span class="lab">${esc(f.label)}</span><span class="ctl"><button class="btn tg adm" data-fl="${f.id}">—</button></span></div>`).join('') +
      `<div class="srow"><span class="lab">Баланс мощности PV</span><span class="ctl"><button class="btn tg adm" data-tg="pv_power_balance">—</button></span></div>`;
    $('#inv-prio').innerHTML = S.output_options.map(([k, t]) => `<button class="btn adm" data-pr="${k}">${esc(t)}</button>`).join('');

    S.settings.forEach((d) => {
      const inp = document.querySelector(`[data-in="${d.id}"]`);
      inp.oninput = () => (inp.dataset.touched = 1);
      document.querySelector(`[data-ap="${d.id}"]`).onclick = async () => {
        if (!requireAdmin()) return;
        const v = inp.value, label = d.options ? inp.selectedOptions[0].text : v + ' ' + d.unit;
        if (v === '' || !(await SB.ask(`${d.label}: установить «${label}»?`))) return;
        delete inp.dataset.touched;
        send(d.id, v, `${d.label} → ${label}`);
      };
    });
    document.querySelectorAll('[data-fl]').forEach((b) => (b.onclick = async () => {
      if (!requireAdmin()) return;
      const f = S.flags.find((x) => x.id === b.dataset.fl);
      if (!(await SB.ask(`${f.label}: ${f.on ? 'выключить' : 'включить'}?`))) return;
      send('flag_' + f.id, f.on ? 'off' : 'on', f.label);
    }));
    document.querySelectorAll('[data-tg]').forEach((b) => (b.onclick = async () => {
      if (!requireAdmin()) return;
      const on = S.pv_power_balance === true;
      if (!(await SB.ask(`Баланс мощности PV: ${on ? 'выключить' : 'включить'}?`))) return;
      send('pv_power_balance', on ? 'off' : 'on', 'Баланс мощности PV');
    }));
    document.querySelectorAll('[data-pr]').forEach((b) => (b.onclick = async () => {
      if (!requireAdmin() || S.output_priority === b.dataset.pr) return;
      if (!(await SB.ask(`Переключить приоритет выхода на «${b.textContent}»? Это меняет режим реального инвертора.`))) return;
      send('output_priority', b.dataset.pr, 'Приоритет выхода → ' + b.textContent);
    }));
  }

  // A stick re-reads settings every 30 min; the button reads them now.
  async function reread() {
    if (!requireAdmin() || busy) return;
    busy = true; $('#inv-reread').disabled = true; toast('Читаю настройки инвертора…');
    try { S = (await api('/api/inverter/reread', { method: 'POST' })).state; toast('Настройки перечитаны'); }
    catch (e) { toast('Не получилось: ' + e.message, true); }
    finally { busy = false; $('#inv-reread').disabled = false; render(); }
  }

  function render() {
    if ($('#inv-reread')) $('#inv-reread').onclick = reread;
    const age = S?.read_at ? Math.round(Date.now() / 1000 - S.read_at) : null;
    $('#inv-readat').textContent = age == null ? '' : `Прочитаны ${age < 90 ? 'только что' : SB.ago(age)}. `;
    $('#inv-mode').textContent = !S?.ok ? 'нет связи с инвертором' : (S.mode_text || '—');
    if (!S?.settings?.length) { $('#inv-raw').textContent = !S?.ok ? 'нет связи с инвертором' : 'настройки ещё не прочитаны — «Перечитать настройки»'; return; }
    const shape = S.settings.map((d) => d.id).join() + '|' + S.flags.map((f) => f.id).join();
    if (built !== shape) { build(); built = shape; }
    document.querySelectorAll('[data-pr]').forEach((b) => b.classList.toggle('on', S.output_priority === b.dataset.pr));
    S.settings.forEach((d) => {
      const cur = document.querySelector(`[data-cur="${d.id}"]`), inp = document.querySelector(`[data-in="${d.id}"]`);
      cur.textContent = 'сейчас: ' + (d.text ?? '—');
      if (document.activeElement !== inp && !inp.dataset.touched && d.value != null) {
        if (!d.options || d.options.some(([v]) => v === d.value)) inp.value = d.value;
      }
    });
    document.querySelectorAll('[data-fl]').forEach((b) => { const x = S.flags.find((f) => f.id === b.dataset.fl)?.on; b.textContent = x == null ? '—' : x ? 'вкл' : 'выкл'; b.classList.toggle('on', !!x); });
    document.querySelectorAll('[data-tg]').forEach((b) => { const x = S.pv_power_balance; b.textContent = x == null ? '—' : x ? 'вкл' : 'выкл'; b.classList.toggle('on', !!x); });
    $('#inv-raw').innerHTML = `QPIRI: <code>${esc(S.raw.qpiri)}</code><br>QFLAG: <code>${esc(S.raw.qflag)}</code>`;
  }

  page('inverter', {
    show() { read(); timer = setInterval(() => { if (!busy) read(); }, 15000); },
    hide() { clearInterval(timer); },
  });
})();
