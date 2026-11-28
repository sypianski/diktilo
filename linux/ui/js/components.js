// Male helpery DOM i komponenty bazowe (bez frameworka).
(function () {
  function h(tag, attrs) {
    var el = document.createElement(tag);
    Object.keys(attrs || {}).forEach(function (k) {
      var v = attrs[k];
      if (v == null || v === false) return;
      if (k === 'class') el.className = v;
      else if (k.slice(0, 2) === 'on') el.addEventListener(k.slice(2), v);
      else if (k === 'text') el.textContent = v;
      else el.setAttribute(k, v === true ? '' : v);
    });
    for (var i = 2; i < arguments.length; i++) append(el, arguments[i]);
    return el;
  }
  function append(el, c) {
    if (c == null || c === false) return;
    if (Array.isArray(c)) c.forEach(function (x) { append(el, x); });
    else el.appendChild(c.nodeType ? c : document.createTextNode(String(c)));
  }
  function icon(name) {
    var s = document.createElementNS('http://www.w3.org/2000/svg', 'svg');
    s.setAttribute('aria-hidden', 'true'); s.setAttribute('focusable', 'false');
    var u = document.createElementNS('http://www.w3.org/2000/svg', 'use');
    u.setAttribute('href', '#i-' + name); s.appendChild(u); return s;
  }
  function button(label, opts) {
    opts = opts || {};
    return h('button', { type: 'button', class: 'btn ' + (opts.kind ? 'btn-' + opts.kind : '') + (opts.small ? ' btn-sm' : ''), onclick: opts.onclick, disabled: opts.disabled, id: opts.id },
      opts.icon ? icon(opts.icon) : null, h('span', { text: label }));
  }
  function iconButton(name, label, onclick, kind) {
    return h('button', { type: 'button', class: 'btn icon-btn btn-ghost ' + (kind ? 'btn-' + kind : ''), 'aria-label': label, title: label, onclick: onclick }, icon(name));
  }
  // Przelacznik: <button role=switch aria-checked>
  function switchEl(checked, label, onchange) {
    var b = h('button', { type: 'button', role: 'switch', class: 'switch', 'aria-checked': String(!!checked), 'aria-label': label });
    b.addEventListener('click', function () {
      var v = b.getAttribute('aria-checked') !== 'true';
      b.setAttribute('aria-checked', String(v)); if (onchange) onchange(v);
    });
    return b;
  }
  // Grupa segmentowa: role=radiogroup; strzalki lewo/prawo obsluguje nawigacja przestrzenna.
  function segmented(options, value, label, onchange) {
    var g = h('div', { class: 'segmented', role: 'radiogroup', 'aria-label': label });
    options.forEach(function (o) {
      var b = h('button', { type: 'button', role: 'radio', 'aria-checked': String(o.value === value), onclick: function () {
        g.querySelectorAll('button').forEach(function (x) { x.setAttribute('aria-checked', String(x === b)); });
        onchange(o.value);
      } }, o.icon ? icon(o.icon) : null, h('span', { text: o.label }));
      g.appendChild(b);
    });
    return g;
  }
  function toast(msg) {
    var el = h('div', { class: 'toast', text: msg });
    document.getElementById('toasts').appendChild(el);
    setTimeout(function () { el.remove(); }, 2600);
  }
  function fmtTime(iso) {
    var d = new Date(iso), p = function (n) { return String(n).padStart(2, '0'); };
    var today = new Date().toDateString() === d.toDateString();
    return (today ? '' : p(d.getDate()) + '.' + p(d.getMonth() + 1) + ' ') + p(d.getHours()) + ':' + p(d.getMinutes());
  }
  function words(s) { return (s || '').trim().split(/\s+/).filter(Boolean).length; }
  function asList(r) { return Array.isArray(r) ? r : (r && r.items) || []; }
  function copy(text, msg) {
    var done = function () { toast(msg || I18n.t('start.copied')); };
    if (navigator.clipboard && navigator.clipboard.writeText) navigator.clipboard.writeText(text).then(done, done); else done();
  }
  // Funkcje schowane w ekranach (TASK-63.11; odpowiednik FeatureGateSection z macOS). Dwa rodzaje:
  //  - mode 'toggle': wylacznik (funkcja zawieszona, ustawienia zachowane - PC-005); opts: checked, onchange(v)
  //  - mode 'collapsible': zwijanie (funkcja dziala, schowane szczegoly); opts: expanded (domyslnie false), onToggle(v)
  // Wspolne: title, summary ("co to jest"), info (opcjonalna pod-podpowiedz), note (nadpisuje notke stanu), id (przelacznika/przycisku),
  // content (wezel, tablica albo funkcja budujaca; budowane LENIWIE - dopiero przy pierwszym odsloenieciu).
  // Zwraca element z metodami setState(bool) i isOpen().
  var gateSeq = 0;
  function featureGate(o) {
    var n = ++gateSeq, ids = { t: 'fg-t-' + n, s: 'fg-s-' + n, n: 'fg-n-' + n, b: 'fg-b-' + n };
    var coll = o.mode === 'collapsible', open = coll ? !!o.expanded : !!o.checked, built = false;
    var body = h('div', { class: 'feature-body', id: ids.b });
    var note = h('p', { class: 'feature-note', id: ids.n });
    var ctl, titleEl;
    function sync() {
      if (open && !built) { built = true; append(body, typeof o.content === 'function' ? o.content() : o.content); }
      body.hidden = !open; note.hidden = open;
      note.textContent = open ? '' : (o.note != null ? o.note : I18n.t(coll ? 'feat.collapsed' : 'feat.off'));
      ctl.setAttribute(coll ? 'aria-expanded' : 'aria-checked', String(open));
    }
    if (coll) {
      ctl = h('button', { type: 'button', class: 'feature-toggle', 'aria-controls': ids.b, 'aria-describedby': ids.s + ' ' + ids.n, id: o.id,
        onclick: function () { open = !open; sync(); if (o.onToggle) o.onToggle(open); } }, h('span', { text: o.title }), icon('down'));
      titleEl = h('h2', { class: 'feature-title', id: ids.t }, ctl);
    } else {
      ctl = switchEl(open, o.title, function (v) { open = v; sync(); if (o.onchange) o.onchange(v); });
      ctl.setAttribute('aria-describedby', ids.s + ' ' + ids.n); ctl.setAttribute('aria-controls', ids.b); if (o.id) ctl.id = o.id;
      titleEl = h('h2', { class: 'feature-title', id: ids.t, text: o.title });
    }
    var head = h('div', { class: 'feature-head card' },
      h('div', { class: 'feature-text' }, titleEl, h('p', { class: 'feature-summary muted', id: ids.s, text: o.summary }),
        o.info ? h('p', { class: 'feature-info muted', text: o.info }) : null, note),
      coll ? null : ctl);
    var root = h('div', { class: 'feature-gate' + (coll ? ' is-collapsible' : ''), role: 'group', 'aria-labelledby': ids.t }, head, body);
    root.setState = function (v) { open = !!v; sync(); };
    root.isOpen = function () { return open; };
    sync();
    return root;
  }
  window.UI = { featureGate: featureGate, copy: copy, h: h, icon: icon, button: button, iconButton: iconButton, switchEl: switchEl, segmented: segmented, toast: toast, fmtTime: fmtTime, words: words, asList: asList };
})();
