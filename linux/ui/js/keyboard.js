// Wspolna klawiatura ekranowa trybu Deck (TASK-66.x, decyzja 7a: jedna nakladka we wszystkich polach tekstowych).
// Modul jest samodzielny: wlasna siatka klawiszy i nawigacja, sterowany akcjami abstrakcyjnymi (te same co PadNav).
// Keyboard.open(el, { onClose }) pokazuje dolna nakladke i pisze do el (input/textarea) zdarzeniami `input`; zamkniecie
// wysyla `change`, jesli wartosc sie zmienila. Keyboard.handle(akcja) -> true, gdy nakladka akcje obsluzyla.
// Akcje: up/down/left/right (siatka), activate (A: wpisz klawisz), back (B: gotowe), delete (X), space (Y),
// prevScreen (L1: wielkie litery na jedna litere), nextScreen (R1: litery <-> cyfry i znaki), prevPage/nextPage (L2/R2: kursor).
(function () {
  var h = UI.h, t = I18n.t;
  var S = null;   // stan otwartej nakladki: { el, wrap, rows, pos, shift, layer, initial, onClose, keys }

  var PL = 'ąćęłńóśźż'.split('');
  var LAYERS = {
    abc: [PL, 'qwertyuiop'.split(''), 'asdfghjkl'.split(''), ['shift'].concat('zxcvbnm'.split(''), ['back'])],
    sym: ['1234567890'.split(''), '-_/:;()@"\''.split(''), '.,?!#%&+=~'.split(''), '*<>[]{}\\|^'.split('').concat(['back'])]
  };
  var NUMERIC = /^(number|tel)$/;

  function isPassword(el) { return el.type === 'password'; }
  function multiline(el) { return el.tagName === 'TEXTAREA'; }

  function keyDef(k) {
    if (k === 'shift') return { id: 'shift', cls: 'kbd-key-fn', grow: 1.6 };
    if (k === 'back') return { id: 'back', cls: 'kbd-key-fn', grow: 1.6 };
    return { id: 'ch', ch: k, cls: '', grow: 1 };
  }
  function bottomRow() {
    var row = [{ id: 'layer', cls: 'kbd-key-fn', grow: 1.6 }, { id: 'ch', ch: ',', cls: '', grow: 1 }, { id: 'space', cls: 'kbd-key-space', grow: 5 }, { id: 'ch', ch: '.', cls: '', grow: 1 }];
    if (multiline(S.el)) row.push({ id: 'enter', cls: 'kbd-key-fn', grow: 1.4 });
    row.push({ id: 'left', cls: 'kbd-key-fn', grow: 1 }, { id: 'right', cls: 'kbd-key-fn', grow: 1 });
    row.push({ id: 'done', cls: 'kbd-key-done', grow: 2.2 });
    return row;
  }
  function label(k) {
    if (k.id === 'ch') return S.layer === 'abc' && S.shift ? k.ch.toUpperCase() : k.ch;
    if (k.id === 'shift') return '⇧';
    if (k.id === 'back') return '⌫';
    if (k.id === 'enter') return '⏎';
    if (k.id === 'left') return '◀';
    if (k.id === 'right') return '▶';
    if (k.id === 'layer') return S.layer === 'abc' ? t('kbd.sym') : t('kbd.abc');
    if (k.id === 'space') return t('kbd.space');
    if (k.id === 'done') return t('kbd.done');
    return '';
  }

  // ---------- tekst ----------
  function setValue(v, caret) {
    var el = S.el;
    if (el.maxLength > 0 && v.length > el.maxLength) return;
    el.value = v; S.pos = caret;
    try { el.setSelectionRange(caret, caret); } catch (e) { /* number: bez karetki */ }
    el.dispatchEvent(new Event('input', { bubbles: true }));
    preview();
  }
  function insert(s) {
    var v = S.el.value, p = Math.min(S.pos, v.length);
    setValue(v.slice(0, p) + s + v.slice(p), p + s.length);
  }
  function remove() {
    var v = S.el.value, p = Math.min(S.pos, v.length); if (p <= 0) return;
    setValue(v.slice(0, p - 1) + v.slice(p), p - 1);
  }
  function caret(d) { S.pos = Math.max(0, Math.min(S.el.value.length, S.pos + d)); try { S.el.setSelectionRange(S.pos, S.pos); } catch (e) { /* number */ } preview(); }
  function preview() {
    if (!S) return;
    var v = S.el.value, mask = function (s) { return isPassword(S.el) ? new Array(s.length + 1).join('•') : s; };
    S.pre.replaceChildren(mask(v.slice(0, S.pos)), h('span', { class: 'kbd-caret' }), mask(v.slice(S.pos)));
    S.pre.classList.toggle('is-empty', !v);
    var c = S.pre.querySelector('.kbd-caret'); if (c && c.scrollIntoView) c.scrollIntoView({ block: 'nearest', inline: 'nearest' });
  }

  // ---------- klawisze ----------
  function press(k) {
    if (k.id === 'ch') { insert(label(k)); if (S.shift) { S.shift = false; build(); } return; }
    if (k.id === 'space') return insert(' ');
    if (k.id === 'enter') return insert('\n');
    if (k.id === 'back') return remove();
    if (k.id === 'shift') { S.shift = !S.shift; return build(); }
    if (k.id === 'layer') { S.layer = S.layer === 'abc' ? 'sym' : 'abc'; S.shift = false; return build(); }
    if (k.id === 'left') return caret(-1);
    if (k.id === 'right') return caret(1);
    if (k.id === 'done') return close(true);
  }
  // przycisk pada na klawiszu (wybór usera z serii „diktilo-sciagawka-ux”, 2026-11-24): zamiast rzędu podpowiedzi pod klawiaturą
  // (konstytucja UI Decka §2a pkt 3a: bez legend) klawisze funkcyjne niosą swój przycisk; reszta skrótów jest w ściągawce (≡ przytrzymane)
  function padOf(k) { return { shift: 'L1', layer: 'R1', back: 'X', space: 'Y', left: 'L2', right: 'R2', done: S.doneKey }[k.id] || null; }
  function where() {   // [rząd, kolumna] klawisza z fokusem (zapas: srodek rzedu 2)
    for (var r = 0; r < S.keys.length; r++) { var c = S.keys[r].findIndex(function (b) { return b.btn === document.activeElement; }); if (c >= 0) return [r, c]; }
    return null;
  }
  function focusKey(r, c) {
    r = Math.max(0, Math.min(S.keys.length - 1, r));
    var row = S.keys[r]; c = Math.max(0, Math.min(row.length - 1, c));
    row[c].btn.focus({ preventScroll: true });
    document.documentElement.classList.add('padnav');
  }
  function nearest(r, cx) {   // klawisz w rzedzie r o srodku najblizszym cx
    var best = 0, bd = Infinity;
    S.keys[r].forEach(function (k, i) { var b = k.btn.getBoundingClientRect(), d = Math.abs(b.left + b.width / 2 - cx); if (d < bd) { bd = d; best = i; } });
    return best;
  }
  function nav(dir) {
    var w = where() || [2, 4], r = w[0], c = w[1];
    if (dir === 'left') return focusKey(r, c - 1);
    if (dir === 'right') return focusKey(r, c + 1);
    var nr = r + (dir === 'down' ? 1 : -1); if (nr < 0 || nr >= S.keys.length) return;
    var b = S.keys[r][c].btn.getBoundingClientRect();
    focusKey(nr, nearest(nr, b.left + b.width / 2));
  }
  function build() {
    var w = S.keys && where();
    var rows = LAYERS[S.layer].map(function (row) { return row.map(keyDef); });
    rows.push(bottomRow());
    S.keys = rows.map(function (row) { return row.map(function (k) { return { def: k }; }); });
    S.grid.replaceChildren.apply(S.grid, rows.map(function (row, r) {
      return h('div', { class: 'kbd-row' }, row.map(function (k, c) {
        var btn = h('button', { type: 'button', class: 'kbd-key ' + k.cls + (k.id === 'shift' && S.shift ? ' is-on' : ''), tabindex: '-1',
          style: 'flex:' + k.grow + ' 1 0', 'aria-label': k.id === 'ch' ? label(k) : t('kbd.' + k.id), text: label(k), onclick: function () { press(k); } },
          padOf(k) ? h('span', { class: 'kbd-pad', 'aria-hidden': 'true', text: padOf(k) }) : null);
        if (k.id === 'shift') btn.setAttribute('aria-pressed', String(S.shift));
        S.keys[r][c].btn = btn; return btn;
      }));
    }));
    if (w) focusKey(w[0], Math.min(w[1], S.keys[Math.min(w[0], S.keys.length - 1)].length - 1));
  }

  // ---------- otwieranie i zamykanie ----------
  function open(el, opts) {
    if (S) close(false);
    var wrap = h('div', { class: 'kbd-dock', role: 'dialog', 'aria-label': t('pad.keyboard') });
    var pre = h('div', { class: 'kbd-preview' + (multiline(el) ? ' is-multi' : ''), 'aria-hidden': 'true' });
    var grid = h('div', { class: 'kbd-grid' });
    // rząd podpowiedzi tylko z opts.extraHint (Tikety: B cofa, Gotowe = View); poza tym przyciski są na klawiszach (padOf)
    var hint = opts && opts.extraHint ? h('div', { class: 'kbd-hints', 'aria-hidden': 'true' }) : null;
    wrap.appendChild(pre); wrap.appendChild(grid); if (hint) wrap.appendChild(hint);
    var start = 0; try { start = el.selectionEnd == null ? el.value.length : el.selectionEnd; } catch (e) { start = el.value.length; }
    S = { el: el, wrap: wrap, pre: pre, grid: grid, pos: start, shift: false, layer: NUMERIC.test(el.type) ? 'sym' : 'abc', initial: el.value, onClose: opts && opts.onClose, doneKey: (opts && opts.doneKey) || 'B', keys: null };
    el.classList.add('pad-editing');
    document.body.appendChild(wrap);
    if (hint) hints(hint, opts);
    build(); preview();
    var mid = S.keys[2]; focusKey(2, nearest(2, innerWidth / 2) || Math.floor(mid.length / 2));
    return true;
  }
  function close(refocus) {
    var s = S; if (!s) return false;
    S = null; s.wrap.remove(); s.el.classList.remove('pad-editing');
    if (s.el.value !== s.initial) s.el.dispatchEvent(new Event('change', { bubbles: true }));
    if (refocus && s.el.isConnected) s.el.focus({ preventScroll: true });
    if (s.onClose) s.onClose(s.el);
    return true;
  }
  function cap(k) { return h('kbd', { class: 'pad-key' }, k); }
  // kilka przyciskow w jednej podpowiedzi to ALTERNATYWA (L2 / R2): jawne „/” miedzy nimi, zeby dwa chipy obok siebie nie wygladaly jak akord
  function caps(keys) { var out = []; keys.forEach(function (k, i) { if (i) out.push(h('span', { class: 'pad-sep', text: '/' })); out.push(cap(k)); }); return out; }
  function hint(keys, text) { return h('span', { class: 'pad-hint' }, caps(keys), h('span', { text: t(text) })); }
  // opts.doneKey: przycisk „Gotowe” w podpowiedzi (domyślnie B); opts.extraHint {keys, text}: dodatkowa podpowiedź z gotowym tekstem
  // (aplikacja Tikety: B tylko cofa, więc „Gotowe” to View, a B ma własny podpis)
  function hints(box, opts) {
    var o = opts || {}, list = [o.extraHint ? null : hint(['✛'], 'pad.move'), hint(['A'], 'pad.kbdType'), hint(['X'], 'pad.kbdDelete'), hint(['Y'], 'pad.kbdSpace'),
      hint(['L1'], 'pad.kbdShift'), hint(['R1'], 'pad.kbdLayer'), hint(['L2', 'R2'], 'pad.kbdCaret'), hint([o.doneKey || 'B'], 'pad.kbdDone')];
    if (o.extraHint) list.push(h('span', { class: 'pad-hint' }, caps(o.extraHint.keys), h('span', { text: o.extraHint.text })));
    box.replaceChildren.apply(box, list.filter(Boolean));   // z dodatkową podpowiedzią bez „✛ Ruch” (inaczej linia nie mieści się w 1280 px)
  }

  // ---------- sterowanie ----------
  function handle(action) {
    if (!S) return false;
    if (action === 'up' || action === 'down' || action === 'left' || action === 'right') nav(action);
    else if (action === 'activate') { var w = where(); if (w) press(S.keys[w[0]][w[1]].def); else focusKey(2, 4); }
    else if (action === 'back') close(true);
    else if (action === 'delete') remove();
    else if (action === 'space') insert(' ');
    else if (action === 'prevScreen') press({ id: 'shift' });
    else if (action === 'nextScreen') press({ id: 'layer' });
    else if (action === 'prevPage') caret(-1);
    else if (action === 'nextPage') caret(1);
    return true;
  }
  // zwykla klawiatura przy otwartej nakladce: znaki i Backspace ida do pola (nakladka ich nie przechwytuje w inny sposob)
  document.addEventListener('keydown', function (e) {
    if (!S || e.altKey || e.ctrlKey || e.metaKey || e.__pad) return;
    if (e.key.length === 1 && e.key !== ' ') { e.preventDefault(); e.stopPropagation(); insert(e.key); }
    else if (e.key === 'Backspace') { e.preventDefault(); e.stopPropagation(); remove(); }
  }, true);
  document.addEventListener('pointerdown', function (e) { if (S && !S.wrap.contains(e.target) && e.target !== S.el) close(false); }, true);

  window.Keyboard = { open: open, close: close, handle: handle, isOpen: function () { return !!S; }, element: function () { return S && S.el; } };
})();
