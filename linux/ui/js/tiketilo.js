// The tiketilo window (TASK-13): a waiting room before the service page. All the connection logic is in the shell (Rust): it checks the service,
// retries and switches to the tiketilo page; this page only shows the state that the shell passes via
// window.tiketiloStatus({stan: 'laczenie' | 'blad', proba, powod, host}). A separate file because of CSP without inline scripts.
(function () {
  'use strict';
  var root = document.getElementById('tl');
  var lead = document.getElementById('tl-lead');
  var reason = document.getElementById('tl-reason');
  var meta = document.getElementById('tl-meta');

  window.tiketiloStatus = function (s) {
    if (!s || typeof s !== 'object') return;
    var blad = s.stan === 'blad';
    root.dataset.state = blad ? 'blad' : 'laczenie';
    lead.textContent = blad ? 'Brak połączenia z usługą tiketilo. Próbuję ponownie…' : 'Łączę z usługą tiketilo…';
    reason.textContent = blad && s.powod ? String(s.powod) : '';
    var parts = [];
    if (s.host) parts.push(String(s.host));
    if (s.proba > 1) parts.push('próba ' + s.proba);
    meta.textContent = parts.join(' · ');
  };
})();
