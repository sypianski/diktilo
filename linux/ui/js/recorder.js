// Panel nagrywania (mini) – strona recorder.html, docelowo osobne okno Tauri (TASK-55). Dane wylacznie z Bridge:
// zdarzenia state / live_text / level / result / error + get_config (chipy) + list_modes (nazwa trybu).
// Parametry URL (tylko do podgladu): ?demo=1 petla cyklu, ?controls=0 ukrywa narzedzia MOCK, ?theme=light|dark.
(function () {
  var h = UI.h, t = I18n.t, q = new URLSearchParams(location.search);
  var HIDE_AFTER_IDLE_MS = 0;

  I18n.load('pl').then(function () {
    if (q.get('theme') === 'light' || q.get('theme') === 'dark') document.documentElement.dataset.theme = q.get('theme');
    build();
  });

  function build() {
    var stage = document.getElementById('stage'), announce = document.getElementById('announce');
    var wv = RecUI.wave();
    var timeEl = h('span', { class: 'rec-time', 'aria-hidden': 'true', text: '0:00' });
    var tm = RecUI.timer(timeEl);
    var btn = h('button', { type: 'button', class: 'rec-btn', 'data-tauri-drag-region': null },
      h('span', { class: 'mark' }),
      svgSpin(), UI.icon('check'));
    btn.lastChild.classList.add('tick');
    var statusLabel = h('span', { class: 'rec-status-label' });
    var dots = h('span', { class: 'rec-dots', 'aria-hidden': 'true' }, [0, 1, 2, 3, 4].map(function () { return h('i'); }));
    var status = h('div', { class: 'rec-status' }, statusLabel, dots);
    var modeEl = h('span', { class: 'rec-mode', role: 'img', 'aria-label': t('rec.mode', { name: '–' }) }, UI.icon('receipt'));
    var center = h('div', { class: 'rec-center' }, wv.el, status);
    var bar = h('div', { class: 'rec-bar', 'data-tauri-drag-region': '' },
      h('div', { class: 'rec-left' }, btn, timeEl), center, h('div', { class: 'rec-right' }, modeEl));
    var liveEl = h('div', { class: 'rec-live' }), liveRule = h('hr', { class: 'rec-rule' });
    var hudRule = h('hr', { class: 'rec-rule' }), hud = h('div', { class: 'rec-hud' });
    var panel = h('div', { class: 'rec-panel is-hidden', role: 'group', 'aria-label': t('rec.panel'), 'data-state': 'idle' },
      liveEl, liveRule, bar, hudRule, hud);
    stage.appendChild(panel);

    var chips = [], lastText = '', resultInfo = null, errMsg = '', demoTimer = 0, cur = 'init';

    Bridge.getConfig().then(function (c) {
      chips = c.finish_chips || [];
      renderHud();
      return Bridge.listModes().then(function (f) {
        var m = f.modes.filter(function (x) { return x.id === f.default_mode; })[0] || f.modes[0];
        if (m) modeEl.setAttribute('aria-label', t('rec.mode', { name: m.name })), modeEl.title = m.name;
      });
    });

    function svgSpin() {
      var ns = 'http://www.w3.org/2000/svg', s = document.createElementNS(ns, 'svg'), p = document.createElementNS(ns, 'path');
      s.setAttribute('viewBox', '0 0 24 24'); s.setAttribute('class', 'spin'); s.setAttribute('aria-hidden', 'true');
      p.setAttribute('d', 'M12 4a8 8 0 1 0 8 8'); p.setAttribute('fill', 'none'); p.setAttribute('stroke', 'currentColor');
      p.setAttribute('stroke-width', '2.4'); p.setAttribute('stroke-linecap', 'round'); s.appendChild(p); return s;
    }

    function renderHud() {
      var list = null;
      if (cur === 'recording' && chips.length) {
        list = h('ul', { class: 'hud-chips', 'aria-label': t('rec.chips') }, RecUI.chips(chips));
      } else if (cur === 'done') {
        var info = resultInfo ? t('rec.done.info', { n: UI.words(resultInfo.final), s: (resultInfo.duration_s || 0).toLocaleString('pl-PL', { maximumFractionDigits: 1 }) }) : t('rec.done.saved');
        list = h('div', { class: 'hud-msg' }, UI.icon('check'), h('span', { text: info }));
      } else if (cur === 'error') {
        list = h('div', { class: 'hud-msg', role: 'alert' }, UI.icon('warn'), h('span', { text: errMsg || t('rec.error.generic') }));
      }
      hud.replaceChildren.apply(hud, list ? [list] : []);
      hud.hidden = hudRule.hidden = !list;
    }

    var dotIv = 0, dotPos = 0;
    function dotsRun(on) {
      clearInterval(dotIv); dotIv = 0;
      var els = dots.children;
      if (!on) return;
      function paint(n) { for (var i = 0; i < els.length; i++) els[i].classList.toggle('on', i <= n); }
      if (RecUI.reduced()) { paint(els.length); return; }     // bez animacji: wszystkie kropki stale
      dotPos = 0; paint(0);
      dotIv = setInterval(function () { dotPos = (dotPos + 1) % (els.length + 2); paint(dotPos > els.length ? -1 : dotPos); }, 180);
    }

    function apply(s) {
      var prev = cur; cur = s; panel.dataset.state = s;
      var live = (s === 'recording' && lastText) || (s === 'done' && resultInfo && resultInfo.final) || '';
      var wide = s === 'recording' || s === 'done' || s === 'error';
      panel.classList.toggle('is-wide', wide);
      panel.classList.toggle('is-hidden', s === 'idle');
      liveEl.textContent = live; liveEl.hidden = liveRule.hidden = !live;
      wv.el.hidden = s !== 'recording'; timeEl.hidden = s !== 'recording'; status.hidden = s === 'recording';
      wv.setActive(s === 'recording');
      if (s !== prev) { if (s === 'recording') tm.start(); else if (s === 'idle') tm.reset(); else tm.stop(); }
      statusLabel.textContent = s === 'processing' ? t('rec.processing') : s === 'done' ? t('state.done') : s === 'error' ? t('state.error') : '';
      dotsRun(s === 'processing');
      var label = s === 'recording' ? t('start.stop') : s === 'processing' ? t('rec.processing') : s === 'error' ? t('rec.retry') : s === 'done' ? t('state.done') : t('start.record');
      btn.setAttribute('aria-label', label); btn.title = label; btn.disabled = s === 'processing' || s === 'done';
      renderHud();
      announce.textContent = ({
        recording: t('rec.say.recording'), processing: t('rec.say.processing'),
        done: t('rec.say.done', { text: (resultInfo && resultInfo.final) || '' }),
        error: t('rec.say.error', { msg: errMsg || t('rec.error.generic') }), idle: ''
      })[s];
      if (s === 'idle') { lastText = ''; resultInfo = null; errMsg = ''; if (q.get('demo') === '1' && Bridge.kind === 'mock') { clearTimeout(demoTimer); demoTimer = setTimeout(function () { window.MockBackend.simulate('cycle'); }, 1500); } }
    }

    btn.addEventListener('click', function () {
      if (cur === 'recording') Bridge.stopRecording(); else if (cur === 'idle' || cur === 'error') Bridge.startRecording();
    });
    document.addEventListener('keydown', function (e) { if (e.key === 'Escape' && cur === 'recording') Bridge.cancelRecording(); });

    Bridge.on('level', function (p) { wv.setLevel(p.rms); });
    Bridge.on('live_text', function (p) { lastText = p.text || ''; if (cur === 'recording') apply('recording'); });
    Bridge.on('result', function (p) { resultInfo = p; });
    Bridge.on('error', function (p) { errMsg = (p && p.message) || ''; if (cur === 'error') renderHud(); });
    Bridge.on('state', function (p) { if (p.state === 'recording') { lastText = ''; resultInfo = null; errMsg = ''; } apply(p.state); });
    Bridge.getState().then(function (s) { apply(s.state); });

    if (Bridge.kind === 'mock' && q.get('controls') !== '0') {
      var M = window.MockBackend;
      document.body.appendChild(h('div', { class: 'rec-dev', role: 'group', 'aria-label': t('rec.dev') },
        h('b', { text: t('rec.dev') }),
        UI.button(t('rec.dev.cycle'), { small: true, onclick: function () { M.simulate('cycle'); } }),
        UI.button(t('rec.dev.error'), { small: true, onclick: function () { M.simulate('error'); } }),
        UI.button(t('start.cancel'), { small: true, onclick: function () { Bridge.cancelRecording(); } })));
    }
    if (q.get('demo') === '1' && Bridge.kind === 'mock') window.MockBackend.simulate('cycle');
    window.RecorderPanel = { panel: panel };
  }
})();
