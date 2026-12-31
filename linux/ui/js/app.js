// App skeleton: navigation, theme, keyboard/pad navigation (arrows + Enter).
(function () {
  var h = UI.h;
  var NAV = {
    primary: [{ id: 'start', icon: 'start' }, { id: 'history', icon: 'history' }, { id: 'modes', icon: 'modes' }],
    secondary: [{ id: 'settings', icon: 'settings' }]
  };
  var current = null, view = null;
  var deck = !!(window.Deck && Deck.on);

  function setTheme(v) {
    if (v === 'light' || v === 'dark') document.documentElement.dataset.theme = v; else delete document.documentElement.dataset.theme;
    try { localStorage.setItem('diktilo.theme', v); } catch (e) { /* ignore */ }
    if (v !== 'light' && v !== 'dark' && window.ThemeFollow) ThemeFollow.refresh();   // "Auto" on the Deck: immediately follows the terminal background (TASK-80)
  }

  function show(id, focusContent) {
    if (view && view.destroy) view.destroy();
    current = id;
    document.querySelectorAll('.nav-item').forEach(function (b) {
      var on = b.dataset.view === id; b.setAttribute('aria-selected', String(on)); b.tabIndex = on ? 0 : -1;
    });
    var main = document.getElementById('main');
    main.setAttribute('role', 'tabpanel'); main.setAttribute('aria-labelledby', 'tab-' + id);
    view = window.Views[id]();
    var kids = deck && window.Service ? [Service.bannerEl(), view] : [view];   // Deck: the service banner above every screen
    main.replaceChildren.apply(main, kids); main.scrollTop = 0;
    try { location.hash = id; } catch (e) { /* ignore */ }
    if (focusContent) main.focus();
  }

  function buildNav(el, items) {
    items.forEach(function (it) {
      var full = I18n.t('nav.' + it.id);   // Deck: the 96 px bar = a short label under the icon, the full name in aria-label
      el.appendChild(h('button', { type: 'button', class: 'nav-item', role: 'tab', id: 'tab-' + it.id, 'data-view': it.id, title: full, 'aria-label': deck ? full : null,
        onclick: function () { show(it.id, false); } }, UI.icon(it.icon), h('span', { text: deck ? I18n.t('nav.short.' + it.id) : full })));
    });
  }

    // Spatial navigation: arrows move focus to the nearest element in the given direction (keyboard and pad through Steam Input).
  var FOCUSABLE = 'button:not([disabled]), a[href], input:not([disabled]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"])';
  function spatial(e) {
    var dirs = { ArrowUp: [0, -1], ArrowDown: [0, 1], ArrowLeft: [-1, 0], ArrowRight: [1, 0] };
    if (e.defaultPrevented) return;   // the view handled the arrow itself (e.g. the History list)
    var d = dirs[e.key]; if (!d || e.altKey || e.ctrlKey || e.metaKey) return;
    var a = document.activeElement;
    if (a && a.tagName === 'SELECT') return;
    if (a && a.tagName === 'TEXTAREA') {   // multi-line: arrows move the caret; outside the field only at the text edge
      var atStart = a.selectionStart === 0 && a.selectionEnd === 0, atEnd = a.selectionStart === a.value.length && a.selectionEnd === a.value.length;
      if (d[0] || (d[1] < 0 && !atStart) || (d[1] > 0 && !atEnd)) return;
    }
    if (a && (a.tagName === 'TEXTAREA' || (a.tagName === 'INPUT' && /^(text|search|url|password|email|number)$/.test(a.type)))) { if (d[0]) return; }
    var from = (a && a !== document.body) ? a.getBoundingClientRect() : null;
    var cands = Array.prototype.filter.call(document.querySelectorAll(FOCUSABLE), function (el) {
      var r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0 && el !== a && !el.closest('[hidden]');
    });
    if (!from) { if (cands[0]) { cands[0].focus(); e.preventDefault(); } return; }
    var cx = from.left + from.width / 2, cy = from.top + from.height / 2, best = null, bs = Infinity;
    cands.forEach(function (el) {
      var r = el.getBoundingClientRect(), x = r.left + r.width / 2, y = r.top + r.height / 2, dx = x - cx, dy = y - cy;
      var main = d[0] ? dx * d[0] : dy * d[1], cross = d[0] ? Math.abs(dy) : Math.abs(dx);
      if (main <= 1) return;
      var s = main + cross * 2.5; if (s < bs) { bs = s; best = el; }
    });
    if (best) { best.focus(); e.preventDefault(); }
  }

  document.addEventListener('keydown', function (e) {
    if (window.PadNav && PadNav.on) return;   // Deck mode: the whole navigation is run by js/padnav.js (TASK-65.6)
    spatial(e);
        // Tab/Enter in the sidebar: Enter moves focus to the content after activation
    if (e.key === 'Enter' && document.activeElement && document.activeElement.classList.contains('nav-item')) {
      var el = document.activeElement; if (el.dataset.view !== current) show(el.dataset.view, false);
    }
  });

  window.App = { setTheme: setTheme, show: show };
  I18n.load('pl').then(function () {
    I18n.apply();
    if (window.Service) Service.render();   // service status bar (TASK-65.1) after the texts have loaded
    buildNav(document.getElementById('nav-primary'), NAV.primary);
    buildNav(document.getElementById('nav-secondary'), NAV.secondary);
    if (deck) {   // L1/R1 badges: switching screens in the order of the bar (above the first and below the last entry)
      var side = document.querySelector('.sidebar');
      side.insertBefore(h('span', { class: 'nav-badge pad-key', 'aria-hidden': 'true', text: 'L1' }), document.getElementById('nav-primary'));
      side.insertBefore(h('span', { class: 'nav-badge pad-key', 'aria-hidden': 'true', text: 'R1' }), document.getElementById('version'));
    }
    var first = (location.hash || '').replace('#', '');
    show(window.Views[first] ? first : 'start', false);
    document.body.dataset.bridge = Bridge.kind;
  });
})();
