// Tikety app (TASK-86, decision PC-013): review and correction of feedback tickets on the Deck, a separate process
// `diktilo-okno --tikety` with a Steam shortcut. Data only through the Bridge (tikety_* and the dictation events state / live_text / result / error).
//
// Screens: a list of notes (left column) with a preview of the selected one (right: screenshot thumbnail, transcription, proposals or created tickets)
// and editing of a single proposal (before creating) or of a created ticket (a fidbek_popraw request). The list arrives immediately from the files
// of the server's replies (tikety_lista), and after a moment from the server (fidbek_lista: current titles, descriptions and statuses).
//
// Controls (simple buttons, no chords; the app is in the foreground):
//   L1/R1 previous/next note · D-pad ↑↓ entry (at the edge moves to the neighbouring note) · R2 select a proposal
//   A approve the selected proposals (for a created ticket: correct) · X correct (edit) · L2 dictate a correction · Y screenshot preview
//   View refresh the list / return from editing · ≡ on the list DISMISS the note (question: A yes, View/B no), in editing save the correction
//   B: a tap = back one step (keyboard → preview → question → editing → list; on the list only a reminder), a HOLD of 1.5 s
//   = EXIT THE APP on every screen, also with the keyboard open, during sending and after an error (the correction draft stays
//   in localStorage). Plus a guard in Rust: holding B for 1.5 s (from the pad, independent of the WebView), no heartbeat from this page for 60 s
//   and 15 min of inactivity end the process.
// Input: the Gamepad API (standard mapping, X/Y swapped in Deck mode as in fidbek.js) AND keys from the Steam Input layout "Tikety"
// (deck/tikety/tikety_deck.py): Enter = A, Escape = B (tap/hold recognised by keydown/keyup), F4 = X, F6 = Y, F7/F8 = L1/R1, F2 = L2, F9 = R2, F5 = View, F10 = ≡, arrows = D-pad.
(function () {
  'use strict';
  var POLL_MS = window.DIKTILO_TK_POLL_MS || 700, LIST_TIMEOUT_MS = window.DIKTILO_TK_LIST_TIMEOUT_MS || 45000, REPLY_TIMEOUT_MS = window.DIKTILO_TK_TIMEOUT_MS || 90000;
  var HOLD_MS = window.DIKTILO_TK_HOLD_MS || 1500, HOLD_SHOW_MS = 200, PULSE_MS = 5000, ROWS = 7, ENTRIES = 4, TITLE_MAX = 100, DESC_MAX = 1500, DRAFT_KEY = 'diktilo.tikety.szkic', DRAFT_TTL_MS = 24 * 3600 * 1000;

  function $(id) { return document.getElementById(id); }
  var html = document.documentElement, root = $('tk');
  var srcEl = $('tk-src'), countEl = $('tk-count'), listEl = $('tk-list'), entriesEl = $('tk-entries'), leadEl = $('tk-lead'), emptyEl = $('tk-empty');
  var whereEl = $('tk-where'), saidEl = $('tk-said'), shotBtn = $('tk-shot'), shotImg = $('tk-shot-img'), shotNone = $('tk-shot-none'), shotZoom = $('tk-shot-zoom');
  var preview = $('tk-preview'), previewImg = $('tk-preview-img'), bye = $('tk-bye'), msgEl = $('tk-msg'), hintEl = $('tk-hint');
  var editWhat = $('tk-edit-what'), eTitle = $('tk-e-title'), eDesc = $('tk-e-desc'), liveEl = $('tk-live');
  var saveBtn = $('tk-save'), saveLabel = $('tk-save-label'), recBtn = $('tk-rec'), recLabel = $('tk-rec-label'), kbdBtn = $('tk-kbd'), backBtn = $('tk-back');
  var confirmEl = $('tk-confirm'), confirmQuote = $('tk-confirm-quote'), confirmWhat = $('tk-confirm-what'), confirmStatus = $('tk-confirm-status'), holdEl = $('tk-hold'), holdBar = $('tk-hold-bar');
  var isDeck = window.DIKTILO_UI === 'deck';

  var S = {
    items: [], i: 0, e: 0, screen: 'list', exiting: false, busy: false, input: false,
    checked: {},    // note id -> {nr: bool} (proposals; all selected by default)
    edits: {},      // note id -> {nr: {title, description}} (proposal corrections before creating)
    shots: {},      // note id -> {available, podglad (preview)} | 'loading'
    edit: null,     // {item, kind: 'proposal'|'ticket', nr, ticket, key, orig: {title, description}}
    rec: 'idle', myRec: false, recField: null, refreshedAt: null,
    hidden: {},     // ids of dismissed notes (a marker in the state directory; also filters the list from the server)
    confirm: null,  // {item}: the open question „Odrzucić tę uwagę?” ("Dismiss this note?")
    hold: null      // {src, t0, timer, fired}: a hold of B is in progress
  };

  var i18nOk = false, i18nReady = I18n.load('pl').then(function () { i18nOk = true; }, function () { i18nOk = true; });
  function kbOpen() { return !!(window.Keyboard && Keyboard.isOpen()); }

    // ---------- helpers ----------
  var MONTHS = ['sty', 'lut', 'mar', 'kwi', 'maj', 'cze', 'lip', 'sie', 'wrz', 'paź', 'lis', 'gru'];
  function when(t) {
    if (!t) return '';
    var d = new Date(t * 1000), s = Math.round((Date.now() - d.getTime()) / 1000);
    if (s >= 0 && s < 90) return 'przed chwilą';
    if (s >= 0 && s < 3600) return Math.round(s / 60) + ' min temu';
    if (s >= 0 && s < 6 * 3600) return Math.round(s / 3600) + ' godz. temu';
    var hh = ('0' + d.getHours()).slice(-2), mm = ('0' + d.getMinutes()).slice(-2);
    return d.getDate() + ' ' + MONTHS[d.getMonth()] + ', ' + hh + ':' + mm;
  }
  function errText(e) {
    if (e && Array.isArray(e.detail) && e.detail.length) return e.detail.map(function (x) { return x.message; }).join('; ');
    var m = e && (e.detail || e.message);
    return String(m || (typeof e === 'string' ? e : 'Coś poszło nie tak.'));
  }
  function setMsg(kind, s) { root.dataset.msg = kind || ''; msgEl.textContent = s || ''; }
  function el(tag, cls, text) { var x = document.createElement(tag); if (cls) x.className = cls; if (text != null) x.textContent = text; return x; }
  function cleanTitle(s) { return String(s || '').split(/\s+/).filter(Boolean).join(' ').replace(/^[-#*\s]+/, '').replace(/\.+$/, '').trim(); }
  function cleanDesc(s) { return String(s || '').replace(/\r/g, '').split('\n').map(function (l) { return l.replace(/\s+$/, ''); }).join('\n').replace(/\n{3,}/g, '\n\n').trim(); }
  function ticketsWord(n) { return n === 1 ? 'tiket' : (n % 10 >= 2 && n % 10 <= 4 && (n % 100 < 10 || n % 100 >= 20)) ? 'tikety' : 'tiketów'; }

    // ---------- note model ----------
  function cur() { return S.items[S.i] || null; }
  function pendingProposals(it) { return !!(it && it.propozycje && it.propozycje.length && !it.zatwierdzone && !(it.tikety && it.tikety.length) && it.stan === 'gotowe'); }
  function entries(it) {
    if (!it) return [];
    if (pendingProposals(it)) return it.propozycje.map(function (p, nr) { return { kind: 'proposal', nr: nr, p: p }; });
    return (it.tikety || []).map(function (t) { return { kind: 'ticket', t: t }; });
  }
  function checkedMap(it) {
    if (!S.checked[it.id]) { S.checked[it.id] = {}; it.propozycje.forEach(function (_, nr) { S.checked[it.id][nr] = true; }); }
    return S.checked[it.id];
  }
  function chosen(it) { var m = checkedMap(it), o = []; it.propozycje.forEach(function (_, nr) { if (m[nr]) o.push(nr); }); return o; }
  function proposalText(it, nr) {
    var p = it.propozycje[nr], e = (S.edits[it.id] || {})[nr] || {};
    return { title: e.title != null ? e.title : (p.tytul || ''), description: e.description != null ? e.description : (p.opis || ''), edited: !!(e.title != null || e.description != null) };
  }
  function itemTitle(it) {
    var t = (it.tikety || [])[0];
    if (t && t.tytul) return t.tytul;
    if (it.propozycje && it.propozycje.length) return proposalText(it, 0).title;
    return it.tekst || it.opis || 'Uwaga bez tytułu';
  }
  function badge(it) {
    if (it.stan === 'przyjeta' || it.stan === 'w_toku') return { kind: 'wait', text: 'W toku' };
    if (it.stan === 'blad') return { kind: 'error', text: 'Błąd' };
    if (pendingProposals(it)) return { kind: 'todo', text: 'Do zatwierdzenia (' + it.propozycje.length + ')' };
    var n = (it.tikety || []).length;
    if (n === 1) return { kind: 'done', text: it.tikety[0].tiket };
    if (n > 1) return { kind: 'done', text: 'Założone: ' + n };
    return { kind: 'wait', text: 'Bez tiketu' };
  }

    // ---------- drawing the list ----------
  function render() {
    var n = S.items.length;
    root.dataset.empty = n ? 'false' : 'true'; emptyEl.hidden = !!n;
    countEl.textContent = n ? (S.i + 1) + ' / ' + n : '';
    if (!n) { listEl.textContent = ''; entriesEl.textContent = ''; renderHint(); return; }
    S.i = Math.max(0, Math.min(S.i, n - 1));
        // window of rows around the cursor (no scrolling)
    var start = Math.max(0, Math.min(S.i - Math.floor(ROWS / 2), n - ROWS)), end = Math.min(n, start + ROWS);
    listEl.textContent = '';
    for (var k = start; k < end; k++) {
      var it = S.items[k], b = badge(it), li = el('li', 'tk-row');
      li.setAttribute('aria-current', k === S.i ? 'true' : 'false'); li.dataset.id = it.id;
      var top = el('div', 'tk-row-top'); top.appendChild(el('span', 'tk-row-app', [it.app || '—', when(it.t)].filter(Boolean).join(' · ')));
      var bd = el('span', 'tk-badge', b.text); bd.dataset.kind = b.kind; top.appendChild(bd);
      li.appendChild(top); li.appendChild(el('div', 'tk-row-title', itemTitle(it)));
      (function (idx) { li.addEventListener('click', function () { select(idx, 0); }); })(k);
      listEl.appendChild(li);
    }
    renderDetail();
    renderHint();
  }
  function renderDetail() {
    var it = cur(); if (!it) return;
    whereEl.textContent = [it.app, it.widok, when(it.t)].filter(Boolean).join(' · ');
    saidEl.textContent = it.tekst ? '„' + it.tekst + '”' : '';
    var es = entries(it);
    S.e = Math.max(0, Math.min(S.e, Math.max(0, es.length - 1)));
    if (it.stan === 'blad') leadEl.textContent = 'Serwer nie założył tiketu: ' + (it.opis || 'błąd') + (it.kod ? ' (' + it.kod + ')' : '');
    else if (it.stan === 'przyjeta' || it.stan === 'w_toku') leadEl.textContent = 'Serwer jeszcze pracuje nad tą uwagą — odśwież za chwilę (View).';
    else if (pendingProposals(it)) {
      var c = chosen(it).length;
      leadEl.textContent = es.length + ' ' + (es.length === 1 ? 'propozycja' : es.length < 5 ? 'propozycje' : 'propozycji') + ' — zaznaczone: ' + c + '. Przycisk A zakłada zaznaczone tikety.';
    } else if (es.length) leadEl.textContent = (es.length === 1 ? 'Założony tiket' : 'Założone tikety') + ' — przycisk X poprawia tytuł i opis.';
    else leadEl.textContent = it.opis || '';
    entriesEl.textContent = '';
    var start = Math.max(0, Math.min(S.e - Math.floor(ENTRIES / 2), es.length - ENTRIES)), end = Math.min(es.length, start + ENTRIES);
    for (var k = start; k < end; k++) entriesEl.appendChild(entryEl(it, es[k], k));
    loadShot(it);
  }
  var KIND = { blad: 'błąd', pomysl: 'pomysł', uwaga: 'uwaga' };
  function entryEl(it, en, k) {
    var row = el('div', 'tk-entry'), body = el('div', 'tk-entry-body'), head = el('div', 'tk-entry-head');
    row.setAttribute('role', 'listitem'); row.setAttribute('aria-current', k === S.e ? 'true' : 'false');
    if (en.kind === 'proposal') {
      var tx = proposalText(it, en.nr), on = !!checkedMap(it)[en.nr];
      row.setAttribute('aria-checked', on ? 'true' : 'false'); row.dataset.nr = en.nr;
      var box = el('span', 'tk-box'); box.setAttribute('aria-hidden', 'true'); row.appendChild(box);
      head.appendChild(el('span', 'tk-entry-title', (en.nr + 1) + '. ' + tx.title));
      if (tx.edited) head.appendChild(el('span', 'tk-entry-edited', 'poprawiona'));
      var kb = el('span', 'tk-badge', KIND[en.p.rodzaj] || 'uwaga'); kb.dataset.kind = en.p.rodzaj === 'blad' ? 'error' : ''; head.appendChild(kb);
      body.appendChild(head); body.appendChild(el('div', 'tk-entry-desc', tx.description));
      (function (nr) { row.addEventListener('click', function () { S.e = k; toggle(nr); }); })(en.nr);
    } else {
      var t = en.t; row.dataset.ticket = t.tiket;
      head.appendChild(el('span', 'tk-entry-no', t.tiket));
      head.appendChild(el('span', 'tk-entry-title', t.tytul || ''));
      if (t.status || t.brak) { var sb = el('span', 'tk-badge', t.brak ? 'nie ma już' : t.status); sb.dataset.kind = t.status === 'Done' ? 'done' : t.brak ? 'error' : ''; head.appendChild(sb); }
      body.appendChild(head); body.appendChild(el('div', 'tk-entry-desc', t.opis || ''));
      row.addEventListener('click', function () { S.e = k; render(); });
    }
    row.appendChild(body);
    return row;
  }
  function loadShot(it) {
    var s = S.shots[it.id];
    var show = function (x) {
      var ok = !!(x && x.available && x.podglad);
      shotImg.hidden = !ok; shotZoom.hidden = !ok; shotNone.hidden = ok; shotBtn.disabled = !ok;
      if (ok) { shotImg.src = x.podglad; previewImg.src = x.podglad; } else { shotImg.removeAttribute('src'); previewImg.removeAttribute('src'); }
      shotNone.textContent = s === 'loading' ? 'Wczytuję zrzut…' : 'Brak zrzutu';
    };
    if (s && s !== 'loading') { show(s); return; }
    show(null);
    if (s === 'loading') return;
    S.shots[it.id] = 'loading'; shotNone.textContent = 'Wczytuję zrzut…';
    Bridge.tiketyZrzut(it.id).then(function (x) { S.shots[it.id] = x || { available: false }; }, function () { S.shots[it.id] = { available: false }; })
      .then(function () { if (cur() === it && S.screen === 'list') loadShot(it); });
  }

    // bottom line: the shortcut map of the current screen. An entry = buttons + description; EVERY button has its own description, and when there are several buttons in one
    // entry an explicit sign stands between them: "/" (alternative) or "+" (chord) — two chips side by side without a sign looked like a chord.
  function hintItems() {
    var EXIT = ['B', 'przytrzymaj: wyjście'];
    if (S.screen === 'edit') return [['≡', 'zapisz'], ['L2', S.rec === 'recording' && S.myRec ? 'zakończ dyktowanie' : 'dyktuj'], ['X', 'klawiatura'], ['↑↓', 'pole'], ['View', 'wróć'], EXIT];
    var it = cur(), out = [['L1', '/', 'R1', 'uwaga'], ['↑↓', 'wpis']];
    if (pendingProposals(it)) out.push(['R2', 'zaznacz'], ['A', 'załóż'], ['X', 'popraw'], ['L2', 'dyktuj']);
    else if (it && entries(it).length) out.push(['X', 'popraw'], ['L2', 'dyktuj']);
    out.push(['Y', 'zrzut'], ['View', 'odśwież']);
    if (it) out.push(['≡', 'odrzuć']);
    out.push(EXIT);
    return out;
  }
  function renderHint() {
    hintEl.textContent = '';
    hintItems().forEach(function (h) {
      var sp = el('span');
      h.slice(0, -1).forEach(function (k) {
        if (k === '/' || k === '+') sp.appendChild(el('span', 'tk-sep', k));
        else sp.appendChild(el('kbd', k.length > 2 ? 'kbd-wide' : '', k));
      });
      sp.appendChild(document.createTextNode(h[h.length - 1])); hintEl.appendChild(sp);
    });
  }

    // ---------- navigation ----------
  function select(i, e) { S.i = i; S.e = e === 'last' ? Math.max(0, entries(S.items[i]).length - 1) : e || 0; setMsg('', ''); render(); }
  function moveItem(d) { if (!S.items.length) return; var n = Math.max(0, Math.min(S.items.length - 1, S.i + d)); if (n !== S.i) select(n, 0); }
  function moveEntry(d) {
    var n = entries(cur()).length;
    if (S.e + d >= 0 && S.e + d < n) { S.e += d; render(); return; }
    if (d > 0 && S.i < S.items.length - 1) select(S.i + 1, 0);
    else if (d < 0 && S.i > 0) select(S.i - 1, 'last');
  }
  function toggle(nr) {
    var it = cur(); if (!pendingProposals(it) || S.busy) return;
    if (nr == null) { var en = entries(it)[S.e]; if (!en) return; nr = en.nr; }
    var m = checkedMap(it); m[nr] = !m[nr]; setMsg('', ''); render();
  }

    // ---------- polling the server's replies ----------
  function poll(id, timeout, done, failed, late) {
    var t0 = Date.now();
    (function again() {
      setTimeout(function () {
        if (S.exiting) return;
        Bridge.tiketyOdpowiedz(id).then(function (r) {
          if (r.state === 'done') done(r);
          else if (r.state === 'failed') failed(r);
          else if (Date.now() - t0 > timeout) late();
          else again();
        }, function () { if (Date.now() - t0 > timeout) late(); else again(); });
      }, POLL_MS);
    })();
  }

    // ---------- list: local immediately, then from the server ----------
  function setSrc(kind, s) { root.dataset.src = kind; srcEl.textContent = s; }
  function setItems(list) {
    var keep = cur() && cur().id;
    S.items = (list || []).filter(function (x) { return x && x.id && !S.hidden[x.id]; });
    var idx = keep ? S.items.findIndex(function (x) { return x.id === keep; }) : -1;
    if (idx >= 0) S.i = idx; else { S.i = 0; S.e = 0; }
    root.dataset.state = 'ready';
    if (S.screen === 'list') render(); else renderHint();
  }
  function refresh() {
    if (S.refreshing) return;
    S.refreshing = true; setSrc('busy', S.refreshedAt ? 'Odświeżam z serwera…' : 'Lista z tego Decka — pobieram bieżący stan z serwera…');
    Bridge.tiketyOdswiez().then(function (r) {
      poll(r.id, LIST_TIMEOUT_MS, function (rep) {
        S.refreshing = false; S.refreshedAt = new Date();
        setItems((rep.wynik && rep.wynik.fidbeki) || []);
        setSrc('ok', 'Z serwera · ' + ('0' + S.refreshedAt.getHours()).slice(-2) + ':' + ('0' + S.refreshedAt.getMinutes()).slice(-2));
      }, function (rep) {
        S.refreshing = false; setSrc('error', 'Serwer odmówił listy: ' + (rep.opis || 'błąd') + ' — pokazuję listę z tego Decka');
      }, function () {
        S.refreshing = false; setSrc('error', 'Serwer nie odpowiedział — pokazuję listę z tego Decka (View: spróbuj ponownie)');
      });
    }, function (e) { S.refreshing = false; setSrc('error', 'Nie wysłałem prośby o listę: ' + errText(e)); });
  }

    // ---------- approving proposals ----------
  function approve() {
    var it = cur();
    if (!pendingProposals(it)) { var en = entries(it)[S.e]; if (en && en.kind === 'ticket') openEdit(); return; }
    if (S.busy) return;
    var ch = chosen(it);
    if (!ch.length) { setMsg('error', 'Zaznacz R2 co najmniej jedną propozycję.'); return; }
    var ed = S.edits[it.id] || {}, edits = ch.filter(function (nr) { return ed[nr]; }).map(function (nr) {
      return { nr: nr, title: ed[nr].title != null ? ed[nr].title : null, description: ed[nr].description != null ? ed[nr].description : null };
    });
    S.busy = true; setMsg('', 'Zakładam ' + ch.length + ' ' + ticketsWord(ch.length) + '…');
    Bridge.tiketyZatwierdz(it.id, ch, edits).then(function (r) {
      poll(r.id, REPLY_TIMEOUT_MS, function (rep) {
        S.busy = false;
        var list = (rep.wynik && rep.wynik.tikety) || [];
        it.tikety = list.map(function (t) { return { tiket: t.tiket, tytul: t.tytul, opis: t.opis, rodzaj: t.rodzaj, plik: t.plik, status: t.status || 'To Do' }; });
        it.zatwierdzone = true; delete S.edits[it.id];
        setMsg('ok', '✓ Założono: ' + (list.map(function (t) { return t.tiket; }).join(', ') || rep.opis || 'gotowe'));
        if (S.screen === 'list') { S.e = 0; render(); }
      }, function (rep) { S.busy = false; setMsg('error', 'Serwer nie założył tiketów: ' + (rep.opis || 'błąd')); },
      function () { S.busy = false; setMsg('error', 'Brak odpowiedzi serwera — tikety mogą jeszcze powstać; odśwież za chwilę (View).'); });
    }, function (e) { S.busy = false; setMsg('error', errText(e)); });
  }

    // ---------- dismissing a wrongly recorded note (≡ on the list) ----------
  function confirmOpen() { return !!S.confirm; }
  function openDiscard() {
    var it = cur();
    if (!it || S.busy) return;
    var live = (it.tikety || []).filter(function (t) { return t.tiket && !t.brak; });
    S.confirm = { item: it, tickets: live };
    confirmQuote.textContent = '„' + itemTitle(it) + '”';
    confirmWhat.textContent = live.length
      ? 'Założone z niej ' + (live.length === 1 ? 'tiket (' : 'tikety (') + live.map(function (t) { return t.tiket; }).join(', ') + ') trafią do archiwum backlogu aplikacji — można je stamtąd przywrócić.'
      : (pendingProposals(it) ? 'Propozycje nie zostaną założone, a uwaga zniknie z listy.' : 'Uwaga zniknie z listy.');
    confirmStatus.textContent = ''; confirmEl.dataset.busy = 'false'; confirmEl.hidden = false;
    setMsg('', '');
  }
  function closeConfirm() { S.confirm = null; confirmEl.hidden = true; confirmEl.dataset.busy = 'false'; renderHint(); }
  function discardDone(it) {
    S.busy = false; S.hidden[it.id] = true; closeConfirm();
    var k = S.items.indexOf(it); S.items = S.items.filter(function (x) { return x !== it; });
    S.i = Math.max(0, Math.min(k < 0 ? S.i : k, S.items.length - 1)); S.e = 0;
    setMsg('ok', '✓ Uwaga odrzucona'); render();
  }
  function discard() {
    var c = S.confirm; if (!c || S.busy) return;
    var it = c.item;
    S.busy = true; confirmEl.dataset.busy = 'true';
    confirmStatus.textContent = c.tickets.length ? 'Proszę serwer o zarchiwizowanie tiketów…' : 'Odrzucam…';
    var fail = function (msg) { S.busy = false; closeConfirm(); setMsg('error', msg + ' Uwaga zostaje na liście.'); };
    var mark = function () {
      Bridge.tiketyOdrzuc(it.id).then(function () { discardDone(it); }, function (e) { fail(errText(e)); });
    };
    if (!c.tickets.length) { mark(); return; }
    Promise.all(c.tickets.map(function (t) {
      return Bridge.tiketyAnuluj(it.app, t.tiket, it.id).then(function (r) {
        return new Promise(function (resolve) {
          poll(r.id, REPLY_TIMEOUT_MS, function () { resolve(null); },
            function (rep) { resolve('Serwer nie zarchiwizował ' + t.tiket + ': ' + (rep.opis || 'błąd') + '.'); },
            function () { resolve('Brak odpowiedzi serwera przy ' + t.tiket + ' — mógł zostać zarchiwizowany; odśwież listę (View).'); });
        });
      }, function (e) { return errText(e); });
    })).then(function (res) {
      var bad = res.filter(Boolean)[0];
      if (bad) fail(bad); else mark();
    });
  }

    // ---------- editing ----------
  function draftLoad(key) {
    try { var d = JSON.parse(localStorage.getItem(DRAFT_KEY) || 'null'); return d && d.key === key && Date.now() - d.t < DRAFT_TTL_MS ? d : null; } catch (e) { return null; }
  }
  function draftSave() {
    if (!S.edit) return;
    try { localStorage.setItem(DRAFT_KEY, JSON.stringify({ key: S.edit.key, title: eTitle.value, description: eDesc.value, t: Date.now() })); } catch (e) { /* no storage: the draft only in memory */ }
  }
  function draftDrop() { try { localStorage.removeItem(DRAFT_KEY); } catch (e) { /* no storage */ } }

  function openEdit(opts) {
    var it = cur(), en = entries(it)[S.e];
    if (!it || !en || S.busy) { if (it && !en) setMsg('error', 'Ta uwaga nie ma jeszcze propozycji ani tiketu do poprawienia.'); return; }
    if (en.kind === 'ticket' && (en.t.edytowalny === false || en.t.brak)) { setMsg('error', 'Tego tiketu nie da się poprawić stąd (nie ma go już albo jest w innym repo).'); return; }
    var orig = en.kind === 'proposal' ? proposalText(it, en.nr) : { title: en.t.tytul || '', description: en.t.opis || '' };
    var key = it.id + ':' + (en.kind === 'proposal' ? 'p' + en.nr : en.t.tiket);
    S.edit = { item: it, kind: en.kind, nr: en.nr, ticket: en.kind === 'ticket' ? en.t.tiket : null, key: key, orig: { title: orig.title, description: orig.description } };
    editWhat.textContent = en.kind === 'proposal'
      ? 'Propozycja ' + (en.nr + 1) + ' przed założeniem · ' + (it.app || '')
      : 'Poprawka ' + en.t.tiket + ' · ' + (it.app || '') + (en.t.status ? ' · ' + en.t.status : '');
    var d = draftLoad(key);
    eTitle.value = d ? d.title : orig.title; eDesc.value = d ? d.description : orig.description;
    saveLabel.textContent = en.kind === 'proposal' ? 'Zachowaj' : 'Zapisz w tikecie';
    S.screen = 'edit'; root.dataset.screen = 'edit'; liveEl.textContent = '';
    setMsg(d ? 'ok' : '', d ? 'Przywrócono niezapisaną poprawkę.' : '');
    (opts && opts.field === 'title' ? eTitle : eDesc).focus();
    renderRec(); renderHint();
    if (opts && opts.dictate) toggleRecord();
  }
  function closeEdit(drop) {
    if (kbOpen()) Keyboard.close(false);
    if (S.rec === 'recording' && S.myRec) Bridge.stopRecording().catch(function () {});
    if (drop) draftDrop();
    S.edit = null; S.screen = 'list'; root.dataset.screen = 'list'; S.busy = false;
    render();
  }
  function save() {
    var ed = S.edit; if (!ed || S.busy) return;
    if (kbOpen()) Keyboard.close(false);
    if (S.rec === 'recording' || S.rec === 'processing') { setMsg('error', 'Najpierw zakończ dyktowanie (L2).'); return; }
    var title = cleanTitle(eTitle.value), desc = cleanDesc(eDesc.value);
    if (!title || title.length > TITLE_MAX) { setMsg('error', 'Tytuł musi mieć od 1 do ' + TITLE_MAX + ' znaków.'); eTitle.focus(); return; }
    if (desc.length > DESC_MAX || (ed.kind === 'ticket' && !desc && ed.orig.description)) { setMsg('error', 'Opis musi mieć od 1 do ' + DESC_MAX + ' znaków.'); eDesc.focus(); return; }
    var tChanged = title !== cleanTitle(ed.orig.title), dChanged = desc !== cleanDesc(ed.orig.description);
    var it = ed.item;
    if (ed.kind === 'proposal') {
      var all = S.edits[it.id] || (S.edits[it.id] = {}), p = it.propozycje[ed.nr];
      var e = {}; if (title !== cleanTitle(p.tytul)) e.title = title; if (desc !== cleanDesc(p.opis) && desc) e.description = desc;
      if (e.title != null || e.description != null) all[ed.nr] = e; else delete all[ed.nr];
      checkedMap(it)[ed.nr] = true;
      closeEdit(true);
      setMsg('ok', 'Poprawka zachowana — A zakłada zaznaczone tikety.');
      return;
    }
    if (!tChanged && !dChanged) { closeEdit(true); setMsg('', 'Bez zmian.'); return; }
    S.busy = true; saveBtn.setAttribute('aria-disabled', 'true'); setMsg('', 'Zapisuję ' + ed.ticket + '…');
    Bridge.tiketyPopraw(it.app, ed.ticket, tChanged ? title : null, dChanged ? desc : null, it.id).then(function (r) {
      poll(r.id, REPLY_TIMEOUT_MS, function (rep) {
        var w = rep.wynik || {};
        (it.tikety || []).forEach(function (t) { if (t.tiket === ed.ticket) { t.tytul = w.tytul || title; if (w.opis != null) t.opis = w.opis; else if (dChanged) t.opis = desc; if (w.status) t.status = w.status; } });
        saveBtn.setAttribute('aria-disabled', 'false');
        if (S.edit === ed) closeEdit(true);
        setMsg('ok', '✓ Poprawiono ' + ed.ticket);
      }, function (rep) {
        S.busy = false; saveBtn.setAttribute('aria-disabled', 'false');
        setMsg('error', rep.kod === 'brak' ? 'Nie ma już tiketu ' + ed.ticket + ' w backlogu aplikacji.' : 'Serwer nie zapisał poprawki: ' + (rep.opis || 'błąd'));
      }, function () {
        S.busy = false; saveBtn.setAttribute('aria-disabled', 'false');
        setMsg('error', 'Brak odpowiedzi serwera — poprawka może jeszcze wejść; szkic zostaje.');
      });
    }, function (e) { S.busy = false; saveBtn.setAttribute('aria-disabled', 'false'); setMsg('error', errText(e)); });
  }
  function openKeyboard() {
    if (S.screen !== 'edit' || S.busy || S.rec === 'recording' || S.rec === 'processing' || !window.Keyboard) return;
    if (!i18nOk) { i18nReady.then(openKeyboard); return; }
    var field = document.activeElement === eTitle ? eTitle : eDesc;
    root.classList.add('kbd-open');
    Keyboard.open(field, { doneKey: 'View', extraHint: { keys: ['B'], text: 'Zamknij' }, onClose: function () { root.classList.remove('kbd-open'); draftSave(); renderHint(); } });
  }

    // ---------- dictation (the diktilo service through the `ctl` bridge: `start plik`, the result as a `result` event) ----------
  function renderRec() {
    var recording = S.rec === 'recording', processing = S.rec === 'processing';
    recBtn.setAttribute('aria-pressed', recording && S.myRec ? 'true' : 'false');
    recBtn.setAttribute('aria-disabled', processing ? 'true' : 'false');
    recLabel.textContent = recording && S.myRec ? 'Zakończ' : processing && S.myRec ? 'Rozpoznaję…' : 'Dyktuj';
    if (!recording && !processing && !S.myRec) liveEl.textContent = '';
  }
  function toggleRecord() {
    if (S.screen !== 'edit' || S.busy) return;
    if (S.rec === 'recording') { Bridge.stopRecording().catch(function (e) { setMsg('error', errText(e)); }); return; }
    if (S.rec === 'processing') return;
    if (kbOpen()) Keyboard.close(false);
    S.myRec = true; S.recField = document.activeElement === eTitle ? eTitle : eDesc;
    liveEl.textContent = 'Słucham… (L2 kończy)'; setMsg('', '');
    Bridge.startRecording().catch(function (e) { S.myRec = false; liveEl.textContent = ''; setMsg('error', 'Dyktowanie niedostępne: ' + errText(e)); renderRec(); });
    renderRec(); renderHint();
  }
  function append(field, t) {
    t = (t || '').trim(); if (!t || !field) return;
    if (field === eTitle) t = t.replace(/[.!?…]+$/, '');
    var v = field.value; field.value = v && !/\s$/.test(v) ? v + ' ' + t : v + t;
    field.focus(); try { field.setSelectionRange(field.value.length, field.value.length); } catch (e) { /* no caret */ }
    draftSave();
  }
  Bridge.on('state', function (s) { S.rec = s.state; if (S.rec === 'idle' || S.rec === 'error') { if (S.rec === 'error') S.myRec = false; } renderRec(); if (S.screen === 'edit') renderHint(); });
  Bridge.on('live_text', function (s) { if (S.myRec && S.rec === 'recording') liveEl.textContent = '🎙 ' + (s.text || 'Słucham…'); });
  Bridge.on('result', function (r) {
    if (S.myRec && S.screen === 'edit') append(S.recField, r.final || r.raw);
    S.myRec = false; liveEl.textContent = ''; renderRec(); if (S.screen === 'edit') renderHint();
  });
  Bridge.on('error', function (e) { if (S.myRec) { S.myRec = false; liveEl.textContent = ''; setMsg('error', e.message || 'Błąd rozpoznawania.'); renderRec(); } });

    // ---------- screenshot preview ----------
  function previewOpen() { return !preview.hidden; }
  function togglePreview() {
    if (previewOpen()) { preview.hidden = true; return; }
    if (S.screen !== 'list' || !previewImg.getAttribute('src')) { setMsg('error', 'Ta uwaga nie ma zrzutu do podglądu.'); return; }
    preview.hidden = false;
  }

    // ---------- exit: ALWAYS POSSIBLE, but only by holding B ----------
  function exit() {
    if (S.exiting) return;
    S.exiting = true;
    holdStop(); holdEl.hidden = true; confirmEl.hidden = true;
    try { if (S.edit) draftSave(); } catch (e) { /* the draft does not block exit */ }
    try { if (kbOpen()) Keyboard.close(false); } catch (e) { /* nothing */ }
    try { if (S.myRec && (S.rec === 'recording' || S.rec === 'processing')) Bridge.cancelRecording().catch(function () {}); } catch (e) { /* nothing */ }
    bye.hidden = false;
        // the shell (Rust) ends the process after this command; should the bridge fail, the guard does it after the missing heartbeat
    try { Bridge.tiketyWyjdz().catch(function () {}); } catch (e) { /* nothing */ }
  }
    // B (pad button 1 or Escape from the Steam Input layout): a tap = a step back, a hold of HOLD_MS = exit. The handling comes BEFORE
    // everything else, so it works in every state (keyboard, sending, error, preview, question). The bar appears after HOLD_SHOW_MS.
  function holdStop() { if (S.hold && S.hold.timer) clearInterval(S.hold.timer); S.hold = null; }
  function holdHide() { holdEl.hidden = true; holdBar.style.transform = 'scaleX(0)'; }
  function bDown(src) {
    if (S.exiting || S.hold) return;
    var h = S.hold = { src: src, t0: Date.now(), fired: false, timer: null };
    h.timer = setInterval(function () {
      var dt = Date.now() - h.t0;
      if (dt >= HOLD_SHOW_MS) { holdEl.hidden = false; holdBar.style.transform = 'scaleX(' + Math.min(1, dt / HOLD_MS) + ')'; }
      if (dt >= HOLD_MS) { h.fired = true; exit(); }
    }, 40);
  }
  function bUp(src) {
    var h = S.hold;
    if (!h || h.src !== src) return;
    holdStop(); holdHide();
    if (!h.fired) dispatch('step');
  }
  function bCancel() { if (S.hold) { holdStop(); holdHide(); } }
    // a tap of B: goes back one step; on the list it closes nothing, only reminds how to exit
  function stepBack() {
    if (S.confirm) { if (!S.busy) closeConfirm(); return; }
    if (previewOpen()) { togglePreview(); return; }
    if (S.screen === 'edit') {
      if (kbOpen()) { Keyboard.close(true); return; }
      if (S.busy) { setMsg('', 'Trwa zapisywanie… Wyjście z aplikacji: przytrzymaj B.'); return; }
      closeEdit(false); return;
    }
    setMsg('', 'Wyjście z aplikacji: przytrzymaj B przez ' + (HOLD_MS / 1000).toLocaleString('pl-PL') + ' s.');
  }

    // ---------- actions (pad and keys from the Steam Input layout) ----------
  function dispatch(a) {
    S.input = true;
    if (a === 'exit') return exit();
    if (S.exiting) return;
    html.classList.add('padnav');
    if (a === 'step') return stepBack();
    if (confirmOpen()) {   // the dismissal question: A yes; View and B (stepBack) no; the other buttons do nothing
      if (a === 'activate') discard(); else if (a === 'back' && !S.busy) closeConfirm();
      return;
    }
    if (previewOpen()) { if (a === 'shot' || a === 'back') togglePreview(); return; }
    if (S.screen === 'edit') {
      if (kbOpen()) {
                // on-screen keyboard: its mapping (A type, X delete, Y space, L1/R1 capitals/symbols, L2/R2 cursor); View = done, ≡ = done + save
        var kmap = { activate: 'activate', edit: 'delete', shot: 'space', prevItem: 'prevScreen', nextItem: 'nextScreen', dictate: 'prevPage', toggle: 'nextPage' };
        if (a === 'back') { Keyboard.close(true); return; }
        if (a === 'save') { Keyboard.close(false); save(); return; }
        Keyboard.handle(kmap[a] || a); return;
      }
      if (a === 'save') save();
      else if (a === 'back') closeEdit(false);
      else if (a === 'dictate') toggleRecord();
      else if (a === 'edit' || a === 'activate') { if (document.activeElement === saveBtn) save(); else if (document.activeElement === recBtn) toggleRecord(); else if (document.activeElement === backBtn) closeEdit(false); else openKeyboard(); }
      else if (a === 'up' || a === 'down') moveEditFocus(a);
      else if (a === 'left' || a === 'right') moveEditButtons(a);
      return;
    }
    if (a === 'prevItem' || a === 'left') moveItem(-1);
    else if (a === 'nextItem' || a === 'right') moveItem(1);
    else if (a === 'up') moveEntry(-1);
    else if (a === 'down') moveEntry(1);
    else if (a === 'toggle') toggle();
    else if (a === 'activate') approve();
    else if (a === 'save') openDiscard();
    else if (a === 'edit') openEdit();
    else if (a === 'dictate') openEdit({ dictate: true });
    else if (a === 'shot') togglePreview();
    else if (a === 'back') refresh();
  }
  var EDIT_ROW = function () { return [saveBtn, recBtn, kbdBtn, backBtn]; };
  function moveEditFocus(dir) {
    var order = [eTitle, eDesc, saveBtn], a = document.activeElement, i = order.indexOf(a);
    if (EDIT_ROW().indexOf(a) >= 0) i = 2;
    var n = Math.max(0, Math.min(order.length - 1, (i < 0 ? 1 : i) + (dir === 'up' ? -1 : 1)));
    order[n].focus();
  }
  function moveEditButtons(dir) {
    var row = EDIT_ROW(), i = row.indexOf(document.activeElement); if (i < 0) return;
    row[Math.max(0, Math.min(row.length - 1, i + (dir === 'right' ? 1 : -1)))].focus();
  }

    // keys: the Steam Input layout "Tikety" sends them instead of pad buttons; on the desktop they also work from the keyboard
  var KEYS = { F4: 'edit', F6: 'shot', F7: 'prevItem', F8: 'nextItem', F2: 'dictate', F9: 'toggle', F5: 'back', F10: 'save', PageUp: 'prevItem', PageDown: 'nextItem' };
  var ARROWS = { ArrowUp: 'up', ArrowDown: 'down', ArrowLeft: 'left', ArrowRight: 'right' };
  document.addEventListener('keydown', function (e) {
    S.input = true;
    if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); if (!e.repeat) bDown('key'); return; }   // B: always, before anything else
    if (e.altKey || e.metaKey) return;
    if (e.key === 'Enter' && e.ctrlKey) { e.preventDefault(); dispatch('save'); return; }
    if (e.ctrlKey) return;
    var a = KEYS[e.key];
    var inField = document.activeElement === eTitle || document.activeElement === eDesc;
    if (!a && ARROWS[e.key]) {
            // in a field on the desktop the arrows move the cursor; on the Deck (D-pad from the layout) and with the on-screen keyboard it is navigation
      if (inField && !isDeck && !kbOpen()) return;
      a = ARROWS[e.key];
    }
    if (!a && e.key === 'Enter') {
      if (inField && !isDeck && !kbOpen() && document.activeElement === eDesc) return;   // desktop: a new line in the description
      a = 'activate';
    }
    if (!a) return;
    e.preventDefault(); e.stopPropagation(); e.__pad = true;
    dispatch(a);
  }, true);
  document.addEventListener('keyup', function (e) { if (e.key === 'Escape') { e.preventDefault(); e.stopPropagation(); bUp('key'); } }, true);
  window.addEventListener('blur', bCancel);
  document.addEventListener('pointerdown', function () { S.input = true; html.classList.remove('padnav'); }, true);
  [eTitle, eDesc].forEach(function (f) { f.addEventListener('input', draftSave); });
  saveBtn.addEventListener('click', save); recBtn.addEventListener('click', toggleRecord); kbdBtn.addEventListener('click', openKeyboard);
  backBtn.addEventListener('click', function () { closeEdit(false); });
  $('tk-confirm-yes').addEventListener('click', discard); $('tk-confirm-no').addEventListener('click', function () { if (!S.busy) closeConfirm(); });
  shotBtn.addEventListener('click', togglePreview); preview.addEventListener('click', togglePreview);

    // The pad through the Gamepad API (without a Steam Input layout or on the desktop): 0 A, 1 B, 2 X, 3 Y, 4 L1, 5 R1, 6 L2, 7 R2, 8 View, 9 ≡, 12-15 D-pad, left stick.
    // On the Deck X and Y arrive swapped (an observation from fidbek.js, TASK-72). B (1): a tap = back, a hold = exit (separate from BTN). L3+R3 = diagnostics.
  var BTN = { 0: 'activate', 4: 'prevItem', 5: 'nextItem', 6: 'dictate', 7: 'toggle', 8: 'back', 9: 'save' };
  BTN[isDeck ? 3 : 2] = 'edit'; BTN[isDeck ? 2 : 3] = 'shot';
  var STICK = { up: [1, -1], down: [1, 1], left: [0, -1], right: [0, 1] }, DPAD = { up: 12, down: 13, left: 14, right: 15 };
  var DEAD = 0.5, DELAY = 400, REPEAT = 120, held = {}, prime = true, diagOn = false, diagWas = false, bPad = false;
  function pressed(b) { return !!b && (b.pressed || b.value > 0.5); }
  function padLoop(ts) {
    var pads = [];
    try { pads = Array.prototype.filter.call(navigator.getGamepads() || [], function (p) { return p && p.connected !== false; }); } catch (e) { pads = []; }
    if (!pads.length) { held = {}; prime = true; if (bPad) { bPad = false; bCancel(); } }
    else {
      var now = {}, sticks = false, bNow = false;
      pads.forEach(function (p) {
        if (pressed(p.buttons[1])) bNow = true;
        sticks = sticks || (pressed(p.buttons[10]) && pressed(p.buttons[11]));
        Object.keys(BTN).forEach(function (i) { if (pressed(p.buttons[i])) now[BTN[i]] = true; });
        Object.keys(DPAD).forEach(function (d) {
          var ax = p.axes ? p.axes[STICK[d][0]] : 0;
          if (pressed(p.buttons[DPAD[d]]) || (typeof ax === 'number' && ax * STICK[d][1] > DEAD)) now[d] = true;
        });
      });
      var diag = $('tk-pad-diag');
      if (sticks && !diagWas) { diagOn = !diagOn; diag.hidden = !diagOn; }
      diagWas = sticks;
      if (diagOn) { var idx = []; pads.forEach(function (p) { for (var i = 0; i < p.buttons.length; i++) if (pressed(p.buttons[i])) idx.push(i); }); diag.textContent = 'Przyciski: ' + (idx.join(', ') || '—'); }
      Object.keys(now).forEach(function (a) {
        if (prime) { held[a] = ts + DELAY; return; }   // a button held at loop start (e.g. A from Steam) does not fire an action
        if (held[a] == null) { held[a] = ts + DELAY; dispatch(a); }
        else if ((STICK[a] || (a === 'edit' && kbOpen())) && ts >= held[a]) { held[a] = ts + REPEAT; dispatch(a); }
      });
      Object.keys(held).forEach(function (a) { if (!now[a]) delete held[a]; });
            // B: already pressed at loop start (e.g. after a Steam shortcut) does not count; afterwards a press starts the hold, a release = a tap
      if (!prime) { if (bNow && !bPad) bDown('pad'); else if (!bNow && bPad) bUp('pad'); }
      bPad = bNow;
      prime = false;
    }
    window.requestAnimationFrame(padLoop);
  }
  if (navigator.getGamepads) window.requestAnimationFrame(padLoop);

    // heartbeat for the guard in Rust: the page is alive (and whether the user did anything — 15 minutes of inactivity ends the app)
  function pulse() { var input = S.input; S.input = false; Bridge.tiketyPuls(input).catch(function () {}); }
  setInterval(pulse, PULSE_MS);

    // ---------- start ----------
  pulse();
  renderHint();
  Bridge.tiketyLista().then(function (r) {
    ((r && r.odrzucone) || []).forEach(function (id) { S.hidden[id] = true; });
    setItems(r && r.fidbeki);
    setSrc('busy', 'Lista z tego Decka — pobieram bieżący stan z serwera…');
  }, function (e) { root.dataset.state = 'ready'; setSrc('error', 'Nie odczytałem listy: ' + errText(e)); render(); })
    .then(refresh);
  Bridge.getState().then(function (s) { S.rec = s.state; renderRec(); }, function () {});

    // tests and diagnostics (no effect on behaviour)
  window.Tikety = { state: function () { return S; }, dispatch: dispatch };
})();
