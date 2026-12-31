// Validation and small logic on the UI side. Mirrors (in Polish, with the same messages) the validation of the Rust core:
// Config::validate (config.rs), ModesFile::validate / validate_target (modes.rs), util::fold / util::slug.
// Used by the forms (immediate feedback) AND by the MOCK (as the "backend"); authoritative
// validation always stays in Rust (set_config / add_mode ... return a list of field errors).
(function () {
  var MASK = '***';
  var TOKENS = ['{date}', '{time}', '{datetime}', '{slug}'];
  var LEGACY_STATE = '.local/state/diktilo';

  // util::fold: letter case + PL/EO/western diacritics
  var FOLD = { 'ą': 'a', 'á': 'a', 'à': 'a', 'â': 'a', 'ä': 'a', 'ã': 'a', 'å': 'a', 'ć': 'c', 'ç': 'c', 'č': 'c', 'ĉ': 'c',
    'ę': 'e', 'é': 'e', 'è': 'e', 'ê': 'e', 'ë': 'e', 'ě': 'e', 'í': 'i', 'ì': 'i', 'î': 'i', 'ï': 'i', 'ł': 'l',
    'ń': 'n', 'ñ': 'n', 'ň': 'n', 'ó': 'o', 'ò': 'o', 'ô': 'o', 'ö': 'o', 'õ': 'o', 'ś': 's', 'š': 's', 'ŝ': 's',
    'ź': 'z', 'ż': 'z', 'ž': 'z', 'ú': 'u', 'ù': 'u', 'û': 'u', 'ü': 'u', 'ŭ': 'u', 'ů': 'u', 'ý': 'y', 'ÿ': 'y',
    'ĝ': 'g', 'ĥ': 'h', 'ĵ': 'j', 'ř': 'r', 'ť': 't', 'ď': 'd' };
  function fold(s) {
    s = String(s == null ? '' : s).toLowerCase(); var out = '';
    for (var i = 0; i < s.length; i++) out += FOLD[s[i]] || s[i];
    return out;
  }
  // util::slug(text, max)
  function slug(text, max) {
    var out = '', words = fold(text).split(/[^a-z0-9]+/);
    for (var i = 0; i < words.length; i++) {
      var w = words[i]; if (!w) continue;
      var extra = w.length + (out ? 1 : 0);
      if (out.length + extra > max) { if (!out) out = w.slice(0, max); break; }
      out += (out ? '-' : '') + w;
    }
    return out || 'notatka';
  }
  function slugId(name) { var s = slug(name, 64).replace(/[^a-z0-9_-]/g, ''); return s === 'notatka' && !fold(name).match(/[a-z0-9]/) ? '' : s; }

  var HK_MODS = ['CTRL', 'CONTROL', 'ALT', 'SHIFT', 'SUPER', 'META', 'WIN', 'LOGO'];
  var HK_NAMES = ['ESC', 'ESCAPE', 'MINUS', 'EQUAL', 'BACKSPACE', 'TAB', 'LEFTBRACE', 'RIGHTBRACE', 'ENTER', 'RETURN', 'LEFTCTRL', 'SEMICOLON',
    'APOSTROPHE', 'GRAVE', 'LEFTSHIFT', 'BACKSLASH', 'COMMA', 'DOT', 'PERIOD', 'SLASH', 'RIGHTSHIFT', 'LEFTALT', 'SPACE', 'CAPSLOCK',
    'NUMLOCK', 'SCROLLLOCK', 'RIGHTCTRL', 'SYSRQ', 'PRINT', 'PRINTSCREEN', 'RIGHTALT', 'ALTGR', 'HOME', 'UP', 'PAGEUP', 'PRIOR', 'LEFT',
    'RIGHT', 'END', 'DOWN', 'PAGEDOWN', 'NEXT', 'INSERT', 'DELETE', 'DEL', 'PAUSE', 'LEFTMETA', 'LEFTSUPER', 'RIGHTMETA', 'RIGHTSUPER', 'COMPOSE', 'MENU'];
  function normKey(s) { return s.trim().toUpperCase().replace(/[\s_-]/g, ''); }
  // HotkeySpec::parse (approximation): "Ctrl+Alt+Space", "F9", "KEY_F9"; returns an error message or null
  function hotkeyError(s) {
    var parts = String(s == null ? '' : s).split('+').map(function (p) { return p.trim(); });
    if (parts.some(function (p) { return !p; })) return 'niepoprawny skrót: pusty człon w „' + s + '” (przykład: "Ctrl+Alt+Space")';
    var key = normKey(parts[parts.length - 1]).replace(/^KEY/, ''), mods = parts.slice(0, -1);
    for (var i = 0; i < mods.length; i++) if (HK_MODS.indexOf(normKey(mods[i])) < 0) return 'niepoprawny skrót: nieznany modyfikator „' + mods[i] + '” (Ctrl, Alt, Shift, Super)';
    var ok = /^[A-Z0-9]$/.test(key) || /^F([1-9]|1[0-9]|2[0-4])$/.test(key) || HK_NAMES.indexOf(key) >= 0;
    return ok ? null : 'niepoprawny skrót: nieznany klawisz „' + parts[parts.length - 1] + '”';
  }
  // Keyboard event -> shortcut string ("Ctrl+Alt+Space"); null for a lone modifier
  function hotkeyFromEvent(e) {
    var k = e.key; if (['Control', 'Alt', 'Shift', 'Meta', 'AltGraph'].indexOf(k) >= 0) return null;
    var names = { ' ': 'Space', 'Enter': 'Enter', 'Escape': 'Esc', 'ArrowUp': 'Up', 'ArrowDown': 'Down', 'ArrowLeft': 'Left', 'ArrowRight': 'Right', 'Backspace': 'Backspace', 'Tab': 'Tab', 'PageUp': 'PageUp', 'PageDown': 'PageDown' };
    var base = names[k] || (k.length === 1 ? k.toUpperCase() : k);
    if (e.code && /^Key[A-Z]$/.test(e.code)) base = e.code.slice(3);
    if (e.code && /^Digit[0-9]$/.test(e.code)) base = e.code.slice(5);
    return (e.ctrlKey ? 'Ctrl+' : '') + (e.altKey ? 'Alt+' : '') + (e.shiftKey ? 'Shift+' : '') + (e.metaKey ? 'Super+' : '') + base;
  }

  function urlOk(u, schemes) {
    u = String(u || '').trim();
    if (/\s/.test(u)) return false;
    var m = /^([^:]+):\/\/(.+)$/.exec(u);
    return !!m && schemes.indexOf(m[1].toLowerCase()) >= 0;
  }
  function validLanguage(l) { return l == null || l === '' || l === 'auto' || /^[a-z]{2,3}$/.test(l); }
  function hasControl(s) { return /[\u0000-\u001f\u007f-\u009f]/.test(s); }
  function E(field, message) { return { field: field, message: message }; }
  function clen(s) { return Array.from(String(s == null ? '' : s)).length; }

  // Limits of the vocabulary lists (config.rs: MAX_REPLACEMENTS / MAX_REPLACEMENT_ORIGINAL_CHARS / MAX_REPLACEMENT_CHARS / MAX_FILLER_WORDS / MAX_FILLER_WORD_CHARS,
  // vocabulary.rs: MAX_VOCABULARY / MAX_VOCABULARY_TERM_CHARS); the UI test compares them with the Rust source.
  var LIM = { replacements: 1000, replOrig: 500, replTo: 2000, filler: 1000, fillerWord: 100, vocabulary: 2000, term: 80 };

  // config::is_safe_audio_device — a SEMANTIC allowlist (not a character blocklist): an ALSA string
  // "tee:null,|command,raw" / "file:/path" in `arecord -D` runs a command or overwrites a file.
  var ALSA_DEVICE_PREFIXES = ['hw', 'plughw', 'default', 'sysdefault', 'front', 'rear', 'center_lfe', 'side', 'surround40',
    'surround51', 'surround71', 'iec958', 'dsnoop', 'pulse', 'pipewire', 'usbstream'];
  var AUDIO_DEVICE_MESSAGE = 'niedozwolona nazwa urządzenia audio — podaj nazwę węzła PipeWire/PulseAudio z `pw-cli ls Node` ' +
    '(znaki A–Z a–z 0–9 . _ @ + -) albo urządzenie ALSA, np. `hw:CARD=PCH,DEV=0`, `plughw:…`, `default`; wtyczki ALSA w rodzaju ' +
    'tee/file/shm są zablokowane (zapisują pliki albo uruchamiają polecenia)';
  function isSafeAudioDevice(d) {
    d = String(d);
    if (!d || d.length > 256 || d[0] === '-') return false;
    var i = d.indexOf(':');
    if (i < 0) return /^[A-Za-z0-9._@+-]+$/.test(d);
    return ALSA_DEVICE_PREFIXES.indexOf(d.slice(0, i).toLowerCase()) >= 0 && /^[A-Za-z0-9._=,:@+-]*$/.test(d.slice(i + 1));
  }

  // Config::validate. A key equal to MASK ("***") means "keep the saved one" and is valid on the UI side (the core unmasks it).
  function validateConfig(c, opts) {
    var errs = [], strictMask = opts && opts.strictMask;
    if (!urlOk(c.speaches_url, ['http', 'https'])) errs.push(E('speaches_url', 'adres speaches musi zaczynać się od http:// lub https://'));
    if (!String(c.model || '').trim()) errs.push(E('model', 'model nie może być pusty'));
    if (String(c.llm_endpoint || '').trim() && !urlOk(c.llm_endpoint, ['http', 'https'])) errs.push(E('llm_endpoint', 'adres LLM musi być pusty albo zaczynać się od http:// lub https://'));
    var hk = hotkeyError(c.hotkey); if (hk) errs.push(E('hotkey', hk));
    var mx = Number(c.hotkey_max_recording_secs);
    if (!(Number.isInteger(mx) && mx >= 1 && mx <= 3600)) errs.push(E('hotkey_max_recording_secs', 'limit nagrania: 1–3600 s'));
    var db = Number(c.hotkey_debounce_ms);
    if (!(Number.isInteger(db) && db >= 0 && db <= 1000)) errs.push(E('hotkey_debounce_ms', 'debounce: 0–1000 ms'));
    if (!validLanguage(c.language)) errs.push(E('language', 'język: kod ISO (np. „pl”) albo „auto”'));
    if (c.audio_device && !isSafeAudioDevice(c.audio_device)) errs.push(E('audio_device', AUDIO_DEVICE_MESSAGE));
    var fw = c.filler_words || [];
    if (fw.length > 1000 || fw.some(function (w) { return Array.from(String(w)).length > 100; })) errs.push(E('filler_words', 'wypełniacze: max 1000 słów, każde max 100 znaków'));
    var rp = c.replacements || [];
    if (rp.length > 1000 || rp.some(function (r) { return Array.from(String(r[0])).length > 500 || Array.from(String(r[1])).length > 2000; }))
      errs.push(E('replacements', 'zamiany: max 1000 pozycji, oryginał max 500 znaków, zamiennik max 2000 znaków'));
    var vc = c.vocabulary || [];
    if (vc.length > LIM.vocabulary || vc.some(function (w) { var s = String(w); return !s.trim() || hasControl(s) || Array.from(s).length > LIM.term; }))
      errs.push(E('vocabulary', 'słownik: max ' + LIM.vocabulary + ' terminów, każdy niepusty, bez znaków sterujących, max ' + LIM.term + ' znaków'));
    ['llm_api_key', 'speaches_api_key'].forEach(function (k) {
      var v = c[k]; if (v && (hasControl(v) || (strictMask && v === MASK))) errs.push(E(k, 'niepoprawny klucz API'));
    });
    if (c.llm_system_prompt && Array.from(c.llm_system_prompt).length > 8000) errs.push(E('llm_system_prompt', 'prompt: max 8000 znaków'));
    if (['push_to_talk', 'toggle'].indexOf(c.hotkey_mode) < 0) errs.push(E('hotkey_mode', 'tryb skrótu: push_to_talk albo toggle'));
    if (['auto', 'portal', 'evdev', 'pad'].indexOf(c.hotkey_backend) < 0) errs.push(E('hotkey_backend', 'backend skrótu: auto, portal, evdev albo pad'));
    if (['type', 'ctrl_v', 'clipboard_only', 'xdotool_gamescope'].indexOf(c.paste_mode) < 0) errs.push(E('paste_mode', 'sposób wklejania: type, ctrl_v, clipboard_only albo xdotool_gamescope'));
    if (c.feedback != null && ['notify', 'beep', 'both'].indexOf(c.feedback) < 0) errs.push(E('feedback', 'sygnalizacja: notify, beep albo both'));
    if (['ctrl_v', 'ctrl_shift_v'].indexOf(c.paste_shortcut) < 0) errs.push(E('paste_shortcut', 'skrót wklejania: ctrl_v albo ctrl_shift_v'));
    return errs;
  }

  function validId(id) { return /^[a-z0-9_-]{1,64}$/.test(id || ''); }
  function checkCommon(errs, prefix, id, name, icon) {
    if (!validId(id)) errs.push(E(prefix + '.id', 'id: 1–64 znaki z zakresu a–z, 0–9, „-”, „_”'));
    var n = Array.from(String(name || '').trim()).length;
    if (n === 0 || n > 80) errs.push(E(prefix + '.name', 'nazwa nie może być pusta (max 80 znaków)'));
    if (Array.from(icon || '').length > 32) errs.push(E(prefix + '.icon', 'ikona: max 32 znaki'));
  }
  function expandHome(dir, home) { return dir === '~' ? home : dir.indexOf('~/') === 0 ? home + '/' + dir.slice(2) : dir; }
  function inLegacy(full, home) { var l = home + '/' + LEGACY_STATE; return full === l || full.indexOf(l + '/') === 0; }

  function validateTarget(t, home) {
    home = home || '/home/deck';
    var errs = [], p = 'targets[' + t.id + ']';
    checkCommon(errs, p, t.id, t.name, t.icon);
    if (t.type === 'file') {
      var d = String(t.directory || '').trim();
      if (!(d.charAt(0) === '/' || d === '~' || d.indexOf('~/') === 0) || d.indexOf('\0') >= 0) errs.push(E(p + '.directory', 'katalog musi być ścieżką bezwzględną (/…) albo zaczynać się od ~/'));
      else {
        var full = expandHome(d, home);
        if (full.split('/').indexOf('..') >= 0) errs.push(E(p + '.directory', 'katalog nie może zawierać „..”'));
        else if (inLegacy(full.replace(/\/+$/, ''), home)) errs.push(E(p + '.directory', '~/.local/state/diktilo należy do starej usługi — wybierz inny katalog'));
      }
      var tpl = String(t.filename_template || '').trim(), rest = tpl;
      TOKENS.forEach(function (k) { rest = rest.split(k).join(''); });
      if (!tpl || tpl.charAt(0) === '.' || tpl.indexOf('/') >= 0 || tpl.indexOf('\0') >= 0 || Array.from(tpl).length > 120) errs.push(E(p + '.filename_template', 'szablon nazwy: niepusty, bez „/”, nie zaczyna się od „.”, max 120 znaków'));
      else if (/[{}]/.test(rest)) errs.push(E(p + '.filename_template', 'nieznany znacznik — dozwolone: {date}, {time}, {datetime}, {slug}'));
    } else if (t.type === 'command') {
      var c = String(t.command || '');
      if (!c.trim() || c.indexOf('\0') >= 0 || c.length > 4096) errs.push(E(p + '.command', 'polecenie nie może być puste (max 4096 znaków)'));
    } else if (t.type === 'url') {
      var u = String(t.template || '').trim();
      if (!/^https?:\/\//i.test(u) || u.length > 4096 || /\s/.test(u)) errs.push(E(p + '.template', 'URL musi zaczynać się od http:// lub https:// (bez spacji, max 4096 znaków)'));
    } else errs.push(E(p + '.type', 'rodzaj celu: file, command albo url'));
    return errs;
  }

  var OUTPUT_TARGET = { paste: null, clipboard: null, file: 'file', command: 'command', url: 'url' };
  function validateMode(m, targets) {
    var errs = [], p = 'modes[' + m.id + ']';
    checkCommon(errs, p, m.id, m.name, m.icon);
    if (!(m.output in OUTPUT_TARGET)) errs.push(E(p + '.output', 'wyjście: paste, clipboard, file, command albo url'));
    var need = OUTPUT_TARGET[m.output], tid = m.save_target || null;
    if (need == null && tid) errs.push(E(p + '.save_target', 'wklejanie/schowek nie używa celu zapisu'));
    else if (need && !tid) errs.push(E(p + '.save_target', 'ten rodzaj wyjścia wymaga celu zapisu'));
    else if (need && tid) {
      var t = (targets || []).filter(function (x) { return x.id === tid; })[0];
      if (!t) errs.push(E(p + '.save_target', 'nie ma celu zapisu „' + tid + '”'));
      else if (t.type !== need) errs.push(E(p + '.save_target', 'rodzaj celu zapisu nie pasuje do wyjścia trybu'));
    }
    if (m.llm_prompt && Array.from(m.llm_prompt).length > 8000) errs.push(E(p + '.llm_prompt', 'prompt: max 8000 znaków'));
    if (!validLanguage(m.language)) errs.push(E(p + '.language', 'język: kod ISO (np. „pl”) albo „auto”'));
    return errs;
  }

  function validateModesFile(f, home) {
    var errs = [], seen = {};
    f.targets.forEach(function (t) {
      errs = errs.concat(validateTarget(t, home));
      if (seen[t.id]) errs.push(E('targets[' + t.id + '].id', 'powtórzone id celu')); seen[t.id] = 1;
    });
    seen = {};
    f.modes.forEach(function (m) {
      errs = errs.concat(validateMode(m, f.targets));
      if (seen[m.id]) errs.push(E('modes[' + m.id + '].id', 'powtórzone id trybu')); seen[m.id] = 1;
    });
    if (f.default_mode && !f.modes.some(function (m) { return m.id === f.default_mode; })) errs.push(E('default_mode', 'nie ma trybu „' + f.default_mode + '”'));
    else if (!f.default_mode && f.modes.length) errs.push(E('default_mode', 'brak trybu domyślnego'));
    return errs;
  }

  // modes::render_filename: {date} 2026-10-07, {time} 14-05-09, {datetime} date_time, {slug} slug(text, 40) + extension
  function renderFilename(tpl, d, text, format) {
    var p = function (n) { return String(n).padStart(2, '0'); };
    var date = d.getFullYear() + '-' + p(d.getMonth() + 1) + '-' + p(d.getDate()), time = p(d.getHours()) + '-' + p(d.getMinutes()) + '-' + p(d.getSeconds());
    var name = String(tpl).trim().split('{datetime}').join(date + '_' + time).split('{date}').join(date).split('{time}').join(time).split('{slug}').join(slug(text, 40));
    return name + '.' + (format === 'plain_text' ? 'txt' : 'md');
  }

  // ---- Vocabulary and replacements (the Slownik screen): validation of ONE item at the field. Returns {field, message} or null.
  // `list` = the current list (replacements: pairs [original, replacement]; terms and filler words: strings), `skip` = index of the item being edited.
  // Rules as in Config::validate (limits) and vocabulary::is_valid_term (non-empty, no control characters, <= 80 characters);
  // duplicates (ignoring letter case and diacritics) are an extra UI safeguard, the core merges them.
  function dupIndex(list, key, skip, pick) {
    var k = fold(key);
    for (var i = 0; i < list.length; i++) if (i !== skip && fold(pick(list[i])) === k) return i;
    return -1;
  }
  function termError(term, list, skip) {
    var s = String(term == null ? '' : term);
    if (!s.trim()) return E('term', 'termin nie może być pusty');
    if (hasControl(s)) return E('term', 'termin nie może zawierać znaków sterujących');
    if (clen(s) > LIM.term) return E('term', 'termin: max ' + LIM.term + ' znaków (jest ' + clen(s) + ')');
    list = list || [];
    if (dupIndex(list, s.trim(), skip == null ? -1 : skip, function (x) { return String(x).trim(); }) >= 0) return E('term', 'taki termin już jest w słowniku');
    if (skip == null && list.length >= LIM.vocabulary) return E('term', 'słownik: max ' + LIM.vocabulary + ' terminów');
    return null;
  }
  function replacementError(orig, to, list, skip) {
    var o = String(orig == null ? '' : orig), r = String(to == null ? '' : to);
    if (!o.trim()) return E('orig', 'oryginał nie może być pusty');
    if (hasControl(o)) return E('orig', 'oryginał nie może zawierać znaków sterujących');
    if (clen(o) > LIM.replOrig) return E('orig', 'oryginał: max ' + LIM.replOrig + ' znaków (jest ' + clen(o) + ')');
    if (!r.trim()) return E('to', 'zamiennik nie może być pusty — pusty zamiennik w wierszu dodawania oznacza termin');
    if (hasControl(r)) return E('to', 'zamiennik nie może zawierać znaków sterujących');
    if (clen(r) > LIM.replTo) return E('to', 'zamiennik: max ' + LIM.replTo + ' znaków (jest ' + clen(r) + ')');
    list = list || [];
    if (dupIndex(list, o.trim(), skip == null ? -1 : skip, function (x) { return String(x[0]).trim(); }) >= 0) return E('orig', 'zamiana dla tego oryginału już istnieje');
    if (skip == null && list.length >= LIM.replacements) return E('orig', 'zamiany: max ' + LIM.replacements + ' pozycji');
    return null;
  }
  function fillerError(word, list, skip) {
    var s = String(word == null ? '' : word);
    if (!s.trim()) return E('word', 'słowo nie może być puste');
    if (hasControl(s)) return E('word', 'słowo nie może zawierać znaków sterujących');
    if (clen(s) > LIM.fillerWord) return E('word', 'słowo: max ' + LIM.fillerWord + ' znaków (jest ' + clen(s) + ')');
    list = list || [];
    if (dupIndex(list, s.trim(), skip == null ? -1 : skip, function (x) { return String(x).trim(); }) >= 0) return E('word', 'to słowo już jest na liście');
    if (skip == null && list.length >= LIM.filler) return E('word', 'wypełniacze: max ' + LIM.filler + ' słów');
    return null;
  }

  // Error field "modes[id].name" -> "name"; "targets[x].directory" -> "directory"; "speaches_url" -> "speaches_url"
  function fieldKey(f) { var i = String(f).lastIndexOf('.'); return i >= 0 ? f.slice(i + 1) : f; }

  window.Validate = { MASK: MASK, TOKENS: TOKENS, fold: fold, slug: slug, slugId: slugId, hotkeyError: hotkeyError, hotkeyFromEvent: hotkeyFromEvent,
    validateConfig: validateConfig, isSafeAudioDevice: isSafeAudioDevice, validateMode: validateMode, validateTarget: validateTarget, validateModesFile: validateModesFile,
    validId: validId, validLanguage: validLanguage, renderFilename: renderFilename, fieldKey: fieldKey,
    LIMITS: LIM, termError: termError, replacementError: replacementError, fillerError: fillerError };
})();
