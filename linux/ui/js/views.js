// Start screen (TASK-52) + shared helpers. History/Modes/Settings: view-history.js, view-modes.js, view-settings.js (TASK-53/54).
(function () {
  var h = UI.h, t = I18n.t;

  function header(title, extra) { return h('div', { class: 'screen-header' }, h('h1', { class: 'screen-title', text: title }), extra); }

  // ---------- Start ----------
  function Start() {
    var root = h('section', { class: 'screen screen-start', 'aria-labelledby': 'start-h' });
    var offs = [];
    var stateEl = h('span', { class: 'rec-state', role: 'status', text: t('state.idle') });
    var dot = h('span', { class: 'rec-dot', 'aria-hidden': 'true' });
    var wv = RecUI.wave();
    var timeEl = h('span', { class: 'rec-time', 'aria-hidden': 'true', text: '0:00' }), tm = RecUI.timer(timeEl);
    var live = h('p', { class: 'live-text muted', 'aria-live': 'off', text: t('start.live.empty') });
    var recBtn = UI.button(t('start.record'), { kind: 'primary', icon: 'mic', id: 'rec-btn' });
    var cancelBtn = UI.button(t('start.cancel'), { kind: 'ghost' }); cancelBtn.hidden = true;
    var shortcut = h('p', { class: 'muted shortcut-hint' });
    // TASK-65.1: the window as a service interface — without a running service or without the ctl queue the Nagrywaj (Record) button is hidden with an explanation
    var svcHint = h('p', { class: 'muted svc-hint' }); svcHint.hidden = true;
    var canRecord = true, curState = 'idle';
    var devRow = Bridge.kind === 'mock' ? h('div', { class: 'hero-actions dev-row', role: 'group', 'aria-label': t('start.dev') },
      h('span', { class: 'label', text: t('start.dev') }),
      UI.button(t('start.dev.cycle'), { small: true, onclick: function () { window.MockBackend.simulate('cycle'); } }),
      UI.button(t('start.dev.error'), { small: true, onclick: function () { window.MockBackend.simulate('error'); } }),
      h('a', { class: 'btn btn-sm btn-ghost', href: 'recorder.html?demo=1', target: '_blank', text: t('start.openPanel') })) : null;
    // Deck (TASK-66.1): left column = a sentence, the card in one row, a shortcut hint; on the right the recent list at full height.
    // Desktop stays with the layout from TASK-59.1.
    var deck = !!(window.Deck && Deck.on);
    var rec, liveBox = null, modeChip = h('span', { class: 'chip', id: 'mode-chip' });
    var errText = h('p', { class: 'err-text' }), errCard = h('div', { class: 'card start-error', role: 'alert' }, errText); errCard.hidden = true;
    if (deck) {
      liveBox = h('div', { class: 'rec-live' }, wv.el, live); liveBox.hidden = true;   // live text and the waveform only during recording
      rec = h('div', { class: 'card recorder', 'data-state': 'idle' },
        h('div', { class: 'rec-row' }, h('div', { class: 'rec-head' }, dot, h('strong', {}, stateEl), timeEl), h('div', { class: 'hero-actions' }, cancelBtn, recBtn)),
        liveBox, svcHint);
    } else {
      rec = h('div', { class: 'card recorder', 'data-state': 'idle' },
        h('div', { class: 'rec-head' }, dot, h('strong', {}, stateEl), timeEl, modeChip),
        wv.el, live, h('div', { class: 'hero-actions' }, recBtn, cancelBtn), svcHint, shortcut, devRow);
    }
    var wordsHl = h('span', { class: 'hl', text: '…' });
    var stats = { entries: h('div', { class: 'stat-value', text: '–' }), words: h('div', { class: 'stat-value', text: '–' }), saved: h('div', { class: 'stat-value', text: '–' }) };
    var recent = h('ul', { class: 'list', 'aria-label': t('start.recent') });
    var recentHead = h('div', { class: 'section-head' }, h('h2', { class: 'section-title', text: t('start.recent') }),
      UI.button(t('start.recent.all'), { kind: 'ghost', small: true, onclick: function () { App.show('history', false); } }));

    if (deck) {
      // header = just the sentence (no intro and perforation), no statistics
      root.append(
        h('div', { class: 'start-main' }, h('div', { class: 'hero' }, h('h2', { id: 'start-h' }, t('start.hero.prefix') + ' ', wordsHl)), rec,
          h('div', { class: 'rec-caption' }, modeChip), errCard, devRow),   // the service shortcut is in the cheat sheet (≡ held), not under the card
        h('div', { class: 'start-recent' }, recentHead, recent));
    } else {
      root.append(
        h('div', { class: 'hero' }, h('h2', { id: 'start-h' }, t('start.hero.prefix') + ' ', wordsHl), h('p', { text: t('start.hero.sub') }), h('hr', { class: 'perforation' })),
        rec,
        h('div', { class: 'grid-3 start-stats' },
          h('div', { class: 'card' }, h('div', { class: 'label', text: t('start.stats.entries') }), stats.entries),
          h('div', { class: 'card' }, h('div', { class: 'label', text: t('start.stats.words') }), stats.words),
          h('div', { class: 'card' }, h('div', { class: 'label', text: t('start.stats.saved') }), stats.saved)),
        h('div', { class: 'start-recent' }, recentHead, recent));
    }

    function setState(s) {
      curState = s; rec.dataset.state = s; stateEl.textContent = (window.Service && Service.stateLabel(s)) || t('state.' + s);
      var on = s === 'recording';
      recBtn.querySelector('span').textContent = on ? t('start.stop') : t('start.record');
      recBtn.replaceChild(UI.icon(on ? 'stop' : 'mic'), recBtn.querySelector('svg'));
      recBtn.disabled = s === 'processing'; recBtn.hidden = !canRecord; cancelBtn.hidden = !on || !canRecord;
      timeEl.hidden = !on; wv.setActive(on);
      if (on) tm.start(); else tm.stop();
      live.classList.remove('is-error');
      if (liveBox) liveBox.hidden = !on;
      if (deck && on) errCard.hidden = true;   // a new recording clears the old error
      if (s === 'recording') live.textContent = '';
      if (s === 'error') live.textContent = '';
      if (s === 'idle' && !live.textContent) live.textContent = t('start.live.empty');
    }
    recBtn.addEventListener('click', function () { Bridge.getState().then(function (s) { return s.state === 'recording' ? Bridge.stopRecording() : Bridge.startRecording(); }); });
    cancelBtn.addEventListener('click', function () { Bridge.cancelRecording(); });
    offs.push(Bridge.on('state', function (p) { setState(p.state); }));
    if (window.Service) offs.push(Service.on(function (svc) {
      var iface = svc && svc.interface, stopped = iface && !svc.running;
      canRecord = !iface || (svc.running && svc.control);
      var banner = deck && stopped;   // Deck: the stopped-service message is in the banner above the screen
      svcHint.hidden = canRecord || banner; svcHint.textContent = canRecord ? '' : t(stopped ? 'start.service.stopped' : 'start.service.noControl');
      rec.dataset.service = iface ? (svc.running ? 'running' : 'stopped') : '';
      setState(curState);
    }));
    offs.push(Bridge.on('live_text', function (p) { live.textContent = p.text; live.classList.remove('muted'); }));
    offs.push(Bridge.on('level', function (p) { wv.setLevel(p.rms); }));
    offs.push(Bridge.on('result', function (p) { live.textContent = p.final; errCard.hidden = true; refresh(); }));
    offs.push(Bridge.on('error', function (p) {
      // Deck: an error is a separate card (a toast is unnecessary, since the screen is on top); desktop as before in the preview field
      if (deck) { errText.textContent = p.message; errCard.hidden = false; return; }
      live.textContent = p.message; live.classList.remove('muted'); live.classList.add('is-error'); UI.toast(p.message);
    }));
    Bridge.getConfig().then(function (c) {
      // the label is computed in the core from the real backend (pad -> gamepad buttons, TASK-65.3); no guessing in JS
      var keys = c.hotkey_label != null ? c.hotkey_label : (c.hotkey || '').replace(/\+/g, ' + ');
      shortcut.textContent = c.hotkey_kind === 'none' ? keys
        : keys ? t('start.shortcut') + ': ' + t(c.hotkey_mode === 'toggle' ? 'start.shortcut.toggle' : 'start.shortcut.ptt', { keys: keys }) : '';
      shortcut.dataset.kind = c.hotkey_kind || '';
    });
    Bridge.getState().then(function (s) { setState(s.state); });

    function refresh() {
      Promise.all([deck ? 0 : Bridge.historyCount(''), Bridge.historyList({ offset: 0, limit: 1000 }), Bridge.listModes()]).then(function (r) {
        var items = UI.asList(r[1]), today = new Date().toDateString(), modeNames = {};
        r[2].modes.forEach(function (m) { modeNames[m.id] = m.name; });
        var total = items.reduce(function (a, e) { return a + UI.words(e.final_text); }, 0);
        var todayW = items.filter(function (e) { return new Date(e.time).toDateString() === today; }).reduce(function (a, e) { return a + UI.words(e.final_text); }, 0);
        var secs = items.reduce(function (a, e) { return a + (e.duration_secs || 0); }, 0);
        var typingSecs = total / 40 * 60;   // assumption: typing at 40 words/min
        var saved = Math.max(0, Math.round((typingSecs - secs) / 60));
        wordsHl.textContent = t('start.hero.words', { n: todayW.toLocaleString('pl-PL') });
        if (!deck) { stats.entries.textContent = r[0]; stats.words.textContent = total.toLocaleString('pl-PL'); stats.saved.textContent = saved + ' min'; }
        var def = r[2].modes.filter(function (m) { return m.id === r[2].default_mode; })[0];
        modeChip.textContent = t('start.mode') + ': ' + (def ? def.name : '–');
        recent.replaceChildren.apply(recent, items.length ? items.slice(0, deck ? 4 : 5).map(function (e) {   // Deck: 4 rows of 2 lines, no mode chip
          return h('li', {}, h('button', { type: 'button', class: 'row', title: t('history.copy'), onclick: function () { copy(e.final_text); } },
            h('span', { class: 'row-meta', text: UI.fmtTime(e.time) }), h('span', { class: 'row-main row-title', text: e.final_text }), deck ? null : h('span', { class: 'chip', text: modeNames[e.mode] || '–' }), UI.icon('copy')));
        }) : [h('li', {}, h('p', { class: 'muted empty', text: t('start.recent.empty') }))]);
      });
    }
    refresh();
    root.destroy = function () { offs.forEach(function (f) { f(); }); };
    return root;
  }

  function copy(text) { UI.copy(text); }

  window.Views = window.Views || {};
  window.Views.start = Start;   // History, Modes, Settings: view-history.js, view-modes.js, view-settings.js
})();
