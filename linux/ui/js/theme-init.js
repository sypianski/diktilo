// Theme set before the first paint (no flicker). A separate file: CSP without inline script.
try {
  var t = localStorage.getItem('diktilo.theme');
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
  else {
    // Deck + "Auto" (TASK-80): the last known terminal background brightness saved by theme-follow.js; a fresh reading
    // from the core will correct it right after startup. Deck mode as in deck-init.js (this file loads before it).
    var ui = null;
    try { ui = new URLSearchParams(location.search).get('ui'); } catch (e) { /* old engine */ }
    var d = localStorage.getItem('diktilo.termdark');
    if ((ui === 'deck' || (ui !== 'desktop' && window.__DIKTILO_UI__ === 'deck')) && (d === '1' || d === '0')) {
      document.documentElement.dataset.theme = d === '1' ? 'dark' : 'light';
    }
  }
} catch (e) { /* localStorage unavailable: the system mode stays */ }
