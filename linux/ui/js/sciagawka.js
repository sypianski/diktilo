// Window shortcut cheat sheet (Deck UI constitution §2a/§2b; the user's choice in the elektilo series „diktilo-sciagawka-ux”, 2026-11-24).
// Replaces the button legend at the bottom of the window (§2a point 3a: no legends on screen). A single entry point stays on screen:
// the caption „≡ przytrzymane: skróty” (≡ held: shortcuts) in the corner (Deck) or „F1: skróty” (F1: shortcuts) in the sidebar (computer).
// Chosen variants: a card on a dimmed background; tabs by window screens (+ Keyboard on the Deck, + Everywhere);
// it opens on the tab of the current screen (or the on-screen keyboard) marked „· tu jesteś” (· you are here); without a basics bar and without a footer
// (a deliberate exception to §2b point 4, the user's decision); on the Deck gamepad buttons, on the computer keys.
// Control: opened and closed by a ≡ hold (padnav.js, button 9 without View for 400 ms) or F1 / ?; B, Esc and Backspace close;
// L1/R1 (keys [ ] Q E) and ← → change the tab. The content is the SKROTY (shortcuts) table below; when changing gamepad or keyboard handling,
// fix it here (tests/ui_tests.py, sciag_tests, checks selected rows against the gamepad and on-screen keyboard behaviour).
(function () {
  var h = UI.h, t = I18n.t;
  var deck = document.documentElement.classList.contains('deck');
  // row: [description, gamepad (Deck), keys (computer)]; null = does not apply to this device (the row disappears)
  var SKROTY = [
    { id: 'start', rows: [
      ['Nagrywaj: zacznij, drugi raz zakończ', 'A', 'Enter'],
      ['Anuluj: odrzuć trwające nagranie', 'A', 'Enter'],
      ['Wpis z ostatnich: skopiuj tekst', 'A', 'Enter'],
      ['Cała historia', 'A', 'Enter'],
      ['Między kartą a listą ostatnich', '✛', 'strzałki']] },
    { id: 'history', rows: [
      ['Poprzedni / następny wpis', '↑ ↓', '↑ ↓'],
      ['Otwórz wpis', 'A', 'Enter'],
      ['Strona wpisów', 'L2 R2', 'PgUp PgDn'],
      ['Pierwszy / ostatni wpis', null, 'Home End'],
      ['Szukaj: z pierwszego wpisu w górę', '↑', null],
      ['W podglądzie: kopiuj albo wklej', 'A', 'Enter'],
      ['Usuń wpis', 'A A', 'Delete, Enter'],
      ['Z podglądu do listy', 'B', null],
      ['Pole szukania: klawiatura ekranowa', 'A', null],
      ['Wyczyść szukanie', null, 'Esc']] },
    { id: 'modes', rows: [
      ['Tryby, Cele zapisu, Słownik', '◀ ▶', null],
      ['Edytuj tryb albo cel', 'A', 'Enter'],
      ['Wróć do listy', 'B', 'Esc'],
      ['Strona kart', 'L2 R2', null]] },
    { id: 'settings', rows: [
      ['Sekcja ustawień (zakładki z lewej)', '↑ ↓', null],
      ['Przełącznik: włącz, wyłącz', 'A', 'Spacja'],
      ['Lista: otwórz wybór', 'A', null],
      ['W liście: ustaw / anuluj', 'A B', null],
      ['Pole: klawiatura ekranowa', 'A', null],
      ['Zakończ edycję pola', 'B', 'Enter'],
      ['Strona ustawień', 'L2 R2', null]] },
    { id: 'keyboard', deckOnly: true, rows: [
      ['Wpisz klawisz', 'A', null],
      ['Usuń znak', 'X', null],
      ['Spacja', 'Y', null],
      ['Wielka litera (jedna)', 'L1', null],
      ['Cyfry i znaki', 'R1', null],
      ['Kursor w lewo / w prawo', 'L2 R2', null],
      ['Gotowe', 'B', null]] },
    { id: 'all', rows: [
      ['Przenieś fokus', '✛', 'strzałki, Tab'],
      ['Wybierz, naciśnij', 'A', 'Enter'],
      ['Wstecz', 'B', null],
      ['Poprzedni / następny ekran', 'L1 R1', null],
      ['Poprzednia / następna strona', 'L2 R2', 'PgUp PgDn'],
      ['Ta ściągawka', '≡ przytrzymane', 'F1 albo ?'],
      ['Dyktowanie w innych oknach', '{hotkey}', '{hotkey}'],
      ['Uwaga głosowa (zrzut i nagranie)', 'L4 + R4 przytrzymane', null]] }
  ];
  var groups = SKROTY.filter(function (g) { return deck || !g.deckOnly; });
  var S = null, hotkey = '';

  function title(id) { return id === 'keyboard' ? t('sciag.tab.keyboard') : id === 'all' ? t('sciag.tab.all') : t('nav.' + id); }
  function here() {
    if (deck && window.Keyboard && Keyboard.isOpen()) return 'keyboard';
    var b = document.querySelector('.nav-item[aria-selected="true"]');
    return (b && b.dataset.view) || 'start';
  }
  // „L2 R2” = two buttons side by side (as in the legend), „ / ” = alternative
  function keys(s) {
    return h('span', { class: 'sciag-k' }, s.replace('{hotkey}', hotkey).split(' / ').map(function (part, i) {
      return [i ? h('span', { class: 'sciag-sep', text: '/' }) : null, h('kbd', { class: 'pad-key', text: part })];
    }));
  }
  function rowsOf(g) {
    return g.rows.map(function (r) { return { o: r[0], k: deck ? r[1] : r[2] }; })
      .filter(function (r) { return r.k && (r.k !== '{hotkey}' || hotkey); });
  }
  function render() {
    var g = groups[S.tab], rows = rowsOf(g);
    S.tabs.forEach(function (b, i) { var on = i === S.tab; b.setAttribute('aria-selected', String(on)); b.tabIndex = on ? 0 : -1; });
    S.pane.classList.toggle('is-cols', rows.length > 5);
    S.pane.setAttribute('aria-labelledby', 'sciag-tab-' + g.id);
    S.pane.replaceChildren.apply(S.pane, rows.map(function (r) { return h('div', { class: 'sciag-r' }, h('span', { class: 'sciag-o', text: r.o }), keys(r.k)); }));
    if (S.tabs[S.tab] && S.box.contains(document.activeElement)) S.tabs[S.tab].focus({ preventScroll: true });
  }
  function tab(d) { if (S) { S.tab = (S.tab + d + groups.length) % groups.length; render(); S.tabs[S.tab].focus({ preventScroll: true }); } }

  function open() {
    if (S) return;
    var cur = here(), start = Math.max(0, groups.findIndex(function (g) { return g.id === cur; }));
    var prev = document.activeElement;
    var head = h('div', { class: 'sciag-head' }, h('h2', { id: 'sciag-h', text: t('sciag.title') }),
      h('span', { class: 'sciag-where', text: '· ' + title(cur) }),
      h('span', { class: 'sciag-close' }, h('kbd', { class: 'pad-key', text: deck ? 'B' : 'Esc' }), h('span', { text: t('sciag.close') })));
    var tabs = groups.map(function (g, i) {
      return h('button', { type: 'button', class: 'sciag-tab', role: 'tab', id: 'sciag-tab-' + g.id, 'aria-controls': 'sciag-pane', tabindex: '-1',
        onclick: function () { S.tab = i; render(); } }, h('span', { text: title(g.id) }), g.id === cur ? h('span', { class: 'sciag-here', text: ' · ' + t('sciag.here') }) : null);
    });
    var list = h('div', { class: 'sciag-tabs', role: 'tablist', 'aria-label': t('sciag.title') },
      deck ? h('kbd', { class: 'pad-key sciag-lr', 'aria-hidden': 'true', text: 'L1' }) : null, tabs,
      deck ? h('kbd', { class: 'pad-key sciag-lr', 'aria-hidden': 'true', text: 'R1' }) : null);
    var pane = h('div', { class: 'sciag-pane', id: 'sciag-pane', role: 'tabpanel' });
    var box = h('div', { class: 'sciag', role: 'dialog', 'aria-modal': 'true', 'aria-labelledby': 'sciag-h' }, head, list, pane);
    var wrap = h('div', { class: 'sciag-wrap' }, box);
    wrap.addEventListener('pointerdown', function (e) { if (!box.contains(e.target)) close(); });
    document.body.appendChild(wrap);
    S = { wrap: wrap, box: box, tabs: tabs, pane: pane, tab: start, prev: prev };
    render(); tabs[start].focus({ preventScroll: true });
    if (window.Bridge && Bridge.getConfig) Bridge.getConfig().then(function (c) {
      var k = c && c.hotkey_kind !== 'none' ? (c.hotkey_label != null ? c.hotkey_label : (c.hotkey || '').replace(/\+/g, ' + ')) : '';
      if (k !== hotkey) { hotkey = k; if (S) render(); }
    });
  }
  function close() {
    var s = S; if (!s) return;
    S = null; s.wrap.remove();
    if (s.prev && s.prev.isConnected && s.prev !== document.body) s.prev.focus({ preventScroll: true });
  }
  // a ≡ hold can arrive by two routes at once: the Gamepad API (padnav.js) and F1 from the Steam Input layout (if the window got
  // with_sciagawka from ~/aparati/steamdeck/wspolne). The second route within 700 ms of the first is skipped, otherwise the cheat sheet would flicker.
  var last = { src: null, at: 0 };
  function toggle(src) {
    var now = Date.now(); src = src || 'api';
    if (last.src && last.src !== src && now - last.at < 700) return;
    last = { src: src, at: now };
    if (S) close(); else open();
  }
  // gamepad actions (padnav.js dispatch) while the cheat sheet is open: everything here, nothing leaks to the window underneath
  function handle(action) {
    if (!S) return false;
    if (action === 'back') close();
    else if (action === 'prevScreen' || action === 'left') tab(-1);
    else if (action === 'nextScreen' || action === 'right') tab(1);
    return true;
  }
  function isText(el) { return !!el && (el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || (el.tagName === 'INPUT' && !/^(button|checkbox|radio|range|submit)$/.test(el.type)) || el.isContentEditable); }
  // before padnav.js and the views (capture phase): a regular keyboard and synthetic gamepad events
  document.addEventListener('keydown', function (e) {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    if (S) {
      var k = e.key;
      if (k === 'F1') toggle('key');
      else if (k === 'Escape' || k === 'Backspace' || k === '?') close();
      else if (k === '[' || k === 'q' || k === 'Q' || k === 'ArrowLeft') tab(-1);
      else if (k === ']' || k === 'e' || k === 'E' || k === 'ArrowRight' || (k === 'Tab' && !e.shiftKey)) tab(1);
      else if (k === 'Tab') tab(-1);
      e.preventDefault(); e.stopPropagation(); return;
    }
    if (e.__pad) return;
    var kb = window.Keyboard && Keyboard.isOpen();
    if (e.key === 'F1' || (e.key === '?' && !kb && !isText(document.activeElement))) { e.preventDefault(); e.stopPropagation(); toggle('key'); }
  }, true);

  // a single entry point on screen (§2a point 3a): Deck = a caption in the bottom right corner of the content, computer = a button in the sidebar
  function mountHint() {
    var b = h('button', { type: 'button', class: 'sciag-hint', tabindex: deck ? '-1' : null, onclick: open, 'data-i18n': deck ? 'sciag.hint.deck' : 'sciag.hint.desk' });
    b.textContent = t(b.dataset.i18n);   // when the texts are already loaded; otherwise I18n.apply() from app.js fills it in
    var side = document.querySelector('.sidebar .version');
    if (deck || !side) { var app = document.getElementById('app'); if (app) app.appendChild(b); }
    else side.parentNode.insertBefore(b, side);
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mountHint); else mountHint();

  window.Sciagawka = { open: open, close: close, toggle: toggle, handle: handle, isOpen: function () { return !!S; }, SKROTY: SKROTY };
})();
