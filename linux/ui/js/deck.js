// Tryb Deck (TASK-65.5): układ 1280x800 bez przewijania. Klasę .deck na <html> ustawia js/deck-init.js;
// tu są klocki, których ekrany używają tylko w tym trybie (desktop ich nie dotyka):
// - Deck.paged(content, opts): treść dzielona na strony przełączane przyciskami (Poprzednia/Następna, PageUp/PageDown).
//   Strona kończy się zawsze między elementami (BREAK), nigdy w połowie wiersza; fokus na elemencie z innej strony
//   (strzałki/pad, Tab) sam przełącza stronę. Widok ma overflow:hidden i przesuwa się tylko programowo (bez paska).
// - Deck.tabs(sections, opts): zakładki sekcji (pionowe: Ustawienia; poziome: Tryby | Cele zapisu), każda sekcja w Deck.paged.
// - Deck.textPager(el): długi tekst (podgląd Historii) dzielony na strony całych linii.
(function () {
  var on = document.documentElement.classList.contains('deck');
  var h = UI.h, t = I18n.t;
  // granice stron: tylko na górnej krawędzi tych elementów (liść = element bez takich potomków nie może być przecięty)
  var BREAK = '.screen-header, .section-title, .sub-title, .section-head, .setting-row, .mode-card, .list > li, .form-actions, .form-error, .lead, .feature-head, .feature-note, .card, p, .empty';
  // elementy niepodzielne: strona nigdy nie tnie ich w środku (ich potomkowie nie są granicami)
  var ATOMIC = '.setting-row, .mode-card, .list > li, .form-actions, .screen-header, .sub-title, .section-head, .feature-head, .hrow';
  var remembered = {};

  function visible(el) { return el.offsetParent !== null && el.offsetHeight > 0; }
  function pagerBar(onPrev, onNext) {
    var prev = UI.button(t('deck.prev'), { onclick: onPrev }), next = UI.button(t('deck.next'), { onclick: onNext });
    prev.classList.add('deck-prev'); next.classList.add('deck-next');
    var label = h('span', { class: 'deck-page-label', 'aria-live': 'polite' });
    var bar = h('nav', { class: 'deck-pager', 'aria-label': t('deck.pager') }, prev, label, next);
    return { el: bar, prev: prev, next: next, label: label };
  }

  // ---------- strony ----------
  function paged(content, opts) {
    opts = opts || {};
    var view = h('div', { class: 'deck-view' }, content);
    var pages = [0], cur = 0, raf = 0, avail = 0;
    var bar = pagerBar(function () { go(cur - 1); }, function () { go(cur + 1); });
    var host = h('div', { class: 'deck-paged' + (opts.cls ? ' ' + opts.cls : '') }, opts.pinTop || null, view, opts.pinBottom || null, bar.el);
    content.classList.add('deck-content');

    function layout() {
      raf = 0;
      if (!host.isConnected || !host.clientHeight) return;
      var anchor = pages[cur] || 0;
      var full = host.clientHeight - (opts.pinTop ? opts.pinTop.offsetHeight + 12 : 0) - (opts.pinBottom ? opts.pinBottom.offsetHeight + 12 : 0);
      var H = content.offsetHeight, pagerH = parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--deck-pager-h')) || 72;
      if (H <= full) { pages = [0]; avail = full; }
      else {
        avail = Math.max(80, full - pagerH);
        var base = content.getBoundingClientRect().top, cands = [], tops = [];
        Array.prototype.forEach.call(content.querySelectorAll(BREAK), function (el) {
          if (!visible(el)) return;
          var up = el.parentElement && el.parentElement.closest(ATOMIC); if (up && content.contains(up)) return;
          var r = el.getBoundingClientRect(), c = { el: el, top: Math.round(r.top - base), bottom: Math.round(r.bottom - base) };
          cands.push(c); tops.push(c.top);
        });
        var leaves = cands.filter(function (c) { return c.el.matches(ATOMIC) || !Array.prototype.some.call(c.el.querySelectorAll(BREAK), visible); });
        var clean = function (y) { return !leaves.some(function (l) { return l.top < y && l.bottom > y; }); };
        pages = [0];
        var s = 0, guard = 0;
        while (s + avail < H && guard++ < 200) {
          var best = -1;
          tops.forEach(function (y) { if (y > s && y <= s + avail && y > best && clean(y)) best = y; });
          if (best < 0) best = s + avail;   // element wyższy niż strona: twarde cięcie
          // podtytuł nie zostaje sam na dole strony: cięcie przed nim, gdy tuż pod nim zaczyna się następny element (Ustawienia: grupa "Zaawansowane")
          var sub = cands.filter(function (c) { return c.el.matches('.sub-title') && c.top > s && c.bottom <= best && best - c.bottom < 40; })[0];
          if (sub) best = sub.top;
          pages.push(best); s = best;
        }
      }
      var a = document.activeElement, p = 0;
      if (a && content.contains(a) && a !== content) p = pageOf(Math.round(a.getBoundingClientRect().top - content.getBoundingClientRect().top));
      else { for (var i = 0; i < pages.length; i++) if (pages[i] <= anchor) p = i; }
      apply(Math.min(p, pages.length - 1));
    }
    function pageOf(y) { var p = 0; for (var i = 0; i < pages.length; i++) if (pages[i] <= y) p = i; return p; }
    function apply(p) {
      cur = Math.max(0, Math.min(p, pages.length - 1));
      var s = pages[cur], e = cur + 1 < pages.length ? pages[cur + 1] : content.offsetHeight;
      view.style.height = Math.max(0, Math.min(avail, e - s)) + 'px';
      view.scrollTop = s;
      var many = pages.length > 1;
      bar.el.hidden = !many;
      bar.label.textContent = t('deck.page', { n: cur + 1, total: pages.length });
      bar.prev.disabled = cur === 0; bar.next.disabled = cur >= pages.length - 1;
      host.dataset.page = String(cur + 1); host.dataset.pages = String(pages.length);
    }
    function go(p, focusFirst) {
      if (p < 0 || p >= pages.length) return;
      apply(p);
      if (focusFirst) {
        var f = Array.prototype.filter.call(content.querySelectorAll(UI.FOCUSABLE || 'button, input, select, textarea, [tabindex="0"]'), function (el) {
          var r = el.getBoundingClientRect(), v = view.getBoundingClientRect(); return visible(el) && r.top >= v.top - 1 && r.bottom <= v.bottom + 1;
        })[0];
        if (f) f.focus();
      }
    }
    function schedule() { if (!raf) raf = requestAnimationFrame(layout); }
    // fokus na elemencie z innej strony (strzałki, Tab) przełącza stronę; przeglądarka przewija przy focus() — wracamy na granicę strony
    content.addEventListener('focusin', function (e) {
      var y = Math.round(e.target.getBoundingClientRect().top - content.getBoundingClientRect().top);
      var p = pageOf(y); if (p !== cur) apply(p); else view.scrollTop = pages[cur];
    });
    view.addEventListener('scroll', function () { if (view.scrollTop !== pages[cur]) view.scrollTop = pages[cur]; });
    host.addEventListener('keydown', function (e) {
      if (e.defaultPrevented || e.altKey || e.ctrlKey || e.metaKey) return;
      if (e.key === 'PageDown' && cur < pages.length - 1) { e.preventDefault(); go(cur + 1, !bar.el.contains(e.target)); }
      else if (e.key === 'PageUp' && cur > 0) { e.preventDefault(); go(cur - 1, !bar.el.contains(e.target)); }
    });
    if (window.ResizeObserver) { var ro = new ResizeObserver(schedule); ro.observe(host); ro.observe(content); }
    schedule();
    return { el: host, view: view, go: go, refresh: schedule, get page() { return cur; }, get count() { return pages.length; } };
  }

  // ---------- zakładki sekcji ----------
  // Domyślnie pionowe (Ustawienia: lista po lewej). opts.horizontal = poziomy pasek (Tryby | Cele zapisu): pasek jest pierwszym wierszem
  // fokusu, a ←/→ na zakładce przełączają zakładki (padnav: wybór zakładki podąża za fokusem). Dodanie kolejnej zakładki (np. Słownik) =
  // dopisanie sekcji do `sections` i tytułu do opts.titles.
  // opts.titles: tytuły zamiast .section-title sekcji; opts.external: pasek (`tabs.list`) wstawia wywołujący (np. do nagłówka ekranu),
  // host zawiera wtedy tylko panele.
  function tabs(sections, opts) {
    opts = opts || {};
    var horiz = !!opts.horizontal;
    var list = h('div', { class: 'deck-tablist' + (horiz ? ' is-h' : ''), role: 'tablist', 'aria-orientation': horiz ? 'horizontal' : 'vertical', 'aria-label': opts.label || '' });
    var panels = h('div', { class: 'deck-panels' });
    var host = h('div', { class: 'deck-tabs' + (horiz ? ' is-h' : '') }, opts.external ? null : list, panels), btns = [], items = [];
    sections.forEach(function (sec, i) {
      var title = (opts.titles && opts.titles[i]) || (sec.querySelector('.section-title') || {}).textContent || String(i + 1);
      var id = (opts.key || 'tabs') + '-' + i;
      var b = h('button', { type: 'button', class: 'deck-tab', role: 'tab', id: id + '-tab', 'aria-controls': id, onclick: function () { select(i); } }, h('span', { text: title }));
      var pg = paged(sec);
      var panel = h('div', { class: 'deck-tabpanel', role: 'tabpanel', id: id, 'aria-labelledby': id + '-tab' }, pg.el);
      btns.push(b); items.push({ panel: panel, pager: pg }); list.appendChild(b); panels.appendChild(panel);
    });
    function select(i) {
      i = Math.max(0, Math.min(i, items.length - 1));
      btns.forEach(function (b, j) { var sel = j === i; b.setAttribute('aria-selected', String(sel)); b.tabIndex = sel ? 0 : -1; items[j].panel.hidden = !sel; });
      if (opts.key) remembered[opts.key] = i;
      items[i].pager.refresh();
      host.dataset.tab = String(i);
    }
    select(opts.key && remembered[opts.key] != null ? remembered[opts.key] : 0);
    return { el: host, list: list, select: select, tabs: btns, pagers: items.map(function (x) { return x.pager; }), get selected() { return +host.dataset.tab; } };
  }

  // ---------- tekst stronicowany całymi liniami ----------
  function textPager(el) {
    var bar = pagerBar(function () { go(page - 1); }, function () { go(page + 1); });
    bar.el.classList.add('deck-pager-sm');
    var frame = h('div', { class: 'deck-text-frame' }, el), wrap = h('div', { class: 'deck-text' }, frame, bar.el);
    var page = 0, pages = 1, step = 0, raf = 0;
    function layout() {
      raf = 0; if (!wrap.isConnected || !wrap.clientHeight) return;
      el.style.height = '';
      var lh = parseFloat(getComputedStyle(el).lineHeight) || 28, fpad = frame.offsetHeight - el.offsetHeight;
      var natural = el.scrollHeight;
      var room = wrap.clientHeight - fpad;
      if (natural <= room) { pages = 1; step = 0; }
      else {
        var lines = Math.max(1, Math.floor((room - (parseFloat(getComputedStyle(document.documentElement).getPropertyValue('--deck-pager-sm-h')) || 60)) / lh));
        step = lines * lh; el.style.height = step + 'px'; pages = Math.ceil(natural / step);
      }
      go(Math.min(page, pages - 1));
    }
    function go(p) {
      if (p < 0 || p >= pages) return; page = p; el.scrollTop = page * step;
      bar.el.hidden = pages < 2; bar.label.textContent = t('deck.page', { n: page + 1, total: pages });
      bar.prev.disabled = page === 0; bar.next.disabled = page >= pages - 1;
    }
    el.addEventListener('scroll', function () { if (el.scrollTop !== page * step) el.scrollTop = page * step; });
    el.addEventListener('keydown', function (e) {
      if (e.key === 'PageDown' && page < pages - 1) { e.preventDefault(); go(page + 1); }
      else if (e.key === 'PageUp' && page > 0) { e.preventDefault(); go(page - 1); }
    });
    var sched = function () { if (!raf) raf = requestAnimationFrame(layout); };
    if (window.ResizeObserver) new ResizeObserver(sched).observe(wrap);
    if (window.MutationObserver) new MutationObserver(sched).observe(el, { childList: true, characterData: true, subtree: true });   // nowy tekst = nowe strony
    requestAnimationFrame(layout);
    return wrap;
  }

  window.Deck = { on: on, paged: paged, tabs: tabs, textPager: textPager, pagerBar: pagerBar, BREAK: BREAK };
})();
