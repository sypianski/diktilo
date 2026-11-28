// Tryb układu Deck (TASK-65.5): klasa .deck na <html> przed pierwszym malowaniem (osobny plik przez CSP).
// Źródła (pierwsze wygrywa): parametr URL ?ui=deck|desktop (podgląd/MOCK, testy), window.__DIKTILO_UI__
// (skrypt startowy powłoki Tauri: pod gamescope albo DIKTILO_UI=deck). Bez nich = desktop bez zmian.
(function () {
  var mode = null;
  try { mode = new URLSearchParams(location.search).get('ui'); } catch (e) { /* stary silnik: bez parametru */ }
  if (mode !== 'deck' && mode !== 'desktop') mode = window.__DIKTILO_UI__ === 'deck' ? 'deck' : 'desktop';
  var root = document.documentElement;
  root.dataset.ui = mode;
  if (mode === 'deck') root.classList.add('deck');
  window.DIKTILO_UI = mode;
})();
