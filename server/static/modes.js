// «Режим работы» on the main page: what the inverter is doing now, output and
// charger priority with one-tap switching (admin, confirmed). Read from the
// server's /api/inverter while the main page is open.

(() => {
  const { $, esc, api, toast, requireAdmin } = SB;
  const OUT_SHORT = { utility: 'Сеть', solar: 'Солнце', battery: 'SBU' };
  let S = null, at = 0, busy = false;

  async function read() {
    try { S = await api('/api/inverter?brief=1'); } catch (e) { S = null; }
    render();
  }

  function render() {
    const el = $('#flow-modes'); if (!el) return;
    const chg = S?.settings?.find((d) => d.id === 'pcp');
    const out = S?.output_options || Object.entries(OUT_SHORT);
    const opts = chg?.options || [['0', 'Сначала сеть'], ['1', 'Сначала солнце'], ['2', 'Солнце + сеть'], ['3', 'Только солнце']];
    el.innerHTML = `<div class="ph"><h2>Режим работы</h2><a class="small" href="#inverter">Все настройки инвертора →</a></div>
      <div class="mnow ${esc(S?.mode_kind || '')}">${S?.ok ? esc(S.mode_text || '—') : 'нет связи с платой инвертора'}</div>
      <div class="mrow"><span>Приоритет выхода</span><div class="seg">${out.map(([k]) => `<button class="btn adm${S?.output_priority === k ? ' on' : ''}" data-out="${k}">${OUT_SHORT[k] || k}</button>`).join('')}</div></div>
      <div class="mrow"><span>Приоритет заряда</span><div class="seg two">${opts.map(([k, t]) => `<button class="btn adm${chg?.value === k ? ' on' : ''}" data-chg="${k}">${esc(t)}</button>`).join('')}</div></div>`;
    el.querySelectorAll('[data-out]').forEach((b) => (b.onclick = () => change(`Приоритет выхода: «${b.textContent}»`, 'output_priority', b.dataset.out, S?.output_priority === b.dataset.out)));
    el.querySelectorAll('[data-chg]').forEach((b) => (b.onclick = () => change(`Приоритет заряда: «${b.textContent}»`, 'pcp', b.dataset.chg, chg?.value === b.dataset.chg)));
  }

  async function change(what, id, value, already) {
    if (already || busy || !requireAdmin()) return;
    if (!(await SB.ask(`${what}? Это меняет режим реального инвертора.`))) return;
    busy = true;
    toast('Отправлено, жду подтверждения от инвертора');
    try { S = (await api('/api/inverter', { json: { id, value } })).state; toast('Применено: ' + what); }
    catch (e) { toast('Не получилось: ' + e.message, true); }
    finally { busy = false; at = Date.now(); render(); }
  }

  SB.modes = {
    refresh(force) { if (busy || (!force && Date.now() - at < 15000)) return; at = Date.now(); read(); },
    render,
  };
})();
