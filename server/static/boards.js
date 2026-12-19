// Boards: status of each board, restart, and firmware upload (native ESPHome
// OTA through the server). Control needs the admin login.

(() => {
  const { $, esc, BOARDS, v, age, ago, dur, num, api, entity, act, toast, requireAdmin, page } = SB;
  let list = [], extra = {}, built = false, flashing = false, stick = null, stickAt = 0, stickLog = null, logAt = 0;

  // The inverter read through its stock Wi-Fi stick: no board, its own card.
  const stickCard = () => `<div class="board" id="bd-stick">
      <div class="bh"><b>Инвертор</b><span class="muted">Wi-Fi-стик Eybond / SmartESS · ${esc(stick.stick)}</span><span class="bst" data-st></span></div>
      <div class="facts" data-facts></div>
      <div data-log></div>
      <p class="muted small">Solarbox раз в 20 с просит стик подключаться к нему вместо облака и сам опрашивает инвертор. Пока так, приложение SmartESS показывает «offline»; остановится Solarbox — стик сам вернётся в облако.</p>
    </div>`;

  function renderStick() {
    const el = document.getElementById('bd-stick'); if (!el || !stick) return;
    const s = stick, a = s.last ? Date.now() / 1000 - s.last : Infinity, ok = s.connected && a < 15;
    el.querySelector('[data-st]').innerHTML = `<span class="dot ${ok ? 'ok' : 'bad'}"></span>${ok ? 'данные идут' : s.connected ? 'подключён, но молчит' : 'не подключён'}`;
    const rows = [
      ['Последний пакет', s.last ? ago(a) : '—'],
      ['Обновление', s.interval ? 'раз в ' + num(s.interval, 1) + ' с' : '—'],
      ['Связь держится', s.since ? dur(Date.now() / 1000 - s.since) : '—'],
      ['Подключений', String(s.connects)],
      ['Инвертор', [s.model, s.serial].filter(Boolean).join(' · ') || '—'],
      ['Серийник стика', s.stick_serial || '—'],
      ['Адрес стика', s.stick_ip || s.stick],
      ['Ответ на перенаправление', s.redirect || '—'],
      ['Последний обрыв', s.dropped ? `${ago(Date.now() / 1000 - s.dropped.ts)}: ${s.dropped.why}` : 'не было'],
    ];
    el.querySelector('[data-facts]').innerHTML = rows.map(([k, t]) => `<div><span>${k}</span><b>${esc(t)}</b></div>`).join('');
    renderLog(el.querySelector('[data-log]'));
  }

  // Link quality by hour (today, then yesterday): how many polls the
  // inverter answered, how it failed, reconnects, the longest gap.
  function renderLog(box) {
    const hs = stickLog?.hours || [];
    if (!hs.length) { box.innerHTML = ''; return; }
    const pct = (h) => { const n = h.ok + h.nak + h.silent + h.bad; return n ? Math.round((100 * h.ok) / n) + ' %' : '—'; };
    const gap = (s) => (s >= 120 ? Math.round(s / 60) + ' мин' : Math.round(s) + ' с');
    let day = '';
    const rows = hs.map((h) => {
      const head = h.day !== day ? `<tr><th colspan="6">${h.today ? 'Сегодня' : esc(h.day)}</th></tr>` : '';
      day = h.day;
      return head + `<tr><td>${String(h.hour).padStart(2, '0')}:00</td><td>${Math.round(h.ok)}</td><td>${pct(h)}</td>` +
        `<td title="NAK / молчание / битые">${Math.round(h.nak)} / ${Math.round(h.silent)} / ${Math.round(h.bad)}</td><td>${Math.round(h.connects)}</td><td>${gap(h.gap_s)}</td></tr>`;
    }).join('');
    box.innerHTML = `<h3 class="small">Связь с инвертором по часам</h3><div class="tscroll"><table class="stab"><tr><th>Час</th><th>Показаний</th><th>Ответил</th><th>NAK / молчал / битые</th><th>Переподкл.</th><th>Макс. пауза</th></tr>${rows}</table></div>`;
  }

  // Search: who on the LAN answers the stick's redirect command.
  const searchPanel = () => `<div class="board" id="stick-search">
      <div class="bh"><b>Поиск Wi-Fi-стика инвертора</b><span class="muted">Eybond / SmartESS</span></div>
      <p class="muted small">Solarbox спрашивает все адреса своей сети. Стик, которым он уже пользуется, ничего не заметит; другой на пару секунд подключится, назовёт серийник и вернётся в облако.</p>
      <div class="bact">
        <button class="btn on adm" data-find>Найти стик</button>
        <input class="field" data-ip placeholder="или адрес: 192.168.0.100" inputmode="decimal">
        <button class="btn adm" data-ask>Проверить адрес</button>
      </div>
      <div data-res></div>
    </div>`;

  async function search(el, ip) {
    if (!requireAdmin()) return;
    const res = el.querySelector('[data-res]');
    el.querySelectorAll('button').forEach((b) => (b.disabled = true));
    res.innerHTML = `<p class="small">${ip ? 'Спрашиваю ' + esc(ip) : 'Ищу по всей сети'}… ≈10 с</p>`;
    try {
      const r = await api('/api/eybond/search', { json: ip ? { ip } : {} });
      res.innerHTML = r.found.length ? r.found.map((f) => `<div class="frow">
          <span><b>${esc(f.ip)}</b> <span class="muted small">${esc(f.serial || 'серийник не назвал')} · ${esc(f.reply)}</span></span><span></span>
          ${f.current ? '<span class="small ok">используется</span>' : `<button class="btn xs on" data-use="${esc(f.ip)}">Использовать</button>`}
        </div>`).join('')
        : `<p class="small bad">${esc(r.note || `Никто не ответил (спрошено адресов: ${r.asked}).`)} Стик должен быть в той же сети; если точка доступа режет широковещательные пакеты — введите его адрес.</p>`;
      res.querySelectorAll('[data-use]').forEach((b) => (b.onclick = () => use(b.dataset.use)));
    } catch (e) { res.innerHTML = `<p class="small bad">${esc(e.message)}</p>`; }
    el.querySelectorAll('button').forEach((b) => (b.disabled = false));
  }

  async function use(ip) {
    if (!requireAdmin()) return;
    if (!(await SB.ask(`Читать инвертор через стик ${ip}?\n\nПока Solarbox держит стик, приложение SmartESS у хозяина показывает «offline».`, { ok: 'Использовать', danger: false }))) return;
    try { await api('/api/eybond/use', { json: { stick: ip } }); toast('Готово: стик подключится в течение ≈20 с'); built = false; load(); }
    catch (e) { toast(e.message, true); }
  }

  // JK BMS read over this machine's own Bluetooth, in turn.
  let jk = [], jkAt = 0;
  const jkCard = (b, i) => `<div class="board" id="bd-jk${i}">
      <div class="bh"><b>${esc(/^bms\d*$/.test(b.device) ? (jk.length > 1 ? 'АКБ ' + (b.device === 'bms' ? 1 : b.device.slice(3)) : 'АКБ') : 'Батарея ' + b.device)}</b><span class="muted">JK BMS по Bluetooth этой машины · ${esc(b.mac)}</span><span class="bst" data-st></span></div>
      <div class="facts" data-facts></div>
    </div>`;

  function renderJk() {
    jk.forEach((b, i) => {
      const el = document.getElementById('bd-jk' + i); if (!el) return;
      const s = b.status || {}, a = s.last ? Date.now() / 1000 - s.last : Infinity, ok = a < 120;
      el.querySelector('[data-st]').innerHTML = `<span class="dot ${ok ? 'ok' : 'bad'}"></span>${ok ? 'данные идут' : s.last ? 'молчит' : 'ещё не прочитан'}`;
      const rows = [
        ['Последнее чтение', s.last ? ago(a) : '—'],
        ['Чтение заняло', s.took_ms ? num(s.took_ms / 1000, 1) + ' с' : '—'],
        ['Модель', [s.model, s.hw && 'hw ' + s.hw, s.fw && 'fw ' + s.fw].filter(Boolean).join(' · ') || '—'],
        ['Сигнал', s.rssi != null ? s.rssi + ' дБм' : '—'],
        ['Удачно / сбоев', `${s.ok || 0} / ${s.failed || 0}`],
        ['Последний сбой', s.error ? `${ago(Date.now() / 1000 - s.error_at)}: ${s.error}` : 'не было'],
      ];
      el.querySelector('[data-facts]').innerHTML = rows.map(([k, t]) => `<div><span>${k}</span><b>${esc(t)}</b></div>`).join('');
    });
  }

  async function loadJk() {
    jkAt = Date.now();
    try { jk = (await api('/api/jkble')).bms || []; } catch (e) { /* keep the last */ }
    renderJk();
  }

  async function loadStick() {
    stickAt = Date.now();
    try { const s = await api('/api/eybond'); stick = s.configured ? s : null; } catch (e) { /* keep the last */ }
    // the hourly log changes once a minute
    if (stick && Date.now() - logAt > 60000) {
      logAt = Date.now();
      try { stickLog = await api('/api/eybond/log'); } catch (e) { /* keep the last */ }
    }
    renderStick();
  }

  function card(b) {
    const ui = BOARDS[b.name] || { title: b.name, chip: '' };
    return `<div class="board" id="bd-${b.name}">
      <div class="bh"><b>${esc(ui.title)}</b><span class="muted">${esc(ui.chip)} · ${esc(b.host)}</span><span class="bst" data-st></span></div>
      <div class="facts" data-facts></div>
      <div class="bact">
        <button class="btn" data-ping>Проверить связь</button>
        <button class="btn adm" data-restart ${ui.restart ? '' : 'disabled'}>Перезагрузить</button>
        <a class="btn" href="http://${esc(b.host)}${b.web_port !== 80 ? ':' + b.web_port : ''}/" target="_blank" rel="noopener">Веб платы ↗</a>
      </div>
      <div class="ota adm-only">
        <button class="btn" data-lib>Обновить прошивку</button>
        <span class="muted small">свежая сборка Solarbox для этой платы, подпись проверяется</span>
        <label>Или своим файлом (.bin из <code>esphome compile</code>, <code>firmware.bin</code> / <code>*.ota.bin</code>):</label>
        <input type="file" accept=".bin" data-file>
        <button class="btn" data-flash>Прошить</button>
        <div class="muted" data-otamsg></div>
      </div>
    </div>`;
  }

  function render() {
    if (stick && Date.now() - stickAt > 3000) loadStick(); else renderStick();
    if (jk.length && Date.now() - jkAt > 3000) loadJk(); else renderJk();
    for (const b of list) {
      const el = document.getElementById('bd-' + b.name); if (!el) continue;
      const a = age(b.name), up = v(b.name, 'uptime'), rssi = v(b.name, 'rssi'), x = extra[b.name] || {};
      const ok = a < 90;
      el.querySelector('[data-st]').innerHTML = `<span class="dot ${ok ? 'ok' : 'bad'}"></span>${ok ? 'данные идут' : 'молчит'}`;
      const rows = [
        ['Последний пакет', ago(a)],
        ['Работает', up !== undefined ? dur(up) : '—'],
        ['Wi-Fi', rssi !== undefined ? num(rssi, 0) + ' дБм' : '—'],
        ['Прошивка', x.version ?? '—'],
        ['Связь с сервером', x.ping ?? '—'],
      ];
      el.querySelector('[data-facts]').innerHTML = rows.map(([k, t]) => `<div><span>${k}</span><b>${esc(t)}</b></div>`).join('');
    }
  }

  async function probe(name) {
    const x = (extra[name] = extra[name] || {});
    try {
      const p = await api(`/api/board/${name}/ping`);
      x.ping = p.ok ? `есть · ${p.ms} мс` : 'нет: ' + (p.error || 'HTTP ' + p.status);
    } catch (e) { x.ping = 'нет: ' + e.message; }
    const ui = BOARDS[name];
    if (ui?.version) { try { x.version = (await entity(name, ui.version)).value; } catch (e) { x.version = '—'; } }
    render();
  }

  async function restart(name) {
    if (!requireAdmin()) return;
    const ui = BOARDS[name];
    if (!(await SB.ask(`Перезагрузить плату «${ui.title}»? Данные с неё пропадут примерно на полминуты.`))) return;
    try { await act(name, ui.restart, 'press'); toast('Плата перезагружается'); }
    catch (e) { toast('Не получилось: ' + e.message, true); }
  }

  async function flash(name, el) {
    if (!requireAdmin()) return;
    if (flashing) return toast('Уже идёт прошивка другой платы', true);
    const f = el.querySelector('[data-file]').files[0];
    if (!f) return toast('Выбери файл прошивки', true);
    const ui = BOARDS[name];
    if (!(await SB.ask(`Прошить «${ui.title}» файлом ${f.name} (${Math.round(f.size / 1024)} КБ)?\n\nЕсли файл от другой платы, она может не загрузиться — проверь имя.`))) return;
    const msg = el.querySelector('[data-otamsg]');
    flashing = true;
    el.querySelectorAll('button').forEach((b) => (b.disabled = true));
    msg.textContent = 'Загружаю прошивку на плату… это занимает до минуты, не закрывай страницу.';
    const before = SB.T[name] || 0;
    try {
      const r = await api(`/api/board/${name}/ota`, { method: 'POST', body: await f.arrayBuffer(), headers: { 'Content-Type': 'application/octet-stream' } });
      msg.textContent = '✔ ' + r.message + '. Жду, когда плата вернётся…';
      toast('Прошивка залита');
      // Success = the board pushes again after the reboot.
      for (let i = 0; i < 40; i++) {
        await new Promise((res) => setTimeout(res, 3000));
        if ((SB.T[name] || 0) > before + 5) { msg.textContent = '✔ ' + r.message + '. Плата вернулась и шлёт данные.'; probe(name); break; }
        if (i === 39) msg.textContent = '✔ Прошивка залита, но плата пока не прислала данных — проверь через минуту.';
      }
    } catch (e) {
      msg.textContent = '✘ ' + e.message;
      toast('Прошивка не удалась: ' + e.message, true);
    } finally {
      flashing = false;
      el.querySelectorAll('button').forEach((b) => (b.disabled = false));
    }
  }

  // Firmware from the release library: Solarbox fetches the board's image
  // (built on demand the first time), checks the signature and flashes it.
  async function fromLibrary(name, el) {
    if (!requireAdmin()) return;
    if (flashing) return toast('Уже идёт прошивка другой платы', true);
    const ui = BOARDS[name];
    if (!(await SB.ask(`Обновить прошивку «${ui.title}» до свежей сборки Solarbox?\n\nПлата перезагрузится, настройки (Wi-Fi, BMS) сохранятся.`, { ok: 'Обновить' }))) return;
    const msg = el.querySelector('[data-otamsg]');
    flashing = true;
    el.querySelectorAll('button').forEach((b) => (b.disabled = true));
    const before = SB.T[name] || 0;
    try {
      let r;
      for (let k = 0; k < 80; k++) {
        msg.textContent = k ? 'Прошивка собирается (≈3–5 мин, один раз для всех таких плат)…' : 'Получаю прошивку и загружаю на плату… до минуты, не закрывайте страницу.';
        r = await api(`/api/board/${name}/update`, { json: {} });
        if (r.status !== 'building') break;
        await new Promise((res) => setTimeout(res, 15000));
      }
      if (!r.ok) throw new Error('сборка идёт слишком долго');
      msg.textContent = `✔ Прошивка ${r.target} ${r.version} залита. Жду, когда плата вернётся…`;
      for (let i = 0; i < 40; i++) {
        await new Promise((res) => setTimeout(res, 3000));
        if ((SB.T[name] || 0) > before + 5) { msg.textContent = `✔ ${r.target} ${r.version}: плата вернулась и шлёт данные.`; probe(name); break; }
        if (i === 39) msg.textContent = '✔ Прошивка залита, но плата пока не прислала данных — проверьте через минуту.';
      }
    } catch (e) {
      msg.textContent = '✘ ' + e.message;
      toast('Обновление не удалось: ' + e.message, true);
    } finally {
      flashing = false;
      el.querySelectorAll('button').forEach((b) => (b.disabled = false));
    }
  }

  async function load() {
    try { list = (await api('/api/boards')).boards; } catch (e) { list = []; }
    await loadStick();
    await loadJk();
    $('#boards').innerHTML = (stick ? stickCard() : '') + jk.map(jkCard).join('') + (list.length ? list.map(card).join('')
      : stick || jk.length ? '' : '<div class="empty">Плат пока нет — подключите их в <a href="/wizard.html">мастере настройки</a>.</div>') + searchPanel();
    const sp = document.getElementById('stick-search');
    sp.querySelector('[data-find]').onclick = () => search(sp);
    sp.querySelector('[data-ask]').onclick = () => { const ip = sp.querySelector('[data-ip]').value.trim(); if (ip) search(sp, ip); else toast('Введите адрес стика', true); };
    for (const b of list) {
      const el = document.getElementById('bd-' + b.name);
      el.querySelector('[data-ping]').onclick = () => probe(b.name);
      el.querySelector('[data-restart]').onclick = () => restart(b.name);
      el.querySelector('[data-flash]').onclick = () => flash(b.name, el);
      el.querySelector('[data-lib]').onclick = () => fromLibrary(b.name, el);
      probe(b.name);
    }
    built = true;
    render();
  }

  page('boards', { show() { if (!built) load(); else list.forEach((b) => probe(b.name)); }, tick: render });
})();
