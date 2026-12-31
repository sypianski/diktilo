// The window theme in Deck mode follows the terminal background (TASK-80). Under gamescope `prefers-color-scheme` in WebKitGTK
// always says "light", so "Auto" gave a light window even at night, when Konsole and Herdr were dark. The source of truth
// is the default Konsole profile, which `sunilo` switches at sunrise and sunset (DeckJasny / Deck, i.e. "Deck light" / "Deck");
// the core reads the brightness of its scheme (the `terminal_theme` command).
// Works only in Deck mode and only when "Auto" is selected (an explicit Light/Dark wins). No answer
// (`dark: null`, error, MOCK) = does nothing, the system theme stays. The last answer is remembered
// (`diktilo.termdark`) so that `theme-init.js` sets the theme before the first paint, without a flash.
(function () {
  var KEY = 'diktilo.termdark', POLL_MS = 60000, started = false;

  function pref() { try { return localStorage.getItem('diktilo.theme') || 'auto'; } catch (e) { return 'auto'; } }

  function refresh() {
    if (window.DIKTILO_UI !== 'deck' || pref() !== 'auto' || !window.Bridge || !Bridge.terminalTheme) return Promise.resolve();
    return Bridge.terminalTheme().then(function (r) {
      if (pref() !== 'auto' || !r || typeof r.dark !== 'boolean') return;   // meanwhile chosen manually or unknown
      document.documentElement.dataset.theme = r.dark ? 'dark' : 'light';
      try { localStorage.setItem(KEY, r.dark ? '1' : '0'); } catch (e) { /* ignoruj */ }
    }, function () { /* demon bez komendy / okno poza Tauri: zostaje motyw systemowy */ });
  }

  function start() {
    if (started) return;
    started = true;
    refresh();
    setInterval(refresh, POLL_MS);   // sunilo changes the profile at dusk, and the window may stay open for hours
    document.addEventListener('visibilitychange', function () { if (!document.hidden) refresh(); });
    window.addEventListener('focus', refresh);
  }

  window.ThemeFollow = { refresh: refresh, start: start };
  start();
})();
