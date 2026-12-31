// History screen (TASK-54): a list grouped by date, search (case- and diacritic-insensitive), raw/final preview,
// copy / paste again / delete. Virtualisation: only the visible window (+ margin) is in the DOM, pages of PAGE entries loaded on scrolling.
// Master-detail layout (list | preview) instead of macOS expandable cards: fixed row height = simple, fast virtualisation.
(function () {
  var h = UI.h, t = I18n.t;
  // Deck (TASK-65.5): larger rows and the list split into pages (no scrolling) instead of virtual scrolling
  var DECK = !!(window.Deck && Deck.on);
  var PAGE = 200, HEAD_H = DECK ? 44 : 38, ROW_H = DECK ? 100 : 84, OVER = 8;
  var DAYS = ['niedziela', 'poniedziałek', 'wtorek', 'środa', 'czwartek', 'piątek', 'sobota'];
  var MONTHS = ['stycznia', 'lutego', 'marca', 'kwietnia', 'maja', 'czerwca', 'lipca', 'sierpnia', 'września', 'października', 'listopada', 'grudnia'];

  function plural(n, key) {
    var m10 = n % 10, m100 = n % 100;
    return t(key + '.' + (n === 1 ? 'one' : (m10 >= 2 && m10 <= 4 && (m100 < 12 || m100 > 14)) ? 'few' : 'many'), { n: n.toLocaleString('pl-PL') });
  }
  function p2(n) { return String(n).padStart(2, '0'); }
  function dayKey(d) { return d.getFullYear() + '-' + p2(d.getMonth() + 1) + '-' + p2(d.getDate()); }
  function dayLabel(d) {
    var now = new Date(), key = dayKey(d);
    if (key === dayKey(now)) return t('history.today');
    var y = new Date(now.getFullYear(), now.getMonth(), now.getDate() - 1); if (key === dayKey(y)) return t('history.yesterday');
    return cap(DAYS[d.getDay()] + ', ' + d.getDate() + ' ' + MONTHS[d.getMonth()] + (d.getFullYear() !== now.getFullYear() ? ' ' + d.getFullYear() : ''));
  }
  function fullDate(d) { return DAYS[d.getDay()] + ', ' + d.getDate() + ' ' + MONTHS[d.getMonth()] + ' ' + d.getFullYear() + ', ' + p2(d.getHours()) + ':' + p2(d.getMinutes()); }
  function cap(s) { return s.charAt(0).toUpperCase() + s.slice(1); }
  function secs(n) { return (n || 0).toLocaleString('pl-PL', { minimumFractionDigits: 1, maximumFractionDigits: 1 }) + ' s'; }

  function History() {
    var root = h('section', { class: 'screen hist', 'aria-labelledby': 'hist-h' });
    var modes = {}, recs = [], total = 0, query = '', loading = false, token = 0, flat = [], recFlat = [], totalH = 0, lastDay = null;
    var selIdx = -1, nodes = {}, raf = 0, searchTimer = 0, tab = 'final', ready = false;

    var count = h('span', { class: 'chip', 'aria-hidden': 'true' });
    var status = h('div', { class: 'visually-hidden', role: 'status', 'aria-live': 'polite' });
    var search = h('input', { type: 'search', class: 'input', placeholder: t('history.search'), 'aria-label': t('history.search'), autocomplete: 'off', spellcheck: 'false', id: 'hist-search' });
    var spacer = h('div', { class: 'hist-spacer' });
    var list = h('div', { class: 'hist-scroll', role: 'listbox', 'aria-label': t('history.title'), 'aria-orientation': 'vertical' }, spacer);
    var foot = h('div', { class: 'hist-foot muted', 'aria-hidden': 'true' });
    var emptyEl = h('div', { class: 'hist-empty', hidden: true });
    var detail = h('div', { class: 'hist-detail card', role: 'region', 'aria-label': t('history.detail') });
    var dpage = 0, dpages = [0], dheads = [null];
    var pager = DECK ? Deck.pagerBar(function () { pageStep(-1, false); }, function () { pageStep(1, false); }) : null;
    var listPane = h('div', { class: 'hist-pane' }, list, emptyEl, foot, pager ? pager.el : null);
    var title = h('h1', { class: 'screen-title', id: 'hist-h', text: t('history.title') });
    var searchWrap = h('div', { class: 'input-wrap' + (DECK ? ' hist-search-wrap' : '') }, UI.icon('search'), search);
    // Deck (TASK-66.3): header in one row - title + counter on the left, search field (460 px) on the right; desktop: the field under the header
    var header = DECK ? h('div', { class: 'screen-header hist-header' }, h('div', { class: 'header-left' }, title, count), searchWrap)
      : h('div', { class: 'screen-header' }, title, count);
    root.append.apply(root, [header, DECK ? null : searchWrap, status, h('div', { class: 'hist-grid' }, listPane, detail)].filter(Boolean));

    // ---------- flat model: date headers + rows ----------
    function addFlat(r, ri) {
      var d = r._d || (r._d = new Date(r.time)), key = dayKey(d);
      if (key !== lastDay) { lastDay = key; flat.push({ k: 'h', key: 'h' + key, label: dayLabel(d), y: totalH, h: HEAD_H }); totalH += HEAD_H; }
      recFlat[ri] = flat.length; flat.push({ k: 'r', key: r.id, rec: r, ri: ri, y: totalH, h: ROW_H }); totalH += ROW_H;
    }
    function resetFlat() {
      flat = []; recFlat = []; totalH = 0; lastDay = null; Object.keys(nodes).forEach(function (k) { nodes[k].remove(); }); nodes = {};
      recs.forEach(addFlat); sizeSpacer();
    }
    function sizeSpacer() { spacer.style.height = totalH + 'px'; }
    function modeOf(r) { return r.mode ? (modes[r.mode] || { name: r.mode, icon: '' }) : { name: t('history.mode.none'), icon: '' }; }

    // ---------- virtualisation ----------
    function firstAt(y) {   // binary search: the first element whose bottom is below y
      var lo = 0, hi = flat.length - 1, ans = flat.length;
      while (lo <= hi) { var mid = (lo + hi) >> 1; if (flat[mid].y + flat[mid].h > y) { ans = mid; hi = mid - 1; } else lo = mid + 1; }
      return ans;
    }
    function makeNode(it) {
      var n;
      if (it.k === 'h') {
        n = h('div', { class: 'hist-head', role: 'presentation', text: it.label });
      } else {
        var r = it.rec, m = modeOf(r), d = r._d;
        n = h('div', { class: 'hrow', role: 'option', tabindex: '-1', id: 'hr-' + r.id, 'aria-selected': 'false', 'aria-posinset': String(it.ri + 1), 'aria-setsize': String(total),
          'aria-label': fullDate(d) + '. ' + r.final_text.slice(0, 160) },
          // Deck: three lines of text without a caption and without the time (mode/time/language are in the preview; the label for the screen reader has the full date)
          DECK ? null : h('span', { class: 'hrow-time mono', 'aria-hidden': 'true', text: p2(d.getHours()) + ':' + p2(d.getMinutes()) }),
          h('div', { class: 'hrow-main', 'aria-hidden': 'true' }, h('div', { class: 'hrow-text', text: r.final_text }),
            DECK ? null : h('div', { class: 'hrow-meta row-meta' }, (m.icon ? m.icon + ' ' : '') + m.name + ' · ' + secs(r.duration_secs) + (r.language ? ' · ' + r.language : ''))));
        n.addEventListener('click', function () { select(it.ri, true); n.focus(); });
      }
      n.style.transform = 'translateY(' + it.y + 'px)'; n.style.height = it.h + 'px';
      return n;
    }
    // ---------- Deck: pages made of whole rows (day header repeated at the top of the page) ----------
    function paginate() {
      var vh = list.clientHeight; dpages = [0]; dheads = [null];
      if (!vh) return;
      var start = 0, used = 0, head = null;
      for (var i = 0; i < flat.length; i++) {
        if (used + flat[i].h > vh && i > start) {
          var s = (flat[i - 1].k === 'h' && i - 1 > start) ? i - 1 : i;   // a day header does not stay alone at the bottom of a page
          var hd = flat[s].k === 'r' ? head : null;
          dpages.push(s); dheads.push(hd); start = s; used = hd != null ? HEAD_H : 0;
          for (var j = s; j < i; j++) used += flat[j].h;
        }
        if (flat[i].k === 'h') head = i;
        used += flat[i].h;
      }
    }
    function pageOfFlat(fi) { var p = 0; for (var i = 0; i < dpages.length; i++) if (dpages[i] <= fi) p = i; return p; }
    function renderDeck() {
      raf = 0; paginate();
      dpage = Math.max(0, Math.min(dpage, dpages.length - 1));
      var lo = dpages[dpage], hi = dpage + 1 < dpages.length ? dpages[dpage + 1] : flat.length, items = [], y = 0, want = {};
      if (lo < hi && flat[lo].k === 'r' && dheads[dpage] != null) { var hf = flat[dheads[dpage]]; items.push({ k: 'h', key: 'c' + hf.key, label: hf.label, y: 0, h: HEAD_H }); }
      for (var i = lo; i < hi; i++) items.push(flat[i]);
      items.forEach(function (it) {
        want[it.key] = 1;
        var n = nodes[it.key]; if (!n) { n = makeNode(it); nodes[it.key] = n; }
        if (n.parentNode !== spacer) spacer.appendChild(n);
        n.style.transform = 'translateY(' + y + 'px)'; y += it.h;
        if (it.k === 'r') n.setAttribute('aria-selected', String(it.ri === selIdx));
      });
      Object.keys(nodes).forEach(function (k) { if (!want[k]) { nodes[k].remove(); delete nodes[k]; } });
      spacer.style.height = y + 'px'; list.scrollTop = 0;
      var rows = items.filter(function (it) { return it.k === 'r'; });
      pager.label.textContent = rows.length ? t('history.deck.range', { from: (rows[0].ri + 1).toLocaleString('pl-PL'), to: (rows[rows.length - 1].ri + 1).toLocaleString('pl-PL'), total: total.toLocaleString('pl-PL') }) : '';
      pager.prev.disabled = dpage === 0; pager.next.disabled = dpage >= dpages.length - 1 && !hasMore();
      pager.el.hidden = !recs.length;
      root.dataset.page = String(dpage + 1);
      applyTabStop();
      if (hasMore() && !loading && dpage >= dpages.length - 2) loadMore();
    }
    function pageStep(d, selectFirst) {
      var np = dpage + d;
      if (np < 0) return;
      if (np >= dpages.length) { if (hasMore()) { var p = loadMore(); if (p) p.then(function () { pageStep(d, selectFirst); }); } return; }
      dpage = np; renderDeck();
      if (selectFirst) {
        var lo = dpages[dpage], fi = lo; while (fi < flat.length && flat[fi].k !== 'r') fi++;
        if (fi < flat.length) { select(flat[fi].ri, false); renderDeck(); var n = nodes[flat[fi].key]; if (n) n.focus(); }
      }
    }
    function render() {
      if (DECK) return renderDeck();
      raf = 0;
      var st = list.scrollTop, vh = list.clientHeight || 600;
      var lo = Math.max(0, firstAt(st) - OVER), hi = lo, lim = st + vh + OVER * ROW_H;
      while (hi < flat.length && flat[hi].y < lim) hi++;
      var want = {}, i, it, n;
      for (i = lo; i < hi; i++) { it = flat[i]; want[it.key] = 1; if (!nodes[it.key]) { n = makeNode(it); nodes[it.key] = n; spacer.appendChild(n); if (it.k === 'r' && it.ri === selIdx) n.setAttribute('aria-selected', 'true'); } }
      var active = document.activeElement;
      Object.keys(nodes).forEach(function (k) { if (!want[k] && nodes[k] !== active) { nodes[k].remove(); delete nodes[k]; } });
      applyTabStop();
      if (hasMore() && !loading && st + vh > totalH - 6 * ROW_H) loadMore();
    }
    function schedule() { if (!raf) raf = requestAnimationFrame(render); }
    function hasMore() { return recs.length < total; }
    function applyTabStop() {   // roving tabindex: only the selected (or first) row is in the Tab order
      var tabbed = false;
      Object.keys(nodes).forEach(function (k) {
        var n = nodes[k]; if (n.getAttribute('role') !== 'option') return;
        var on = n.id === 'hr-' + (recs[selIdx] && recs[selIdx].id); n.tabIndex = on ? 0 : -1; if (on) tabbed = true;
      });
      if (!tabbed) { var f = list.querySelector('[role=option]'); if (f) f.tabIndex = 0; }
    }
    list.addEventListener('scroll', schedule, { passive: true });
    if (window.ResizeObserver) new ResizeObserver(schedule).observe(list);

    // ---------- selection and keyboard ----------
    function ensureVisible(ri) {
      var it = flat[recFlat[ri]]; if (!it) return;
      if (DECK) { paginate(); dpage = pageOfFlat(recFlat[ri]); return; }
      var top = it.y, st = list.scrollTop, vh = list.clientHeight;
      // row right under the header: show the header too
      var prev = flat[recFlat[ri] - 1]; if (prev && prev.k === 'h') top = prev.y;
      if (top < st) list.scrollTop = top; else if (it.y + it.h > st + vh) list.scrollTop = it.y + it.h - vh;
    }
    function select(ri, byUser) {
      if (ri < 0 || ri >= recs.length) return;
      var prevId = recs[selIdx] && recs[selIdx].id; selIdx = ri;
      var pn = prevId && nodes[prevId]; if (pn) pn.setAttribute('aria-selected', 'false');
      var nn = nodes[recs[ri].id]; if (nn) nn.setAttribute('aria-selected', 'true');
      applyTabStop(); renderDetail();
      if (byUser) root.classList.add('is-detail');
    }
    function goto(ri) {
      ri = Math.max(0, Math.min(recs.length - 1, ri)); select(ri, false); ensureVisible(ri); render();
      var n = nodes[recs[ri].id]; if (n) n.focus();
    }
    list.addEventListener('keydown', function (e) {
      // starting point = the focused row (after spatial movement from the preview the focus may be on a different row than the selected one)
      var fr = e.target.closest && e.target.closest('.hrow'), fi = fr ? parseInt(fr.getAttribute('aria-posinset'), 10) - 1 : NaN;
      var cur = fi >= 0 && fi < recs.length ? fi : (selIdx < 0 ? 0 : selIdx), page = Math.max(1, Math.floor(list.clientHeight / ROW_H) - 1);
      var map = { ArrowDown: cur + 1, ArrowUp: cur - 1, PageDown: cur + page, PageUp: cur - page, Home: 0, End: recs.length - 1 };
      if (DECK && (e.key === 'PageDown' || e.key === 'PageUp')) { e.preventDefault(); pageStep(e.key === 'PageDown' ? 1 : -1, true); return; }
      if (DECK && e.key === 'ArrowUp' && cur === 0) return;   // Deck: from the first row up = spatial focus (search)
      if (e.key in map) { e.preventDefault(); goto(map[e.key]); if (map[e.key] >= recs.length - 1 && hasMore()) loadMore(); }
      else if (e.key === 'Enter' || e.key === ' ') { e.preventDefault(); select(cur, true); var b = Array.prototype.filter.call(detail.querySelectorAll('button'), function (x) { return x.offsetParent !== null; })[0]; if (b) b.focus(); }
      else if (e.key === 'Delete') { e.preventDefault(); var d = detail.querySelector('[data-del]'); if (d) d.focus(); }
    });

    // ---------- preview ----------
    function renderDetail() {
      var r = recs[selIdx];
      if (!r) { detail.replaceChildren(h('p', { class: 'muted empty', text: t('history.detail.none') })); return; }
      var m = modeOf(r), d = r._d, same = r.raw_text === r.final_text;
      // Deck: the Final/Raw toggle only when the texts differ (an entry with identical texts always shows the final one)
      var showRaw = tab === 'raw' && !(DECK && same), txt = showRaw ? r.raw_text : r.final_text;
      var tabs = DECK && same ? null : UI.segmented([{ value: 'final', label: t('history.tab.final') }, { value: 'raw', label: t('history.tab.raw') }], tab, t('history.tab'), function (v) { tab = v; renderDetail(); });
      var delArmed = false, timer, del;
      if (DECK) {   // Deck: trash icon on the right; name via aria-label and title, after the first press the confirmation caption is visible too
        del = h('button', { type: 'button', class: 'btn btn-danger hist-del', 'aria-label': t('history.delete'), title: t('history.delete') },
          UI.icon('trash'), h('span', { class: 'hist-del-label', text: t('history.delete.confirm') }));
      } else del = UI.button(t('history.delete'), { kind: 'danger', icon: 'trash' });
      del.setAttribute('data-del', '');
      function arm(on) {
        delArmed = on;
        var lbl = t(on ? 'history.delete.confirm' : 'history.delete');
        if (DECK) { del.classList.toggle('is-armed', on); del.setAttribute('aria-label', lbl); del.title = lbl; } else del.querySelector('span').textContent = lbl;
      }
      del.addEventListener('click', function () {
        if (!delArmed) { arm(true); timer = setTimeout(function () { arm(false); }, 4000); return; }
        clearTimeout(timer); remove(r);
      });
      var back = UI.button(t('history.back'), { kind: 'ghost', icon: 'back', onclick: function () { root.classList.remove('is-detail'); var n = nodes[r.id]; if (n) n.focus(); } }); back.classList.add('hist-back');
      var meta = DECK
        ? h('p', { class: 'hist-meta-line mono', text: (m.icon ? m.icon + ' ' : '') + m.name + ' · ' + secs(r.duration_secs) + ' · ' + (r.language || t('history.meta.auto')) + ' · ' + plural(UI.words(r.final_text), 'history.words') })
        : h('dl', { class: 'hist-meta' },
          metaItem(t('history.meta.mode'), (m.icon ? m.icon + ' ' : '') + m.name), metaItem(t('history.meta.duration'), secs(r.duration_secs)),
          metaItem(t('history.meta.language'), r.language || t('history.meta.auto')), metaItem(t('history.meta.source'), t('history.source.' + r.source)),
          metaItem(t('history.meta.words'), String(UI.words(r.final_text))));
      var textBox = h('div', { class: 'hist-text', tabindex: '0', role: 'region', 'aria-label': t(showRaw ? 'history.tab.raw' : 'history.tab.final'), lang: r.language || undefined, text: txt });
      var textEl = DECK ? Deck.textPager(textBox) : textBox;
      var acts = [UI.button(t('history.copy'), { kind: 'primary', icon: 'copy', onclick: function () { UI.copy(txt); } })];
      if (Bridge.caps.paste) acts.push(UI.button(t('history.paste'), { icon: 'paste', onclick: function () { Bridge.pasteText(txt).then(function () { UI.toast(t('history.pasted')); }, function (e) { UI.toast(String(e && (e.detail || e.message) || e)); }); } }));
      acts.push(del);
      detail.replaceChildren.apply(detail, [back, h('h2', { class: 'hist-date', text: cap(fullDate(d)) }), meta, tabs,
        same && tab === 'raw' && !DECK ? h('p', { class: 'muted', text: t('history.same') }) : null, textEl, h('div', { class: 'form-actions' + (DECK ? ' hist-actions' : ''), role: DECK ? 'group' : undefined }, acts)].filter(Boolean));
    }
    function metaItem(k, v) { return h('div', { class: 'hist-meta-item' }, h('dt', { text: k }), h('dd', { text: v })); }

    function remove(r) {
      Bridge.historyDelete(r.id).then(function () {
        var i = recs.indexOf(r); if (i < 0) return; recs.splice(i, 1); total = Math.max(0, total - 1);
        var keep = Math.min(i, recs.length - 1); selIdx = keep; resetFlat(); updateCount(); render(); renderDetail(); showEmpty();
        UI.toast(t('history.deleted')); if (recs.length) { var n = nodes[recs[keep].id]; if (n) n.focus(); } else search.focus();
      }, function (e) { UI.toast(String(e && (e.detail || e.message) || e)); });
    }

    // ---------- loading ----------
    function updateCount() {
      count.textContent = query ? plural(total, 'history.found') : plural(total, 'history.count');
      foot.textContent = hasMore() ? t('history.loaded', { n: recs.length.toLocaleString('pl-PL'), total: total.toLocaleString('pl-PL') }) : '';
    }
    function showEmpty() {
      var none = !recs.length && ready && !loading;
      emptyEl.hidden = !none; list.hidden = none;
      if (none) emptyEl.replaceChildren(UI.icon('search'), h('p', { class: 'empty-title', text: query ? t('history.empty.search') : t('history.empty.none') }), h('p', { class: 'muted', text: query ? t('history.empty.search.hint') : t('history.empty.none.hint') }));
    }
    function loadMore() {
      if (loading) return; loading = true; var my = token;
      return Bridge.historyList({ offset: recs.length, limit: PAGE, query: query }).then(function (p) {
        if (my !== token) return;
        var items = UI.asList(p); total = p.total != null ? p.total : total;
        items.forEach(function (r) { recs.push(r); addFlat(r, recs.length - 1); });
        sizeSpacer(); loading = false; updateCount(); render();
      }, function (e) { loading = false; UI.toast(String(e && (e.detail || e.message) || e)); });
    }
    function reset() {
      token++; recs = []; total = 0; selIdx = -1; loading = false; list.scrollTop = 0; resetFlat();
      var my = token; loading = true;
      return Bridge.historyList({ offset: 0, limit: PAGE, query: query }).then(function (p) {
        if (my !== token) return;
        recs = UI.asList(p).slice(); total = p.total != null ? p.total : recs.length; loading = false; ready = true;
        flat = []; recFlat = []; totalH = 0; lastDay = null; recs.forEach(addFlat); sizeSpacer();
        if (recs.length) selIdx = 0;
        updateCount(); showEmpty(); render(); renderDetail();
        status.textContent = query ? plural(total, 'history.found') : '';
      });
    }

    search.addEventListener('input', function () { clearTimeout(searchTimer); searchTimer = setTimeout(function () { query = search.value; reset(); }, 150); });
    search.addEventListener('keydown', function (e) {
      if (e.key === 'ArrowDown' && recs.length) { e.preventDefault(); goto(Math.max(0, selIdx)); }
      else if (e.key === 'Escape' && search.value && !DECK) {   // Deck: B = leave the field without losing the value (padnav.js)
        search.value = ''; clearTimeout(searchTimer); query = ''; reset(); }
    });
    // performance: markers for measurement from tests (performance.now at the first render)
    var t0 = performance.now();
    Bridge.listModes().then(function (f) { f.modes.forEach(function (m) { modes[m.id] = m; }); return reset(); }).then(function () {
      root.dataset.firstRenderMs = String(Math.round(performance.now() - t0));
    });
    // new entry (from the window daemon or from the `diktilo run` service via the bridge, TASK-65.2): refresh the list without restarting the window.
    // Does not yank the user who scrolled the list or chose an older entry - then the new entry appears after re-entering the screen.
    var offResult = Bridge.on('result', function () {
      if (!ready || loading || list.scrollTop > 0 || selIdx > 0) return;
      reset();
    });
    root.destroy = function () { offResult(); clearTimeout(searchTimer); if (raf) cancelAnimationFrame(raf); };
    root._api = { get recs() { return recs; }, get flat() { return flat; }, get nodeCount() { return Object.keys(nodes).length; }, list: list };
    return root;
  }
  window.Views = window.Views || {};
  window.Views.history = History;
})();
