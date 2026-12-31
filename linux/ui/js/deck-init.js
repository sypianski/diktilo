// Deck layout mode (TASK-65.5): the .deck class on <html> before the first paint (a separate file because of CSP).
// Sources (the first one wins): URL parameter ?ui=deck|desktop (preview/MOCK, tests), window.__DIKTILO_UI__
// (startup script of the Tauri shell: under gamescope or DIKTILO_UI=deck). Without them = desktop unchanged.
(function () {
  var mode = null;
  try { mode = new URLSearchParams(location.search).get('ui'); } catch (e) { /* stary silnik: bez parametru */ }
  if (mode !== 'deck' && mode !== 'desktop') mode = window.__DIKTILO_UI__ === 'deck' ? 'deck' : 'desktop';
  var root = document.documentElement;
  root.dataset.ui = mode;
  if (mode === 'deck') root.classList.add('deck');
  window.DIKTILO_UI = mode;
})();
