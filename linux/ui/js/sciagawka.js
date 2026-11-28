// Ściągawka skrótów okna (konstytucja UI Decka §2a/§2b; wybór usera w serii elektilo „diktilo-sciagawka-ux”, 2026-11-24).
// Zastępuje legendę przycisków na dole okna (§2a pkt 3a: bez legend na ekranie). Na ekranie zostaje jedno wejście:
// podpis „≡ przytrzymane: skróty” w rogu (Deck) albo „F1: skróty” w pasku bocznym (komputer).
// Wybrane warianty: karta na przyciemnionym tle; zakładki według ekranów okna (+ Klawiatura na Decku, + Wszędzie);
// otwiera się na zakładce bieżącego ekranu (albo klawiatury ekranowej) oznaczonej „· tu jesteś”; bez paska podstaw i bez stopki
// (świadomy wyjątek od §2b pkt 4, decyzja usera); na Decku przyciski pada, na komputerze klawisze.
// Sterowanie: otwiera i zamyka ≡ przytrzymane (padnav.js, przycisk 9 bez View przez 400 ms) albo F1 / ?; B, Esc i Backspace zamykają;
// L1/R1 (klawisze [ ] Q E) i ← → zmieniają zakładkę. Treść jest tabelą SKROTY poniżej; zmieniając obsługę pada albo klawiatury,
// popraw ją tutaj (tests/ui_tests.py, sciag_tests, sprawdza wybrane wiersze z działaniem pada i klawiatury ekranowej).
(function () {
  var h = UI.h, t = I18n.t;
  var deck = document.documentElement.classList.contains('deck');
  // wiersz: [opis, pad (Deck), klawisze (komputer)]; null = nie dotyczy tego urządzenia (wiersz znika)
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
  // „L2 R2” = dwa przyciski obok siebie (jak w legendzie), „ / ” = alternatywa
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
  // ≡ przytrzymane może przyjść dwiema drogami naraz: Gamepad API (padnav.js) i F1 z układu Steam Input (gdyby okno dostało
  // with_sciagawka z ~/aparati/steamdeck/wspolne). Druga droga w ciągu 700 ms od pierwszej jest pomijana, inaczej ściągawka by mignęła.
  var last = { src: null, at: 0 };
  function toggle(src) {
    var now = Date.now(); src = src || 'api';
    if (last.src && last.src !== src && now - last.at < 700) return;
    last = { src: src, at: now };
    if (S) close(); else open();
  }
  // akcje pada (padnav.js dispatch) przy otwartej ściągawce: wszystko tutaj, nic nie przecieka do okna pod spodem
  function handle(action) {
    if (!S) return false;
    if (action === 'back') close();
    else if (action === 'prevScreen' || action === 'left') tab(-1);
    else if (action === 'nextScreen' || action === 'right') tab(1);
    return true;
  }
  function isText(el) { return !!el && (el.tagName === 'TEXTAREA' || el.tagName === 'SELECT' || (el.tagName === 'INPUT' && !/^(button|checkbox|radio|range|submit)$/.test(el.type)) || el.isContentEditable); }
  // przed padnav.js i widokami (faza przechwytywania): zwykła klawiatura i syntetyczne zdarzenia pada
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

  // jedno wejście na ekranie (§2a pkt 3a): Deck = podpis w prawym dolnym rogu treści, komputer = przycisk w pasku bocznym
  function mountHint() {
    var b = h('button', { type: 'button', class: 'sciag-hint', tabindex: deck ? '-1' : null, onclick: open, 'data-i18n': deck ? 'sciag.hint.deck' : 'sciag.hint.desk' });
    b.textContent = t(b.dataset.i18n);   // gdy teksty są już wczytane; inaczej uzupełni je I18n.apply() z app.js
    var side = document.querySelector('.sidebar .version');
    if (deck || !side) { var app = document.getElementById('app'); if (app) app.appendChild(b); }
    else side.parentNode.insertBefore(b, side);
  }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', mountHint); else mountHint();

  window.Sciagawka = { open: open, close: close, toggle: toggle, handle: handle, isOpen: function () { return !!S; }, SKROTY: SKROTY };
})();
