// «Доступ»: opening Solarbox to the internet through the router (port forward
// + IP Cloud name), the certificate fingerprint to check on a new device, and
// who is logged in. Router changes are confirmed with the router password,
// which goes to the router once and is not kept.

(() => {
  const { $, esc, api, toast, page, ask, askText } = SB;
  let d = null, disp = [];

  const when = (t) => {
    const x = new Date(t * 1000), p = (n) => String(n).padStart(2, '0');
    return `${p(x.getDate())}.${p(x.getMonth() + 1)} ${p(x.getHours())}:${p(x.getMinutes())}`;
  };
  const who = (u) => u ? esc(u) : `<span class="muted">${d?.standalone ? 'пароль solarbox' : 'аварийный пароль'}</span>`;

  async function load() {
    try { d = await api('/api/access'); } catch (e) { $('#access').innerHTML = `<div class="panel bad">${esc(e.message)}</div>`; return; }
    try { disp = (await api('/api/displays')).displays; } catch (e) { disp = []; }
    render();
  }

  // Not on a MikroTik: no port forward from here.
  const standalone = () => `<div class="panel"><h2>Доступ из интернета</h2>
      <p>solarbox работает не на роутере MikroTik${d.own_ip ? `, а на отдельной машине <code>${esc(d.own_ip)}</code>` : ''}, поэтому открыть доступ отсюда нельзя.</p>
      <p class="muted small">В локальной сети: <code>https://${esc(d.own_ip || 'адрес-машины')}:${esc(location.port || '443')}</code>. Снаружи — через VPN или проброс порта на вашем роутере.</p>
    </div>`;

  function render() {
    const s = d.status, port = s?.open_port;
    const urls = s && port ? [s.public_ip && `https://${s.public_ip}:${port}`, s.ddns_name && `https://${s.ddns_name}:${port}`].filter(Boolean) : [];
    let state;
    if (!s) state = `<p class="bad">${esc(d.status_error || 'роутер недоступен')}</p>` + (d.cmd_firewall ?
      `<p class="small">Роутеру нужно одно правило: оно пускает solarbox только к REST роутера и больше никуда. Вставьте в терминал роутера (Winbox → New Terminal) и обновите страницу:</p><pre>${esc(d.cmd_firewall)}</pre>` : '');
    else if (port) state = `<p><span class="dot ok"></span><b>Открыт</b> — порт ${port}</p>` +
      urls.map((u) => `<div class="frow"><code>${esc(u)}</code><span></span><button class="btn xs" data-copy="${esc(u)}">Копировать</button></div>`).join('') +
      (s.ddns_name ? '<p class="muted small">Если IP у провайдера меняется, заходите по имени — оно не меняется.</p>' : '') +
      (s.old_rule ? '<p class="small bad">Правило старого вида: по этим адресам заходит только снаружи, из Wi-Fi объекта — нет. Нажмите «Обновить правило» (порт останется тот же).</p>' : '');
    else if (s.grey) state = `<p><span class="dot bad"></span><b>Невозможен</b></p><p class="small">У роутера нет белого адреса (WAN: ${esc(s.wan.join(', '))}): провайдер или роутер выше по сети делает NAT, и проброс отсюда не сработает. Попросите у провайдера белый IP или заходите через MikroTik Back To Home.</p>`;
    else state = `<p><span class="dot"></span><b>Закрыт</b>${s.public_ip ? ` — внешний адрес ${esc(s.public_ip)}` : ''}</p>`;

    $('#access').innerHTML = (d.standalone ? standalone() : `
      <div class="panel"><h2>Доступ из интернета</h2>${state}
        <div class="row">
          ${s && !port && !s.grey ? '<button class="btn on" id="ac-open">Открыть доступ</button>' : ''}
          ${s && port && s.old_rule ? '<button class="btn on" id="ac-fix">Обновить правило</button>' : ''}
          ${s && port ? '<button class="btn danger" id="ac-close">Закрыть доступ</button>' : ''}
          ${!d.service && !d.cmd_firewall ? '<button class="btn" id="ac-svc">Подключить к роутеру</button>' : ''}
        </div>
        <p class="muted small">Изменения на роутере подтверждаются паролем роутера — он уходит роутеру один раз и нигде не сохраняется.
          Открытие включает IP Cloud (имя вида *.sn.mynetname.net) и добавляет одно правило NAT с комментарием <code>solarbox-access</code>; закрытие удаляет только его.</p>
        ${d.cmd_open && !s?.grey ? `<details><summary class="small">Команды RouterOS, если кнопки не работают</summary>
          <p class="small">Открыть:</p><pre>${esc(d.cmd_open)}</pre><p class="small">Закрыть:</p><pre>${esc(d.cmd_close)}</pre></details>` : ''}
        ${s ? `<div class="facts wide" style="margin-top:10px;word-break:break-all">
          <div><span>WAN</span><b class="small">${esc(s.wan.join(', ') || '—')}</b></div>
          <div><span>IP Cloud</span><b class="small">${s.ddns_enabled ? esc(s.ddns_name || 'включён') : 'выключен'}</b></div>
          <div><span>Роутер в сети</span><b class="small">${esc(s.lan?.join(', ') || '—')}</b></div>
          <div><span>Внутренняя связь</span><b class="small muted">solarbox ${esc(d.own_ip || '—')}<br>роутер ${esc((d.router || '—').replace(/^https?:\/\//, ''))}</b></div></div>` : ''}
      </div>`) + `
      <div class="panel"><h2>Сертификат</h2>
        <p class="small">Сертификат solarbox самоподписанный, поэтому браузер на новом устройстве предупредит «соединение не защищено». Перед тем как согласиться, откройте в браузере сведения о сертификате и сверьте отпечаток SHA-256 с этим:</p>
        <pre>${esc(d.fingerprint.slice(0, 47))}\n${esc(d.fingerprint.slice(48))}</pre>
        <p class="muted small">Совпадает — принимайте, это solarbox. Не совпадает — кто-то подменяет соединение, пароль не вводите. Отпечаток не меняется никогда, он же приходит в Telegram при открытии доступа.</p>
        <details><summary class="small">Для скриптов</summary><pre>SB_PIN=${esc(d.pin)}</pre></details>
      </div>
      <div class="panel"><h2>Устройства</h2>
        <p class="small">Программа solarbox на планшете или табло входит не паролем, а своим ключом. <b>Только чтение</b> — ключ открывает сводку <code>/api/display</code> и больше ничего. <b>Управление</b> — ключ даёт всё, что даёт вход паролем, поэтому выдавайте его только устройству, которое стоит в доме.</p>
        ${disp.map((x) => `<div class="frow"><span>${esc(x.name)} · ${x.full ? '<b>управление</b>' : 'только чтение'}<br><span class="muted small">создан ${when(x.created)}${x.seen ? ` · ${esc(x.ip)}` : ' · ещё не заходило'}</span></span><span class="muted small">${x.seen ? when(x.seen) : ''}</span><button class="btn xs danger" data-del="${esc(x.id)}">Отозвать</button></div>`).join('')}
        <div class="row" style="margin-top:8px"><button class="btn" id="ac-disp" data-full="">Добавить табло (только чтение)</button><button class="btn" id="ac-dev" data-full="1">Добавить устройство с управлением</button></div>
        <div id="ac-disp-new"></div>
      </div>
      <div class="panel"><h2>Кто вошёл</h2>
        ${d.sessions.sort((a, b) => b.seen - a.seen).map((x) => `<div class="frow"><span>${who(x.user)} · ${esc(x.browser)}<br><span class="muted small">${esc(x.ip)} · вход ${when(x.created)}</span></span><span class="muted small">${when(x.seen)}</span><span></span></div>`).join('')}
        <div class="row" style="margin-top:8px"><button class="btn" id="ac-all">Выйти везде</button></div>
        <p class="muted small">Сессия живёт 30 дней с последнего захода.${d.standalone ? '' : ' Раз в сутки solarbox проверяет, что пользователь ещё есть на роутере и не отключён, иначе закрывает его сессии.'}</p>
      </div>`;

    $('#access').querySelectorAll('[data-copy]').forEach((b) => (b.onclick = async () => {
      try { await navigator.clipboard.writeText(b.dataset.copy); toast('Скопировано'); } catch (e) { toast(b.dataset.copy); }
    }));
    if ($('#ac-open')) $('#ac-open').onclick = () => change('open', 'Открыть доступ к solarbox из интернета?');
    if ($('#ac-fix')) $('#ac-fix').onclick = () => change('open', null);
    if ($('#ac-close')) $('#ac-close').onclick = () => change('close', 'Закрыть доступ из интернета?');
    if ($('#ac-svc')) $('#ac-svc').onclick = () => change('service', null);
    $('#access').querySelectorAll('[data-del]').forEach((b) => (b.onclick = async () => {
      const x = disp.find((y) => y.id === b.dataset.del);
      if (!(await ask(`Отозвать ключ «${x?.name}»? Устройство сразу потеряет доступ.`, { ok: 'Отозвать', danger: true }))) return;
      try { await api('/api/displays/' + encodeURIComponent(b.dataset.del), { method: 'DELETE' }); toast('Ключ отозван'); } catch (e) { toast(e.message, true); }
      load();
    }));
    const addDevice = async (full) => {
      const name = await askText('Название устройства (например, «Планшет на кухне»)', { ok: 'Дальше', plain: true });
      if (!name) return;
      if (full && !(await ask(`«${name}» получит полное управление solarbox — инвертор, BMS, автоматизации, доступ. Создать ключ?`, { ok: 'Создать' }))) return;
      let r;
      try { r = await api('/api/displays', { json: { name, full } }); } catch (e) { toast(e.message, true); return; }
      await load();
      const host = location.host;
      $('#ac-disp-new').innerHTML = `<p class="small"><b>Ключ показан один раз</b> — сохраните его в программе табло. Потеряли — отзовите и создайте новый.</p>
        <div class="frow"><code style="word-break:break-all">${esc(r.token)}</code><span></span><button class="btn xs" data-copy="${esc(r.token)}">Копировать</button></div>
        <p class="small">Адрес <code>https://${esc(host)}</code>, сертификат проверяется по ключу <code>${esc(d.pin)}</code>. Проверка:</p>
        <pre>curl --insecure --pinnedpubkey 'sha256//${esc(d.pin)}' \\
  -H 'Authorization: Bearer ${esc(r.token)}' \\
  https://${esc(host)}/api/display</pre>`;
      $('#ac-disp-new').querySelectorAll('[data-copy]').forEach((b) => (b.onclick = async () => {
        try { await navigator.clipboard.writeText(b.dataset.copy); toast('Скопировано'); } catch (e) { toast(b.dataset.copy); }
      }));
    };
    $('#ac-disp').onclick = () => addDevice(false);
    $('#ac-dev').onclick = () => addDevice(true);
    $('#ac-all').onclick = async () => {
      if (!(await ask('Закрыть все сессии на всех устройствах, включая эту?', { ok: 'Выйти везде', danger: true }))) return;
      try { await api('/api/logout-all', { method: 'POST' }); } catch (e) { /* login page anyway */ }
      location.href = '/login.html';
    };
  }

  // Router credentials for one change: the logged-in router user, or ask for
  // the login too after an emergency-password login.
  async function change(what, question) {
    if (question && !(await ask(question))) return;
    let user = d.user;
    if (!user) { user = await askText('Логин роутера', { ok: 'Дальше', plain: true }); if (!user) return; }
    const password = await askText(`Пароль роутера (${user})`, { ok: 'Подтвердить' });
    if (!password) return;
    try {
      const r = await api('/api/access/' + what, { json: { user, password } });
      toast(what === 'open' ? `Доступ открыт, порт ${r.port}` : what === 'close' ? 'Доступ закрыт' : 'solarbox подключён к роутеру');
    } catch (e) { toast(e.message, true); }
    load();
  }

  // QR pairing: the device made its key itself and shows only its SHA-256 (h),
  // its name (n) and the certificate key pin it sees (p). A different pin means
  // the device talks to someone else — never add it then.
  SB.pair = async (hash) => {
    const q = new URLSearchParams(hash.slice(hash.indexOf('?') + 1));
    const h = (q.get('h') || '').toLowerCase(), n = (q.get('n') || 'Устройство').trim().slice(0, 40), p = q.get('p') || '';
    history.replaceState(null, '', '/#access');
    window.dispatchEvent(new HashChangeEvent('hashchange'));
    let me; try { me = await api('/api/me'); } catch (e) { toast(e.message, true); return; }
    const norm = (x) => x.replace(/-/g, '+').replace(/_/g, '/').replace(/=+$/, '');
    if (!/^[0-9a-f]{64}$/.test(h)) { await ask('Код устройства в QR повреждён. Покажите QR ещё раз.', { ok: 'Понятно', danger: false }); return; }
    if (!p || norm(p) !== norm(me.pin)) {
      await ask(`⚠ «${n}» видит другой сертификат, чем у этого solarbox. Его соединение перехвачено, или оно нашло другой сервер. Устройство НЕ добавлено.`, { ok: 'Понятно', danger: true });
      return;
    }
    const r = await ask(`Добавить устройство «${n}»?\n\n«С управлением» — полный доступ, как вход паролем: инвертор, BMS, автоматизации, доступ.\n«Только чтение» — только показ данных.`,
      { ok: 'С управлением', extra: 'Только чтение', danger: false });
    if (!r) return;
    try {
      await api('/api/displays', { json: { name: n, full: r === true, hash: h } });
      toast(`Готово: «${n}» подключится само через пару секунд`);
    } catch (e) { toast(e.message, true); }
    if (location.hash === '#access') load();
  };

  page('access', { show: load });
})();
