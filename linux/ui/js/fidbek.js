// Popup uwagi do tiketu (fidbek z oknem, TASK-90): karta na środku ekranu z polem tekstu (dyktowanie View+≡ albo klawiatura X),
// przełącznikiem „załącz zrzut ekranu” i polem „od razu uruchom sesję w projekcie”. ≡ Wyślij oddaje uwagę i okno OD RAZU się zamyka:
// wysyłka idzie w tle, a wynik (numer tiketu albo błąd) pokazuje demon jako krótkie powiadomienie (znacznik `fidbek-okno-wyslane-<id>`,
// który zostawia Rust w `fidbek_send`). Błąd zapisu prośby (za krótka uwaga, brak folderu biblioteki) zostaje w oknie — można poprawić albo anulować.
// Dane wyłącznie przez Bridge (fidbek_pending / fidbek_send / fidbek_close; w przeglądzie fidbek_reply / fidbek_approve / fidbek_dismiss)
// i zdarzenia state / live_text / result / error. Ścieżek ani poleceń UI nie przekazuje: Rust sam liczy je z id. To osobna strona
// (bez padnav.js/deck.js), więc ma własną pętlę Gamepad API.
// Pad: A = to, co ma fokus (w polu otwiera WSPÓLNĄ klawiaturę ekranową js/keyboard.js, na przełączniku przełącza), B = anuluj (zawsze;
// przy otwartej klawiaturze/podglądzie najpierw je zamyka), X = pisz, Y = podgląd zrzutu (w podglądzie A przełącza „załącz”, B/Y zamyka),
// ≡ = wyślij (po PUSZCZENIU i tylko bez View w międzyczasie), View+≡ = dyktowanie (przełącznik). D-pad: pole → zrzut → sesja → przyciski.
// Wyjście nie zależy tylko od tej strony: powłoka zamyka formularz także po przytrzymaniu B czytanym z pada w Rust i gdy oczekująca uwaga zniknie.
// Tryb przeglądu (`tryb: "przeglad"`, przytrzymanie skrótu w trybie przełącznika): bez formularza, od razu propozycje uwagi wysłanej przez demona.
(function () {
  'use strict';
  var MIN_CHARS = 3, REPLY_EVERY_MS = 700, INACTIVE_CLOSE_MS = 4000, SENT_CLOSE_MS = 900;
  // testy mogą skrócić czasy (init script); domyślnie 90 s oczekiwania na tiket i 6 s do zamknięcia po sukcesie (przegląd)
  var REPLY_TIMEOUT_MS = window.DIKTILO_FB_TIMEOUT_MS || 90000, CLOSE_AFTER_S = window.DIKTILO_FB_CLOSE_S || 6;

  function $(id) { return document.getElementById(id); }
  var html = document.documentElement;
  var root = $('fb'), text = $('fb-text'), msg = $('fb-msg'), ctx = $('fb-ctx'), titleEl = $('fb-title'), bg = $('fb-bg');
  var typeBtn = $('fb-type'), recBtn = $('fb-rec'), recLabel = $('fb-rec-label'), sendBtn = $('fb-send'), cancelBtn = $('fb-cancel');
  var cancelLabel = $('fb-cancel-label');
  var shotToggle = $('fb-shot-toggle'), shotState = $('fb-shot-state'), sessToggle = $('fb-session'), sessLabel = $('fb-session-label');
  var shotImg = $('fb-shot-img'), previewState = $('fb-preview-state'), shotNone = $('fb-shot-none'), shotView = $('fb-shot'), shotZoom = $('fb-shot-zoom');
  var preview = $('fb-preview'), previewImg = $('fb-preview-img');
  var ghostPre = $('fb-ghost-pre'), ghostLive = $('fb-ghost-live'), ghost = $('fb-ghost');
  var resTitle = $('fb-result-title'), resTicket = $('fb-ticket'), resDetail = $('fb-result-detail'), resList = $('fb-tickets');
  var propLead = $('fb-prop-lead'), propList = $('fb-prop-list'), propMsg = $('fb-prop-msg'), approveBtn = $('fb-approve'), approveLabel = $('fb-approve-label');

  var state = 'loading', withShot = true, hasShot = false, session = false, recState = 'idle', myRec = false;
  var propItems = [], propRows = [], busy = false, sentId = null, pollTimer = 0, closeTimer = 0, countTimer = 0, lastBtn = null, closing = false;
  var isDeck = window.DIKTILO_UI === 'deck' || html.classList.contains('deck');
  var reviewMode = false;   // tryb przeglądu: uwaga już poszła (demon), okno pokazuje tylko jej propozycje; B = odrzuć

  // teksty klawiatury ekranowej (kbd.*, pad.kbd*) z i18n/pl.json; otwarcie czeka na słownik
  var i18nOk = false;
  var i18nReady = I18n.load('pl').then(function () { i18nOk = true; }, function () { i18nOk = true; });

  function kbOpen() { return !!(window.Keyboard && Keyboard.isOpen()); }

  function setState(s) {
    state = s; root.dataset.state = s;
    cancelLabel.textContent = s === 'form' ? 'Anuluj' : s === 'proposals' ? 'Odrzuć' : 'Zamknij';
    if (s !== 'form' && s !== 'loading' && s !== 'proposals') cancelBtn.focus();
    showFocus();
  }
  function setMsg(kind, str) { root.dataset.msg = kind || ''; msg.textContent = str || ''; propMsg.textContent = str || ''; }
  function errText(e) {
    if (e && Array.isArray(e.detail) && e.detail.length) return e.detail.map(function (x) { return x.message; }).join('; ');
    var m = e && (e.detail || e.message);
    return String(m || (typeof e === 'string' ? e : 'Nie udało się wysłać uwagi.'));
  }

  // ---------- zrzut ekranu i sesja ----------
  function setShot(on) {
    if (!hasShot) on = false;
    withShot = on;
    shotToggle.setAttribute('aria-checked', on ? 'true' : 'false');
    shotToggle.disabled = !hasShot;
    shotState.textContent = on ? 'tak' : 'nie'; previewState.textContent = on ? 'tak' : 'nie';
    root.dataset.shot = on ? 'on' : 'off';
  }
  function toggleShot() { if (state === 'form' && !busy) setShot(!withShot); }
  function setSession(on) { session = !!on; sessToggle.setAttribute('aria-checked', session ? 'true' : 'false'); root.dataset.session = session ? 'on' : 'off'; }
  function toggleSession() { if ((state === 'form' || state === 'proposals') && !busy) setSession(!session); }
  // podgląd na całym ekranie (Y albo miniatura): w podglądzie A przełącza „załącz do uwagi”, B / Y / Esc / dotyk zamykają, reszta pada jest ignorowana
  function previewOpen() { return !preview.hidden; }
  function openPreview() {
    if (state !== 'form' || busy) return;
    if (!previewImg.src) { setMsg('error', 'Brak zrzutu do podglądu.'); return; }
    if (kbOpen()) Keyboard.close(false);
    preview.hidden = false;
  }
  function closePreview() { preview.hidden = true; shotView.focus(); showFocus(); }

  // ---------- dyktowanie ----------
  function append(t) {
    t = (t || '').trim(); if (!t) return;
    var cur = text.value;
    text.value = cur && !/\s$/.test(cur) ? cur + ' ' + t : cur + t;
    text.focus();
    text.setSelectionRange(text.value.length, text.value.length);
    setMsg('', '');
  }
  // tekst na żywo: szara kursywa za dotychczasowym tekstem pola (kopia pola .fb-ghost); po wyniku wraca zwykłe pismo
  function setLive(on, str) {
    root.dataset.live = on ? 'on' : 'off';
    if (!on) { ghostPre.textContent = ''; ghostLive.textContent = ''; return; }
    var cur = text.value;
    ghostPre.textContent = cur && !/\s$/.test(cur) ? cur + ' ' : cur;
    ghostLive.textContent = str || 'Słucham…';
    ghost.scrollTop = ghost.scrollHeight;
  }
  function renderRec() {
    var recording = recState === 'recording', processing = recState === 'processing';
    recBtn.setAttribute('aria-pressed', recording ? 'true' : 'false');
    recBtn.setAttribute('aria-disabled', processing ? 'true' : 'false');   // nie disabled: przycisk zachowuje fokus pada
    recLabel.textContent = recording ? 'Zakończ' : processing ? 'Rozpoznaję…' : 'Dyktuj';
    if (!recording && !processing) setLive(false);
    else if (myRec && !ghostLive.textContent) setLive(true);
  }
  function toggleRecord() {
    if (state !== 'form' || busy) return;
    if (recState === 'recording') { Bridge.stopRecording().catch(function (e) { setMsg('error', errText(e)); }); return; }
    if (recState !== 'idle' && recState !== 'done' && recState !== 'error') return;
    if (kbOpen()) Keyboard.close(false);
    myRec = true; setMsg('', '');
    Bridge.startRecording().catch(function (e) { myRec = false; setLive(false); setMsg('error', errText(e)); });
  }
  Bridge.on('state', function (s) {
    recState = s.state; renderRec();
    if (recState === 'idle') myRec = false;
  });
  Bridge.on('live_text', function (s) { if (myRec && recState === 'recording') setLive(true, s.text || ''); });
  Bridge.on('result', function (r) {
    // Deck: wynik wraca zdarzeniem (nic się nie wkleja). Pulpit: tekst wkleił się do pola sam.
    setLive(false);
    if (isDeck && myRec && state === 'form') append(r.final || r.raw);
    myRec = false;
  });
  Bridge.on('error', function (e) { myRec = false; setLive(false); if (state === 'form') setMsg('error', e.message || 'Błąd rozpoznawania.'); });

  // ---------- klawiatura ekranowa (wspólna, js/keyboard.js) ----------
  function openKeyboard() {
    if (state !== 'form' || busy || recState === 'recording' || recState === 'processing' || !window.Keyboard) return;
    if (!i18nOk) { i18nReady.then(openKeyboard); return; }
    root.dataset.kb = 'open';
    Keyboard.open(text, { onClose: function () { root.dataset.kb = ''; showFocus(); } });
  }

  // ---------- wysyłka: w tle, okno od razu się zamyka ----------
  function send() {
    if (state !== 'form' || busy) return;
    if (kbOpen()) Keyboard.close(false);
    if (recState === 'recording' || recState === 'processing') { setMsg('error', 'Najpierw zakończ dyktowanie.'); return; }
    var v = text.value.trim();
    if (v.length < MIN_CHARS) { setMsg('error', 'Uwaga jest za krótka — podyktuj albo wpisz coś więcej.'); text.focus(); return; }
    busy = true; setMsg('', 'Wysyłam…');
    Bridge.fidbekSend(v, withShot, session).then(function (r) {
      busy = false; sentId = r && r.id; text.readOnly = true;
      resTitle.textContent = '✓ Wysłano';
      resTicket.hidden = true; resList.hidden = true; resDetail.hidden = false;
      resDetail.textContent = session ? 'Wynik przyjdzie w powiadomieniu, a sesja w projekcie ruszy po założeniu tiketu.' : 'Wynik przyjdzie w powiadomieniu.';
      setState('sent'); setMsg('', '');
      closeTimer = setTimeout(close, SENT_CLOSE_MS);   // chwila na potwierdzenie; powłoka i tak wychodzi, gdy uwaga zniknie
    }, function (e) {
      busy = false; setMsg('error', errText(e));
    });
  }
  // odpowiedź serwera na prośbę `id` (przegląd: uwaga albo zatwierdzenie): propozycje -> ekran akceptacji, done -> tikety, failed/brak -> błąd
  function pollReply(id, t0) {
    pollTimer = setTimeout(function () {
      Bridge.fidbekReply(id).then(function (r) {
        if (r.state === 'proposals' && r.items && r.items.length) showProposals(r.items);
        else if (r.state === 'done') done(r.text || 'Tiket gotowy');
        else if (r.state === 'failed') fail('Serwer nie utworzył tiketu', 'Serwer: ' + (r.text || 'błąd'));
        else if (Date.now() - t0 > REPLY_TIMEOUT_MS) fail('Brak odpowiedzi serwera', 'Tiket może jeszcze powstać — sprawdź w aplikacji Tikety.');
        else pollReply(id, t0);
      }, function () { pollReply(id, t0); });
    }, REPLY_EVERY_MS);
  }

  // ---------- przegląd: propozycje tiketów ----------
  var KIND_LABEL = { blad: 'Błąd', pomysl: 'Pomysł', uwaga: 'Uwaga' };
  function chosenIdx() { var o = []; propRows.forEach(function (b, i) { if (b.getAttribute('aria-checked') === 'true') o.push(i); }); return o; }
  function renderApprove() {
    var n = chosenIdx().length;
    approveLabel.textContent = n === propRows.length ? 'Załóż tikety (' + n + ')' : n ? 'Załóż wybrane (' + n + ')' : 'Załóż tikety';
    approveBtn.setAttribute('aria-disabled', n ? 'false' : 'true');
  }
  function toggleProp(b) {
    if (state !== 'proposals' || busy) return;
    b.setAttribute('aria-checked', b.getAttribute('aria-checked') === 'true' ? 'false' : 'true');
    setMsg('', ''); renderApprove();
  }
  function toggleAllProps() {
    if (state !== 'proposals' || busy) return;
    var on = chosenIdx().length !== propRows.length;
    propRows.forEach(function (b) { b.setAttribute('aria-checked', on ? 'true' : 'false'); });
    setMsg('', ''); renderApprove();
  }
  function showProposals(items) {
    propItems = items.slice(0, 8); propRows = []; propList.textContent = '';
    propItems.forEach(function (it, i) {
      var b = document.createElement('button'); b.type = 'button'; b.className = 'fb-prop'; b.setAttribute('role', 'checkbox'); b.setAttribute('aria-checked', 'true');
      var box = document.createElement('span'); box.className = 'fb-prop-box'; box.setAttribute('aria-hidden', 'true');
      var body = document.createElement('span'); body.className = 'fb-prop-body';
      var head = document.createElement('span'); head.className = 'fb-prop-head';
      var title = document.createElement('span'); title.className = 'fb-prop-title'; title.textContent = (i + 1) + '. ' + (it.title || '');
      var kind = document.createElement('span'); kind.className = 'fb-prop-kind'; kind.dataset.kind = it.kind || 'uwaga'; kind.textContent = KIND_LABEL[it.kind] || 'Uwaga';
      var desc = document.createElement('span'); desc.className = 'fb-prop-desc'; desc.textContent = it.description || '';
      head.appendChild(title); head.appendChild(kind); body.appendChild(head); if (it.description) body.appendChild(desc);
      b.appendChild(box); b.appendChild(body);
      b.addEventListener('click', function () { toggleProp(b); });
      propList.appendChild(b); propRows.push(b);
    });
    var n = propItems.length;
    propLead.textContent = n === 1 ? 'Z uwagi powstał 1 tiket — sprawdź go i zatwierdź.'
      : 'Z uwagi ' + (n < 5 ? 'powstały ' + n + ' tikety' : 'powstało ' + n + ' tiketów') + ' — odznacz te, których nie chcesz, i zatwierdź.';
    busy = false; setMsg('', ''); renderApprove();
    setState('proposals'); propRows[0].focus(); showFocus();
  }
  // zatwierdzenie: serwer zakłada wybrane tikety; odpowiedź czytamy pod id prośby zatwierdzającej
  function approve() {
    if (state !== 'proposals' || busy) return;
    var chosen = chosenIdx();
    if (!chosen.length) { setMsg('error', 'Zaznacz co najmniej jeden tiket albo odrzuć wszystkie.'); return; }
    busy = true; setMsg('', 'Zatwierdzam…');
    Bridge.fidbekApprove(sentId, chosen, session).then(function (r) {
      busy = false;
      resTitle.textContent = 'Zatwierdzono'; resTicket.hidden = true; resList.hidden = true; resDetail.hidden = false;
      resDetail.textContent = chosen.length === 1 ? 'Zakładam tiket…' : 'Zakładam ' + chosen.length + ' tikety…';
      setState('waiting'); setMsg('', '');
      pollReply(r.id, Date.now());
    }, function (e) { busy = false; setMsg('error', errText(e)); });
  }
  // tiket gotowy (przegląd): przycisk "Zamknij · za N s" odlicza i zamyka okno
  function done(str) {
    var lines = String(str).split('\n').map(function (l) { return l.trim(); }).filter(Boolean);
    var parsed = lines.map(function (l) { return /^(\S+-\d+(?:\.\d+)*)\s*[—–-]\s*(.+)$/.exec(l); });
    var multi = lines.length > 1 && parsed.every(Boolean);
    var m = multi ? null : parsed[0];
    resTitle.textContent = multi ? '✓ Tikety gotowe (' + lines.length + ')' : '✓ Tiket gotowy';
    resList.textContent = ''; resList.hidden = !multi;
    if (multi) parsed.forEach(function (x) {
      var li = document.createElement('li'), no = document.createElement('b'), t = document.createElement('span');
      no.textContent = x[1]; t.textContent = x[2]; li.appendChild(no); li.appendChild(t); resList.appendChild(li);
    });
    resTicket.hidden = !m; resTicket.textContent = m ? m[1] : '';
    resDetail.hidden = multi; resDetail.textContent = m ? m[2] : multi ? '' : str;
    var left = CLOSE_AFTER_S;
    var tick = function () { cancelLabel.textContent = 'Zamknij · za ' + left + ' s'; };
    setState('done'); tick();
    countTimer = setInterval(function () { if (--left <= 0) { clearInterval(countTimer); close(); } else tick(); }, 1000);
  }
  function fail(title, detail) {
    resTitle.textContent = title; resTicket.hidden = true; resList.hidden = true; resDetail.hidden = false; resDetail.textContent = detail;
    setState('error'); setMsg('', '');
  }

  // ---------- zamknięcie ----------
  function close() {
    if (closing) return;
    closing = true;
    clearTimeout(pollTimer); clearTimeout(closeTimer); clearInterval(countTimer);
    if (kbOpen()) Keyboard.close(false);
    if (recState === 'recording' || recState === 'processing') Bridge.cancelRecording().catch(function () {});
    // powłoka okna (Rust) zamyka formularz po tej komendzie; w przeglądarce (MOCK) zostaje stan „closed”
    Bridge.fidbekClose().then(function () { if (Bridge.kind !== 'tauri') root.dataset.closed = 'yes'; }, function () { closing = false; });
  }
  function cancel() {
    // przegląd + propozycje: B odrzuca uwagę (znacznik w kolejce), inaczej wracałaby przy następnym przeglądzie
    if (reviewMode && state === 'proposals' && sentId) { Bridge.fidbekDismiss(sentId).then(close, close); return; }
    close();
  }

  // ---------- fokus pada ----------
  function buttons() {
    return [typeBtn, recBtn, sendBtn, approveBtn, cancelBtn].filter(function (b) { return b.getClientRects().length > 0 && b.getAttribute('aria-disabled') !== 'true'; });
  }
  function showFocus() { root.dataset.focus = document.activeElement === text && state === 'form' ? 'text' : 'btn'; }
  // rzędy: pole tekstowe, zrzut (miniatura + przełącznik; tylko gdy jest zrzut), sesja, przyciski; lewo/prawo działa w obrębie rzędu
  function shotRow() { return [shotView, shotToggle].filter(function (b) { return !b.disabled; }); }
  function rows() {
    var r = [];
    if (state === 'form') { r.push([text]); if (hasShot) r.push(shotRow()); r.push([sessToggle]); }
    if (state === 'proposals') { propRows.forEach(function (b) { r.push([b]); }); r.push([sessToggle]); }
    r.push(buttons());
    return r.filter(function (x) { return x.length > 0; });
  }
  function moveFocus(dir) {
    var a = document.activeElement, bs = buttons(), rs = rows(), ri = -1, i;
    for (i = 0; i < rs.length; i++) if (rs[i].indexOf(a) >= 0) ri = i;
    if (bs.indexOf(a) >= 0) lastBtn = a;
    if (ri < 0) { var last = rs[rs.length - 1]; if (last && last.length) last[0].focus(); showFocus(); return; }
    if (dir === 'up' || dir === 'down') {
      var to = rs[ri + (dir === 'up' ? -1 : 1)];
      if (to) (to.length > 1 && lastBtn && to.indexOf(lastBtn) >= 0 ? lastBtn : to[0]).focus();
    } else if (rs[ri].length > 1) {
      var n = Math.max(0, Math.min(rs[ri].length - 1, rs[ri].indexOf(a) + (dir === 'right' ? 1 : -1)));
      rs[ri][n].focus();
    }
    showFocus();
  }
  function activate() {
    var a = document.activeElement;
    if (a === text) return openKeyboard();
    if (propRows.indexOf(a) >= 0) return toggleProp(a);
    if (a === shotView) return openPreview();
    if (a === shotToggle || a === sessToggle || buttons().indexOf(a) >= 0) return a.click();
    var bs = buttons(); if (bs.length) bs[0].focus(); showFocus();
  }
  // akcje abstrakcyjne jak w padnav.js: up/down/left/right, activate (A), back (B), delete (X), space (Y), prevScreen/nextScreen (L1/R1), prevPage/nextPage (L2/R2);
  // dodatkowo menu (≡ puszczone bez View) i record (View+≡). Przy otwartej klawiaturze X/Y/A/B idą do klawiatury (usuń / spacja / wpisz / zamknij).
  function dispatch(a) {
    html.classList.add('padnav');
    if (a === 'record') { if (isDeck && !previewOpen()) toggleRecord(); return; }   // pulpit: dyktowanie z pada robi usługa (wkleja do pola)
    if (previewOpen()) { if (a === 'back' || a === 'space') closePreview(); else if (a === 'activate') toggleShot(); return; }
    if (a === 'menu') { if (kbOpen()) return; if (state === 'proposals') approve(); else send(); return; }
    if (kbOpen()) { Keyboard.handle(a); return; }
    if (a === 'back') { cancel(); return; }   // B: zawsze wyjście (także w trakcie wysyłki)
    if (a === 'up' || a === 'down' || a === 'left' || a === 'right') moveFocus(a);
    else if (a === 'activate') activate();
    else if (a === 'delete') openKeyboard();                                                   // X: pisz
    else if (a === 'space') { if (state === 'proposals') toggleAllProps(); else openPreview(); }   // Y: podgląd zrzutu (propozycje: zaznacz wszystko)
  }

  // ---------- sterowanie ----------
  typeBtn.addEventListener('click', openKeyboard);
  recBtn.addEventListener('click', toggleRecord);
  sendBtn.addEventListener('click', send);
  approveBtn.addEventListener('click', approve);
  cancelBtn.addEventListener('click', cancel);
  shotToggle.addEventListener('click', toggleShot);
  sessToggle.addEventListener('click', toggleSession);
  shotView.addEventListener('click', openPreview);
  preview.addEventListener('click', closePreview);
  text.addEventListener('focus', showFocus); text.addEventListener('blur', function () { setTimeout(showFocus, 0); });
  document.addEventListener('pointerdown', function () { html.classList.remove('padnav'); }, true);
  document.addEventListener('keydown', function (e) {
    if (e.key === 'Escape') { e.preventDefault(); if (previewOpen()) closePreview(); else if (kbOpen()) Keyboard.close(true); else cancel(); }
    else if (e.key === 'Enter' && (e.ctrlKey || e.metaKey)) { e.preventDefault(); if (state === 'proposals') approve(); else send(); }
    else if (e.key === 'F2') { e.preventDefault(); toggleRecord(); }
    else if (!kbOpen() && !e.ctrlKey && !e.altKey && !e.metaKey && /^Arrow(Up|Down|Left|Right)$/.test(e.key) && document.activeElement !== text) {
      e.preventDefault(); html.classList.add('padnav'); moveFocus(e.key.slice(5).toLowerCase());   // strzałki poza polem: jak D-pad
    }
  });

  // Pad przez Gamepad API (mapowanie standard: 0 A, 1 B, 2 X, 3 Y, 4 L1, 5 R1, 6 L2, 7 R2, 8 View/Back, 9 Menu/Start, 12-15 d-pad, lewy drążek jak d-pad).
  // Zbocze narastające; kierunki i X (usuń w klawiaturze) powtarzają się po 400 ms co 120 ms; przycisk trzymany w chwili startu pętli nie odpala akcji.
  // X i Y: WebKitGTK na Decku (libmanette + wirtualny pad Steama) zgłasza je odwrotnie niż standard W3C — przycisk opisany X przychodzi jako 3,
  // Y jako 2 (obserwacja usera 2026-11-11, TASK-72; na pulpicie z Chrome zostaje standard). Zamiana dotyczy tylko trybu Deck.
  // View (8) i Menu (9) nie idą tą tabelą: patrz padChord (Menu odpala po puszczeniu, View+Menu to dyktowanie). Indeksy 8/9 na Decku niesprawdzone —
  // L3+R3 (10+11) pokazuje diagnostykę z numerami wciśniętych przycisków.
  var VIEW = 8, MENU = 9;
  var BTN = { 0: 'activate', 1: 'back', 4: 'prevScreen', 5: 'nextScreen', 6: 'prevPage', 7: 'nextPage' };
  BTN[isDeck ? 3 : 2] = 'delete'; BTN[isDeck ? 2 : 3] = 'space';
  var STICK = { up: [1, -1], down: [1, 1], left: [0, -1], right: [0, 1] }, DPAD = { up: 12, down: 13, left: 14, right: 15 };
  var DEAD = 0.5, DELAY = 400, REPEAT = 120;
  var held = {}, repeatOk = {}, prime = true, menuWas = false, menuTainted = false, chordFired = false, diagOn = false, diagWas = false;
  function pressed(b) { return !!b && (b.pressed || b.value > 0.5); }
  // View+Menu = dyktowanie; Menu samo = wyślij, ale dopiero po puszczeniu i tylko gdy View nie było wciśnięte w trakcie (inaczej akord dałby i nagranie, i wysyłkę)
  function padChord(view, menu) {
    if (view && menu) { menuTainted = true; if (!chordFired) { chordFired = true; dispatch('record'); } }
    if (menu && !menuWas && view) menuTainted = true;
    if (!menu && menuWas) { if (!menuTainted) dispatch('menu'); menuTainted = false; }
    if (!view && !menu) chordFired = false;
    menuWas = menu;
  }
  // diagnostyka pada (L3+R3 przełącza): numery wciśniętych przycisków — do sprawdzenia mapowania na Decku
  function padDiag(pads, on) {
    var el = $('fb-pad-diag');
    if (on !== diagWas && on) { diagOn = !diagOn; if (el) el.hidden = !diagOn; }
    diagWas = on;
    if (!diagOn || !el) return;
    var idx = [];
    pads.forEach(function (p) { for (var i = 0; i < p.buttons.length; i++) if (pressed(p.buttons[i])) idx.push(i); });
    el.textContent = 'Przyciski: ' + (idx.join(', ') || '—');
  }
  function padLoop(ts) {
    var pads = [];
    try { pads = Array.prototype.filter.call(navigator.getGamepads() || [], function (p) { return p && p.connected !== false; }); } catch (e) { pads = []; }
    if (!pads.length) { held = {}; prime = true; menuWas = false; menuTainted = false; chordFired = false; }
    else {
      var now = {}, view = false, menu = false, sticks = false;
      pads.forEach(function (p) {
        view = view || pressed(p.buttons[VIEW]); menu = menu || pressed(p.buttons[MENU]);
        sticks = sticks || (pressed(p.buttons[10]) && pressed(p.buttons[11]));
        Object.keys(BTN).forEach(function (i) { if (pressed(p.buttons[i])) now[BTN[i]] = true; });
        Object.keys(DPAD).forEach(function (d) {
          var ax = p.axes ? p.axes[STICK[d][0]] : 0;
          if (pressed(p.buttons[DPAD[d]]) || (typeof ax === 'number' && ax * STICK[d][1] > DEAD)) now[d] = true;
        });
      });
      padDiag(pads, sticks);
      if (prime) { menuWas = menu; menuTainted = menu; chordFired = view && menu; }   // przycisk trzymany przy starcie pętli nie odpala akcji
      else padChord(view, menu);
      Object.keys(now).forEach(function (a) {
        if (prime) { held[a] = ts + DELAY; return; }
        if (held[a] == null) { held[a] = ts + DELAY; repeatOk[a] = kbOpen(); dispatch(a); }   // X powtarza się tylko jako „usuń” w klawiaturze (nie po otwarciu jej tym X)
        else if ((STICK[a] || (a === 'delete' && repeatOk[a])) && ts >= held[a]) { held[a] = ts + REPEAT; dispatch(a); }
      });
      Object.keys(held).forEach(function (a) { if (!now[a]) delete held[a]; });
      prime = false;
    }
    window.requestAnimationFrame(padLoop);
  }
  if (navigator.getGamepads) window.requestAnimationFrame(padLoop);

  // ---------- start ----------
  function init(p, err) {
    if (!p || !p.active) {
      resTitle.textContent = 'Brak oczekującej uwagi'; resTicket.hidden = true; resDetail.textContent = err ? errText(err) : 'Okno zamknie się samo.';
      setState('inactive'); text.disabled = true;
      closeTimer = setTimeout(close, INACTIVE_CLOSE_MS); return;
    }
    if (p.app) sessLabel.textContent = 'Od razu uruchom sesję w projekcie ' + p.app;
    setSession(false);
    if (p.podglad && isDeck) bg.src = p.podglad;   // tło popupu: aplikacja, z której wywołano uwagę
    if (p.tryb === 'przeglad') {
      reviewMode = true; sentId = p.id; text.readOnly = true;
      $('fb-session-sub').textContent = 'Claude zajmie się założonymi tiketami w repo aplikacji';
      root.dataset.mode = 'review';
      titleEl.textContent = 'Przegląd tiketów';
      resTitle.textContent = 'Przegląd tiketów'; resTicket.hidden = true; resList.hidden = true; resDetail.textContent = 'Czekam na propozycje z ostatniej uwagi…';
      setState('waiting'); setMsg('', '');
      pollReply(sentId, Date.now());
      return;
    }
    var where = [p.widok, p.app].filter(Boolean).join(' · ');
    if (where) { ctx.textContent = where; ctx.hidden = false; }
    hasShot = !!p.zrzut;
    if (p.podglad) { shotImg.src = p.podglad; previewImg.src = p.podglad; shotImg.hidden = false; shotNone.hidden = true; }
    else { shotImg.hidden = true; shotNone.hidden = false; shotNone.textContent = hasShot ? 'Zrzut gotowy' : 'Brak zrzutu'; }
    shotView.disabled = !p.podglad; shotZoom.hidden = !p.podglad;
    setShot(hasShot);
    setState('form'); renderRec();
    text.focus(); showFocus();   // fokus startowy: pole tekstowe (A albo X otwiera klawiaturę; View+≡ dyktuje, ≡ wysyła)
    Bridge.getState().then(function (s) { recState = s.state; renderRec(); }, function () {});
  }
  Bridge.fidbekPending().then(function (p) { init(p); }, function (e) { init(null, e); });
})();
