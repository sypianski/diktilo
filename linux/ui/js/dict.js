// Slownik i zamiany (TASK-59.9, wybor UX 66.8 "wybor/slownik-linux"): zamiany (replacements), terminy (vocabulary) i slowa wypelniajace (filler_words).
// Komponent bez wlasnego ekranu: view-modes.js osadza go jako trzecia zakladke Tryby (Deck) / dodatkowa sekcje (desktop), za bramka UI.featureGate.
// Dane czyta i zapisuje WYLACZNIE przez Bridge.getConfig/setConfig (pola `replacements`, `vocabulary`, `filler_words` z GUI_FIELDS; `vocabulary_file`
// jest chronione i tu nieruszane). Zapis = od razu przy kazdej zmianie (dodaj / edytuj / usun), patch tylko jednego pola; Bridge.setConfig scala go
// ze swiezym configiem, wiec pozostale pola i klucze API ("***") zostaja nietkniete. Usluga i tak restartuje sie po zapisie sama (TASK-65.4).
//
// Uklad: jedna lista "Slowa i zamiany" bez naglowkow sekcji, z odznaka rodzaju. Pierwszy wiersz = pola dodawania (oryginal | zamiennik; pusty
// zamiennik = termin). Wiersz zamiany "oryginal -> zamiennik" + ✎, wiersz terminu "termin" + ✕; A/klik na wierszu = edycja w miejscu.
// Pole "Szukaj w slowniku" filtruje bez wzgledu na wielkosc liter i diakrytyki (Validate.fold). Pod lista: "Slowa wypelniajace" (chipy z ✕ + dodawanie).
// Pasek ostrzezenia tylko wtedy, gdy zaden tryb nie ma wlaczonego LLM (termin pomaga poprawiac pisownie tylko przy LLM).
// Klawiatura ekranowa (Deck) zaslania dol: gdy pole jest edytowane (.pad-editing), reszta ekranu chowa sie (data-typing), a wiersz pol laduje u gory.
(function () {
  var h = UI.h, t = I18n.t, F = Forms, V = Validate;

  // o.data   = wspolny obiekt {replacements:[[o,r]], vocabulary:[], filler_words:[], error:null|string} (wlasnosc view-modes; tu aktualizowany po zapisie)
  // o.hasLlm = () => bool (czy jakikolwiek tryb ma enhance), o.onOpenModes = () => void
  function create(o) {
    var data = o.data, root = h('div', { class: 'dict' });
    if (data.error) {
      root.append(h('p', { class: 'form-error', role: 'alert', text: t('dict.loadError', { msg: data.error }) }));
      return { el: root };
    }
    var query = '', edit = null;   // edit = { kind: 'repl'|'term', idx, el, focusFirst }
    var chain = Promise.resolve();

    // ---------- zapis ----------
    // Optymistycznie: lista w `data` od razu, przy odrzuceniu (blad pola z rdzenia / zapis) wraca poprzednia. Zapisy ida po kolei (chain).
    function save(key, next) {
      var prev = data[key], patch = {}; data[key] = next; patch[key] = next;
      var p = chain.then(function () { return Bridge.setConfig(patch); }).then(function (r) { if (!r.ok) data[key] = prev; return r; }, function (e) {
        data[key] = prev; return { ok: false, errors: [], message: String((e && (e.message || e.detail)) || e) };
      });
      chain = p.then(null, function () { /* wyniki juz obsluzone */ });
      return p;
    }
    function failText(r) { return (r.errors && r.errors[0] && r.errors[0].message) || r.message || t('dict.saveError'); }
    function clone(a) { return a.map(function (x) { return Array.isArray(x) ? [x[0], x[1]] : x; }); }

    // ---------- wiersz dodawania ----------
    var aOrig = F.input({ label: t('dict.add.orig'), placeholder: t('dict.add.orig.ph'), cls: 'dict-input' });
    var aTo = F.input({ label: t('dict.add.to'), placeholder: t('dict.add.to.ph'), cls: 'dict-input' });
    aOrig.setAttribute('data-zone', 'add'); aTo.setAttribute('data-zone', 'add'); aOrig.id = 'dict-add-orig'; aTo.id = 'dict-add-to';
    var aBtn = UI.button(t('dict.add.term'), { kind: 'primary', icon: 'plus', id: 'dict-add-btn', onclick: function () { commitAdd(); } });
    var aErr = F.errorSlot([aOrig, aTo]);
    var addLi = h('li', { class: 'dict-add' }, h('div', { class: 'dict-fields' }, aOrig, h('span', { class: 'dict-arrow', 'aria-hidden': 'true', text: '→' }), aTo, aBtn), aErr.el);
    function syncAddBtn() { aBtn.querySelector('span').textContent = t(aTo.value.trim() ? 'dict.add.repl' : 'dict.add.term'); aErr.clear(); }
    aTo.addEventListener('input', syncAddBtn); aOrig.addEventListener('input', function () { aErr.clear(); });
    [aOrig, aTo].forEach(function (i) { i.addEventListener('keydown', function (e) { if (e.key === 'Enter' && !e.__pad) { e.preventDefault(); commitAdd(); } }); });

    function commitAdd() {
      var orig = aOrig.value.trim(), to = aTo.value.trim();
      if (!orig && !to) return aErr.set(t('dict.err.empty'), aOrig), aOrig.focus();
      var err, ctl = aOrig;
      if (!to) err = V.termError(orig, data.vocabulary);
      else { err = V.replacementError(orig, to, data.replacements); if (err && err.field === 'to') ctl = aTo; }
      if (err) return aErr.set(err.message, ctl), ctl.focus();
      var isTerm = !to;
      var p = isTerm ? save('vocabulary', data.vocabulary.concat([orig])) : save('replacements', clone(data.replacements).concat([[orig, to]]));
      p.then(function (r) {
        if (!r.ok) return aErr.set(failText(r), aOrig);
        aOrig.value = ''; aTo.value = ''; syncAddBtn();
        UI.toast(isTerm ? t('dict.added.term', { x: orig }) : t('dict.added.repl', { from: orig, to: to }));
        renderList(); aOrig.focus();
      });
    }

    // ---------- lista ----------
    var search = F.input({ label: t('dict.search'), placeholder: t('dict.search'), cls: 'dict-input' });
    search.id = 'dict-search'; search.setAttribute('data-zone', 'search');
    var count = h('span', { class: 'dict-count muted', 'aria-live': 'polite' });
    var tools = h('div', { class: 'dict-tools' }, h('div', { class: 'input-wrap' }, UI.icon('search'), search), count);
    var list = h('ul', { class: 'list dict-list', 'aria-label': t('dict.list') });
    var timer = 0;
    search.addEventListener('input', function () { clearTimeout(timer); timer = setTimeout(function () { query = search.value; renderList(); }, 120); });
    search.addEventListener('keydown', function (e) { if (e.key === 'Escape' && search.value && !e.__pad) { e.preventDefault(); e.stopPropagation(); search.value = ''; query = ''; renderList(); } });

    function items() {
      var out = [];
      data.replacements.forEach(function (p, i) { out.push({ kind: 'repl', idx: i, from: p[0], to: p[1] }); });
      data.vocabulary.forEach(function (w, i) { out.push({ kind: 'term', idx: i, term: w }); });
      return out;
    }
    function isEditing(it) { return !!edit && edit.kind === it.kind && edit.idx === it.idx; }
    function rowId(it) { return 'dict-' + it.kind + '-' + it.idx; }

    function chip(kind) { return h('span', { class: 'chip dict-kind' + (kind === 'repl' ? ' is-repl' : ''), text: t('dict.kind.' + kind) }); }
    function rowEl(it) {
      if (isEditing(it)) return edit.el;
      var main, li = h('li', { class: 'dict-row', 'data-kind': it.kind });
      if (it.kind === 'repl') {
        main = h('button', { type: 'button', class: 'row dict-main', id: rowId(it), 'aria-label': t('dict.row.repl', { from: it.from, to: it.to }), title: it.from + ' → ' + it.to,
          onclick: function () { startEdit(it); } },
        chip('repl'), h('span', { class: 'dict-text' }, h('span', { class: 'dict-from', text: it.from }), h('span', { class: 'dict-arrow', 'aria-hidden': 'true', text: '→' }), h('span', { class: 'dict-to', text: it.to })), UI.icon('edit'));
        li.append(main);
      } else {
        main = h('button', { type: 'button', class: 'row dict-main', id: rowId(it), 'aria-label': t('dict.row.term', { term: it.term }), title: it.term, onclick: function () { startEdit(it); } },
          chip('term'), h('span', { class: 'dict-text' }, h('span', { class: 'dict-from', text: it.term })));
        var x = UI.iconButton('close', t('dict.term.remove', { term: it.term }), function () { removeItem(it); }); x.id = 'dict-x-' + it.idx;
        li.append(main, x);
      }
      return li;
    }

    function renderList(focusId) {
      var all = items(), q = V.fold(query.trim());
      var shown = all.filter(function (it) {
        if (isEditing(it) || !q) return true;
        return V.fold(it.kind === 'repl' ? it.from + ' ' + it.to : it.term).indexOf(q) >= 0;
      });
      var kids = [addLi];
      shown.forEach(function (it) { kids.push(rowEl(it)); });
      if (!all.length) kids.push(h('li', {}, h('p', { class: 'muted empty', text: t('dict.empty') })));
      else if (!shown.length) kids.push(h('li', {}, h('p', { class: 'muted empty', text: t('dict.noResults') })));
      list.replaceChildren.apply(list, kids);
      count.textContent = q ? t('dict.count.filtered', { n: shown.length, total: all.length }) : t('dict.count', { total: all.length });
      if (focusId) { var f = root.querySelector('#' + CSS.escape(focusId)); if (f) f.focus(); }
      if (edit && edit.focusFirst) { edit.focusFirst = false; var i = edit.el.querySelector('input'); if (i) i.focus(); }
    }

    // ---------- edycja w miejscu ----------
    function startEdit(it) {
      if (edit) cancelEdit(true);
      var inFrom = F.input({ value: it.kind === 'repl' ? it.from : it.term, label: t(it.kind === 'repl' ? 'dict.add.orig' : 'dict.edit.term'), cls: 'dict-input' });
      var inTo = it.kind === 'repl' ? F.input({ value: it.to, label: t('dict.add.to'), cls: 'dict-input' }) : null;
      [inFrom, inTo].forEach(function (i) { if (i) i.setAttribute('data-zone', 'row'); });
      var ctls = inTo ? [inFrom, inTo] : [inFrom], err = F.errorSlot(ctls);
      var name = it.kind === 'repl' ? it.from : it.term;
      var okBtn = UI.button(t('dict.save'), { kind: 'primary', small: true, icon: 'check', onclick: function () { commitEdit(it, inFrom, inTo, err); } });
      var noBtn = UI.button(t('dict.cancel'), { small: true, onclick: function () { cancelEdit(); } });
      var delBtn = UI.button(t('dict.remove'), { kind: 'danger', small: true, icon: 'trash', onclick: function () { removeItem(it); } });
      delBtn.setAttribute('aria-label', t('dict.remove') + ': ' + name);
      var el = h('li', { class: 'dict-edit', 'data-kind': it.kind }, h('div', { class: 'dict-fields' }, chip(it.kind), inFrom,
        inTo ? [h('span', { class: 'dict-arrow', 'aria-hidden': 'true', text: '→' }), inTo] : null), h('div', { class: 'dict-edit-actions' }, okBtn, noBtn, delBtn), err.el);
      ctls.forEach(function (i) {
        i.addEventListener('input', function () { err.clear(); });
        i.addEventListener('keydown', function (e) {
          if (e.key === 'Enter' && !e.__pad) { e.preventDefault(); commitEdit(it, inFrom, inTo, err); }
          else if (e.key === 'Escape' && !e.__pad) { e.preventDefault(); e.stopPropagation(); cancelEdit(); }
        });
      });
      edit = { kind: it.kind, idx: it.idx, el: el, focusFirst: true };
      renderList();
    }
    function cancelEdit(quiet) {
      if (!edit) return;
      var id = rowId(edit); edit = null;
      if (!quiet) renderList(id);
    }
    function commitEdit(it, inFrom, inTo, err) {
      var a = inFrom.value.trim(), b = inTo ? inTo.value.trim() : '', e, ctl = inFrom;
      if (it.kind === 'repl') { e = V.replacementError(a, b, data.replacements, it.idx); if (e && e.field === 'to') ctl = inTo; }
      else e = V.termError(a, data.vocabulary, it.idx);
      if (e) return err.set(e.message, ctl), ctl.focus();
      var p;
      if (it.kind === 'repl') { var nr = clone(data.replacements); nr[it.idx] = [a, b]; p = save('replacements', nr); }
      else { var nt = data.vocabulary.slice(); nt[it.idx] = a; p = save('vocabulary', nt); }
      p.then(function (r) {
        if (!r.ok) return err.set(failText(r), inFrom);
        var id = rowId(it); edit = null; UI.toast(t('dict.saved')); renderList(id);
      });
    }
    function removeItem(it) {
      var name = it.kind === 'repl' ? it.from : it.term, p;
      edit = null;   // indeksy przesuwaja sie po usunieciu: niezapisana edycja (tego albo innego wiersza) jest porzucana
      if (it.kind === 'repl') p = save('replacements', clone(data.replacements).filter(function (x, i) { return i !== it.idx; }));
      else p = save('vocabulary', data.vocabulary.filter(function (x, i) { return i !== it.idx; }));
      p.then(function (r) {
        if (!r.ok) { UI.toast(failText(r)); return; }
        UI.toast(t('dict.removed', { x: name }));
        // fokus: wiersz, ktory zajal miejsce usunietego (indeksy w obrebie rodzaju przesunely sie), inaczej pole dodawania
        renderList(rowId({ kind: it.kind, idx: it.idx }));
        if (!root.contains(document.activeElement) || document.activeElement === document.body) aOrig.focus();
      });
    }

    // ---------- slowa wypelniajace ----------
    var fWord = F.input({ label: t('dict.fill.word'), placeholder: t('dict.fill.word.ph'), cls: 'dict-input' });
    fWord.setAttribute('data-zone', 'fill'); fWord.id = 'dict-fill-word';
    var fBtn = UI.button(t('dict.fill.add'), { kind: 'primary', icon: 'plus', id: 'dict-fill-btn', onclick: function () { commitFill(); } });
    var fErr = F.errorSlot([fWord]);
    fWord.addEventListener('input', function () { fErr.clear(); });
    fWord.addEventListener('keydown', function (e) { if (e.key === 'Enter' && !e.__pad) { e.preventDefault(); commitFill(); } });
    var chips = h('ul', { class: 'list dict-chips', 'aria-label': t('dict.fill.title') });
    function renderFill(focusIdx) {
      var ws = data.filler_words;
      chips.replaceChildren.apply(chips, ws.length ? ws.map(function (w, i) {
        return h('li', {}, h('button', { type: 'button', class: 'chip-btn dict-chip', id: 'dict-fw-' + i, 'aria-label': t('dict.fill.remove', { word: w }), title: w, onclick: function () { removeFiller(i); } },
          h('span', { text: w }), UI.icon('close')));
      }) : [h('li', { class: 'dict-chips-empty' }, h('p', { class: 'muted empty', text: t('dict.fill.empty') }))]);
      if (focusIdx != null) { var f = chips.querySelector('#dict-fw-' + Math.min(focusIdx, ws.length - 1)) || fWord; f.focus(); }
    }
    function commitFill() {
      var w = fWord.value.trim(), e = V.fillerError(w, data.filler_words);
      if (e) return fErr.set(e.message, fWord), fWord.focus();
      save('filler_words', data.filler_words.concat([w])).then(function (r) {
        if (!r.ok) return fErr.set(failText(r), fWord);
        fWord.value = ''; fErr.clear(); UI.toast(t('dict.fill.added', { word: w })); renderFill(); fWord.focus();
      });
    }
    function removeFiller(i) {
      var w = data.filler_words[i];
      save('filler_words', data.filler_words.filter(function (x, j) { return j !== i; })).then(function (r) {
        if (!r.ok) return UI.toast(failText(r));
        UI.toast(t('dict.removed', { x: w })); renderFill(i);
        if (!data.filler_words.length) fWord.focus();
      });
    }

    // ---------- skladanie ----------
    var warn = null;
    if (o.hasLlm && !o.hasLlm()) {
      warn = h('div', { class: 'card dict-warn', role: 'status' }, UI.icon('warn'), h('p', { text: t('dict.warn') }),
        UI.button(t('dict.warn.open'), { id: 'dict-open-modes', onclick: function () { if (o.onOpenModes) o.onOpenModes(); } }));
    }
    var mainSec = h('div', { class: 'dict-sec dict-sec-main' }, tools, list);
    var fillSec = h('div', { class: 'dict-sec dict-sec-fill' }, h('h3', { class: 'sub-title dict-sub', text: t('dict.fill.title') }), h('p', { class: 'muted dict-sub-hint', text: t('dict.fill.hint') }),
      h('ul', { class: 'list dict-fill-add' }, h('li', { class: 'dict-add' }, h('div', { class: 'dict-fields' }, fWord, fBtn), fErr.el)), chips);
    if (warn) root.append(warn);
    root.append(mainSec, fillSec);
    renderList(); renderFill();

    // klawiatura ekranowa zaslania dol okna: gdy pole jest edytowane (.pad-editing ustawia Keyboard/PadNav), pokaz tylko jego strefe, wiersz pol jest wtedy u gory
    var mo = new MutationObserver(function () {
      var ed = root.querySelector('.pad-editing'), zone = ed ? ed.getAttribute('data-zone') : null, gate = root.closest('.feature-gate');
      if (zone) root.dataset.typing = zone; else delete root.dataset.typing;
      if (gate) gate.classList.toggle('dict-typing', !!zone);
    });
    mo.observe(root, { subtree: true, attributes: true, attributeFilter: ['class'] });

    return { el: root, refresh: function () { renderList(); renderFill(); } };
  }

  window.Dict = { create: create };
})();
