// Settings screen (TASK-53): all Config fields from config.rs, UI-side validation + errors from set_config, API keys only as password fields.
// Deck mode (TASK-66.5): five groups (Wyglad (Appearance), Serwer (Server), Skrot i nagrywanie (Shortcut and recording), Wklejanie i sygnalizacja (Pasting and signalling), Zaawansowane (Advanced)) as vertical tabs,
// hints under the "?" button, save state permanently in the header, API keys as a state in words + Zmien/Usun (Change/Delete), the microphone as a picker popup.
(function () {
  var h = UI.h, t = I18n.t, F = Forms;
    // known fields: everything else (e.g. engine, pad_enabled, local_*) is rendered generically in "Dodatkowe" (Extra)
  var KNOWN = ['speaches_url', 'model', 'speaches_api_key', 'language', 'hotkey', 'hotkey_mode', 'hotkey_backend', 'hotkey_max_recording_secs', 'hotkey_debounce_ms',
    'audio_device', 'llm_endpoint', 'llm_model', 'llm_api_key', 'prewarm_enabled', 'llm_system_prompt', 'text_formatting', 'filler_words', 'replacements',
    'vocabulary',   // edited on the Tryby > Slownik (Modes > Vocabulary) screen (TASK-59.9); not rendered in Settings
    'paste_mode', 'paste_shortcut', 'feedback'];
  var NOT_CONFIG = ['version', 'finish_chips', 'default_mode'];   // UI additions in the MOCK get_config, not Config fields
  var DECK_HIDDEN = ['hotkey_kind', 'hotkey_label'];   // UI additions from the window (TASK-65.3): on the Deck they are not fields (the desktop shows them as before in "Dodatkowe" (Extra))
    // = config::PROTECTED_FIELDS (F1/TASK-57): they point to a program to run; the core rejects a change from the GUI
  var PROTECTED = ['local_server_path', 'vocabulary_file', 'app_bridge_dir'];

  function Settings() {
    var deck = !!(window.Deck && Deck.on);
    var root = h('section', { class: 'screen', 'aria-labelledby': 'set-h' });
    var body = h('div', { class: 'form-stack' });
        // Deck: save state permanently in the header ("✓ Wszystkie zmiany zapisane, HH:MM" (All changes saved) / "✕ N pol nie zapisanych" (N fields not saved)); desktop: only a toast after saving
    var status = deck ? h('div', { class: 'save-state', role: 'status', 'aria-live': 'polite' }) : null;
    root.append(h('div', { class: 'screen-header' }, h('h1', { class: 'screen-title', id: 'set-h', text: t('settings.title') }), status), body);
    var cfg = null, rows = {}, hkLabel = null, bad = {}, savedAt = null;

    function pl(n, key) {
      var m10 = n % 10, m100 = n % 100;
      return t(key + '.' + (n === 1 ? 'one' : (m10 >= 2 && m10 <= 4 && (m100 < 12 || m100 > 14)) ? 'few' : 'many'), { n: n });
    }
    function showStatus() {
      if (!status) return;
      var n = Object.keys(bad).length;
      status.classList.toggle('is-bad', n > 0);
      status.textContent = n ? '✕ ' + pl(n, 'settings.status.bad') : '✓ ' + t('settings.status.ok') + (savedAt ? ', ' + savedAt : '');
    }
    showStatus();

    function localErrors(key, val) {
      var c = Object.assign({}, cfg); c[key] = val;
      return Validate.validateConfig(c).filter(function (e) { return e.field === key; });
    }
        // The shortcut label computed by the core (hotkey_label) changes with hotkey and hotkey_backend
    function refreshLabel() {
      if (!hkLabel) return;
      Bridge.getConfig().then(function (c) { if (c.hotkey_label) hkLabel.textContent = c.hotkey_label; });
    }
        // Saving one field: first UI validation, then set_config (the core may return its own field errors).
    function commit(key, val) {
      var r = rows[key], le = localErrors(key, val);
      if (le.length) { r.setError(le[0].message); return Promise.resolve(false); }
      var p = {}; p[key] = val;
      return Bridge.setConfig(p).then(function (res) {
        if (res.ok) {
          cfg[key] = /_api_key$/.test(key) ? (val ? '***' : null) : val; r.setError(null);
          var d = new Date(); savedAt = String(d.getHours()).padStart(2, '0') + ':' + String(d.getMinutes()).padStart(2, '0'); showStatus();
          if (key === 'hotkey' || key === 'hotkey_backend') refreshLabel();
          if (!deck) UI.toast(t('settings.saved'));
          return true;
        }
        var mine = res.errors.filter(function (e) { return e.field === key; })[0];
        r.setError(mine ? mine.message : res.message); return false;
      });
    }
    function live(key, ctl, parse) {   // immediate error feedback while typing
      ctl.addEventListener('input', function () { var le = localErrors(key, parse(ctl.value)); rows[key].setError(le.length ? le[0].message : null); });
    }
    function nullable(v) { v = v.trim(); return v === '' ? null : v; }
        // Row registry; setError counts fields with an error (state in the Deck header) and expands the collapsed group that contains the error
    function reg(key, title, hint, control, opts) {
      var r = F.row(title, hint, control, Object.assign({ key: key, help: deck }, opts || {})), inner = r.setError;
      r.setError = function (msg) {
        inner(msg); if (msg) bad[key] = 1; else delete bad[key];
        if (msg && r.collapsible) r.collapsible.open();
        showStatus();
      };
      rows[key] = r; return r;
    }
    function label(key) { return t('cfg.' + key); }
    function hint(key) { var k = 'cfg.' + key + '.hint'; var v = t(k); return v === k ? '' : v; }

        // --- field factories ---
    function text(key, o) {
      o = o || {}; var parse = o.nullable ? nullable : function (v) { return v.trim(); };
      var ph = t('cfg.' + key + '.ph'), ctl = F.input({ type: o.type, value: cfg[key], label: label(key), placeholder: ph === 'cfg.' + key + '.ph' ? o.placeholder : ph, list: o.list });
      ctl.addEventListener('change', function () { commit(key, parse(ctl.value)); }); live(key, ctl, parse);
      return reg(key, label(key), hint(key), ctl);
    }
    function number(key, min, max) {
      var ctl = F.input({ type: 'number', value: cfg[key], label: label(key), min: min, max: max, step: 1, inputmode: 'numeric' });
      var parse = function (v) { return v.trim() === '' ? NaN : Number(v); };
      ctl.addEventListener('change', function () { commit(key, parse(ctl.value)); }); live(key, ctl, parse);
      return reg(key, label(key), hint(key), ctl);
    }
    function secret(key) { return deck ? secretDeck(key) : secretDesktop(key); }
    function secretDesktop(key) {
      var set = cfg[key] === '***', wrap = h('div', { class: 'input-group setting-field' });
      var ctl = F.input({ type: 'password', value: '', label: label(key), placeholder: set ? t('cfg.secret.set') : t('cfg.secret.unset'), cls: '' });
      ctl.setAttribute('autocomplete', 'new-password');
      var clear = UI.button(t('cfg.secret.clear'), { small: true, kind: 'danger', onclick: function () { commit(key, null).then(function (ok) { if (ok) refresh(); }); } });
      clear.hidden = !set;
      function refresh() { var s = cfg[key] === '***'; ctl.value = ''; ctl.placeholder = s ? t('cfg.secret.set') : t('cfg.secret.unset'); clear.hidden = !s; chip.textContent = s ? t('cfg.secret.chip.set') : t('cfg.secret.chip.unset'); }
      var chip = h('span', { class: 'chip', text: set ? t('cfg.secret.chip.set') : t('cfg.secret.chip.unset') });
      ctl.addEventListener('change', function () { var v = ctl.value; if (v === '') return; commit(key, v).then(function (ok) { if (ok) refresh(); else ctl.value = ''; }); });
      wrap.append(ctl, clear);
      return reg(key, label(key), hint(key), wrap, { labelFor: ctl });
    }
        // Deck: state in words ("Klucz zapisany" (Key saved) / "Brak klucza" (No key)) + "Zmien" (Change) / "Usun klucz" (Delete key); the paste field is a hidden input whose echo is shown by
        // the shared on-screen keyboard (A on "Zmien"). Semantics as on the desktop: the value goes through commit (validation, "***" after saving), the core
        // keeps the key on "***", and an address change on "***" is rejected on the core side. Deleting the key needs a second A (confirmation).
    function secretDeck(key) {
      var group = h('div', { class: 'secret-group' }), armed = 0;
      var state = h('span', { class: 'chip secret-state', 'aria-live': 'polite' });
      var ctl = F.input({ type: 'password', value: '', label: label(key), cls: '' });
      ctl.setAttribute('autocomplete', 'new-password'); ctl.hidden = true;
      var change = UI.button('', { small: true, onclick: function () { Keyboard.open(ctl, { onClose: function () { change.focus({ preventScroll: true }); } }); } });
      var remove = UI.button('', { small: true, kind: 'danger', onclick: function () {
        if (!armed) { armed = setTimeout(disarm, 4000); remove.classList.add('is-armed'); drawRemove(); return; }
        disarm(); commit(key, null).then(function (ok) { if (ok) refresh(); });
      } });
      function disarm() { if (armed) clearTimeout(armed); armed = 0; remove.classList.remove('is-armed'); drawRemove(); }
      function drawRemove() {
        var txt = armed ? t('cfg.secret.confirm') : t('cfg.secret.clear');
        remove.querySelector('span').textContent = txt; remove.setAttribute('aria-label', txt + ': ' + label(key));
      }
      function refresh() {
        var set = cfg[key] === '***'; ctl.value = '';
        state.textContent = set ? t('cfg.secret.state.set') : t('cfg.secret.state.unset'); state.classList.toggle('is-set', set);
        var txt = set ? t('cfg.secret.change') : t('cfg.secret.add');
        change.querySelector('span').textContent = txt; change.setAttribute('aria-label', txt + ': ' + label(key));
        if (!set && document.activeElement === remove) change.focus({ preventScroll: true });
        remove.hidden = !set; disarm();
      }
      remove.addEventListener('blur', disarm);
      ctl.addEventListener('change', function () {
        var v = ctl.value; if (v === '') return;
        commit(key, v).then(function (ok) { ctl.value = ''; if (ok) refresh(); });
      });
      group.append(state, change, remove, ctl); refresh();
      return reg(key, label(key), hint(key), group, { labelFor: null });
    }
    function sw(key) {
      var ctl = UI.switchEl(cfg[key], label(key), function (v) { commit(key, v).then(function (ok) { if (!ok) { ctl.setAttribute('aria-checked', String(!v)); } }); });
      return reg(key, label(key), hint(key), ctl);
    }
    function sel(key, options, onchange) {
      var ctl = F.select(options.map(function (o) { return [o, t('cfg.' + key + '.' + o)]; }), cfg[key], label(key));
      ctl.addEventListener('change', function () { commit(key, ctl.value).then(function () { if (onchange) onchange(ctl.value); }); });
      return reg(key, label(key), hint(key), ctl);
    }
    function seg(key, options) {
      var ctl = UI.segmented(options.map(function (o) { return { value: o, label: t('cfg.' + key + '.' + o) }; }), cfg[key], label(key), function (v) { commit(key, v); });
      return reg(key, label(key), hint(key), ctl, { labelFor: null });
    }
    function lines(key) {
      var ctl = F.textarea({ value: (cfg[key] || []).join('\n'), label: label(key), rows: 4 });
      ctl.addEventListener('change', function () { commit(key, ctl.value.split(/[\n,]+/).map(function (x) { return x.trim(); }).filter(Boolean)); });
      return reg(key, label(key), hint(key), ctl, { stack: true });
    }
    function prompt() {
      var key = 'llm_system_prompt', ctl = F.textarea({ value: cfg[key] || '', label: label(key), rows: 5, placeholder: t('cfg.llm_system_prompt.ph') });
      var count = h('span', { class: 'muted char-count', 'aria-hidden': 'true' });
      function upd() { var n = Array.from(ctl.value).length; count.textContent = n + ' / 8000'; count.classList.toggle('is-over', n > 8000); }
      var reset = UI.button(t('cfg.llm_system_prompt.reset'), { small: true, onclick: function () { ctl.value = ''; upd(); commit(key, null); } });
      ctl.addEventListener('input', upd); live(key, ctl, nullable); ctl.addEventListener('change', function () { commit(key, nullable(ctl.value)); }); upd();
      return reg(key, label(key), hint(key), h('div', { class: 'stack-control' }, ctl, h('div', { class: 'stack-foot' }, reset, count)), { stack: true, labelFor: ctl });
    }
    function hotkey() {
      var key = 'hotkey', ctl = F.input({ value: cfg[key], label: label(key), cls: '' }), capturing = false, btn = null;
      function onKey(e) {
        e.preventDefault(); e.stopPropagation();
        if (e.key === 'Escape' && !e.ctrlKey && !e.altKey && !e.shiftKey && !e.metaKey) return stop();
        var v = Validate.hotkeyFromEvent(e); if (!v) return;
        ctl.value = v; stop(); commit(key, v);
      }
      function start() { capturing = true; btn.querySelector('span').textContent = t('cfg.hotkey.capturing'); document.addEventListener('keydown', onKey, true); }
      function stop() { capturing = false; btn.querySelector('span').textContent = t('cfg.hotkey.capture'); document.removeEventListener('keydown', onKey, true); ctl.focus(); }
      ctl.addEventListener('change', function () { commit(key, ctl.value.trim()); }); live(key, ctl, function (v) { return v.trim(); });
      var group = h('div', { class: 'input-group setting-field' }, ctl);
      if (!deck) {   // "Przechwyc" (Capture) listens to the physical keyboard - on the Deck (pad, on-screen keyboard) there is none
        btn = UI.button(t('cfg.hotkey.capture'), { small: true, onclick: function () { capturing ? stop() : start(); } });
        btn.addEventListener('blur', function () { if (capturing) stop(); });
        group.append(btn);
      }
      var r = reg(key, label(key), hint(key), group, { labelFor: ctl });
      if (deck && cfg.hotkey_label) {   // Deck: the shortcut visible in human form (a pad combo or keys), computed by the core
        hkLabel = h('small', { class: 'hotkey-label', text: cfg.hotkey_label });
        var txt = r.el.querySelector('.setting-text'); txt.insertBefore(hkLabel, txt.querySelector('.field-error'));
      }
      return r;
    }
    function replacements() {
      var key = 'replacements', box = h('div', { class: 'repl-list' }), pairs = (cfg[key] || []).map(function (p) { return [p[0], p[1]]; });
      var addBtn = UI.button(t('cfg.replacements.add'), { small: true, icon: 'plus', onclick: function () { pairs.push(['', '']); draw(); var ins = box.querySelectorAll('input'); ins[ins.length - 2].focus(); } });
      function save() { commit(key, pairs.filter(function (p) { return p[0].trim(); }).map(function (p) { return [p[0].trim(), p[1]]; })); }
      function draw() {
        box.replaceChildren.apply(box, pairs.map(function (p, i) {
          var a = F.input({ value: p[0], label: t('cfg.replacements.from') + ' ' + (i + 1), placeholder: t('cfg.replacements.from'), cls: '' });
          var b = F.input({ value: p[1], label: t('cfg.replacements.to') + ' ' + (i + 1), placeholder: t('cfg.replacements.to'), cls: '' });
          a.addEventListener('input', function () { p[0] = a.value; }); b.addEventListener('input', function () { p[1] = b.value; });
          a.addEventListener('change', save); b.addEventListener('change', save);
          return h('div', { class: 'repl-row' }, a, h('span', { class: 'muted', 'aria-hidden': 'true', text: '→' }), b,
            UI.iconButton('trash', t('cfg.replacements.remove') + ' ' + (i + 1), function () { pairs.splice(i, 1); draw(); save(); }, 'danger'));
        }));
        if (!pairs.length) box.append(h('p', { class: 'muted empty-inline', text: t('cfg.replacements.empty') }));
      }
      draw();
      return reg(key, label(key), hint(key), h('div', { class: 'stack-control' }, box, h('div', { class: 'stack-foot' }, addBtn)), { stack: true, labelFor: null });
    }
        // Read-only field: protected (a program to run) or unknown to this version of the window.
        // No change handling — the value changes only manually in the config file.
    function readonly(key) {
      var v = cfg[key], known = t('cfg.' + key) !== 'cfg.' + key, title = known ? label(key) : key;
      if (v !== null && typeof v === 'object') v = JSON.stringify(v);
      var ctl = F.input({ value: v == null ? '' : String(v), label: title, readonly: true });
      ctl.setAttribute('aria-readonly', 'true');
      return reg(key, title, PROTECTED.indexOf(key) >= 0 ? t('cfg.protected.hint') : t('cfg.extra.hint'), ctl);
    }
        // Fields outside the main sections: known ones get their own control, protected and unknown ones are read-only.
    function extra(key) {
      if (PROTECTED.indexOf(key) >= 0 || !(key in EXTRA)) return readonly(key);
      return EXTRA[key]();
    }
    var EXTRA = {
      engine: function () { return sel('engine', ['speaches', 'local']); },
      local_model: function () { return text('local_model'); },
      local_threads: function () { return number('local_threads', 1, 256); },
      local_port: function () { return number('local_port', 1024, 65535); },
      local_idle_secs: function () { return number('local_idle_secs', 1, 86400); },
      silence_peak: function () { return number('silence_peak', 0, 32767); },
      pad_buttons_file: function () { return text('pad_buttons_file', { nullable: true }); }
    };

        // --- Deck: microphone (decision 7a) ---
        // From Bridge.caps.audio (MOCK; in Tauri only once the core gets list_audio_devices/mic_test): the "Mikrofon" (Microphone) row = a button with the name of the current
        // device and "›"; A opens a popup in the middle (like the picker list from padnav.js): devices, a level meter, "Testuj" (Test). Without caps: a plain
        // text field audio_device (isSafeAudioDevice validation in commit), empty = the default microphone.
    function micRow() {
      var key = 'audio_device';
      if (!Bridge.caps.audio) {
        var r = text(key, { nullable: true }); r.control.placeholder = t('settings.mic.default'); return r;
      }
      var devices = [], nameEl = h('span', { class: 'mic-name' });
      var btn = h('button', { type: 'button', class: 'btn mic-btn', 'aria-haspopup': 'dialog' }, nameEl, h('span', { class: 'mic-chev', 'aria-hidden': 'true', text: '›' }));
      function nameOf(id) { if (!id) return t('settings.mic.default'); var d = devices.filter(function (x) { return x.id === id; })[0]; return d ? d.name : id; }
      function sync() { nameEl.textContent = nameOf(cfg[key]); btn.setAttribute('aria-label', label(key) + ': ' + nameOf(cfg[key])); }
      function fetchDevices() { return Bridge.listAudioDevices().then(function (l) { devices = l || []; sync(); }, function () { devices = []; sync(); }); }
      btn.addEventListener('click', function () { fetchDevices().then(function () { micDialog(btn, devices, nameOf, sync); }); });
      fetchDevices();
      return reg(key, label(key), t('settings.mic.hint'), btn, { labelFor: null });
    }
    function micDialog(opener, devices, nameOf, sync) {
      var key = 'audio_device', testing = false, off = null, closed = false;
      var list = h('div', { class: 'mic-list', role: 'listbox', 'aria-label': label(key) });
      var fill = h('div', { class: 'mic-meter-fill' });
      var meter = h('div', { class: 'mic-meter', role: 'meter', 'aria-label': t('settings.mic.level'), 'aria-valuemin': '0', 'aria-valuemax': '100', 'aria-valuenow': '0' }, fill);
      var result = h('p', { class: 'mic-result', role: 'status', 'aria-live': 'polite' });
      var testBtn = UI.button(t('settings.mic.test'), { kind: 'primary', onclick: test });
      var doneBtn = UI.button(t('settings.mic.done'), { onclick: function () { closeIt(); } });
      var box = h('div', { class: 'pad-picker mic-picker', role: 'dialog', 'aria-modal': 'true', 'aria-label': t('settings.mic.title') },
        h('h2', { class: 'mic-title', text: t('settings.mic.title') }), list, meter, result, h('div', { class: 'mic-actions' }, testBtn, doneBtn));
      var wrap = h('div', { class: 'pad-picker-wrap' }, box);
      var entries = [{ id: null, name: t('settings.mic.default') }].concat(devices);
      if (cfg[key] && !devices.some(function (d) { return d.id === cfg[key]; })) entries.push({ id: cfg[key], name: cfg[key] });   // a device from the config outside the list
      function mark() {
        list.querySelectorAll('.pad-option').forEach(function (b) { b.setAttribute('aria-selected', String((b.dataset.value || null) === (cfg[key] || null))); });
      }
      entries.forEach(function (d) {
        list.append(h('button', { type: 'button', class: 'pad-option', role: 'option', 'data-value': d.id || '', text: d.name, onclick: function () {
          commit(key, d.id).then(function (ok) { mark(); sync(); result.textContent = ok ? t('settings.mic.chosen', { name: nameOf(d.id) }) : t('settings.mic.notSaved'); });
        } }));
      });
      mark();
      function setLevel(rms) {
        var pct = Math.max(0, Math.min(100, Math.round(Math.sqrt(Math.max(0, rms || 0)) * 100)));
        fill.style.width = pct + '%'; meter.setAttribute('aria-valuenow', String(pct));
      }
      function done(msg) {
        testing = false; if (off) { off(); off = null; }
        if (closed) return;
        setLevel(0); result.textContent = msg; testBtn.querySelector('span').textContent = t('settings.mic.test');
      }
      function test() {
        if (testing) return;
        testing = true; testBtn.querySelector('span').textContent = t('settings.mic.testing'); result.textContent = t('settings.mic.speak'); setLevel(0);
        off = Bridge.on('level', function (p) { if (!closed) setLevel(p && p.rms); });
        Bridge.micTest(cfg[key] || null).then(function (res) {
          done(res && res.ok ? t('settings.mic.heard') : t('settings.mic.silent'));
        }, function (e) {
          var d = e && (e.detail || e.message); if (Array.isArray(d)) d = d.map(function (x) { return x.message; }).join('; ');
          done(String(d || t('settings.mic.failed')));
        });
      }
      function cleanup() { closed = true; if (off) { off(); off = null; } }
      function closeIt() { if (window.PadNav && PadNav.on) PadNav.closePicker(true); else { cleanup(); wrap.remove(); opener.focus(); } }
      if (window.PadNav && PadNav.on) PadNav.openDialog(wrap, box, opener, cleanup);
      else { document.body.appendChild(wrap); (box.querySelector('[aria-selected="true"]') || box.querySelector('button')).focus(); }
    }

        // --- appearance (local, not Config) ---
    var theme = (function () { try { return localStorage.getItem('diktilo.theme') || 'auto'; } catch (e) { return 'auto'; } })();
    var themeCtl = UI.segmented([
      { value: 'auto', label: t('settings.theme.auto'), icon: 'auto' }, { value: 'light', label: t('settings.theme.light'), icon: 'sun' }, { value: 'dark', label: t('settings.theme.dark'), icon: 'moon' }
    ], theme, t('settings.theme'), function (v) { window.App.setTheme(v); });
    var langSel = F.select(Object.keys(I18n.available).map(function (k) { return [k, I18n.available[k]]; }), I18n.lang, t('settings.language'));
    var appearance = F.card(t('settings.appearance'), [F.row(t('settings.theme'), '', themeCtl), F.row(t('settings.language'), '', langSel)]);
    if (!deck) body.append(appearance);

        // Deck: a collapsible group of fields ("Zaawansowane nagrywanie ▾" (Advanced recording)): a button in the row + a body with rows; a field error in a collapsed group expands it
    function collapsible(title, rs) {
      var bodyEl = h('div', { class: 'adv-body', id: 'adv-' + rs[0].el.dataset.field, hidden: true }, rs.map(function (r) { return r.el; }));
      var chev = h('span', { class: 'adv-chev', 'aria-hidden': 'true', text: '▾' });
      var btn = h('button', { type: 'button', class: 'btn adv-toggle', 'aria-expanded': 'false', 'aria-controls': bodyEl.id }, h('span', { text: title }), chev);
      var api = { els: [h('div', { class: 'setting-row adv-head' }, btn), bodyEl], open: function () { set(true); } };
      function set(on) { bodyEl.hidden = !on; btn.setAttribute('aria-expanded', String(on)); chev.textContent = on ? '▴' : '▾'; }
      btn.addEventListener('click', function () { set(bodyEl.hidden); });
      rs.forEach(function (r) { r.collapsible = api; });
      return api;
    }
    function sub(title) { return h('h3', { class: 'sub-title', text: title }); }

    function deckSections(pasteRows) {
      var hk = hotkey(), mode = seg('hotkey_mode', ['push_to_talk', 'toggle']), backend = sel('hotkey_backend', ['auto', 'portal', 'evdev', 'pad']), mic = micRow();
      var adv = collapsible(t('settings.advRec'), [number('hotkey_max_recording_secs', 1, 3600), number('hotkey_debounce_ms', 0, 1000)]);
      var llm = [sub(t('settings.llm')), text('llm_endpoint', { type: 'url' }), text('llm_model'), secret('llm_api_key'), sw('prewarm_enabled'), prompt()];
      var tx = [sub(t('settings.text')), sw('text_formatting'), lines('filler_words'), replacements()];
            // description of the "Własne tryby" (Custom modes) feature (the card disappeared from the Tryby (Modes) screen, TASK-66.4): short, visible text; the toggle stays on the Tryby screen
      var modes = [sub(t('settings.modes')), h('div', { class: 'setting-row info-row' }, h('div', { class: 'setting-text' },
        h('p', { text: t('feat.modes.summary') }), h('p', { class: 'muted', text: t('feat.modes.info') }), h('p', { class: 'muted', text: t('settings.modes.where') })))];
      var rest = Object.keys(cfg).filter(function (k) { return KNOWN.indexOf(k) < 0 && NOT_CONFIG.indexOf(k) < 0 && DECK_HIDDEN.indexOf(k) < 0; });
      var order = Object.keys(EXTRA).concat(PROTECTED);   // known first (fixed order), then unknown
      rest.sort(function (a, b) { var ia = order.indexOf(a), ib = order.indexOf(b); return (ia < 0 ? 1e3 : ia) - (ib < 0 ? 1e3 : ib); });
      var extras = rest.map(extra).filter(Boolean);
      return [
        appearance,
        F.card(t('settings.g.server'), [text('speaches_url', { type: 'url' }), text('model'), secret('speaches_api_key'), text('language', { nullable: true, list: 'lang-list' })], F.languageList()),
        F.card(t('settings.hotkey'), [hk, mode, backend, mic].concat(adv.els)),
        F.card(t('settings.paste'), pasteRows()),
        F.card(t('settings.g.advanced'), llm.concat(tx, modes, extras.length ? [sub(t('settings.extra'))].concat(extras) : []))
      ];
    }

    Bridge.getConfig().then(function (c) {
      cfg = c;
      var pasteShortcut;
      function pasteRows() {
        return [sel('paste_mode', ['type', 'ctrl_v', 'clipboard_only', 'xdotool_gamescope'], function (v) { syncShortcut(v); }),
          pasteShortcut = sel('paste_shortcut', ['ctrl_v', 'ctrl_shift_v'])].concat('feedback' in cfg ? [sel('feedback', ['notify', 'beep', 'both'])] : []);
      }
      var sections;
      if (deck) sections = deckSections(pasteRows);
      else {
        sections = [
          F.card(t('settings.server'), [text('speaches_url', { type: 'url' }), text('model'), secret('speaches_api_key'), text('language', { nullable: true, list: 'lang-list' })], F.languageList()),
          F.card(t('settings.hotkey'), [hotkey(), seg('hotkey_mode', ['push_to_talk', 'toggle']), sel('hotkey_backend', ['auto', 'portal', 'evdev', 'pad']),
            number('hotkey_max_recording_secs', 1, 3600), number('hotkey_debounce_ms', 0, 1000), text('audio_device', { nullable: true })]),
          F.card(t('settings.llm'), [text('llm_endpoint', { type: 'url' }), text('llm_model'), secret('llm_api_key'), sw('prewarm_enabled'), prompt()]),
          F.card(t('settings.text'), [sw('text_formatting'), lines('filler_words'), replacements()]),
          F.card(t('settings.paste'), pasteRows())
        ];
      }
      function syncShortcut(mode) { var on = mode === 'ctrl_v'; pasteShortcut.control.disabled = !on; pasteShortcut.el.classList.toggle('is-off', !on); }
      syncShortcut(cfg.paste_mode);
      if (!deck) {
        var rest = Object.keys(cfg).filter(function (k) { return KNOWN.indexOf(k) < 0 && NOT_CONFIG.indexOf(k) < 0; });
        var order = Object.keys(EXTRA).concat(PROTECTED);   // known first (fixed order), then unknown
        rest.sort(function (a, b) { var ia = order.indexOf(a), ib = order.indexOf(b); return (ia < 0 ? 1e3 : ia) - (ib < 0 ? 1e3 : ib); });
        var extras = rest.map(extra).filter(Boolean);
        if (extras.length) sections.push(F.card(t('settings.extra'), extras));
      }
      body.append.apply(body, sections);
      body.append(h('p', { class: 'muted', text: t('settings.footer') }));
            // Deck (TASK-65.5/66.5): groups as vertical tabs with full names, each split into pages (no scrolling)
      if (deck) {
        var tabs = Deck.tabs(Array.prototype.filter.call(body.children, function (el) { return el.classList.contains('form-section'); }), { label: t('settings.title'), key: 'settings' });
        body.replaceChildren(tabs.el); root._tabs = tabs;
      }
      document.getElementById('version').textContent = 'Diktilo ' + (c.version || '?');
    });
    return root;
  }
  window.Views = window.Views || {};
  window.Views.settings = Settings;
})();
