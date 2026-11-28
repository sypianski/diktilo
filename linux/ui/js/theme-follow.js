// Motyw okna w trybie Deck idzie za tłem terminala (TASK-80). Pod gamescope `prefers-color-scheme` w WebKitGTK
// zawsze mówi „jasny”, więc „Auto” dawało jasne okno także w nocy, gdy Konsole i Herdr były ciemne. Źródło prawdy
// to domyślny profil Konsole, który `sunilo` przestawia o wschodzie i zachodzie słońca (DeckJasny / Deck);
// rdzeń odczytuje jasność jego schematu (komenda `terminal_theme`).
// Działa tylko w trybie Deck i tylko przy wyborze „Auto” (jawny Jasny/Ciemny wygrywa). Brak odpowiedzi
// (`dark: null`, błąd, MOCK) = nic nie robi, zostaje motyw systemowy. Ostatnia odpowiedź jest zapamiętana
// (`diktilo.termdark`), żeby `theme-init.js` ustawił motyw przed pierwszym malowaniem, bez błysku.
(function () {
  var KEY = 'diktilo.termdark', POLL_MS = 60000, started = false;

  function pref() { try { return localStorage.getItem('diktilo.theme') || 'auto'; } catch (e) { return 'auto'; } }

  function refresh() {
    if (window.DIKTILO_UI !== 'deck' || pref() !== 'auto' || !window.Bridge || !Bridge.terminalTheme) return Promise.resolve();
    return Bridge.terminalTheme().then(function (r) {
      if (pref() !== 'auto' || !r || typeof r.dark !== 'boolean') return;   // w międzyczasie wybrano ręcznie albo nie wiadomo
      document.documentElement.dataset.theme = r.dark ? 'dark' : 'light';
      try { localStorage.setItem(KEY, r.dark ? '1' : '0'); } catch (e) { /* ignoruj */ }
    }, function () { /* demon bez komendy / okno poza Tauri: zostaje motyw systemowy */ });
  }

  function start() {
    if (started) return;
    started = true;
    refresh();
    setInterval(refresh, POLL_MS);   // sunilo zmienia profil o zmierzchu, a okno bywa otwarte godzinami
    document.addEventListener('visibilitychange', function () { if (!document.hidden) refresh(); });
    window.addEventListener('focus', refresh);
  }

  window.ThemeFollow = { refresh: refresh, start: start };
  start();
})();
