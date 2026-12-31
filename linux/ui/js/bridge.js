// A thin UI <-> backend layer. Two transport implementations: Tauri (window.__TAURI__) and MOCK (the default in a browser).
// MOCK speaks exactly the Rust core's commands (TASK-47: Core::*), so the whole UI <-> Rust adaptation lives here, in one place.
// Contract (README.md): API keys never come back in clear ("***" or null); "***" in set_config = keep the saved one.
(function () {
  var tauri = window.__TAURI__ && window.__TAURI__.core && window.__TAURI__.event;
  var impl = tauri ? {
    kind: 'tauri',
    invoke: function (cmd, args) { return window.__TAURI__.core.invoke(cmd, args || {}); },
    // returns an unregistering function (Tauri: listen returns Promise<unlisten>)
    listen: function (ev, cb) {
      var p = window.__TAURI__.event.listen(ev, function (e) { cb(e.payload); });
      return function () { p.then(function (un) { un(); }); };
    }
  } : { kind: 'mock', invoke: window.MockBackend.invoke, listen: window.MockBackend.listen };

  function call(cmd, args) { return impl.invoke(cmd, args); }

  // CommandError of the core: {kind:'invalid', detail:[{field,message}]} | {kind:'not_found'|'failed', detail:'text'} | {kind:'not_running'}
  function toResult(e) {
    if (e && e.kind === 'invalid' && Array.isArray(e.detail)) return { ok: false, errors: e.detail, message: e.detail.map(function (x) { return x.message; }).join('; ') };
    var msg = (e && (e.detail || e.message)) || (typeof e === 'string' ? e : 'Nieznany błąd');
    if (e && e.kind === 'not_running') msg = 'Demon dyktowania nie działa.';
    return { ok: false, errors: [], message: String(msg) };
  }
  // a command returning ModesFile -> {ok, errors, message, file}
  function file(cmd, args) {
    return call(cmd, args).then(function (f) { return { ok: true, errors: [], file: f }; }, toResult);
  }

  window.Bridge = {
    kind: impl.kind,
    // Capabilities the Rust core does not have yet (the buttons are then hidden in Tauri; in MOCK they work). See README -> "Braki backendu" (Backend gaps).
    caps: { reorder: impl.kind === 'mock', paste: impl.kind === 'mock', audio: impl.kind === 'mock', clipboard: impl.kind === 'mock' },
    on: impl.listen,           // on('state'|'live_text'|'level'|'result'|'error'|'service', payload => ...)
    startRecording: function () { return call('start_recording'); },
    stopRecording: function () { return call('stop_recording'); },
    cancelRecording: function () { return call('cancel_recording'); },
    getState: function () { return call('get_state'); },
    terminalTheme: function () { return call('terminal_theme'); },                          // -> {dark: true|false|null} (background of the default Konsole profile; null = unknown)
    // TASK-65.1: the window as an interface to the diktilo.service service -> {interface, forced, running, starting, pid, activity, bridge, control, message, apply, apply_message}
    getService: function () { return call('get_service'); },
    startService: function () { return call('start_service'); },   // systemd StartUnit diktilo.service (the unit name is hard-coded in Rust)

    // --- feedback with a window (fidbek.html): the note form; the screenshot and library root paths are computed by Rust ---
    fidbekPending: function () { return call('fidbek_pending'); },                                   // -> {active, id, app, widok, zrzut, podglad} | {active:false}
    // popup (TASK-90): a regular feedback (the server creates the tickets right away), session = after creating, start a Claude session in the app's repo -> {id}
    fidbekSend: function (text, withShot, sesja) { return call('fidbek_send', { text: text, with_shot: withShot, sesja: !!sesja }); },
    fidbekReply: function (id) { return call('fidbek_reply', { id: id }); },                         // -> {state: waiting|pending|done|failed|proposals, text?, items?: [{title, description, kind}]}
    fidbekApprove: function (id, chosen, sesja) { return call('fidbek_approve', { id: id, chosen: chosen, sesja: !!sesja }); },   // creates the chosen tickets (numbers from 0) -> {id}; the reply is under this new id
    fidbekDismiss: function (id) { return call('fidbek_dismiss', { id: id }); },                      // dismisses the note from the review queue (does not create tickets)
    fidbekClose: function () { return call('fidbek_close'); },
    // --- the Tikety app (tikety.html, TASK-86): review and editing of tickets from feedback; requests go over the file channel like feedback ---
    tiketyLista: function () { return call('tikety_lista'); },                                        // -> {fidbeki: [...], odrzucone: [id], lokalne: true} (from respondoj/, immediately, without dismissed ones)
    tiketyOdswiez: function () { return call('tikety_odswiez'); },                                    // request fidbek_lista -> {id}
    tiketyOdpowiedz: function (id) { return call('tikety_odpowiedz', { id: id }); },                  // -> {state: waiting|pending|done|failed, opis?, wynik?, kod?}
    tiketyZatwierdz: function (id, chosen, edits) { return call('tikety_zatwierdz', { id: id, chosen: chosen, edits: edits }); },   // edits: [{nr, title?, description?}] -> {id: <id>-zatw}
    tiketyPopraw: function (app, ticket, title, description, source) { return call('tikety_popraw', { app: app, ticket: ticket, title: title, description: description, source: source }); },   // -> {id}
    tiketyOdrzuc: function (id) { return call('tikety_odrzuc', { id: id }); },                        // the note disappears from this Deck's list (a marker in the state directory) -> {id, odrzucone}
    tiketyAnuluj: function (app, ticket, source) { return call('tikety_anuluj', { app: app, ticket: ticket, source: source }); },   // request fidbek_anuluj: the server archives the ticket -> {id}
    tiketyZrzut: function (id) { return call('tikety_zrzut', { id: id }); },                          // -> {available, podglad?}
    tiketyPuls: function (input) { return call('tikety_puls', { input: input }); },                   // every few s; no heartbeat for 60 s = Rust quits the app
    tiketyWyjdz: function () { return call('tikety_wyjdz'); },                                        // exit from the app (B)
    // Copying to the clipboard ("Kopiuj tekst" (Copy text) in the feedback window, TASK-66.6): a bridge command only with caps.clipboard (MOCK; in Tauri the core does not have it yet),
    // on a command error and without caps -> navigator.clipboard.writeText (may be unavailable in the WebView). Rejects when no route works.
    copyToClipboard: function (text) {
      var viaWeb = function () {
        return navigator.clipboard && navigator.clipboard.writeText ? navigator.clipboard.writeText(text) : Promise.reject(new Error('schowek niedostępny'));
      };
      return window.Bridge.caps.clipboard ? call('copy_to_clipboard', { text: text }).then(function () { return null; }, viaWeb) : viaWeb();
    },

    // --- config ---
    getConfig: function () { return call('get_config'); },
    // Rust: set_config(config) takes the whole Config. The UI sends only the changed fields (a patch) -> merged here with the current config
    // (the *_api_key keys from get_config have "***" = keep). Returns {ok, errors:[{field,message}], message}.
    setConfig: function (patch) {
      return call('get_config').then(function (cur) {
        var cfg = {}; Object.keys(cur).forEach(function (k) { cfg[k] = cur[k]; });
        Object.keys(patch).forEach(function (k) { cfg[k] = patch[k]; });
        return call('set_config', { config: cfg });
      }).then(function () { return { ok: true, errors: [] }; }, toResult);
    },

    // --- modes and write targets (modes.rs); every mutation returns {ok, errors, file: ModesFile} ---
    listModes: function () { return call('list_modes'); },                                  // -> ModesFile {default_mode, modes[], targets[]}
    addMode: function (profile) { return file('add_mode', { profile: profile }); },
    updateMode: function (profile) { return file('update_mode', { profile: profile }); },
    removeMode: function (id) { return file('remove_mode', { id: id }); },
    setDefaultMode: function (id) { return file('set_default_mode', { id: id }); },
    reorderModes: function (ids) { return file('reorder_modes', { ids: ids }); },           // MISSING in Rust (caps.reorder)
    listTargets: function () { return call('list_targets'); },
    addTarget: function (target) { return file('add_target', { target: target }); },
    updateTarget: function (target) { return file('update_target', { target: target }); },
    removeTarget: function (id) { return file('remove_target', { id: id }); },

    // --- history (history.rs); entry: {id, time, raw_text, final_text, mode(id|null), duration_secs, language, source} ---
    // -> {items, total}; with a query it calls history_search, without - history_list
    historyList: function (o) {
      o = o || {}; var offset = o.offset || 0, limit = o.limit || 50, q = (o.query || '').trim();
      return q ? call('history_search', { query: q, offset: offset, limit: limit }) : call('history_list', { offset: offset, limit: limit });
    },
    historyDelete: function (id) { return call('history_delete', { id: id }); },
    // Rust history_count() does not take a query: for search we take total from the page
    historyCount: function (query) {
      var q = (query || '').trim();
      return q ? call('history_search', { query: q, offset: 0, limit: 1 }).then(function (p) { return p.total; }) : call('history_count');
    },
    pasteText: function (text) { return call('paste_text', { text: text }); },              // MISSING in Rust (caps.paste)

    // --- microphone (TASK-66.5; the Settings screen in Deck mode) ---
    listAudioDevices: function () { return call('list_audio_devices'); },                  // MISSING in Rust (caps.audio) -> [{id, name}]; the id goes into audio_device
    micTest: function (device) { return call('mic_test', { device: device }); }            // MISSING in Rust (caps.audio): ~2.5 s of recording with `level` events, result {ok, peak 0-1}
  };
})();
