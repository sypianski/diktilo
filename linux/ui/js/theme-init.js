// Motyw ustawiany przed pierwszym malowaniem (bez migotania). Osobny plik: CSP bez inline script.
try {
  var t = localStorage.getItem('diktilo.theme');
  if (t === 'light' || t === 'dark') document.documentElement.dataset.theme = t;
  else {
    // Deck + „Auto” (TASK-80): ostatnia znana jasność tła terminala zapisana przez theme-follow.js; świeży odczyt
    // z rdzenia poprawi ją zaraz po starcie. Tryb Deck jak w deck-init.js (ten plik ładuje się przed nim).
    var ui = null;
    try { ui = new URLSearchParams(location.search).get('ui'); } catch (e) { /* stary silnik */ }
    var d = localStorage.getItem('diktilo.termdark');
    if ((ui === 'deck' || (ui !== 'desktop' && window.__DIKTILO_UI__ === 'deck')) && (d === '1' || d === '0')) {
      document.documentElement.dataset.theme = d === '1' ? 'dark' : 'light';
    }
  }
} catch (e) { /* localStorage niedostepny: zostaje tryb systemowy */ }
