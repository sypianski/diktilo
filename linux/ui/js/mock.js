// MOCK backend: sample data and a simulated event stream. Used when there is no window.__TAURI__.
(function () {
  if (window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.event) return;   // in Tauri the core supplies the data; MOCK generates nothing
  var seed = 42;
  function rnd() { seed = (seed * 1664525 + 1013904223) % 4294967296; return seed / 4294967296; }
  function pick(a) { return a[Math.floor(rnd() * a.length)]; }

  var SENT = [
    'Spotkanie przeniesione na czwartek, proszę potwierdzić do jutra rana.',
    'Przypomnij mi, żeby odpisać do biblioteki w sprawie skanów rękopisu.',
    'Zakupy: chleb, masło, jajka, dwie cytryny i kawa w ziarnach.',
    'W rozdziale trzecim należy uzupełnić przypisy i sprawdzić cytaty z Ibn Chaldūna.',
    'Pociąg odjeżdża o szesnastej dwadzieścia z peronu drugiego.',
    'Dzień dobry, piszę w sprawie umowy najmu lokalu przy ulicy Długiej.',
    'Pomysł na artykuł: porównanie dwóch tradycji komentatorskich w Bagdadzie i Kairze.',
    'Zadzwonić do mechanika i umówić wymianę oleju na przyszły tydzień.',
    'Nowa wersja klienta działa stabilnie, zostały drobne poprawki w interfejsie.',
    'Notatka z lektury: autor przesuwa akcent z kolekcji na praktykę kopistów.'
  ];
  // ---- data shaped like the Rust core (modes.rs, history.rs, config.rs) ----
  var HOME = '/home/deck';
  var MODES_FILE = {
    default_mode: 'wklej',
    modes: [
      { id: 'wklej', name: 'Wklej', icon: '📋', output: 'paste', enhance: true },
      { id: 'schowek', name: 'Tylko schowek', icon: '✂️', output: 'clipboard', enhance: false },
      { id: 'notatki', name: 'Notatki (Obsidian)', icon: '🗒️', output: 'file', save_target: 'obsidian-inbox', enhance: true, llm_prompt: 'Zapisz jako krótką notatkę w punktach.', language: 'pl' },
      { id: 'email', name: 'E-mail', icon: '✉️', output: 'paste', enhance: true, llm_prompt: 'Popraw interpunkcję i nadaj uprzejmy ton.', language: 'pl' },
      { id: 'esperanto', name: 'Esperanto', icon: '🌍', output: 'paste', enhance: false, language: 'eo' },
      { id: 'dziennik', name: 'Dziennik (polecenie)', icon: '⌨️', output: 'command', save_target: 'dziennik-cli', enhance: false }
    ],
    targets: [
      { id: 'obsidian-inbox', name: 'Obsidian: inbox', icon: '📓', type: 'file', directory: '~/vulti/vault2/inbox', filename_template: '{date}-{slug}', format: 'markdown', append: false },
      { id: 'dziennik-cli', name: 'Dziennik (CLI)', icon: '⌨️', type: 'command', command: 'dziennik dodaj --stdin' },
      { id: 'webhook', name: 'Webhook domowy', icon: '🔗', type: 'url', template: 'https://hooks.example.net/diktilo?t={datetime}' }
    ]
  };
  var SECRETS = { llm_api_key: 'sk-or-v1-mock-secret', speaches_api_key: null };

  var now = Date.now();
  var HISTORY = [], HCOUNT = 5000;   // newest first; 5000 entries for the performance test
  var MODE_IDS = MODES_FILE.modes.map(function (m) { return m.id; });
  var t0 = now;
  for (var i = 0; i < HCOUNT; i++) {
    var n = 1 + Math.floor(rnd() * 3), txt = [];
    for (var j = 0; j < n; j++) txt.push(pick(SENT));
    var final = txt.join(' ');
    t0 -= rnd() * 3200000 + 400000;
    HISTORY.push({
      id: '01J' + String(HCOUNT - i).padStart(10, '0') + 'MOCK', time: new Date(t0).toISOString(),
      raw_text: final.toLowerCase().replace(/[.,]/g, ''), final_text: final, mode: rnd() > .08 ? pick(MODE_IDS) : null,
      duration_secs: Math.round((3 + rnd() * 40) * 10) / 10, language: rnd() > .85 ? 'eo' : (rnd() > .1 ? 'pl' : null),
      source: rnd() > .85 ? 'batch' : (rnd() > .97 ? 'local' : 'realtime')
    });
  }

  // Config 1:1 with config.rs (Option -> null); *_api_key masked. version/finish_chips are UI additions (outside Config; in Tauri from a separate command).
  var CONFIG = {
    speaches_url: 'http://100.64.0.10:8000', model: 'Systran/faster-whisper-small',
    llm_endpoint: 'https://openrouter.ai/api/v1', llm_model: 'openai/gpt-4o-mini', llm_api_key: '***', speaches_api_key: null,
    hotkey: 'Ctrl+Alt+Space', hotkey_mode: 'push_to_talk', hotkey_backend: 'auto', hotkey_max_recording_secs: 120, hotkey_debounce_ms: 30,
    prewarm_enabled: true, audio_device: null, llm_system_prompt: null,
    filler_words: ['yyy', 'eee', 'no więc', 'znaczy'], text_formatting: true, replacements: [['kopiuj, kopi uj', 'Kopiuj'], ['ibn chaldun', 'Ibn Chaldūn']],
    vocabulary: ['Herdr', 'KOReader', 'Syncthing'],   // TASK-59.9.1 (vocabulary_file is protected, the mock does not have it)
    paste_mode: 'type', paste_shortcut: 'ctrl_v', language: 'pl',
    feedback: 'notify',   // field from TASK-50 (optional for the UI)
    pad_buttons_file: null,   // TASK-49
    engine: 'speaches', local_server_path: '/home/linuxbrew/.linuxbrew/bin/whisper-server', local_model: '~/.local/share/diktilo/ggml-large-v3-turbo-q5_0.bin',
    local_threads: 6, local_port: 18080, local_idle_secs: 300, silence_peak: 600   // TASK-48
  };
  // Protected fields (config::PROTECTED_FIELDS, F1/TASK-57): they point to a program to run — the core rejects every change from the GUI.
  var PROTECTED = ['local_server_path', 'vocabulary_file', 'app_bridge_dir'];
  var PROTECTED_MSG = 'to pole wskazuje program albo plik czytany przez demona — zmień je ręcznie w ~/.config/diktilo/config.toml';
  var UI_EXTRAS = {
    version: '0.2.2',
    // recording endings shown in the panel (chips); icon = SVG symbol name, keys = Ctrl/Alt/Super labels
    finish_chips: [
      { id: 'copy', icon: 'copy', keys: 'Ctrl+Alt+C', label: 'Kopiuj do schowka' },
      { id: 'paste', icon: 'paste', keys: 'Ctrl+Alt+V', label: 'Wklej w aktywnym oknie' },
      { id: 'save', icon: 'save', keys: 'Ctrl+S', label: 'Zapisz do pliku' },
      { id: 'vault', icon: 'receipt', keys: 'Ctrl+Alt+D', label: 'Zapisz w Obsidian: inbox' },
      { id: 'enter', icon: 'enter', keys: 'Super+Enter', label: 'Wklej i naciśnij Enter' }
    ]
  };
  var state = 'idle';
  var listeners = {};
  var timers = [];

  function emit(ev, payload) { (listeners[ev] || []).slice().forEach(function (f) { try { f(payload); } catch (e) { console.error(e); } }); }
  function setState(s) { state = s; emit('state', { state: s }); svcFollow(s); }
  function clearTimers() { timers.forEach(clearInterval); timers.forEach(clearTimeout); timers = []; }

  // ---- the diktilo.service service (TASK-65.1/65.4): ?service=stopped|running|recording|nobridge|waiting; none = a window with its own daemon (desktop as before) ----
  var SVC_MODE = (function () { try { return new URLSearchParams(location.search).get('service'); } catch (e) { return null; } })();
  var SERVICE = SVC_MODE ? {
    interface: true, forced: true, running: SVC_MODE !== 'stopped', starting: false, pid: SVC_MODE === 'stopped' ? null : 4242,
    activity: SVC_MODE === 'stopped' ? 'stopped' : 'idle', bridge: SVC_MODE !== 'nobridge', control: SVC_MODE !== 'nobridge' && SVC_MODE !== 'stopped',
    message: null, apply: 'none', apply_message: null
  } : { interface: false, forced: false, running: true, starting: false, pid: 4242, activity: 'idle', bridge: false, control: false, message: null, apply: 'none', apply_message: null };
  var svcTimer = null, ACT = { idle: 'idle', recording: 'recording', processing: 'processing', done: 'done', error: 'error' };
  function svc(patch) { Object.keys(patch || {}).forEach(function (k) { SERVICE[k] = patch[k]; }); emit('service', clone(SERVICE)); }
  function svcBusy() { return SERVICE.activity === 'recording' || SERVICE.activity === 'processing'; }
  // like ApplyMachine in glue: restart only when the service is neither recording nor recognizing
  function svcTryApply() {
    if (SERVICE.apply !== 'waiting' || !SERVICE.running || svcBusy() || svcTimer) return;
    svcTimer = setTimeout(function () {
      svcTimer = null; if (svcBusy()) return;
      svc({ apply: 'applying' }); setTimeout(function () { svc({ apply: 'applied', pid: SERVICE.pid + 1 }); }, 700);
    }, 900);
  }
  function svcFollow(s) { if (!SERVICE.interface || !SERVICE.running) return; svc({ activity: ACT[s] || 'idle' }); svcTryApply(); }
  function svcSaved() { if (!SERVICE.interface) return; svc({ apply: SERVICE.forced ? 'waiting' : 'manual' }); svcTryApply(); }
  function svcCanRecord() { if (SERVICE.interface && !(SERVICE.running && SERVICE.control)) throw { kind: 'not_running' }; }
  if (SVC_MODE === 'recording' || SVC_MODE === 'waiting') setTimeout(function () { startRec(); if (SVC_MODE === 'waiting') svcSaved(); }, 30);

  function startRec() {
    if (state === 'recording') return;
    clearTimers(); setState('recording');
    var words = 'to jest przykładowy podgląd na żywo z symulowanego strumienia rozpoznawania mowy'.split(' '), k = 0, shown = [], tick = 0;
    timers.push(setInterval(function () { tick++; emit('level', { rms: Math.min(1, .12 + .45 * Math.abs(Math.sin(tick / 4)) + rnd() * .25) }); }, 80));
    timers.push(setInterval(function () { shown.push(words[k++ % words.length]); emit('live_text', { text: shown.join(' ') }); }, 450));
  }
  function stopRec() {
    if (state !== 'recording') return;
    clearTimers(); emit('level', { rms: 0 }); setState('processing');
    timers.push(setTimeout(function () {
      var final = pick(SENT), mode = MODES_FILE.default_mode;
      var rec = { id: '01J' + String(Date.now()).padStart(10, '0') + 'LIVE', time: new Date().toISOString(), raw_text: final.toLowerCase().replace(/[.,]/g, ''), final_text: final,
        mode: mode, duration_secs: 4.2, language: 'pl', source: 'realtime' };
      HISTORY.unshift(rec);
      // the 'result' event keeps the shape from TASK-52 (raw/final/duration_s); the mapping from the core's Event::Result is done by the bridge (TASK-46/55)
      emit('result', { raw: rec.raw_text, final: final, source: 'realtime', duration_s: 4.2, mode: mode });
      setState('done');
      timers.push(setTimeout(function () { setState('idle'); }, 2800));   // the panel shows the preview for about 2.8 s
    }, 1400));
  }
  var ERROR_MSG = 'Nie udało się połączyć z serwerem rozpoznawania mowy. Sprawdź połączenie z siecią i spróbuj ponownie.';
  // Simulation of full cycles for the panel/Start screen: 'cycle' (idle>recording>processing>done>idle), 'error'.
  function simulate(kind) {
    startRec();
    if (kind === 'error') {
      timers.push(setTimeout(function () {
        clearTimers(); emit('level', { rms: 0 }); emit('error', { message: ERROR_MSG }); setState('error');
        timers.push(setTimeout(function () { setState('idle'); }, 4500));
      }, 1800));
    } else {
      timers.push(setTimeout(stopRec, 4800));
    }
  }
  function cancelRec() { clearTimers(); emit('level', { rms: 0 }); setState('idle'); }

  // ---- commands shaped like the Rust core API (Core::*); errors like CommandError {kind, detail} ----
  function clone(x) { return JSON.parse(JSON.stringify(x)); }
  function invalid(errs) { var e = { kind: 'invalid', detail: errs }; throw e; }
  function notFound(what) { throw { kind: 'not_found', detail: what }; }
  // like hotkey::label::hotkey_label in the core (TASK-65.3): pad -> gamepad buttons (a sample przyciski.json from the Deck), otherwise the shortcut from the config
  function hotkeyLabel(c) {
    if (c.hotkey_backend === 'pad') return { kind: 'pad', label: 'View + Menu na padzie' };
    var h = (c.hotkey || '').trim();
    return h ? { kind: 'key', label: h.split('+').map(function (x) { return x.trim(); }).join(' + ') } : { kind: 'none', label: 'brak skrótu — ustaw w Ustawieniach' };
  }
  function maskedConfig() {
    var c = clone(CONFIG); Object.keys(SECRETS).forEach(function (k) { c[k] = SECRETS[k] ? '***' : null; });
    Object.keys(UI_EXTRAS).forEach(function (k) { c[k] = clone(UI_EXTRAS[k]); });
    var hk = hotkeyLabel(c); c.hotkey_kind = hk.kind; c.hotkey_label = hk.label;
    return c;
  }
  // saving ModesFile with validation of the whole (like ModesStore::modify); on error nothing changes
  function modify(fn) {
    var draft = clone(MODES_FILE); fn(draft);
    var errs = Validate.validateModesFile(draft, HOME); if (errs.length) invalid(errs);
    MODES_FILE = draft; svcSaved(); return clone(MODES_FILE);
  }
  function clean(o) { Object.keys(o).forEach(function (k) { if (o[k] === '' || o[k] == null) delete o[k]; }); return o; }
  function newId() { return ('m' + Date.now().toString(36) + Math.floor(rnd() * 1e6).toString(36)); }

  var foldCache = {};
  function folded(r) { return foldCache[r.id] || (foldCache[r.id] = Validate.fold(r.raw_text + '\n' + r.final_text)); }
  function page(q, offset, limit) {
    var all = HISTORY, nq = Validate.fold((q || '').trim());
    if (nq) all = HISTORY.filter(function (r) { return folded(r).indexOf(nq) >= 0; });
    return { items: clone(all.slice(offset || 0, (offset || 0) + (limit || 50))), total: all.length };
  }

  // feedback with a window: a thumbnail placeholder (a grey background with a diagonal line) and the sending state
  // ?fidbek=noshot (no screenshot) | nolib (fidbek_send fails: no library folder) | przeglad (review mode) | propozycje / fail / slow (server
  // replies — today only in the review: the TASK-90 popup closes after sending); ?clipboard=fail (the copy command fails)
  var FB_MODE = (function () { try { return new URLSearchParams(location.search).get('fidbek'); } catch (e) { return null; } })();
  var CLIP_FAIL = (function () { try { return new URLSearchParams(location.search).get('clipboard') === 'fail'; } catch (e) { return false; } })();
  var FIDBEK_SENT = null;
  // ?fidbek=propozycje: the server replies with ticket proposals (3), and after fidbek_approve creates the chosen ones; without it a single ticket right away (old server)
  var FB_PROPOSALS = [
    { title: 'Przycisk Pobierz jest za mały', description: 'Na ekranie Pobieranie przycisk jest trudny do trafienia palcem na Decku.', kind: 'blad' },
    { title: 'Dodać filtr po kanale', description: 'Lista filmów powinna dać się zawęzić do jednego kanału.', kind: 'pomysl' },
    { title: 'Tło ekranu jest zbyt jasne wieczorem', description: 'Jasne tło razi w oczy; przydałby się tryb ciemny.', kind: 'uwaga' }];
  var FIDBEK = { active: true, id: '1794150000-deck-aa11bb', app: 'steamdeck', widok: 'Konsole', zrzut: true,
    podglad: 'data:image/svg+xml;utf8,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="320" height="200"><rect width="320" height="200" fill="#8a8378"/><path d="M0 200L320 0" stroke="#fbf4e8" stroke-width="6"/></svg>') };
  if (FB_MODE === 'noshot') { FIDBEK.zrzut = false; FIDBEK.podglad = null; }
  // ?fidbek=przeglad: review mode (holding the shortcut) — the note was already sent by the daemon, the window immediately waits for its proposals
  var FB_PROP = FB_MODE === 'propozycje' || FB_MODE === 'przeglad';
  window.__fbDismissed = []; window.__fbMarkers = [];
  if (FB_MODE === 'przeglad') { FIDBEK.zrzut = false; FIDBEK.podglad = null; FIDBEK.widok = ''; FIDBEK.tryb = 'przeglad'; FIDBEK_SENT = { id: FIDBEK.id, text: '', with_shot: false, polls: 0 }; }

  // --- the Tikety (Tickets) app (tikety.html, TASK-86): a list of notes from feedback; ?tikety=pusto | blad | wolno ---
  var TK_MODE = (function () { try { return new URLSearchParams(location.search).get('tikety'); } catch (e) { return null; } })();
  var TK_NOW = 1794150000;
  var TK_SHOT = 'data:image/svg+xml;utf8,' + encodeURIComponent('<svg xmlns="http://www.w3.org/2000/svg" width="1280" height="800"><rect width="1280" height="800" fill="#2b2a28"/><rect x="60" y="60" width="1160" height="80" fill="#8a8378"/><rect x="60" y="180" width="560" height="560" fill="#4a4741"/><path d="M0 800L1280 0" stroke="#fbf4e8" stroke-width="8"/></svg>');
  var TK = TK_MODE === 'pusto' ? [] : [
    { id: (TK_NOW - 120) + '-deck-a1b2c3', app: 'spektilo', t: TK_NOW - 120, stan: 'gotowe', opis: 'Propozycje tiketów do zatwierdzenia: 3', tryb: 'propozycje',
      tekst: 'Przycisk pobierz jest za mały, lista nie filtruje po kanale i tło jest za jasne wieczorem.', widok: 'Spektilo — Pobieranie', zrzut: true,
      propozycje: [
        { tytul: 'Przycisk Pobierz jest za mały', opis: 'Na ekranie Pobieranie przycisk jest trudny do trafienia palcem na Decku.', rodzaj: 'blad' },
        { tytul: 'Dodać filtr po kanale', opis: 'Lista filmów powinna dać się zawęzić do jednego kanału.', rodzaj: 'pomysl' },
        { tytul: 'Tło ekranu jest zbyt jasne wieczorem', opis: 'Jasne tło razi w oczy; przydałby się tryb ciemny.', rodzaj: 'uwaga' }],
      tikety: [] },
    { id: (TK_NOW - 3600) + '-deck-d4e5f6', app: 'ludilo', t: TK_NOW - 3600, stan: 'gotowe', opis: 'Fidbek zapisany: TASK-41 — Licznik czasu znika po pauzie', tryb: '',
      tekst: 'Po pauzie licznik czasu znika i nie wraca.', widok: 'Ludilo', zrzut: true,
      tikety: [{ tiket: 'TASK-41', tytul: 'Licznik czasu znika po pauzie', opis: 'Po wznowieniu filmu licznik czasu w rogu nie wraca do czasu następnej pauzy.', rodzaj: 'blad', status: 'To Do', edytowalny: true }] },
    { id: (TK_NOW - 7200) + '-deck-0a0b0c', app: 'steamdeck', t: TK_NOW - 7200, stan: 'gotowe', opis: 'Założone tikety: 2', tryb: 'propozycje', zatwierdzone: true,
      tekst: 'Skrót Steam nie ma ikony, a lista gier się przewija.', widok: 'Steam', zrzut: false,
      propozycje: [{ tytul: 'Skrót bez ikony', opis: 'Skrót „Tikety” w bibliotece nie ma grafiki.', rodzaj: 'uwaga' }, { tytul: 'Lista się przewija', opis: 'Na liście widać pasek przewijania.', rodzaj: 'blad' }],
      tikety: [{ tiket: 'TASK-12', tytul: 'Skrót bez ikony', opis: 'Skrót „Tikety” w bibliotece nie ma grafiki.', rodzaj: 'uwaga', status: 'Done', edytowalny: true },
        { tiket: 'TASK-13', tytul: 'Lista się przewija', opis: 'Na liście widać pasek przewijania.', rodzaj: 'blad', status: 'In Progress', edytowalny: true }] },
    { id: (TK_NOW - 9000) + '-deck-ffeedd', app: 'kinetoskopo', t: TK_NOW - 9000, stan: 'blad', opis: 'Model nie odpowiedział w czasie', kod: 'model', tryb: 'propozycje',
      tekst: 'Napisy wchodzą na pasek postępu.', widok: 'Kinetoskopo', zrzut: false, tikety: [] },
    { id: (TK_NOW - 30) + '-deck-112233', app: 'spektilo', t: TK_NOW - 30, stan: 'w_toku', opis: '', tryb: 'propozycje', tekst: '', widok: 'Spektilo', zrzut: false, tikety: [] }];
  var TK_SHOTS = {}; TK.forEach(function (f) { if (f.zrzut) TK_SHOTS[f.id] = TK_SHOT; });
  var TK_REQ = {}; var TK_SEQ = 0;
  window.__tkRequests = [];
  var TK_HIDDEN = []; window.__tkDismissed = TK_HIDDEN;   // rejected notes (like the odrzucone-<id> markers in the state directory)
  function tkLocal() {   // local list: without transcription and statuses (like tikety::list_local)
    return { lokalne: true, odrzucone: TK_HIDDEN.slice(), fidbeki: TK.filter(function (f) { return TK_HIDDEN.indexOf(f.id) < 0; }).sort(function (a, b) { return b.t - a.t; }).map(function (f) {
      var c = clone(f); delete c.tekst; delete c.widok; delete c.zrzut; c.lokalne = true;
      c.tikety = c.tikety.map(function (t) { delete t.status; delete t.edytowalny; return t; }); return c; }) };
  }
  function tkRequest(body, id) {
    id = id || ((TK_NOW + (++TK_SEQ)) + '-deck-' + ('00000' + TK_SEQ).slice(-6));
    TK_REQ[id] = { body: body, polls: 0 }; window.__tkRequests.push({ id: id, body: clone(body) }); return { id: id };
  }
  function tkFind(id) { return TK.filter(function (f) { return f.id === id; })[0]; }

  var commands = {
    start_recording: function () { svcCanRecord(); startRec(); return null; },
    stop_recording: function () { svcCanRecord(); stopRec(); return null; },
    cancel_recording: function () { svcCanRecord(); cancelRec(); return null; },
    get_service: function () { return clone(SERVICE); },
    start_service: function () {
      if (!SERVICE.interface) throw { kind: 'failed', detail: 'okno ma własnego demona dyktowania — usługa nie jest potrzebna' };
      if (!SERVICE.running) { svc({ starting: true, message: null }); setTimeout(function () { svc({ running: true, starting: false, pid: 4243, activity: 'idle', control: SERVICE.bridge }); }, 800); }
      return commands.get_service();
    },
    get_state: function () { return { state: state }; },
    // TASK-80: the "Auto" preview on the Deck in a browser: ?ui=deck&term=dark|light; no parameter = unknown (like the daemon without Konsole)
    terminal_theme: function () {
      var q = null; try { q = new URLSearchParams(location.search).get('term'); } catch (e) { /* old engine */ }
      return { dark: q === 'dark' ? true : q === 'light' ? false : null };
    },
    get_config: function () { return maskedConfig(); },
    set_config: function (a) {
      var cfg = clone(a.config || {}), errs;
      // like Core::set_config: a change of a protected field -> a field error, nothing is saved
      errs = PROTECTED.filter(function (k) { return k in cfg && JSON.stringify(cfg[k]) !== JSON.stringify(CONFIG[k]); })
        .map(function (k) { return { field: k, message: PROTECTED_MSG }; });
      if (errs.length) invalid(errs);
      Object.keys(SECRETS).forEach(function (k) {   // Config::unmask_from: "***" = keep the saved one
        if (cfg[k] === '***') cfg[k] = SECRETS[k]; else if (cfg[k] === '') cfg[k] = null;
      });
      errs = Validate.validateConfig(cfg, { strictMask: true });
      Object.keys(SECRETS).forEach(function (k) { if (cfg[k] === '***') errs.push({ field: k, message: 'niepoprawny klucz API' }); });
      if (errs.length) invalid(errs);
      Object.keys(cfg).forEach(function (k) { if (k in SECRETS) SECRETS[k] = cfg[k] || null; else if (!(k in UI_EXTRAS) && k !== 'hotkey_kind' && k !== 'hotkey_label') CONFIG[k] = cfg[k]; });
      svcSaved();
      return null;
    },
    list_modes: function () { return clone(MODES_FILE); },
    add_mode: function (a) {
      var p = clean(clone(a.profile)); if (!p.id) p.id = newId();
      return modify(function (f) {
        if (f.modes.some(function (m) { return m.id === p.id; })) invalid([{ field: 'modes[' + p.id + '].id', message: 'tryb o tym id już istnieje' }]);
        if (!f.default_mode) f.default_mode = p.id; f.modes.push(p);
      });
    },
    update_mode: function (a) {
      var p = clean(clone(a.profile));
      return modify(function (f) { var i = f.modes.findIndex(function (m) { return m.id === p.id; }); if (i < 0) notFound('tryb ' + p.id); f.modes[i] = p; });
    },
    remove_mode: function (a) {
      return modify(function (f) {
        var n = f.modes.length; f.modes = f.modes.filter(function (m) { return m.id !== a.id; });
        if (f.modes.length === n) notFound('tryb ' + a.id);
        if (f.default_mode === a.id) f.default_mode = f.modes.length ? f.modes[0].id : null;
      });
    },
    set_default_mode: function (a) { return modify(function (f) { if (!f.modes.some(function (m) { return m.id === a.id; })) notFound('tryb ' + a.id); f.default_mode = a.id; }); },
    // MOCK only: Rust does not have a reorder command yet (see README: Bridge.caps.reorder)
    reorder_modes: function (a) {
      return modify(function (f) { f.modes = a.ids.map(function (id) { return f.modes.filter(function (m) { return m.id === id; })[0]; }).filter(Boolean); });
    },
    list_targets: function () { return clone(MODES_FILE.targets); },
    add_target: function (a) {
      var t = clean(clone(a.target)); if (!t.id) t.id = newId();
      return modify(function (f) {
        if (f.targets.some(function (x) { return x.id === t.id; })) invalid([{ field: 'targets[' + t.id + '].id', message: 'cel o tym id już istnieje' }]);
        f.targets.push(t);
      });
    },
    update_target: function (a) {
      var t = clean(clone(a.target));
      return modify(function (f) { var i = f.targets.findIndex(function (x) { return x.id === t.id; }); if (i < 0) notFound('cel zapisu ' + t.id); f.targets[i] = t; });
    },
    remove_target: function (a) {
      return modify(function (f) {
        var used = f.modes.filter(function (m) { return m.save_target === a.id; })[0];
        if (used) invalid([{ field: 'targets[' + a.id + ']', message: 'cel jest używany przez tryb „' + used.name + '”' }]);
        var n = f.targets.length; f.targets = f.targets.filter(function (x) { return x.id !== a.id; }); if (f.targets.length === n) notFound('cel zapisu ' + a.id);
      });
    },
    history_list: function (a) { a = a || {}; return page('', a.offset, a.limit); },
    history_search: function (a) { a = a || {}; return page(a.query, a.offset, a.limit); },
    history_count: function () { return HISTORY.length; },
    history_delete: function (a) {
      var i = HISTORY.findIndex(function (h) { return h.id === a.id; }); if (i < 0) notFound('wpis historii ' + a.id);
      HISTORY.splice(i, 1); return null;
    },
    // feedback with a window (fidbek.html): in MOCK one feedback with a placeholder thumbnail is always waiting
    fidbek_pending: function () { return FIDBEK ? clone(FIDBEK) : { active: false }; },
    fidbek_send: function (a) {
      if (!FIDBEK) throw { kind: 'failed', detail: 'brak oczekującego fidbeku (wygasł albo już wysłany)' };
      if (String(a.text || '').trim().length < 3) throw { kind: 'invalid', detail: [{ field: 'text', message: 'uwaga musi mieć co najmniej 3 znaki' }] };
      if (FB_MODE === 'nolib') throw { kind: 'failed', detail: 'brak folderu biblioteki /home/deck/video/YouTube/.spektilo' };
      var id = FIDBEK.id; FIDBEK_SENT = { id: id, text: a.text, with_shot: a.with_shot, sesja: !!a.sesja, polls: 0 }; FIDBEK = null;
      window.__fbMarkers.push(id);   // Rust leaves the marker fidbek-okno-wyslane-<id> for the daemon (the result goes in a notification)
      return { id: id };
    },
    fidbek_approve: function (a) {
      if (!FIDBEK_SENT || FIDBEK_SENT.id !== a.id || !FB_PROP) throw { kind: 'failed', detail: 'brak propozycji do zatwierdzenia' };
      if (!Array.isArray(a.chosen) || !a.chosen.length) throw { kind: 'invalid', detail: [{ field: 'chosen', message: 'wybierz co najmniej jeden tiket' }] };
      FIDBEK_SENT.approved = { id: a.id + '-zatw', chosen: a.chosen.slice().sort(), sesja: !!a.sesja, polls: 0 };
      return { id: FIDBEK_SENT.approved.id };
    },
    fidbek_reply: function (a) {
      if (FIDBEK_SENT && FIDBEK_SENT.approved && FIDBEK_SENT.approved.id === a.id) {
        var ap = FIDBEK_SENT.approved;
        if (++ap.polls < 3) return { state: 'pending' };
        return { state: 'done', text: ap.chosen.map(function (i, n) { return 'TASK-' + (77 + n) + ' — ' + FB_PROPOSALS[i].title; }).join('\n') };
      }
      if (!FIDBEK_SENT || FIDBEK_SENT.id !== a.id) return { state: 'waiting' };
      if (FB_PROP) return ++FIDBEK_SENT.polls < 3 ? { state: 'pending' } : { state: 'proposals', items: clone(FB_PROPOSALS) };
      if (FB_MODE === 'slow') return { state: 'pending' };
      if (FB_MODE === 'fail') return ++FIDBEK_SENT.polls < 3 ? { state: 'pending' } : { state: 'failed', text: 'serwer zwrócił błąd 500' };
      return ++FIDBEK_SENT.polls < 3 ? { state: 'pending' } : { state: 'done', text: 'TASK-77 — Przykładowy tiket z uwagi' };
    },
    fidbek_dismiss: function (a) { window.__fbDismissed.push(a.id); return null; },
    fidbek_close: function () { FIDBEK = null; return null; },
    // the Tikety app (TASK-86); replies after 2 polls, ?tikety=wolno = never, ?tikety=blad = a server error
    tikety_lista: function () { return tkLocal(); },
    tikety_odswiez: function () { return tkRequest({ typ: 'fidbek_lista', limit: 30 }); },
    tikety_odpowiedz: function (a) {
      var r = TK_REQ[a.id]; if (!r) return { state: 'waiting' };
      if (TK_MODE === 'wolno' || ++r.polls < 2) return { state: 'pending' };
      if (TK_MODE === 'blad') return { state: 'failed', opis: 'serwer zwrócił błąd', kod: 'blad' };
      var b = r.body;
      if (b.typ === 'fidbek_anuluj') {   // the server archives the ticket: it disappears from the backlog, the note stays (without a ticket)
        var hitA = null; TK.forEach(function (x) { if (x.app === b.app) x.tikety.forEach(function (t) { if (t.tiket === b.tiket) hitA = { f: x, t: t }; }); });
        if (!hitA) return { state: 'failed', opis: 'nie ma tiketu ' + b.tiket, kod: 'brak' };
        hitA.f.tikety = hitA.f.tikety.filter(function (t) { return t !== hitA.t; });
        return { state: 'done', opis: 'Zarchiwizowano ' + b.tiket, wynik: { tiket: b.tiket, app: b.app, zarchiwizowany: true } };
      }
      if (b.typ === 'fidbek_lista') return { state: 'done', opis: 'Fidbeki: ' + TK.length, wynik: { fidbeki: clone(TK.slice().sort(function (x, y) { return y.t - x.t; })), limit: 30 } };
      if (b.typ === 'fidbek_zatwierdz') {
        var f = tkFind(b.id); var zm = {}; (b.zmiany || []).forEach(function (z) { zm[z.nr] = z; });
        var nr = 90;
        f.tikety = b.wybrane.map(function (i) { var p = f.propozycje[i]; var z = zm[i] || {};
          return { tiket: 'TASK-' + (nr++), tytul: z.tytul || p.tytul, opis: z.opis || p.opis, rodzaj: p.rodzaj, status: 'To Do', edytowalny: true }; });
        f.zatwierdzone = true; f.opis = 'Założone tikety: ' + f.tikety.length;
        return { state: 'done', opis: f.opis, wynik: { tikety: clone(f.tikety), app: f.app } };
      }
      if (b.typ === 'fidbek_popraw') {
        var hit = null; TK.forEach(function (x) { if (x.app === b.app) x.tikety.forEach(function (t) { if (t.tiket === b.tiket) hit = t; }); });
        if (!hit) return { state: 'failed', opis: 'nie ma tiketu ' + b.tiket, kod: 'brak' };
        var prev = { tytul: hit.tytul, opis: hit.opis };
        if (b.tytul) hit.tytul = b.tytul; if (b.opis) hit.opis = b.opis;
        return { state: 'done', opis: 'Poprawiono ' + b.tiket, wynik: { tiket: b.tiket, app: b.app, tytul: hit.tytul, opis: hit.opis, status: hit.status, poprzedni: prev } };
      }
      return { state: 'failed', opis: 'nieznana prośba', kod: 'typ' };
    },
    tikety_zatwierdz: function (a) {
      var f = tkFind(a.id);
      if (!f || !f.propozycje) throw { kind: 'failed', detail: 'brak propozycji do zatwierdzenia' };
      if (!Array.isArray(a.chosen) || !a.chosen.length) throw { kind: 'invalid', detail: [{ field: 'chosen', message: 'nie wybrano żadnego tiketu' }] };
      var zmiany = (a.edits || []).filter(function (e) { return e.title || e.description; }).map(function (e) {
        var z = { nr: e.nr }; if (e.title) z.tytul = String(e.title).trim(); if (e.description) z.opis = String(e.description).trim(); return z; });
      var body = { typ: 'fidbek_zatwierdz', id: a.id, wybrane: a.chosen.slice().sort() }; if (zmiany.length) body.zmiany = zmiany;
      return tkRequest(body, a.id + '-zatw');
    },
    tikety_popraw: function (a) {
      if (!a.title && !a.description) throw { kind: 'invalid', detail: [{ field: 'title', message: 'nic do poprawienia' }] };
      var body = { typ: 'fidbek_popraw', app: a.app, tiket: String(a.ticket).toUpperCase() }; if (a.title) body.tytul = a.title; if (a.description) body.opis = a.description;
      if (a.source) body.zrodlo = a.source;
      return tkRequest(body);
    },
    tikety_odrzuc: function (a) {
      if (!/^[0-9a-z-]{1,64}$/.test(String(a.id))) throw { kind: 'invalid', detail: [{ field: 'id', message: 'złe id uwagi' }] };
      if (TK_MODE === 'odrzuc-blad') throw { kind: 'failed', detail: 'odrzucenie uwagi: brak miejsca na dysku' };
      if (TK_HIDDEN.indexOf(a.id) < 0) TK_HIDDEN.push(a.id);
      return { id: a.id, odrzucone: true };
    },
    tikety_anuluj: function (a) {
      if (!a.app || !/^[A-Za-z]+-\d+(\.\d+)*$/.test(String(a.ticket))) throw { kind: 'invalid', detail: [{ field: 'ticket', message: 'zły numer tiketu (np. TASK-12)' }] };
      var body = { typ: 'fidbek_anuluj', app: a.app, tiket: String(a.ticket).toUpperCase() }; if (a.source) body.zrodlo = a.source;
      return tkRequest(body);
    },
    tikety_zrzut: function (a) { return TK_SHOTS[a.id] ? { available: true, podglad: TK_SHOTS[a.id] } : { available: false }; },
    tikety_puls: function () { window.MockBackend.pulses = (window.MockBackend.pulses || 0) + 1; return null; },
    tikety_wyjdz: function () { window.MockBackend.exited = (window.MockBackend.exited || 0) + 1; return null; },
    // MOCK only: "Kopiuj tekst" (Copy text) (the core has no command for it yet; Bridge.caps.clipboard). Remembers the text in MockBackend.lastClipboard
    // (tests) and also tries the real clipboard; ?clipboard=fail simulates a command error (the UI then falls back to navigator.clipboard).
    copy_to_clipboard: function (a) {
      if (CLIP_FAIL) throw { kind: 'failed', detail: 'schowek niedostępny' };
      window.MockBackend.lastClipboard = String(a.text || '');
      try { if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(a.text).catch(function () {}); } catch (e) { /* without the system clipboard */ }
      return null;
    },
    // MOCK only: "wklej ponownie" (paste again) (the core has no such command yet; Bridge.caps.paste)
    paste_text: function () { return null; },
    // MOCK only: device list and microphone test (the core has no such commands yet; Bridge.caps.audio).
    // The test = ~2.5 s of a simulated signal: `level` events as from a recording, result {ok, peak}; the device 'cichy' (hw:CARD=Cichy) gives silence.
    list_audio_devices: function () {
      return [{ id: 'alsa_input.pci-0000_04_00.5-platform-acp5x_mach.0.HiFi__Internal_Mic__source', name: 'Wbudowany mikrofon' },
        { id: 'alsa_input.usb-Blue_Snowball.analog-stereo', name: 'Blue Snowball (USB)' }, { id: 'hw:CARD=Headset,DEV=0', name: 'Zestaw słuchawkowy' }, { id: 'hw:CARD=Cichy,DEV=0', name: 'Mikrofon bez sygnału' }];
    },
    mic_test: function (a) {
      if (state === 'recording') throw { kind: 'failed', detail: 'trwa nagranie — test mikrofonu jest chwilowo niedostępny' };
      var dev = (a && a.device) || null;
      if (dev && !Validate.isSafeAudioDevice(dev)) invalid([{ field: 'audio_device', message: 'niedozwolone urządzenie audio' }]);
      var quiet = dev === 'hw:CARD=Cichy,DEV=0', peak = 0, tick = 0;
      return new Promise(function (res) {
        var iv = setInterval(function () {
          tick++; var rms = quiet ? .004 : Math.min(1, .1 + .5 * Math.abs(Math.sin(tick / 3)) + rnd() * .2);
          peak = Math.max(peak, rms); emit('level', { rms: rms });
          if (tick >= 30) { clearInterval(iv); emit('level', { rms: 0 }); res({ ok: peak > .02, peak: Math.round(peak * 100) / 100 }); }
        }, 80);
      });
    }
  };

  window.MockBackend = {
    simulate: simulate,
    service: svc,   // tests: MockBackend.service({running:false, ...}) -> the 'service' event
    invoke: function (cmd, args) {
      return new Promise(function (res, rej) {
        setTimeout(function () {
          if (!commands[cmd]) return rej(new Error('mock: nieznana komenda ' + cmd));
          try { res(commands[cmd](args || {})); } catch (e) { rej(e); }
        }, 20);
      });
    },
    listen: function (ev, cb) {
      (listeners[ev] = listeners[ev] || []).push(cb);
      return function () { listeners[ev] = listeners[ev].filter(function (f) { return f !== cb; }); };
    }
  };
})();
