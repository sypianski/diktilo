// Gamepad handling in Deck mode (TASK-65.6). A single focus module for the whole window; works only under :root.deck (desktop unchanged).
// Abstract actions: up/down/left/right, activate (A), back (B), prevScreen/nextScreen (L1/R1), prevPage/nextPage (L2/R2).
// Sources (all go through the same path):
//  - keyboard: arrows, Enter/Space = A, Escape/Backspace = B, Q/E or [ ] = L1/R1, PageUp/PageDown = L2/R2;
//  - WebView Gamepad API (navigator.getGamepads, standard mapping): a requestAnimationFrame loop only when the window is visible and focused;
//  - a future core event `nav` {action} (PadNav.connectCore(); nobody emits it today).
// A on a text field opens the shared on-screen keyboard (js/keyboard.js); while it is open, all actions go to it.
// X/Y (delete/space) exist only for the on-screen keyboard - outside it they do nothing.
// PadNav.dispatch(action) sends a synthetic keydown with the action's key to the focused element: first the views handle it
// (History list, mode editor Escape, PageUp/PageDown in Deck.paged), and only when nobody called preventDefault - this module.
// The gamepad does NOT use View/Steam/L3/R3 (8/16/10/11): those are service buttons (recording, feedback) - see linux/CLAUDE.md. Menu (9) only when held
// without View = the shortcut cheat sheet (js/sciagawka.js); a short Menu and View + Menu (service dictation) are skipped by the window.
(function () {
  var root = document.documentElement, on = root.classList.contains('deck');
  var ACTIONS = ['up', 'down', 'left', 'right', 'activate', 'back', 'prevScreen', 'nextScreen', 'prevPage', 'nextPage'];
  var KB_ONLY = ['delete', 'space'];   // X, Y: only with the on-screen keyboard open
  var state = { editing: null, picker: null, looping: false, polls: 0, pads: {}, last: null };
  if (!on) {   // desktop: no listeners and no gamepad loop
    window.PadNav = { on: false, ACTIONS: ACTIONS, state: state, dispatch: function () { return false; }, closePicker: function () {}, fromCore: function () {}, connectCore: function () { return function () {}; } };
    return;
  }
  var h = UI.h, t = I18n.t;
  var KEY_OF = { up: 'ArrowUp', down: 'ArrowDown', left: 'ArrowLeft', right: 'ArrowRight', activate: 'Enter', back: 'Escape',
    prevPage: 'PageUp', nextPage: 'PageDown', prevScreen: '[', nextScreen: ']' };
  var ACTION_OF = { ArrowUp: 'up', ArrowDown: 'down', ArrowLeft: 'left', ArrowRight: 'right', Enter: 'activate', ' ': 'activate',
    Escape: 'back', Backspace: 'back', PageUp: 'prevPage', PageDown: 'nextPage', '[': 'prevScreen', ']': 'nextScreen', q: 'prevScreen', Q: 'prevScreen', e: 'nextScreen', E: 'nextScreen' };
  var DIRS = { up: [0, -1], down: [0, 1], left: [-1, 0], right: [1, 0] };
  var BEAM = 100000;
  // .sciag-hint (the „≡ przytrzymane: skróty” (≡ held: shortcuts) caption in the corner) is not a focus target: the cheat sheet is opened by a ≡ hold or by touch
  var FOCUSABLE = 'button:not([disabled]):not(.sciag-hint), a[href], input:not([disabled]):not([type="hidden"]), select:not([disabled]), textarea:not([disabled]), [tabindex]:not([tabindex="-1"]), [role="option"], [role="tab"]';
  // first sensible element of the screen (in this order), otherwise the first one visible in the content
  var FIRST = ['.pad-picker [aria-selected="true"]', '#main [data-autofocus]', '#rec-btn:not([hidden])', '#main .hrow[aria-selected="true"]', '#main .hrow[tabindex="0"]', '#main .deck-tab[aria-selected="true"]'];

  function kbOpen() { return !!(window.Keyboard && Keyboard.isOpen()); }
  function isText(el) { return !!el && !el.readOnly && (el.tagName === 'TEXTAREA' || (el.tagName === 'INPUT' && /^(text|search|url|password|email|number|tel)$/.test(el.type))); }
  // visible on screen: non-zero size, outside [hidden], in the window and fully within its clipping window (Deck.paged page, History list)
  function shown(el) {
    if (!el || !el.isConnected || el.closest('[hidden]')) return false;
    var r = el.getBoundingClientRect();
    if (r.width <= 0 || r.height <= 0 || r.right > innerWidth + 1 || r.bottom > innerHeight + 1 || r.left < -1 || r.top < -1) return false;
    var clip = el.parentElement && el.parentElement.closest('.deck-view, .hist-scroll, .deck-text-frame');
    if (clip) { var v = clip.getBoundingClientRect(); if (r.top < v.top - 1 || r.bottom > v.bottom + 1) return false; }
    return getComputedStyle(el).visibility !== 'hidden';
  }
  function scope() { return state.picker ? state.picker.el : document.getElementById('app'); }
  function candidates(within) { return Array.prototype.filter.call((within || scope()).querySelectorAll(FOCUSABLE), shown); }
  function current() { var a = document.activeElement; return a && a !== document.body && a.id !== 'main' && shown(a) ? a : null; }
  function focus(el) { if (el) { el.focus({ preventScroll: true }); root.classList.add('padnav'); } return !!el; }
  function focusFirst() {
    var main = document.getElementById('main');
    for (var i = 0; i < FIRST.length; i++) { var el = document.querySelector(FIRST[i]); if (el && shown(el) && scope().contains(el)) return focus(el); }
    var c = candidates(state.picker ? null : main); if (c.length) return focus(c[0]);
    return focus(document.querySelector('.nav-item[aria-selected="true"]'));
  }
  // after a screen change the content arrives asynchronously (data from the bridge): wait a few frames for an element from FIRST
  function settle(frames) {
    var n = frames || 30;
    (function tick() {
      if (current() && !document.querySelector('.nav-item:focus')) return;
      var main = document.getElementById('main');
      for (var i = 0; i < FIRST.length; i++) { var el = document.querySelector(FIRST[i]); if (el && shown(el)) return focus(el); }
      if (--n <= 0) return focusFirst();
      requestAnimationFrame(tick);
    })();
  }

  // ---------- spatial focus ----------
  // A candidate must lie in the direction (centre farther by > 1 px and the far edge farther). First the "beam": candidates whose cross-axis
  // projection overlaps the focused element (the same row/column, e.g. the sidebar column), only then the rest (BEAM).
  // Score = edge gap along the axis + 3 x gap of the cross-axis projections + 0.3 x difference of the cross-axis centres (breaks ties).
  function move(dir) {
    var a = current(); if (!a) return focusFirst();
    var d = DIRS[dir], f = a.getBoundingClientRect(), best = null, bs = Infinity;
    var fc = [f.left + f.width / 2, f.top + f.height / 2];
    // the sidebar vertically is a closed column: from the last item downwards we do not escape into the content (this used to be prevented by
    // the legend bar under the content; without it a button at the bottom of the content lay "below" Settings)
    var side = d[1] && a.closest('.sidebar');
    candidates(side || null).forEach(function (el) {
      if (el === a || el.contains(a) || a.contains(el)) return;
      var r = el.getBoundingClientRect(), c = [r.left + r.width / 2, r.top + r.height / 2], s;
      if (d[0]) {
        if ((c[0] - fc[0]) * d[0] <= 1 || (d[0] > 0 ? r.right <= f.right : r.left >= f.left)) return;
        var gx = d[0] > 0 ? r.left - f.right : f.left - r.right, oy = Math.max(0, Math.max(r.top, f.top) - Math.min(r.bottom, f.bottom));
        s = (oy > 0 ? BEAM : 0) + Math.max(0, gx) + 3 * oy + 0.3 * Math.abs(c[1] - fc[1]);
      } else {
        if ((c[1] - fc[1]) * d[1] <= 1 || (d[1] > 0 ? r.bottom <= f.bottom : r.top >= f.top)) return;
        var gy = d[1] > 0 ? r.top - f.bottom : f.top - r.bottom, ox = Math.max(0, Math.max(r.left, f.left) - Math.min(r.right, f.right));
        s = (ox > 0 ? BEAM : 0) + Math.max(0, gy) + 3 * ox + 0.3 * Math.abs(c[0] - fc[0]);
      }
      if (s < bs) { bs = s; best = el; }
    });
    // vertically in Deck.paged: down, when the focus would leave Deck.paged (from the pager, fixed actions) = next page;
    // up from the content of page > 1, when the focus would leave the page = previous page (the pager remains reachable downward from the end of a page)
    var host = d[1] ? a.closest('.deck-paged') : null;
    if (host) {
      var view = host.querySelector(':scope > .deck-view'), pg = +host.dataset.page || 1, n = +host.dataset.pages || 1;
      if (d[1] > 0 && pg < n && (!best || !host.contains(best))) return turn(a, view, true);
      if (d[1] < 0 && pg > 1 && view.contains(a) && (!best || !view.contains(best))) return turn(a, view, false);
    }
    if (best) return focus(best);
    return false;
  }
  // next page: the first element of the new page; previous page: the last (Deck.paged switches the page on PageDown/PageUp)
  function turn(a, view, fwd) {
    send(a, fwd ? 'nextPage' : 'prevPage', true);
    var c = candidates(view); if (!c.length) return false;
    return focus(fwd ? c[0] : c[c.length - 1]);
  }

  // ---------- A ----------
  function activate(a) {
    if (!a) return focusFirst();
    if (a.tagName === 'SELECT') return openPicker(a);
    if (isText(a)) return openKeyboard(a);
    var nav = a.classList.contains('nav-item');
    a.click();
    if (nav) { var main = document.getElementById('main'); if (main) { main.focus({ preventScroll: true }); settle(); } }
  }

  // ---------- B ----------
  function back(a) {
    if (state.picker) return closePicker(true);
    if (kbOpen()) return Keyboard.close(true);
    if (state.editing) return stopEditing();
    if (!a) return;
    var q = function (s) { var el = document.querySelector(s); return el && shown(el) ? el : null; };
    if (a.closest('.hist-detail')) {
      var hb = q('#main .hist-back'); if (hb) return hb.click();
      return focus(q('#main .hrow[aria-selected="true"]') || q('#main .hrow[tabindex="0"]') || q('#hist-search'));
    }
    var bb = a.closest('#main') && q('#main .header-left > .btn-ghost');   // a subordinate screen (mode/target editor) -> list
    if (bb) return bb.click();
    if (a.closest('.deck-tabpanel')) return focus(q('#main .deck-tab[aria-selected="true"]'));
    if (a.closest('#main')) return focus(q('.nav-item[aria-selected="true"]'));
    // sidebar = the main screen: nothing
  }

  // ---------- L1/R1: screens in sidebar order ----------
  function screen(delta) {
    closePicker(false); stopEditing(); if (kbOpen()) Keyboard.close(false);
    var items = Array.prototype.slice.call(document.querySelectorAll('.nav-item'));
    if (!items.length) return;
    var i = items.findIndex(function (b) { return b.getAttribute('aria-selected') === 'true'; });
    var next = items[((i < 0 ? 0 : i) + delta + items.length) % items.length];
    next.click();
    var main = document.getElementById('main'); if (main) main.focus({ preventScroll: true });
    settle();
  }

  // ---------- L2/R2: pages (when nobody on the way handled PageUp/PageDown) ----------
  function page(act) {
    var target = document.querySelector('#main .hist-scroll') || (function () {
      var hs = Array.prototype.filter.call(document.querySelectorAll('#main .deck-paged'), function (x) { return !x.closest('[hidden]') && x.dataset.pages !== '1'; });
      return hs[0];
    })();
    if (target) send(target, act, true);
  }

  // ---------- text field: A = on-screen keyboard; typing from a regular keyboard = editing in the field (B/Enter ends without losing the value) ----------
  function openKeyboard(el) {
    if (!window.Keyboard) return startEditing(el);
    stopEditing();
    Keyboard.open(el);
  }
  function startEditing(el, typed) {
    if (state.editing === el) return;
    stopEditing(); state.editing = el; el.classList.add('pad-editing');
    if (!typed) { try { var n = el.value.length; el.setSelectionRange(n, n); } catch (e) { /* number: no caret */ } }
  }
  function stopEditing() {
    var el = state.editing; if (!el) return;
    state.editing = null; el.classList.remove('pad-editing');
    if (document.activeElement === el) { el.blur(); el.focus({ preventScroll: true }); }   // blur = native `change` (saved as on leaving the field)
  }

  // ---------- a pick list instead of the native <select> (GTK popup under gamescope and arrows = focus movement) ----------
  function openPicker(sel) {
    closePicker(false);
    var opts = Array.prototype.filter.call(sel.options, function (o) { return !o.disabled; });
    var box = h('div', { class: 'pad-picker' + (opts.length > 8 ? ' is-cols' : ''), role: 'listbox', 'aria-label': sel.getAttribute('aria-label') || '' },
      opts.map(function (o) {
        return h('button', { type: 'button', class: 'pad-option', role: 'option', 'aria-selected': String(o.value === sel.value), 'data-value': o.value,
          onclick: function () { choose(o.value); } }, o.text);
      }));
    var wrap = h('div', { class: 'pad-picker-wrap' }, box);   // a small window in the centre, dimmed background
    document.body.appendChild(wrap);
    state.picker = { el: box, wrap: wrap, sel: sel };
    focus(box.querySelector('[aria-selected="true"]') || box.querySelector('button'));
  }
  // a custom picker window (Settings: microphone, TASK-66.5): the same handling as the pick list - focus scope inside the window, B closes,
  // pointerdown outside the window closes; the opener gets focus after closing, onClose cleans up
  function openDialog(wrap, box, opener, onClose) {
    closePicker(false);
    document.body.appendChild(wrap);
    state.picker = { el: box, wrap: wrap, sel: opener, onClose: onClose };
    focus(box.querySelector('[aria-selected="true"]') || box.querySelector('button'));
  }
  function choose(v) {
    var s = state.picker && state.picker.sel; closePicker(false); if (!s) return;
    if (s.value !== v) { s.value = v; s.dispatchEvent(new Event('input', { bubbles: true })); s.dispatchEvent(new Event('change', { bubbles: true })); }
    focus(s);
  }
  function closePicker(refocus) {
    var p = state.picker; if (!p) return;
    state.picker = null; (p.wrap || p.el).remove();
    if (p.onClose) p.onClose();
    if (refocus && p.sel.isConnected) focus(p.sel);
  }

  // ---------- common path ----------
  function send(target, action, fallback) {
    var ev = new KeyboardEvent('keydown', { key: KEY_OF[action], bubbles: true, cancelable: true });
    ev.__pad = action; ev.__padFallback = !!fallback;
    target.dispatchEvent(ev);
    return ev;
  }
  // entry point for all sources: action -> synthetic keydown on the focused element
  function dispatch(action, src) {
    var kb = kbOpen();
    if (ACTIONS.indexOf(action) < 0 && !(kb && KB_ONLY.indexOf(action) >= 0)) return false;
    state.last = { action: action, src: src || 'api' };
    root.classList.add('padnav');
    if (window.Sciagawka && Sciagawka.isOpen()) return Sciagawka.handle(action);   // an open cheat sheet (≡ held) takes everything
    if (kb) return Keyboard.handle(action);
    var a = current();
    if (!a && !state.picker && DIRS[action]) { focusFirst(); return true; }
    send(a || document.body, action, false);
    return true;
  }
  function perform(act, a) {
    if (DIRS[act]) return move(act);
    if (act === 'activate') return activate(a);
    if (act === 'back') return back(a);
    if (act === 'prevScreen' || act === 'nextScreen') return screen(act === 'nextScreen' ? 1 : -1);
    return page(act);
  }

  // Escape/Enter in an edited field before the views (mode editor Escape = Cancel, search Escape = clearing)
  document.addEventListener('keydown', function (e) {
    var el = state.editing;
    if (!el || document.activeElement !== el || e.altKey || e.ctrlKey || e.metaKey) return;
    var pad = e.__pad;
    if (e.key === 'Escape' || (e.key === 'Enter' && el.tagName === 'INPUT') || (pad && DIRS[pad])) {
      e.preventDefault(); e.stopPropagation(); stopEditing();
      if (pad && DIRS[pad]) move(pad);   // a direction from the gamepad ends editing and moves focus; keyboard arrows move the caret
    }
  }, true);

  document.addEventListener('keydown', function (e) {
    if (e.altKey || e.ctrlKey || e.metaKey) return;
    if (kbOpen()) {   // the on-screen keyboard takes over everything (characters and Backspace from a regular keyboard it handles itself)
      var ka = e.__pad || ACTION_OF[e.key];
      if (ka) { e.preventDefault(); root.classList.add('padnav'); Keyboard.handle(ka); }
      return;
    }
    var a = document.activeElement, act = e.__pad || ACTION_OF[e.key];
    if (e.defaultPrevented) { if (act) root.classList.add('padnav'); return; }
    if (state.editing) { if (a === state.editing) return; stopEditing(); }
    if (isText(a)) {   // a field without editing: arrows move focus, A = edit, typing = edit
      if (act === 'activate' && e.key === 'Enter') { e.preventDefault(); return e.__pad ? openKeyboard(a) : startEditing(a); }   // pad: on-screen keyboard; regular Enter: typing in the field
      if (!e.__pad && (e.key.length === 1 || e.key === 'Backspace')) return startEditing(a, true);
    }
    if (!act || (e.__padFallback && (act === 'prevPage' || act === 'nextPage'))) return;
    if (e.key === 'Backspace' && !e.__pad && isText(a)) return;
    e.preventDefault(); root.classList.add('padnav');
    perform(act, current());
  });
  document.addEventListener('pointerdown', function (e) {
    root.classList.remove('padnav');
    if (state.picker && !state.picker.el.contains(e.target)) closePicker(false);
  }, true);
  document.addEventListener('focusout', function (e) { if (e.target === state.editing) { state.editing.classList.remove('pad-editing'); state.editing = null; } });
  // tabs (Deck.tabs): the selection follows the focus. Vertical (Settings): directions immediately show the sections, right = into its fields.
  // Horizontal (Modes | Save targets): the bar is the first focus row, so <-/-> on a tab switch tabs (focus by spatial movement
  // lands on the neighbouring tab, and this handler turns on its panel); from the last tab to the right the focus goes on, to the next controls of the row.
  document.addEventListener('focusin', function (e) {
    var el = e.target;
    if (el.classList && el.classList.contains('deck-tab') && el.getAttribute('aria-selected') !== 'true') el.click();
  });

  // ---------- Gamepad API ----------
  // standard: 0 A, 1 B, 2 X, 3 Y, 4 L1, 5 R1, 6 L2, 7 R2, 8 View, 9 Menu, 10 L3, 11 R3, 12-15 d-pad, 16 Steam/Guide
  // X and Y: WebKitGTK on the Deck (libmanette + Steam's virtual gamepad) reports them swapped relative to the W3C standard — the button labelled X arrives as 3,
  // Y as 2 (the user's observation 2026-11-11, TASK-72; on desktop with Chrome the standard stays). The swap applies only to Deck mode.
  var BTN = { 0: 'activate', 1: 'back', 4: 'prevScreen', 5: 'nextScreen', 6: 'prevPage', 7: 'nextPage' };
  BTN[window.DIKTILO_UI === 'deck' ? 3 : 2] = 'delete'; BTN[window.DIKTILO_UI === 'deck' ? 2 : 3] = 'space';
  var STICK = { up: [1, -1], down: [1, 1], left: [0, -1], right: [0, 1] }, DPAD = { up: 12, down: 13, left: 14, right: 15 };
  var DEAD = 0.5, DELAY = 400, REPEAT = 120;
  var held = {}, raf = 0, prime = true;
  // ≡ (Menu, 9) held >= 400 ms without View (8) = the shortcut cheat sheet (js/sciagawka.js; Deck UI constitution §2a, threshold like SCIAGAWKA_MS
  // in the Steam Input layouts). View during the hold = the service dictation chord (View + ≡), so then nothing; one hold = one toggle.
  var MENU_HOLD = 400, menu = { since: null, chord: false, fired: false };
  function menuHold(down, view, ts) {
    if (!down) { menu.since = null; return; }
    if (menu.since == null) { menu.since = ts; menu.chord = view; menu.fired = prime; return; }   // pressed before the loop started: no action
    if (view) menu.chord = true;
    if (!menu.chord && !menu.fired && ts - menu.since >= MENU_HOLD) { menu.fired = true; if (window.Sciagawka) Sciagawka.toggle('pad'); }
  }
  function pressed(b) { return !!b && (b.pressed || b.value > 0.5); }
  // window visible and focused; hasFocus() or the last window focus/blur event (in case WebKitGTK under gamescope misreports hasFocus)
  var winFocus = null;
  function canPoll() { return document.visibilityState !== 'hidden' && (document.hasFocus() || winFocus === 'focus'); }
  function seen(p) {
    var k = p.index + ':' + p.id; if (state.pads[k]) return;
    state.pads[k] = { id: p.id, mapping: p.mapping || '' };
    // diagnostics (TASK-65.6 AC4): console (visible from devtools) + toast + data-pad on <html>
    console.info('pad: ' + p.id + ' mapping=' + (p.mapping || '(brak)'));
    root.dataset.pad = p.mapping === 'standard' ? 'standard' : 'other';
    if (window.UI && UI.toast) UI.toast(t('pad.connected', { id: p.id }) + (p.mapping === 'standard' ? '' : ' · ' + t('pad.nonstandard')));
  }
  function poll(ts) {
    raf = 0;
    if (!canPoll()) { state.looping = false; held = {}; prime = true; menu.since = null; return; }
    state.polls++;
    var pads = [];
    try { pads = Array.prototype.filter.call(navigator.getGamepads() || [], function (p) { return p && p.connected !== false; }); } catch (e) { pads = []; }
    if (!pads.length) { state.looping = false; held = {}; prime = true; menu.since = null; return; }   // returns on gamepadconnected
    var now = {}, menuDown = false, viewDown = false;
    pads.forEach(function (p) {
      seen(p);
      if (pressed(p.buttons[9])) menuDown = true;
      if (pressed(p.buttons[8])) viewDown = true;
      Object.keys(BTN).forEach(function (i) { if (pressed(p.buttons[i])) now[BTN[i]] = true; });
      Object.keys(DPAD).forEach(function (d) {
        var ax = p.axes ? p.axes[STICK[d][0]] : 0;
        if (pressed(p.buttons[DPAD[d]]) || (typeof ax === 'number' && ax * STICK[d][1] > DEAD)) now[d] = true;
      });
    });
    menuHold(menuDown, viewDown, ts);
    Object.keys(now).forEach(function (a) {
      if (prime) { held[a] = ts + DELAY; return; }   // pressed before the loop started (e.g. after the focus returned) - no action
      if (held[a] == null) { held[a] = ts + DELAY; dispatch(a, 'gamepad'); }
      else if ((DIRS[a] || a === 'delete') && ts >= held[a]) { held[a] = ts + REPEAT; dispatch(a, 'gamepad'); }
    });
    Object.keys(held).forEach(function (a) { if (!now[a]) delete held[a]; });
    prime = false;
    raf = requestAnimationFrame(poll);
  }
  function startLoop() { if (raf || !navigator.getGamepads || !canPoll()) return; state.looping = true; raf = requestAnimationFrame(poll); }
  window.addEventListener('gamepadconnected', function (e) { if (e.gamepad) seen(e.gamepad); startLoop(); });
  window.addEventListener('gamepaddisconnected', function (e) {
    if (e.gamepad) delete state.pads[e.gamepad.index + ':' + e.gamepad.id];
    if (!Object.keys(state.pads).length) delete root.dataset.pad;
  });
  window.addEventListener('focus', function () { winFocus = 'focus'; startLoop(); });
  window.addEventListener('blur', function () { winFocus = 'blur'; });
  document.addEventListener('visibilitychange', startLoop);

  // every new screen (App.show replaces #main): focus on the first sensible element
  function watchMain() {
    var main = document.getElementById('main'); if (!main || !window.MutationObserver) return;
    new MutationObserver(function () {

      if (state.picker && !state.picker.sel.isConnected) closePicker(false);
      if (kbOpen() && !Keyboard.element().isConnected) Keyboard.close(false);
      var a = document.activeElement; if (!a || a === document.body) settle(10);
    }).observe(main, { childList: true });
  }
  function init() { watchMain(); settle(); startLoop(); }
  if (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', init); else init();

  window.PadNav = {
    on: true, ACTIONS: ACTIONS, state: state, dispatch: dispatch, focusFirst: focusFirst, openDialog: openDialog, closePicker: closePicker,
    // core event `nav` {action} (e.g. a future evdev read in Rust) - the same path as the gamepad and keyboard
    fromCore: function (p) { if (p && p.action) dispatch(p.action, 'core'); },
    connectCore: function () { return window.Bridge && Bridge.on ? Bridge.on('nav', window.PadNav.fromCore) : function () {}; }
  };
})();
