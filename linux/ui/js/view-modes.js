// Modes screen (TASK-53): output profiles (OutputProfile) and save targets (SaveTarget) per modes.rs. CRUD, default mode, ordering (when the backend supports it).
(function () {
  var h = UI.h, t = I18n.t, F = Forms;
  var OUTPUTS = ['paste', 'clipboard', 'file', 'command', 'url'];
  var NEED = { paste: null, clipboard: null, file: 'file', command: 'command', url: 'url' };
  var ICONS = ['📋', '✂️', '🗒️', '✉️', '🌍', '⌨️', '📓', '🔗', '💬', '🎙️'];
  var SAMPLE = 'Spotkanie przeniesione na czwartek';

  function clone(x) { return JSON.parse(JSON.stringify(x)); }

  function Modes() {
    var root = h('section', { class: 'screen', 'aria-labelledby': 'modes-h' });
    var file = { default_mode: null, modes: [], targets: [] };
    var deck = !!(window.Deck && Deck.on);   // Deck (TASK-66.4): tiles + tabs on the list, two columns in the editor; desktop unchanged

    function show(node, focusEl) {
      if (window.Deck && Deck.on) {   // Deck (TASK-65.5): header and actions fixed, the rest on pages
        var pin = function (sel) { var x = node.querySelector(':scope > ' + sel); if (x) x.remove(); return x; };
        var top = pin('.screen-header'), bottom = pin('.form-actions');
        if (bottom) bottom.addEventListener('keydown', function (e) { if (e.key === 'Escape' && !e.defaultPrevented) { e.preventDefault(); var b = top && top.querySelector('.btn-ghost'); if (b) b.click(); } });
        root.replaceChildren(Deck.paged(node, { pinTop: top, pinBottom: bottom }).el);
      } else root.replaceChildren(node);
      var m = document.getElementById('main'); if (m) m.scrollTop = 0;
      var f = focusEl || node.querySelector('[data-autofocus]'); if (f) f.focus();
    }
    function targetName(id) { var x = file.targets.filter(function (z) { return z.id === id; })[0]; return x ? x.name : id; }
    // migration of flags (Features) after the first fetch of the modes file, before rendering the list
    // Vocabulary (TASK-59.9): replacements, terms and filler words from the config (Bridge.getConfig). A shared, mutable object - js/dict.js updates it after saving.
    // When the config failed to load, `error` blocks editing (saving from an empty list would wipe the saved data).
    var dictData = { replacements: [], vocabulary: [], filler_words: [], error: null };
    var tabsRef = null;
    function loadDict(c) {
      dictData.replacements = (c.replacements || []).map(function (p) { return [p[0], p[1]]; });
      dictData.vocabulary = (c.vocabulary || []).slice(); dictData.filler_words = (c.filler_words || []).slice(); dictData.error = null;
      Features.runConfigMigrationOnce(c);
    }
    function reload() {
      var cfg = Bridge.getConfig().then(function (c) { return { c: c }; }, function (e) { return { err: (e && (e.detail || e.message)) || String(e) }; });
      return Promise.all([Bridge.listModes(), cfg]).then(function (r) {
        file = r[0]; Features.runMigrationOnce(file);
        if (r[1].c) loadDict(r[1].c); else dictData.error = String(r[1].err);
      });
    }

    // ---------- list ----------
    // save targets: list + gate (the saveTargets switch); shared by desktop (under the cards) and the Deck tab
    function targetsGateEl() {
      var tlist = h('ul', { class: 'list', 'aria-label': t('modes.targets.title') });
      if (!file.targets.length) tlist.appendChild(h('li', {}, h('p', { class: 'muted empty', text: t('modes.targets.empty') })));
      file.targets.forEach(function (x) {
        var summary = x.type === 'file' ? x.directory + '/' + x.filename_template + '.' + (x.format === 'plain_text' ? 'txt' : 'md') : x.type === 'command' ? x.command : x.template;
        tlist.appendChild(h('li', {}, h('button', { type: 'button', class: 'row', id: 'edit-t-' + x.id, 'aria-label': t('modes.targets.edit', { name: x.name }), onclick: function () { editTarget(x, showList); } },
          h('span', { class: 'mode-icon sm', 'aria-hidden': 'true', text: x.icon || '📄' }),
          h('div', { class: 'row-main' }, h('div', { class: 'row-title', text: x.name }), h('div', { class: 'row-meta ellipsis', text: summary })),
          h('span', { class: 'chip', text: t('modes.target.type.' + x.type) }), UI.icon('edit'))));
      });
      return UI.featureGate({ id: 'gate-targets', mode: 'toggle', title: t('modes.targets.title'), summary: t('modes.targets.lead'), info: t('feat.saveTargets.info'),
        checked: Features.isEnabled('saveTargets'), onchange: function (v) { Features.setEnabled('saveTargets', v); },
        content: function () {
          return h('div', { class: 'screen-body' },
            h('div', { class: 'section-head' }, UI.button(t('modes.targets.new'), { small: true, icon: 'plus', onclick: function () { editTarget(null, showList); } })), tlist);
        } });
    }
    // Vocabulary and replacements: gate (the dictionary switch) + the Dict component; shared by desktop (under the save targets) and the Deck tab
    function openModesFromDict() {
      if (deck && tabsRef) { tabsRef.select(0); tabsRef.tabs[0].focus(); return; }
      var f = root.querySelector('.modes-grid button') || root.querySelector('#gate-modes'); if (f) { f.scrollIntoView({ block: 'center' }); f.focus(); }
    }
    function dictGateEl() {
      var n = dictData.replacements.length, v = dictData.vocabulary.length;
      return UI.featureGate({ id: 'gate-dict', mode: 'toggle', title: t('dict.title'), summary: t('feat.dictionary.summary'), info: deck ? null : t('feat.dictionary.info'),
        note: n + v ? t('dict.off.active', { r: n, v: v }) : null, checked: Features.isEnabled('dictionary'), onchange: function (on) { Features.setEnabled('dictionary', on); },
        content: function () {
          return Dict.create({ data: dictData, onOpenModes: openModesFromDict, hasLlm: function () { return file.modes.some(function (m) { return !!m.enhance; }); } }).el;
        } });
    }
    function showList(focusId, noFocus) {
      if (deck) return showListDeck(focusId, noFocus);
      var modesOn = Features.isEnabled('modes');
      var heading = h('h1', { class: 'screen-title', id: 'modes-h', tabindex: '-1', text: t('modes.title') });
      // the modes list content is built lazily by UI.featureGate (when Modes are disabled, nothing is built; data in the file untouched - PC-005)
      function modesContent() {
        var grid = h('div', { class: 'modes-grid' });
        file.modes.forEach(function (m, i) {
          var isDef = file.default_mode === m.id;
          var meta = [t('modes.output.' + m.output)];
          if (m.save_target) meta.push(targetName(m.save_target));
          meta.push(t('modes.language') + ': ' + (m.language || t('modes.language.inherit')));
          var enh = UI.switchEl(m.enhance, t('modes.enhance') + ': ' + m.name, function (v) {
            var p = clone(m); p.enhance = v;
            Bridge.updateMode(p).then(function (r) { if (r.ok) { file = r.file; m.enhance = v; } else { enh.setAttribute('aria-checked', String(!v)); UI.toast(r.message); } });
          });
          var acts = [h('div', { class: 'switch-inline' }, h('span', { class: 'label', text: t('modes.enhance') }), enh),
            UI.button(t('modes.edit'), { small: true, icon: 'edit', onclick: function () { editMode(m, showList); }, id: 'edit-' + m.id })];
          if (!isDef) acts.push(UI.button(t('modes.setDefault'), { small: true, onclick: function () { Bridge.setDefaultMode(m.id).then(function (r) { if (r.ok) { file = r.file; showList(m.id); UI.toast(t('modes.defaultSet', { name: m.name })); } else UI.toast(r.message); }); } }));
          if (Bridge.caps.reorder) {
            var move = function (d) { var ids = file.modes.map(function (x) { return x.id; }); var j = i + d; var tmp = ids[i]; ids[i] = ids[j]; ids[j] = tmp;
              Bridge.reorderModes(ids).then(function (r) { if (r.ok) { file = r.file; showList('edit-' + m.id); } else UI.toast(r.message); }); };
            acts.push(h('div', { class: 'reorder' },
              i > 0 ? UI.iconButton('up', t('modes.up', { name: m.name }), function () { move(-1); }) : null,
              i < file.modes.length - 1 ? UI.iconButton('down', t('modes.down', { name: m.name }), function () { move(1); }) : null));
          }
          grid.appendChild(h('article', { class: 'card mode-card' + (isDef ? ' is-default' : ''), 'aria-label': m.name },
            h('div', { class: 'mode-head' }, h('span', { class: 'mode-icon', 'aria-hidden': 'true', text: m.icon || '🎙️' }), h('h2', { class: 'mode-name', text: m.name }),
              isDef ? h('span', { class: 'badge', text: t('modes.default') }) : null),
            h('div', { class: 'row-meta wrap', text: meta.join(' · ') }),
            m.enhance && m.llm_prompt ? h('p', { class: 'muted clamp', text: m.llm_prompt }) : null,
            h('div', { class: 'mode-actions' }, acts)));
        });
        return h('div', { class: 'screen-body' }, h('p', { class: 'muted lead', text: t('modes.lead') }), grid, targetsGateEl(), dictGateEl());
      }
      var wrap = h('div', { class: 'screen-body' },
        h('div', { class: 'screen-header' }, heading, modesOn ? UI.button(t('modes.new'), { kind: 'primary', icon: 'plus', onclick: function () { editMode(null, showList) } }) : null),
        UI.featureGate({ id: 'gate-modes', mode: 'toggle', title: t('feat.modes.title'), summary: t('feat.modes.summary'), info: t('feat.modes.info'),
          checked: modesOn, onchange: function (v) { Features.setEnabled('modes', v); showList('gate-modes'); }, content: modesContent }));
      show(wrap, noFocus ? { focus: function () {} } : heading);
      if (focusId && !noFocus) { var f = wrap.querySelector('#' + CSS.escape(focusId)); if (f) f.focus(); }
    }

    // ---------- list on the Deck (TASK-66.4) ----------
    // Header (one row = the first focus row): tabs Modes | Save targets | Vocabulary (TASK-59.9, js/dict.js), the "Wlasne tryby" ("Own modes") switch, "Nowy tryb" ("New mode").
    // A tile = information only (icon, name, output, LLM, language, default marker); A on a tile opens the editor.
    // The LLM switch, "Set as default" and ordering are only in the mode editor. There is no feature description on this screen (it stays in i18n feat.modes.*).
    function modeTile(m) {
      var isDef = file.default_mode === m.id;
      var out = t('modes.output.' + m.output) + (m.save_target ? ' → ' + targetName(m.save_target) : '');
      return h('button', { type: 'button', class: 'card mode-card mode-tile' + (isDef ? ' is-default' : ''), id: 'edit-' + m.id, onclick: function () { editMode(m, showList); } },
        h('span', { class: 'mode-head' }, h('span', { class: 'mode-icon', 'aria-hidden': 'true', text: m.icon || '🎙️' }), h('span', { class: 'mode-name', text: m.name }),
          isDef ? h('span', { class: 'badge', text: t('modes.default') }) : null),
        h('span', { class: 'tile-out', text: out }),
        h('span', { class: 'tile-meta' }, h('span', { class: 'chip' + (m.enhance ? ' is-on' : ''), text: t(m.enhance ? 'modes.tile.llm.on' : 'modes.tile.llm.off') }),
          h('span', { class: 'tile-lang', text: t('modes.language') + ': ' + (m.language || t('modes.language.inherit')) })));
    }
    function showListDeck(focusId, noFocus) {
      var modesOn = Features.isEnabled('modes');
      var heading = h('h1', { class: 'screen-title' + (modesOn ? ' visually-hidden' : ''), id: 'modes-h', tabindex: '-1', text: t('modes.title') });   // with modes enabled the tabs serve as the title
      var sum = h('p', { class: 'visually-hidden', id: 'gate-modes-d', text: t('feat.modes.summary') });
      var sw = UI.switchEl(modesOn, t('modes.toggle'), function (v) { Features.setEnabled('modes', v); showList('gate-modes'); });
      sw.id = 'gate-modes'; sw.setAttribute('aria-describedby', 'gate-modes-d');
      var actions = h('div', { class: 'modes-head-actions' }, h('div', { class: 'switch-inline' }, h('span', { class: 'label', text: t('modes.toggle') }), sw), sum,
        modesOn ? UI.button(t('modes.new'), { kind: 'primary', icon: 'plus', onclick: function () { editMode(null, showList); } }) : null);
      var head = h('div', { class: 'screen-header modes-head' }, heading), tabs = null, body;
      if (modesOn) {
        var grid = h('div', { class: 'screen-body' }, h('div', { class: 'modes-grid' }, file.modes.map(modeTile)));
        tabs = Deck.tabs([grid, h('div', { class: 'screen-body' }, targetsGateEl()), h('div', { class: 'screen-body' }, dictGateEl())],
          { horizontal: true, external: true, key: 'modes', label: t('modes.tabs'), titles: [t('modes.tab.modes'), t('modes.tab.targets'), t('modes.tab.dict')] });
        tabsRef = tabs; head.appendChild(tabs.list); body = tabs.el;
      } else body = h('p', { class: 'muted empty', text: t('feat.off') });
      head.appendChild(actions);
      root.replaceChildren(head, body);
      var m = document.getElementById('main'); if (m) m.scrollTop = 0;
      if (noFocus) return;
      var f = (focusId && root.querySelector('#' + CSS.escape(focusId))) || (tabs && tabs.list.querySelector('[aria-selected="true"]')) || sw;
      f.focus();
    }

    // ---------- shared editor shell ----------
    function shell(title, rows, actions, back, cls) {
      var formErr = h('p', { class: 'form-error', role: 'alert', hidden: true });
      var node = h('div', { class: 'screen-body' + (cls ? ' ' + cls : '') },
        h('div', { class: 'screen-header' }, h('div', { class: 'header-left' }, UI.button(t('modes.back'), { kind: 'ghost', icon: 'back', onclick: back }), h('h1', { class: 'screen-title', id: 'modes-h', tabindex: '-1', text: title }))),
        formErr, h('div', { class: cls ? 'editor-body' : 'list form-list' }, rows.map(function (r) { return r.el || r; })), h('div', { class: 'form-actions' }, actions));
      node.addEventListener('keydown', function (e) { if (e.key === 'Escape' && !e.defaultPrevented && e.target.tagName !== 'SELECT') { e.preventDefault(); back(); } });
      return { node: node, formError: function (m) { formErr.hidden = !m; formErr.textContent = m || ''; } };
    }
    // assigns errors (local or from the backend) to rows by field name; the rest -> a message above the form
    function applyErrors(rows, errs, sh) {
      Object.keys(rows).forEach(function (k) { rows[k].setError(null); });
      var rest = [];
      errs.forEach(function (e) { var r = rows[Validate.fieldKey(e.field)]; if (r) { if (!r._shown) { r.setError(e.message); r._shown = true; } } else rest.push(e.message); });
      Object.keys(rows).forEach(function (k) { rows[k]._shown = false; });
      sh.formError(rest.join('; '));
      var first = root.querySelector('[aria-invalid="true"]'); if (first) first.focus();
    }
    function confirmDelete(label, doDelete) {
      var armed = false, btn = UI.button(label, { kind: 'danger', icon: 'trash' }), timer;
      btn.addEventListener('click', function () {
        if (!armed) { armed = true; btn.querySelector('span').textContent = t('modes.confirmDelete'); timer = setTimeout(function () { armed = false; btn.querySelector('span').textContent = label; }, 4000); return; }
        clearTimeout(timer); doDelete();
      });
      return btn;
    }

    // ---------- mode editor ----------
    // Deck (TASK-66.4): two columns without scrolling. Left: name, output, save target, language. Right: icon (only 10 ready-made ones), LLM switch,
    // prompt, "Set as default" and ordering (these two actions work immediately, they do not wait for Save); the identifier in small print.
    function editMode(orig, back, draftIn) {
      var isNew = !orig, d = draftIn || (orig ? clone(orig) : { id: '', name: '', icon: '🎙️', output: 'paste', enhance: true });
      var rows = {}, idTouched = !isNew || !!d.id;
      function reg(k, title, hint, ctl, o) { rows[k] = F.row(title, hint, ctl, Object.assign({ key: k }, o)); return rows[k]; }
      var name = F.input({ value: d.name, label: t('modes.f.name'), maxlength: 160 }); name.setAttribute('data-autofocus', '');
      var id = deck ? h('input', { type: 'hidden', value: d.id || '' }) : F.input({ value: d.id, label: t('modes.f.id'), readonly: !isNew });
      var idPrint = deck ? h('span', { class: 'id-print mono', text: d.id || '—' }) : null;
      var icon = deck ? h('input', { type: 'hidden', value: d.icon || ICONS[ICONS.length - 1] }) : F.input({ value: d.icon, label: t('modes.f.icon'), cls: 'icon-input' });
      function syncPicks() { Array.prototype.forEach.call(picks.children, function (b) { b.setAttribute('aria-checked', String(b.textContent === icon.value)); }); }
      var picks = deck
        ? h('div', { class: 'icon-picks icon-grid', role: 'radiogroup', 'aria-label': t('modes.f.icon.picks') }, ICONS.map(function (e) {
            return h('button', { type: 'button', class: 'btn icon-pick', role: 'radio', 'aria-checked': String(e === icon.value), 'aria-label': t('modes.f.icon.pick', { icon: e }), onclick: function () { icon.value = e; syncPicks(); } }, e);
          }))
        : h('div', { class: 'icon-picks', role: 'group', 'aria-label': t('modes.f.icon.picks') }, ICONS.map(function (e) {
            return h('button', { type: 'button', class: 'btn btn-ghost icon-pick', 'aria-label': t('modes.f.icon.pick', { icon: e }), onclick: function () { icon.value = e; } }, e);
          }));
      var output = F.select(OUTPUTS.map(function (o) { return [o, t('modes.output.' + o)]; }), d.output, t('modes.f.output'));
      var targetSel = F.select([], '', t('modes.f.save_target'));
      var addTargetBtn = UI.button(t('modes.f.save_target.add'), { small: true, icon: 'plus', onclick: function () {
        var cur = collect(); editTarget(null, function () { editMode(orig, back, Object.assign(cur, { save_target: lastTargetId || cur.save_target })); }, NEED[cur.output] || 'file', function (tid) { lastTargetId = tid; });
      } });
      var lastTargetId = null;
      var enhance = UI.switchEl(d.enhance, t('modes.enhance'), function (v) { promptRow.el.hidden = !v; });
      var prompt = F.textarea({ value: d.llm_prompt || '', label: t('modes.f.prompt'), rows: deck ? 3 : 5, placeholder: t('modes.f.prompt.ph') });
      var lang = F.input({ value: d.language || '', label: t('modes.f.language'), list: 'lang-list', placeholder: t('modes.language.inherit') });

      reg('name', t('modes.f.name'), t('modes.f.name.hint'), name);
      if (deck) reg('id', t('modes.f.id'), '', idPrint, { labelFor: null });
      else reg('id', t('modes.f.id'), isNew ? t('modes.f.id.hint') : t('modes.f.id.fixed'), id);
      if (deck) reg('icon', t('modes.f.icon'), '', h('div', { class: 'stack-control' }, icon, picks), { stack: true, labelFor: null });
      else reg('icon', t('modes.f.icon'), t('modes.f.icon.hint'), h('div', { class: 'stack-control' }, icon, picks), { stack: true, labelFor: icon });
      reg('output', t('modes.f.output'), t('modes.f.output.hint'), output);
      var targetRow = reg('save_target', t('modes.f.save_target'), '', h('div', { class: 'input-group setting-field' }, targetSel, addTargetBtn), { labelFor: targetSel });
      var enhRow = reg('enhance', t('modes.enhance'), t('modes.f.enhance.hint'), enhance);
      var promptRow = reg('llm_prompt', t('modes.f.prompt'), t('modes.f.prompt.hint'), prompt, { stack: true });
      reg('language', t('modes.f.language'), t('modes.f.language.hint'), lang);
      promptRow.el.hidden = !d.enhance;

      function fillTargets() {
        var need = NEED[output.value]; targetRow.el.hidden = !need; if (!need) return;
        var opts = file.targets.filter(function (x) { return x.type === need; });
        targetSel.replaceChildren.apply(targetSel, [h('option', { value: '', text: opts.length ? t('modes.f.save_target.choose') : t('modes.f.save_target.none') })].concat(opts.map(function (x) { return h('option', { value: x.id, text: x.name }); })));
        var want = lastTargetId || d.save_target; if (opts.some(function (x) { return x.id === want; })) targetSel.value = want;
      }
      output.addEventListener('change', function () { lastTargetId = null; d.save_target = null; fillTargets(); });
      fillTargets();
      name.addEventListener('input', function () {
        if (!isNew || idTouched) return;
        var base = Validate.slugId(name.value), v = base, n = 2; while (v && file.modes.some(function (m) { return m.id === v; })) v = base + '-' + (n++); id.value = v;
        if (idPrint) idPrint.textContent = v || '—';
      });
      id.addEventListener('input', function () { idTouched = true; });

      function collect() {
        var p = { id: id.value.trim(), name: name.value.trim(), icon: icon.value.trim(), output: output.value, enhance: enhance.getAttribute('aria-checked') === 'true' };
        if (NEED[p.output] && targetSel.value) p.save_target = targetSel.value;
        if (p.enhance && prompt.value.trim()) p.llm_prompt = prompt.value.trim();
        if (lang.value.trim()) p.language = lang.value.trim();
        return p;
      }
      var sh;
      function save() {
        var p = collect(), errs = Validate.validateMode(p, file.targets);
        if (isNew && file.modes.some(function (m) { return m.id === p.id; })) errs.push({ field: 'modes[' + p.id + '].id', message: 'tryb o tym id już istnieje' });
        if (errs.length) return applyErrors(rows, errs, sh);
        (isNew ? Bridge.addMode(p) : Bridge.updateMode(p)).then(function (r) {
          if (!r.ok) return applyErrors(rows, r.errors.length ? r.errors : [{ field: '', message: r.message }], sh);
          file = r.file; UI.toast(t('modes.saved')); back('edit-' + p.id);
        });
      }
      var backTo = deck && !isNew ? 'edit-' + orig.id : undefined;   // Deck: return with focus on this mode's tile
      var actions = [UI.button(t('modes.save'), { kind: 'primary', icon: 'check', onclick: save }), UI.button(t('modes.cancel'), { onclick: function () { back(backTo); } })];
      if (!isNew) actions.push(confirmDelete(t('modes.delete'), function () {
        Bridge.removeMode(orig.id).then(function (r) { if (!r.ok) return applyErrors(rows, r.errors.length ? r.errors : [{ field: '', message: r.message }], sh); file = r.file; UI.toast(t('modes.deleted')); back(); });
      }));
      var list = [rows.name, rows.id, rows.icon, rows.output, rows.save_target, rows.enhance, rows.llm_prompt, rows.language];
      if (deck) {
        // live actions (existing mode only): default and ordering
        var extra = null;
        if (!isNew) {
          var defSlot = h('div', { class: 'def-slot' });
          var idx = function () { return file.modes.map(function (x) { return x.id; }).indexOf(orig.id); };
          var up = UI.iconButton('up', t('modes.up', { name: orig.name }), function () { move(-1); }), down = UI.iconButton('down', t('modes.down', { name: orig.name }), function () { move(1); });
          var order = h('div', { class: 'order-slot', role: 'group', 'aria-label': t('modes.order') }, up, down);
          var drawOrder = function () { var i = idx(); up.hidden = i <= 0; down.hidden = i < 0 || i >= file.modes.length - 1; order.hidden = !Bridge.caps.reorder || (up.hidden && down.hidden); };
          var drawDefault = function () {
            defSlot.replaceChildren(file.default_mode === orig.id ? h('span', { class: 'badge badge-lg', text: t('modes.default') })
              : UI.button(t('modes.setDefault'), { id: 'set-default', onclick: function () {
                Bridge.setDefaultMode(orig.id).then(function (r) {
                  if (!r.ok) return UI.toast(r.message);
                  file = r.file; UI.toast(t('modes.defaultSet', { name: orig.name })); drawDefault(); drawOrder();
                  var f = order.hidden ? name : (up.hidden ? down : up); f.focus();
                });
              } }));
          };
          var move = function (dir) {
            var ids = file.modes.map(function (x) { return x.id; }), i = idx(), j = i + dir; if (j < 0 || j >= ids.length) return;
            var tmp = ids[i]; ids[i] = ids[j]; ids[j] = tmp;
            Bridge.reorderModes(ids).then(function (r) {
              if (!r.ok) return UI.toast(r.message);
              file = r.file; drawOrder(); var f = dir < 0 ? up : down; if (f.hidden) f = dir < 0 ? down : up; if (!f.hidden) f.focus();
            });
          };
          drawDefault(); drawOrder();
          extra = h('div', { class: 'editor-live' }, defSlot, order);
        }
        var left = h('div', { class: 'editor-col editor-left list form-list' }, [rows.name.el, rows.output.el, rows.save_target.el, rows.language.el]);
        var right = h('div', { class: 'editor-col editor-right list form-list' }, [rows.icon.el, rows.enhance.el, rows.llm_prompt.el, extra, rows.id.el]);
        list = [h('div', { class: 'editor-cols' }, left, right)];
      }
      sh = shell(isNew ? t('modes.new') : t('modes.edit.title', { name: orig.name }), list, actions, function () { back(backTo); }, deck ? 'mode-editor' : '');
      show(sh.node, name);
      root.appendChild(F.languageList());
    }

    // ---------- save target editor ----------
    function editTarget(orig, back, forceType, onSaved) {
      var isNew = !orig, d = orig ? clone(orig) : { id: '', name: '', icon: '📄', type: forceType || 'file', directory: '~/', filename_template: '{date}-{slug}', format: 'markdown', append: false, command: '', template: 'https://' };
      var rows = {}, idTouched = !isNew;
      function reg(k, title, hint, ctl, o) { rows[k] = F.row(title, hint, ctl, Object.assign({ key: k }, o)); return rows[k]; }
      var name = F.input({ value: d.name, label: t('modes.f.name') }); name.setAttribute('data-autofocus', '');
      var id = F.input({ value: d.id, label: t('modes.f.id'), readonly: !isNew });
      var icon = F.input({ value: d.icon, label: t('modes.f.icon'), cls: 'icon-input' });
      var type = UI.segmented(['file', 'command', 'url'].map(function (k) { return { value: k, label: t('modes.target.type.' + k) }; }), d.type, t('modes.f.type'), function (v) { d.type = v; syncType(); });
      var dir = F.input({ value: d.directory, label: t('modes.f.directory'), placeholder: '~/Documents/Diktilo' });
      var tpl = F.input({ value: d.filename_template, label: t('modes.f.template'), cls: 'mono' });
      var tokens = h('div', { class: 'token-row', role: 'group', 'aria-label': t('modes.f.tokens') }, Validate.TOKENS.map(function (k) {
        return h('button', { type: 'button', class: 'chip chip-btn', 'aria-label': t('modes.f.token.insert', { token: k }), onclick: function () {
          var s = tpl.selectionStart == null ? tpl.value.length : tpl.selectionStart, e = tpl.selectionEnd == null ? s : tpl.selectionEnd;
          tpl.value = tpl.value.slice(0, s) + k + tpl.value.slice(e); tpl.focus(); tpl.setSelectionRange(s + k.length, s + k.length); preview(); } }, k);
      }));
      var prev = h('div', { class: 'preview mono', 'aria-live': 'polite' });
      var format = UI.segmented([{ value: 'markdown', label: t('modes.format.markdown') }, { value: 'plain_text', label: t('modes.format.plain_text') }], d.format || 'markdown', t('modes.f.format'), function (v) { d.format = v; preview(); });
      var append = UI.switchEl(d.append, t('modes.f.append'), function (v) { d.append = v; });
      var command = F.textarea({ value: d.command || '', label: t('modes.f.command'), rows: 3, placeholder: 'dziennik dodaj --stdin' });
      var url = F.input({ value: d.template || '', label: t('modes.f.url'), type: 'url', cls: 'mono wide' });
      function preview() { prev.textContent = t('modes.f.preview') + ': ' + Validate.renderFilename(tpl.value || '…', new Date(), SAMPLE, d.format); }
      tpl.addEventListener('input', preview);

      reg('name', t('modes.f.name'), '', name);
      reg('id', t('modes.f.id'), isNew ? t('modes.f.id.hint') : t('modes.f.id.fixed'), id);
      reg('icon', t('modes.f.icon'), '', icon);
      reg('type', t('modes.f.type'), t('modes.f.type.hint'), type, { labelFor: null });
      reg('directory', t('modes.f.directory'), t('modes.f.directory.hint'), dir);
      reg('filename_template', t('modes.f.template'), t('modes.f.template.hint'), h('div', { class: 'stack-control' }, tpl, tokens, prev), { stack: true, labelFor: tpl });
      reg('format', t('modes.f.format'), '', format, { labelFor: null });
      reg('append', t('modes.f.append'), t('modes.f.append.hint'), append);
      reg('command', t('modes.f.command'), t('modes.f.command.hint'), command, { stack: true });
      reg('template', t('modes.f.url'), t('modes.f.url.hint'), url, { stack: true });
      function syncType() {
        var ty = d.type;
        ['directory', 'filename_template', 'format', 'append'].forEach(function (k) { rows[k].el.hidden = ty !== 'file'; });
        rows.command.el.hidden = ty !== 'command'; rows.template.el.hidden = ty !== 'url';
      }
      syncType(); preview();
      name.addEventListener('input', function () {
        if (!isNew || idTouched) return;
        var base = Validate.slugId(name.value), v = base, n = 2; while (v && file.targets.some(function (m) { return m.id === v; })) v = base + '-' + (n++); id.value = v;
      });
      id.addEventListener('input', function () { idTouched = true; });

      function collect() {
        var p = { id: id.value.trim(), name: name.value.trim(), icon: icon.value.trim(), type: d.type };
        if (d.type === 'file') { p.directory = dir.value.trim(); p.filename_template = tpl.value.trim(); p.format = d.format || 'markdown'; p.append = append.getAttribute('aria-checked') === 'true'; }
        else if (d.type === 'command') p.command = command.value;
        else p.template = url.value.trim();
        return p;
      }
      var sh;
      function save() {
        var p = collect(), errs = Validate.validateTarget(p);
        if (isNew && file.targets.some(function (x) { return x.id === p.id; })) errs.push({ field: 'targets[' + p.id + '].id', message: 'cel o tym id już istnieje' });
        if (errs.length) return applyErrors(rows, errs, sh);
        (isNew ? Bridge.addTarget(p) : Bridge.updateTarget(p)).then(function (r) {
          if (!r.ok) return applyErrors(rows, r.errors.length ? r.errors : [{ field: '', message: r.message }], sh);
          file = r.file; UI.toast(t('modes.targets.saved')); if (onSaved) onSaved(p.id); back('edit-t-' + p.id);
        });
      }
      var backTo = deck && !isNew ? 'edit-t-' + orig.id : undefined;   // Deck: return with focus on this target's row
      var actions = [UI.button(t('modes.save'), { kind: 'primary', icon: 'check', onclick: save }), UI.button(t('modes.cancel'), { onclick: function () { back(backTo); } })];
      if (!isNew) actions.push(confirmDelete(t('modes.targets.delete'), function () {
        Bridge.removeTarget(orig.id).then(function (r) { if (!r.ok) return sh.formError(r.message); file = r.file; UI.toast(t('modes.targets.deleted')); back(); });
      }));
      sh = shell(isNew ? t('modes.targets.new') : t('modes.targets.edit.title', { name: orig.name }), [rows.name, rows.id, rows.icon, rows.type, rows.directory, rows.filename_template, rows.format, rows.append, rows.command, rows.template], actions, function () { back(backTo); });
      show(sh.node, name);
    }

    // Warning: back() called without an argument by the editors must behave like returning to the list
    root.append(h('p', { class: 'muted empty', role: 'status', text: t('modes.loading') }));
    reload().then(function () { showList(undefined, true); });
    root.editMode = editMode;
    return root;
  }
  window.Views = window.Views || {};
  window.Views.modes = Modes;
})();
