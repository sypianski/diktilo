// Klocki formularzy: wiersz ustawienia z podpowiedzia i komunikatem bledu, pola, listy. Wspolne dla Ustawien i Trybow.
(function () {
  var h = UI.h, uid = 0;
  var LANGS = [['pl', 'polski'], ['en', 'angielski'], ['eo', 'esperanto'], ['de', 'niemiecki'], ['fr', 'francuski'], ['es', 'hiszpański'], ['it', 'włoski'],
    ['ru', 'rosyjski'], ['ar', 'arabski'], ['la', 'łacina'], ['el', 'greka'], ['cs', 'czeski'], ['uk', 'ukraiński']];

  // Wiersz: tytul + podpowiedz (+ komunikat bledu) po lewej, kontrolka po prawej (albo pod spodem przy opts.stack).
  // Zwraca {el, control, setError(msg|null)}; kontrolka dostaje aria-describedby i aria-invalid.
  // opts.help (tryb Deck, TASK-66.5): podpowiedz zwinieta; przy nazwie jest przycisk "?" (aria-expanded, aria-controls), A rozwija tresc pod nazwa.
  function row(title, hint, control, opts) {
    opts = opts || {}; var id = 'f' + (++uid), help = !!(opts.help && hint);
    var err = h('small', { class: 'field-error', id: id + '-e', hidden: true });
    var hintEl = hint ? h('small', { id: id + '-h', class: help ? 'setting-hint' : null, hidden: help || null, text: hint }) : null;
    var lab = h('label', { class: 'setting-title', text: title });
    var target = opts.labelFor || control;
    if (target && target.nodeType && /^(INPUT|SELECT|TEXTAREA)$/.test(target.tagName)) { target.id = target.id || id; lab.setAttribute('for', target.id); }
    else lab = h('div', { class: 'setting-title', text: title, id: id + '-t' });
    var helpBtn = null;
    if (help) {
      helpBtn = h('button', { type: 'button', class: 'help-btn', text: '?', 'aria-expanded': 'false', 'aria-controls': id + '-h', 'aria-label': I18n.t('settings.help', { name: title }) });
      helpBtn.addEventListener('click', function () {
        var open = hintEl.hidden; hintEl.hidden = !open; helpBtn.setAttribute('aria-expanded', String(open));
      });
    }
    var el = h('div', { class: 'setting-row' + (opts.stack ? ' stack' : ''), 'data-field': opts.key || null },
      h('div', { class: 'setting-text' }, helpBtn ? h('div', { class: 'setting-titleline' }, lab, helpBtn) : lab, hintEl, err), control);
    function setError(msg) {
      err.hidden = !msg; err.textContent = msg || '';
      var targets = [control].concat(control && control.querySelectorAll ? Array.prototype.slice.call(control.querySelectorAll('input,select,textarea')) : []);
      targets.forEach(function (c) {
        if (!c || !c.setAttribute || !/^(INPUT|SELECT|TEXTAREA)$/.test(c.tagName)) return;
        if (msg) { c.setAttribute('aria-invalid', 'true'); c.setAttribute('aria-describedby', id + '-e'); }
        else { c.removeAttribute('aria-invalid'); if (hintEl) c.setAttribute('aria-describedby', id + '-h'); else c.removeAttribute('aria-describedby'); }
      });
    }
    if (hintEl && control && control.setAttribute && /^(INPUT|SELECT|TEXTAREA)$/.test(control.tagName)) control.setAttribute('aria-describedby', id + '-h');
    return { el: el, control: control, setError: setError, helpBtn: helpBtn, hintEl: hintEl };
  }
  // Komunikat bledu przy grupie pol poza F.row (np. wiersz dodawania w slowniku): zwraca {el, set(msg, kontrolka?), clear()}.
  // Ustawia aria-invalid na wskazanej kontrolce (albo pierwszej z `controls`) i aria-describedby na komunikat.
  function errorSlot(controls) {
    var id = 'f' + (++uid) + '-e', el = h('small', { class: 'field-error', id: id, role: 'alert', hidden: true }), cur = null;
    function clear() {
      el.hidden = true; el.textContent = '';
      controls.forEach(function (c) { c.removeAttribute('aria-invalid'); c.removeAttribute('aria-describedby'); });
      cur = null;
    }
    function set(msg, ctl) {
      clear(); if (!msg) return;
      el.hidden = false; el.textContent = msg; cur = ctl || controls[0];
      cur.setAttribute('aria-invalid', 'true'); cur.setAttribute('aria-describedby', id);
    }
    return { el: el, set: set, clear: clear, get invalid() { return cur; } };
  }
  function card(title, rows, extra) {
    return h('section', { class: 'form-section' }, h('h2', { class: 'section-title', text: title }), extra || null,
      h('div', { class: 'list form-list' }, rows.map(function (r) { return r.el || r; })));
  }
  function input(o) {
    o = o || {};
    return h('input', { type: o.type || 'text', class: 'input ' + (o.cls || 'setting-field'), value: o.value == null ? '' : o.value, placeholder: o.placeholder,
      'aria-label': o.label, autocomplete: 'off', spellcheck: 'false', list: o.list, inputmode: o.inputmode, min: o.min, max: o.max, step: o.step, maxlength: o.maxlength,
      autocapitalize: 'off', readonly: o.readonly });
  }
  function textarea(o) {
    return h('textarea', { class: 'input textarea', rows: o.rows || 4, 'aria-label': o.label, placeholder: o.placeholder, spellcheck: 'false' }, o.value || '');
  }
  function select(options, value, label, cls) {
    var s = h('select', { class: 'select ' + (cls || 'setting-field'), 'aria-label': label },
      options.map(function (o) { return h('option', { value: o[0], text: o[1] }); }));
    if (options.some(function (o) { return o[0] === value; })) s.value = value;
    return s;
  }
  function datalist(id, pairs) { return h('datalist', { id: id }, pairs.map(function (p) { return h('option', { value: p[0], label: p[1] }); })); }
  function languageList() { return datalist('lang-list', [['auto', 'autodetekcja']].concat(LANGS)); }
  window.Forms = { row: row, errorSlot: errorSlot, card: card, input: input, textarea: textarea, select: select, datalist: datalist, languageList: languageList, LANGS: LANGS };
})();
