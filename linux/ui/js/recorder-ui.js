// Wspolne klocki nagrywania: fala poziomu, licznik czasu, chipy zakonczen. Uzywane przez ekran Start i recorder.html.
// Fala odtwarza AudioVisualizer.swift (15 slupkow 3 px, odstep 2, wysokosc 4..28, przesuniecie fazy 0.4, wzmocnienie srodka).
// Przy prefers-reduced-motion fala staje sie statycznym wskaznikiem (pasek poziomu, bez animacji).
(function () {
  var BARS = 15, MIN_H = 4, MAX_H = 28;
  var mq = window.matchMedia ? window.matchMedia('(prefers-reduced-motion: reduce)') : null;
  function reduced() { return !!(mq && mq.matches); }

  function wave() {
    var h = UI.h, bars = [], i;
    var barsBox = h('span', { class: 'wave-bars', 'aria-hidden': 'true' });
    for (i = 0; i < BARS; i++) { var b = h('i'); bars.push(b); barsBox.appendChild(b); }
    var fill = h('i'); var level = h('span', { class: 'wave-level', 'aria-hidden': 'true' }, fill);
    var el = h('div', { class: 'wave', role: 'meter', 'aria-label': t('start.level'), 'aria-valuemin': '0', 'aria-valuemax': '100', 'aria-valuenow': '0' }, barsBox, level);
    var target = 0, amp = 0, active = false, raf = 0, lastAria = -1;

    function paintStatic() {
      var pct = Math.round(Math.max(0, Math.min(1, target)) * 100);
      fill.style.width = pct + '%';
    }
    function frame(ts) {
      raf = 0;
      var a = Math.pow(Math.max(0, Math.min(1, target)), 0.7);
      amp += (a - amp) * (a > amp ? 0.5 : 0.18);               // szybkie narastanie, wolniejsze opadanie
      for (var k = 0; k < BARS; k++) {
        var wv = Math.sin(ts / 1000 * 8 + k * 0.4) * 0.5 + 0.5;
        var boost = 1 - (Math.abs(k - BARS / 2) / (BARS / 2)) * 0.4;
        bars[k].style.height = Math.max(MIN_H, MIN_H + amp * wv * boost * (MAX_H - MIN_H)).toFixed(1) + 'px';
      }
      if (active && !reduced()) raf = requestAnimationFrame(frame);
    }
    function render() {
      el.classList.toggle('is-static', reduced());
      el.classList.toggle('is-active', active);
      if (reduced() || !active) {
        if (raf) { cancelAnimationFrame(raf); raf = 0; }
        bars.forEach(function (x) { x.style.height = MIN_H + 'px'; });
        amp = 0; paintStatic();
      } else if (!raf) raf = requestAnimationFrame(frame);
    }
    if (mq && mq.addEventListener) mq.addEventListener('change', render);
    render();
    return {
      el: el,
      setActive: function (v) { active = !!v; if (!active) target = 0; render(); },
      setLevel: function (rms) {
        target = Math.max(0, Math.min(1, Number(rms) || 0));
        var v = Math.round(target * 100);
        if (v !== lastAria) { lastAria = v; el.setAttribute('aria-valuenow', v); }
        if (reduced()) paintStatic();
      }
    };
  }

  // licznik czasu m:ss (od momentu przejscia w 'recording')
  function timer(node) {
    var t0 = 0, iv = 0;
    function fmt(ms) { var s = Math.floor(ms / 1000); return Math.floor(s / 60) + ':' + String(s % 60).padStart(2, '0'); }
    function tick() { node.textContent = fmt(Date.now() - t0); }
    return {
      start: function () { t0 = Date.now(); tick(); clearInterval(iv); iv = setInterval(tick, 250); },
      stop: function () { clearInterval(iv); iv = 0; },
      reset: function () { clearInterval(iv); iv = 0; node.textContent = '0:00'; },
      fmt: fmt
    };
  }

  // chipy skrotow zakonczen: {icon, keys, label}; keys to etykiety Ctrl/Alt/Super (nie symbole macOS)
  function chips(items) {
    var h = UI.h;
    return (items || []).slice(0, 6).map(function (c) {
      return h('li', { class: 'hud-chip', title: c.label + ': ' + c.keys },
        UI.icon(c.icon || 'check'), h('span', { class: 'visually-hidden', text: c.label + ': ' }), h('span', { class: 'hud-keys', text: c.keys.replace(/\+/g, '+') }));
    });
  }

  function t(k, v) { return I18n.t(k, v); }
  window.RecUI = { wave: wave, timer: timer, chips: chips, reduced: reduced };
})();
