// Dodatkowe symbole ikon SVG (wstrzykiwane do dokumentu). Wspolne dla index.html i recorder.html;
// symbole juz obecne w sprite'cie strony (np. w index.html) nie sa duplikowane.
(function () {
  var S = 'fill="none" stroke="currentColor" stroke-width="1.8" stroke-linecap="round" stroke-linejoin="round"';
  var ICONS = {
    mic: '<path d="M12 3a3 3 0 0 0-3 3v6a3 3 0 0 0 6 0V6a3 3 0 0 0-3-3zM6 11a6 6 0 0 0 12 0M12 17v4" ' + S + '/>',
    stop: '<rect x="6" y="6" width="12" height="12" rx="2" fill="currentColor"/>',
    copy: '<path d="M8 8h11v12H8zM5 16V4h11" ' + S + '/>',
    check: '<path d="M5 12l5 5 9-10" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round"/>',
    paste: '<path d="M9 4h6v3H9zM8 5.5H5v15h14v-15h-3M9 12h6M9 16h6" ' + S + '/>',
    save: '<path d="M5 5h9l5 5v9H5zM8 5v5h6V5M8 19v-5h8v5" ' + S + '/>',
    receipt: '<path d="M6 3h12v18l-2-1.5L14 21l-2-1.5L10 21l-2-1.5L6 21zM9 8h6M9 12h6M9 16h4" ' + S + '/>',
    enter: '<path d="M19 6v6H6M10 8l-4 4 4 4" ' + S + '/>',
    plus: '<path d="M12 5v14M5 12h14" ' + S + '/>',
    edit: '<path d="M4 20h4L19 9l-4-4L4 16zM13 7l4 4" ' + S + '/>',
    up: '<path d="M12 19V5M6 11l6-6 6 6" ' + S + '/>',
    down: '<path d="M12 5v14M6 13l6 6 6-6" ' + S + '/>',
    back: '<path d="M19 12H5M11 6l-6 6 6 6" ' + S + '/>',
    star: '<path d="M12 4l2.5 5.2 5.5.8-4 4 1 5.6-5-2.7-5 2.7 1-5.6-4-4 5.5-.8z" ' + S + '/>',
    close: '<path d="M6 6l12 12M18 6L6 18" ' + S + '/>',
    warn: '<path d="M12 4l9 16H3zM12 10v4.5M12 17.2v.1" ' + S + '/>'
  };
  function inject() {
    var NS = 'http://www.w3.org/2000/svg', svg = document.createElementNS(NS, 'svg'), n = 0;
    svg.setAttribute('width', '0'); svg.setAttribute('height', '0'); svg.setAttribute('aria-hidden', 'true'); svg.style.position = 'absolute';
    Object.keys(ICONS).forEach(function (k) {
      if (document.getElementById('i-' + k)) return; n++;
      var sym = document.createElementNS(NS, 'symbol'); sym.id = 'i-' + k; sym.setAttribute('viewBox', '0 0 24 24');
      sym.innerHTML = ICONS[k]; svg.appendChild(sym);
    });
    if (n) document.body.insertBefore(svg, document.body.firstChild);
  }
  if (document.body) inject(); else document.addEventListener('DOMContentLoaded', inject);
})();
