// diktilo service status bar (TASK-65.1/65.4) in the sidebar's #status-slot.
// A window without its own daemon (interface-only mode, or another daemon is running) is an interface of the systemd service:
// it shows running/not running/recording/recognising, a "Uruchom usluge" (Start the service) button and the state of applying settings changes.
// With its own daemon (desktop as before) the slot stays empty.
(function () {
  var h = UI.h, t = I18n.t;
  var status = null, subs = [];

  // service state label key
  function key(s) {
    if (!s.running) return s.starting ? 'service.starting' : 'service.stopped';
    return 'service.activity.' + s.activity;
  }
  function applyText(s) {
    switch (s.apply) {
      case 'waiting': return (s.activity === 'recording' || s.activity === 'processing') ? t('service.apply.afterRecording') : t('service.apply.waiting');
      case 'applying': return t('service.apply.applying');
      case 'applied': return t('service.apply.applied');
      case 'failed': return t('service.apply.failed') + (s.apply_message ? ': ' + s.apply_message : '');
      case 'manual': return s.apply_message || t('service.apply.manual');
      default: return '';
    }
  }

  // Deck: the 96 px bar fits only a dot and one word; the full message and the button are a banner above the content of every screen (TASK-66, 7a).
  var deck = !!(window.Deck && Deck.on), banner = null;
  function bannerEl() { if (!banner) { banner = h('div', { class: 'svc-banner', id: 'svc-banner', role: 'status', 'aria-live': 'polite', hidden: true }); } return banner; }
  function shortKey(s) {
    if (!s.running) return s.starting ? 'starting' : 'stopped';
    return ['recording', 'processing', 'done', 'error'].indexOf(s.activity) >= 0 ? s.activity : 'idle';
  }

  function render() {
    var slot = document.getElementById('status-slot');
    if (!slot) return;
    var s = status, bn = deck ? bannerEl() : null;
    if (!s || !s.interface) { slot.replaceChildren(); slot.removeAttribute('data-service'); slot.removeAttribute('title'); if (bn) { bn.replaceChildren(); bn.hidden = true; } return; }
    var dot = s.running ? (s.activity === 'recording' ? 'recording' : s.activity === 'processing' ? 'processing' : s.activity === 'error' ? 'error' : 'running') : (s.starting ? 'starting' : 'stopped');
    slot.dataset.service = dot;
    var ap = applyText(s);
    if (deck) {
      slot.title = t(key(s));
      slot.replaceChildren(h('div', { class: 'svc-head' }, h('span', { class: 'svc-dot', 'aria-hidden': 'true' }), h('strong', { class: 'svc-label', text: t('service.short.' + shortKey(s)) })));
      var text = [];
      if (!s.running && !s.starting) text.push(h('strong', { text: t(key(s)) }), h('p', { class: 'svc-msg', text: s.message || t('service.stopped.hint') }));
      else if (s.starting) text.push(h('strong', { text: t(key(s)) }));
      else if (s.message) text.push(h('p', { class: 'svc-msg is-error', text: s.message }));
      if (ap) text.push(h('p', { class: 'svc-apply', 'data-apply': s.apply, text: ap }));
      var kids = [h('div', { class: 'svc-banner-text' }, text)];
      if (!s.running && !s.starting) kids.push(h('button', { type: 'button', class: 'btn btn-primary', id: 'svc-start', 'data-autofocus': '', onclick: start }, h('span', { text: t('service.start') })));
      bn.dataset.service = dot; bn.hidden = !text.length;
      bn.replaceChildren.apply(bn, text.length ? kids : []);
      return;
    }
    var parts = [h('div', { class: 'svc-head' }, h('span', { class: 'svc-dot', 'aria-hidden': 'true' }),
      h('strong', { class: 'svc-label', text: t(key(s)) }))];
    if (!s.running && !s.starting) {
      parts.push(h('p', { class: 'svc-msg muted', text: s.message || t('service.stopped.hint') }));
      parts.push(UI.button(t('service.start'), { kind: 'primary', small: true, id: 'svc-start', onclick: start }));
    } else if (s.message) {
      parts.push(h('p', { class: 'svc-msg is-error', text: s.message }));
    }
    if (ap) parts.push(h('p', { class: 'svc-apply', 'data-apply': s.apply, text: ap }));
    slot.replaceChildren.apply(slot, parts);
  }

  function set(s) { status = s; render(); subs.slice().forEach(function (f) { try { f(s); } catch (e) { console.error(e); } }); }

  function start() {
    var b = document.getElementById('svc-start'); if (b) b.disabled = true;
    Bridge.startService().then(set, function (e) {
      UI.toast((e && (e.detail || e.message)) || t('service.start.failed'));
      if (b) b.disabled = false;
    });
  }

  Bridge.on('service', set);
  Bridge.getService().then(set, function () { /* old core without get_service: no bar */ });

  window.Service = {
    get: function () { return status; },
    render: render,
    bannerEl: bannerEl,
    // change subscription; returns an unregistering function
    on: function (f) { subs.push(f); if (status) f(status); return function () { subs = subs.filter(function (x) { return x !== f; }); }; },
    // recording state label in interface mode (without a false "Gotowy" (Ready) when the service is not running)
    stateLabel: function (state) {
      var s = status;
      if (!s || !s.interface) return null;
      if (!s.running) return t(s.starting ? 'service.starting' : 'service.stopped');
      if (state === 'idle') return t('service.activity.idle');
      return null;
    }
  };
})();
