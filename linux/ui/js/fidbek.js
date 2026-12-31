// Feedback ticket popup (feedback with a window, TASK-90): a card in the middle of the screen with a text field (dictation View+≡ or keyboard X),
// a „załącz zrzut ekranu” (attach a screenshot) toggle and a „od razu uruchom sesję w projekcie” (start a session in the project right away) field. ≡ Send hands the note over and the window closes IMMEDIATELY:
// sending goes on in the background, and the result (ticket number or error) is shown by the daemon as a short notification (marker `fidbek-okno-wyslane-<id>`,
// which Rust leaves in `fidbek_send`). A request write error (note too short, no library folder) stays in the window — it can be fixed or cancelled.
// Data only through Bridge (fidbek_pending / fidbek_send / fidbek_close; in the review fidbek_reply / fidbek_approve / fidbek_dismiss)
// and the state / live_text / result / error events. The UI passes neither paths nor commands: Rust computes them from the id. This is a separate page
// (without padnav.js/deck.js), so it has its own Gamepad API loop.
// Gamepad: A = whatever has focus (in the field it opens the SHARED on-screen keyboard js/keyboard.js, on a toggle it switches), B = cancel (always;
// with the keyboard/preview open it closes them first), X = type, Y = screenshot preview (in the preview A toggles „załącz” (attach), B/Y closes),
// ≡ = send (on RELEASE and only without View in the meantime), View+≡ = dictation (toggle). D-pad: field → screenshot → session → buttons.
// Exit does not depend on this page alone: the shell also closes the form after a B hold read from the gamepad in Rust and when the pending note disappears.
// Review mode (`tryb: "przeglad"`, a shortcut hold in toggle mode): no form, straight to the proposals of the note sent by the daemon.
(function () {
  'use strict';
  var MIN_CHARS = 3, REPLY_EVERY_MS = 700, INACTIVE_CLOSE_MS = 4000, SENT_CLOSE_MS = 900;
  // tests can shorten the times (init script); by default 90 s of waiting for the ticket and 6 s until closing after success (review)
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
  var reviewMode = false;   // review mode: the note has already gone (daemon), the window shows only its proposals; B = reject

  // on-screen keyboard texts (kbd.*, pad.kbd*) from i18n/pl.json; opening waits for the dictionary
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

  // ---------- screenshot and session ----------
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
  // full-screen preview (Y or the thumbnail): in the preview A toggles „załącz do uwagi” (attach to the note), B / Y / Esc / touch close, the rest of the gamepad is ignored
  function previewOpen() { return !preview.hidden; }
  function openPreview() {
    if (state !== 'form' || busy) return;
    if (!previewImg.src) { setMsg('error', 'Brak zrzutu do podglądu.'); return; }
    if (kbOpen()) Keyboard.close(false);
    preview.hidden = false;
  }
  function closePreview() { preview.hidden = true; shotView.focus(); showFocus(); }

  // ---------- dictation ----------
  function append(t) {
    t = (t || '').trim(); if (!t) return;
    var cur = text.value;
    text.value = cur && !/\s$/.test(cur) ? cur + ' ' + t : cur + t;
    text.focus();
    text.setSelectionRange(text.value.length, text.value.length);
    setMsg('', '');
  }
  // live text: grey italics after the field's existing text (a copy of the field .fb-ghost); after the result the regular type returns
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
    recBtn.setAttribute('aria-disabled', processing ? 'true' : 'false');   // not disabled: the button keeps the gamepad focus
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
    // Deck: the result returns as an event (nothing is pasted). Desktop: the text was pasted into the field by itself.
    setLive(false);
    if (isDeck && myRec && state === 'form') append(r.final || r.raw);
    myRec = false;
  });
  Bridge.on('error', function (e) { myRec = false; setLive(false); if (state === 'form') setMsg('error', e.message || 'Błąd rozpoznawania.'); });

  // ---------- on-screen keyboard (shared, js/keyboard.js) ----------
  function openKeyboard() {
    if (state !== 'form' || busy || recState === 'recording' || recState === 'processing' || !window.Keyboard) return;
    if (!i18nOk) { i18nReady.then(openKeyboard); return; }
    root.dataset.kb = 'open';
    Keyboard.open(text, { onClose: function () { root.dataset.kb = ''; showFocus(); } });
  }

  // ---------- sending: in the background, the window closes immediately ----------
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
      closeTimer = setTimeout(close, SENT_CLOSE_MS);   // a moment for confirmation; the shell exits anyway when the note disappears
    }, function (e) {
      busy = false; setMsg('error', errText(e));
    });
  }
  // server response to request `id` (review: a note or an approval): proposals -> approval screen, done -> tickets, failed/missing -> error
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

  // ---------- review: ticket proposals ----------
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
  // approval: the server creates the chosen tickets; we read the response under the id of the approving request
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
  // ticket ready (review): the "Zamknij · za N s" (Close · in N s) button counts down and closes the window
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

  // ---------- closing ----------
  function close() {
    if (closing) return;
    closing = true;
    clearTimeout(pollTimer); clearTimeout(closeTimer); clearInterval(countTimer);
    if (kbOpen()) Keyboard.close(false);
    if (recState === 'recording' || recState === 'processing') Bridge.cancelRecording().catch(function () {});
    // the window shell (Rust) closes the form after this command; in a browser (MOCK) the „closed” state remains
    Bridge.fidbekClose().then(function () { if (Bridge.kind !== 'tauri') root.dataset.closed = 'yes'; }, function () { closing = false; });
  }
  function cancel() {
    // review + proposals: B rejects the note (a marker in the queue), otherwise it would come back at the next review
    if (reviewMode && state === 'proposals' && sentId) { Bridge.fidbekDismiss(sentId).then(close, close); return; }
    close();
  }

  // ---------- gamepad focus ----------
  function buttons() {
    return [typeBtn, recBtn, sendBtn, approveBtn, cancelBtn].filter(function (b) { return b.getClientRects().length > 0 && b.getAttribute('aria-disabled') !== 'true'; });
  }
  function showFocus() { root.dataset.focus = document.activeElement === text && state === 'form' ? 'text' : 'btn'; }
  // rows: text field, screenshot (thumbnail + toggle; only when there is a screenshot), session, buttons; left/right works within a row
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
  // abstract actions as in padnav.js: up/down/left/right, activate (A), back (B), delete (X), space (Y), prevScreen/nextScreen (L1/R1), prevPage/nextPage (L2/R2);
  // additionally menu (≡ released without View) and record (View+≡). With the keyboard open X/Y/A/B go to the keyboard (delete / space / type / close).
  function dispatch(a) {
    html.classList.add('padnav');
    if (a === 'record') { if (isDeck && !previewOpen()) toggleRecord(); return; }   // desktop: gamepad dictation is done by the service (it pastes into the field)
    if (previewOpen()) { if (a === 'back' || a === 'space') closePreview(); else if (a === 'activate') toggleShot(); return; }
    if (a === 'menu') { if (kbOpen()) return; if (state === 'proposals') approve(); else send(); return; }
    if (kbOpen()) { Keyboard.handle(a); return; }
    if (a === 'back') { cancel(); return; }   // B: always exit (also during sending)
    if (a === 'up' || a === 'down' || a === 'left' || a === 'right') moveFocus(a);
    else if (a === 'activate') activate();
    else if (a === 'delete') openKeyboard();                                                   // X: type
    else if (a === 'space') { if (state === 'proposals') toggleAllProps(); else openPreview(); }   // Y: screenshot preview (proposals: select all)
  }

  // ---------- controls ----------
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
      e.preventDefault(); html.classList.add('padnav'); moveFocus(e.key.slice(5).toLowerCase());   // arrows outside the field: like the D-pad
    }
  });

  // Gamepad via the Gamepad API (standard mapping: 0 A, 1 B, 2 X, 3 Y, 4 L1, 5 R1, 6 L2, 7 R2, 8 View/Back, 9 Menu/Start, 12-15 d-pad, left stick like the d-pad).
  // Rising edge; directions and X (delete in the keyboard) repeat after 400 ms every 120 ms; a button held when the loop starts does not fire an action.
  // X and Y: WebKitGTK on the Deck (libmanette + Steam's virtual gamepad) reports them swapped relative to the W3C standard — the button labelled X arrives as 3,
  // Y as 2 (the user's observation 2026-11-11, TASK-72; on desktop with Chrome the standard stays). The swap applies only to Deck mode.
  // View (8) and Menu (9) do not go through this table: see padChord (Menu fires on release, View+Menu is dictation). Indices 8/9 on the Deck are unverified —
  // L3+R3 (10+11) shows diagnostics with the numbers of the pressed buttons.
  var VIEW = 8, MENU = 9;
  var BTN = { 0: 'activate', 1: 'back', 4: 'prevScreen', 5: 'nextScreen', 6: 'prevPage', 7: 'nextPage' };
  BTN[isDeck ? 3 : 2] = 'delete'; BTN[isDeck ? 2 : 3] = 'space';
  var STICK = { up: [1, -1], down: [1, 1], left: [0, -1], right: [0, 1] }, DPAD = { up: 12, down: 13, left: 14, right: 15 };
  var DEAD = 0.5, DELAY = 400, REPEAT = 120;
  var held = {}, repeatOk = {}, prime = true, menuWas = false, menuTainted = false, chordFired = false, diagOn = false, diagWas = false;
  function pressed(b) { return !!b && (b.pressed || b.value > 0.5); }
  // View+Menu = dictation; Menu alone = send, but only on release and only when View was not pressed in the meantime (otherwise the chord would give both a recording and a send)
  function padChord(view, menu) {
    if (view && menu) { menuTainted = true; if (!chordFired) { chordFired = true; dispatch('record'); } }
    if (menu && !menuWas && view) menuTainted = true;
    if (!menu && menuWas) { if (!menuTainted) dispatch('menu'); menuTainted = false; }
    if (!view && !menu) chordFired = false;
    menuWas = menu;
  }
  // gamepad diagnostics (L3+R3 toggles): numbers of the pressed buttons — for checking the mapping on the Deck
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
      if (prime) { menuWas = menu; menuTainted = menu; chordFired = view && menu; }   // a button held at loop start does not fire an action
      else padChord(view, menu);
      Object.keys(now).forEach(function (a) {
        if (prime) { held[a] = ts + DELAY; return; }
        if (held[a] == null) { held[a] = ts + DELAY; repeatOk[a] = kbOpen(); dispatch(a); }   // X repeats only as „delete” in the keyboard (not after it was opened with that X)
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
    if (p.podglad && isDeck) bg.src = p.podglad;   // popup background: the application the note was invoked from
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
    text.focus(); showFocus();   // initial focus: the text field (A or X opens the keyboard; View+≡ dictates, ≡ sends)
    Bridge.getState().then(function (s) { recState = s.state; renderRec(); }, function () {});
  }
  Bridge.fidbekPending().then(function (p) { init(p); }, function (e) { init(null, e); });
})();
