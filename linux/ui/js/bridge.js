// Cienka warstwa UI <-> backend. Dwie implementacje transportu: Tauri (window.__TAURI__) i MOCK (domyslnie w przegladarce).
// MOCK mowi dokladnie komendami rdzenia Rust (TASK-47: Core::*), wiec cala adaptacja UI <-> Rust zyje tu, w jednym miejscu.
// Kontrakt (README.md): klucze API nigdy nie wracaja jawnie ("***" albo null); "***" w set_config = zachowaj zapisany.
(function () {
  var tauri = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.event;
  var impl = tauri ? {
    kind: 'tauri',
    invoke: function (cmd, args) { return window.__TAURI__.core.invoke(cmd, args || {}); },
    // zwraca funkcje wyrejestrowujaca (Tauri: listen zwraca Promise<unlisten>)
    listen: function (ev, cb) {
      var p = window.__TAURI__.event.listen(ev, function (e) { cb(e.payload); });
      return function () { p.then(function (un) { un(); }); };
    }
  } : { kind: 'mock', invoke: window.MockBackend.invoke, listen: window.MockBackend.listen };

  function call(cmd, args) { return impl.invoke(cmd, args); }

  // CommandError rdzenia: {kind:'invalid', detail:[{field,message}]} | {kind:'not_found'|'failed', detail:'tekst'} | {kind:'not_running'}
  function toResult(e) {
    if (e && e.kind === 'invalid' && Array.isArray(e.detail)) return { ok: false, errors: e.detail, message: e.detail.map(function (x) { return x.message; }).join('; ') };
    var msg = (e && (e.detail || e.message)) || (typeof e === 'string' ? e : 'Nieznany błąd');
    if (e && e.kind === 'not_running') msg = 'Demon dyktowania nie działa.';
    return { ok: false, errors: [], message: String(msg) };
  }
  // komenda zwracajaca ModesFile -> {ok, errors, message, file}
  function file(cmd, args) {
    return call(cmd, args).then(function (f) { return { ok: true, errors: [], file: f }; }, toResult);
  }

  window.Bridge = {
    kind: impl.kind,
    // Zdolnosci, ktorych rdzen Rust jeszcze nie ma (przyciski sa wtedy ukryte w Tauri; w MOCK dzialaja). Patrz README -> "Braki backendu".
    caps: { reorder: impl.kind === 'mock', paste: impl.kind === 'mock', audio: impl.kind === 'mock', clipboard: impl.kind === 'mock' },
    on: impl.listen,           // on('state'|'live_text'|'level'|'result'|'error'|'service', payload => ...)
    startRecording: function () { return call('start_recording'); },
    stopRecording: function () { return call('stop_recording'); },
    cancelRecording: function () { return call('cancel_recording'); },
    getState: function () { return call('get_state'); },
    terminalTheme: function () { return call('terminal_theme'); },                          // -> {dark: true|false|null} (tlo domyslnego profilu Konsole; null = nie wiadomo)
    // TASK-65.1: okno jako interfejs uslugi diktilo.service -> {interface, forced, running, starting, pid, activity, bridge, control, message, apply, apply_message}
    getService: function () { return call('get_service'); },
    startService: function () { return call('start_service'); },   // systemd StartUnit diktilo.service (nazwa jednostki na sztywno w Rust)

    // --- fidbek z oknem (fidbek.html): formularz uwagi; sciezek zrzutu i korzenia biblioteki liczy Rust ---
    fidbekPending: function () { return call('fidbek_pending'); },                                   // -> {active, id, app, widok, zrzut, podglad} | {active:false}
    // popup (TASK-90): zwykły fidbek (serwer od razu zakłada tikety), sesja = po założeniu uruchom sesję Claude w repo aplikacji -> {id}
    fidbekSend: function (text, withShot, sesja) { return call('fidbek_send', { text: text, with_shot: withShot, sesja: !!sesja }); },
    fidbekReply: function (id) { return call('fidbek_reply', { id: id }); },                         // -> {state: waiting|pending|done|failed|proposals, text?, items?: [{title, description, kind}]}
    fidbekApprove: function (id, chosen, sesja) { return call('fidbek_approve', { id: id, chosen: chosen, sesja: !!sesja }); },   // zaklada wybrane tikety (numery od 0) -> {id}; odpowiedz pod tym nowym id
    fidbekDismiss: function (id) { return call('fidbek_dismiss', { id: id }); },                      // odrzuca uwage z kolejki przegladu (tiketow nie zaklada)
    fidbekClose: function () { return call('fidbek_close'); },
    // --- aplikacja Tikety (tikety.html, TASK-86): przegląd i poprawianie tiketów z fidbeku; prośby idą kanałem plikowym jak fidbek ---
    tiketyLista: function () { return call('tikety_lista'); },                                        // -> {fidbeki: [...], odrzucone: [id], lokalne: true} (z respondoj/, od razu, bez odrzuconych)
    tiketyOdswiez: function () { return call('tikety_odswiez'); },                                    // prośba fidbek_lista -> {id}
    tiketyOdpowiedz: function (id) { return call('tikety_odpowiedz', { id: id }); },                  // -> {state: waiting|pending|done|failed, opis?, wynik?, kod?}
    tiketyZatwierdz: function (id, chosen, edits) { return call('tikety_zatwierdz', { id: id, chosen: chosen, edits: edits }); },   // edits: [{nr, title?, description?}] -> {id: <id>-zatw}
    tiketyPopraw: function (app, ticket, title, description, source) { return call('tikety_popraw', { app: app, ticket: ticket, title: title, description: description, source: source }); },   // -> {id}
    tiketyOdrzuc: function (id) { return call('tikety_odrzuc', { id: id }); },                        // uwaga znika z listy tego Decka (znacznik w katalogu stanu) -> {id, odrzucone}
    tiketyAnuluj: function (app, ticket, source) { return call('tikety_anuluj', { app: app, ticket: ticket, source: source }); },   // prośba fidbek_anuluj: serwer archiwizuje tiket -> {id}
    tiketyZrzut: function (id) { return call('tikety_zrzut', { id: id }); },                          // -> {available, podglad?}
    tiketyPuls: function (input) { return call('tikety_puls', { input: input }); },                   // co kilka s; brak pulsu 60 s = Rust kończy aplikację
    tiketyWyjdz: function () { return call('tikety_wyjdz'); },                                        // wyjście z aplikacji (B)
    // Kopiowanie do schowka ("Kopiuj tekst" w oknie fidbeku, TASK-66.6): komenda mostu tylko z caps.clipboard (MOCK; w Tauri rdzen jeszcze jej nie ma),
    // przy bledzie komendy i bez caps -> navigator.clipboard.writeText (w WebView moze byc niedostepny). Odrzuca, gdy zadna droga nie zadziala.
    copyToClipboard: function (text) {
      var viaWeb = function () {
        return navigator.clipboard && navigator.clipboard.writeText ? navigator.clipboard.writeText(text) : Promise.reject(new Error('schowek niedostępny'));
      };
      return window.Bridge.caps.clipboard ? call('copy_to_clipboard', { text: text }).then(function () { return null; }, viaWeb) : viaWeb();
    },

    // --- config ---
    getConfig: function () { return call('get_config'); },
    // Rust: set_config(config) przyjmuje caly Config. UI wysyla tylko zmienione pola (patch) -> tu scalane z aktualnym configiem
    // (klucze *_api_key z get_config maja "***" = zachowaj). Zwraca {ok, errors:[{field,message}], message}.
    setConfig: function (patch) {
      return call('get_config').then(function (cur) {
        var cfg = {}; Object.keys(cur).forEach(function (k) { cfg[k] = cur[k]; });
        Object.keys(patch).forEach(function (k) { cfg[k] = patch[k]; });
        return call('set_config', { config: cfg });
      }).then(function () { return { ok: true, errors: [] }; }, toResult);
    },

    // --- tryby i cele zapisu (modes.rs); kazda mutacja zwraca {ok, errors, file: ModesFile} ---
    listModes: function () { return call('list_modes'); },                                  // -> ModesFile {default_mode, modes[], targets[]}
    addMode: function (profile) { return file('add_mode', { profile: profile }); },
    updateMode: function (profile) { return file('update_mode', { profile: profile }); },
    removeMode: function (id) { return file('remove_mode', { id: id }); },
    setDefaultMode: function (id) { return file('set_default_mode', { id: id }); },
    reorderModes: function (ids) { return file('reorder_modes', { ids: ids }); },           // BRAK w Rust (caps.reorder)
    listTargets: function () { return call('list_targets'); },
    addTarget: function (target) { return file('add_target', { target: target }); },
    updateTarget: function (target) { return file('update_target', { target: target }); },
    removeTarget: function (id) { return file('remove_target', { id: id }); },

    // --- historia (history.rs); wpis: {id, time, raw_text, final_text, mode(id|null), duration_secs, language, source} ---
    // -> {items, total}; z query wola history_search, bez - history_list
    historyList: function (o) {
      o = o || {}; var offset = o.offset || 0, limit = o.limit || 50, q = (o.query || '').trim();
      return q ? call('history_search', { query: q, offset: offset, limit: limit }) : call('history_list', { offset: offset, limit: limit });
    },
    historyDelete: function (id) { return call('history_delete', { id: id }); },
    // Rust history_count() nie przyjmuje zapytania: dla szukania bierzemy total ze strony
    historyCount: function (query) {
      var q = (query || '').trim();
      return q ? call('history_search', { query: q, offset: 0, limit: 1 }).then(function (p) { return p.total; }) : call('history_count');
    },
    pasteText: function (text) { return call('paste_text', { text: text }); },              // BRAK w Rust (caps.paste)

    // --- mikrofon (TASK-66.5; ekran Ustawienia w trybie Deck) ---
    listAudioDevices: function () { return call('list_audio_devices'); },                  // BRAK w Rust (caps.audio) -> [{id, name}]; id trafia do audio_device
    micTest: function (device) { return call('mic_test', { device: device }); }            // BRAK w Rust (caps.audio): ~2,5 s nagrania ze zdarzeniami `level`, wynik {ok, peak 0-1}
  };
})();
