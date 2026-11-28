// Minimalne i18n: wszystkie teksty UI w i18n/<jezyk>.json. Dodanie jezyka = nowy plik + wpis w I18n.available.
(function () {
  var dict = {};
  var I18n = {
    lang: 'pl',
    available: { pl: 'Polski' },
    load: function (lang) {
      I18n.lang = lang || 'pl';
      return fetch('i18n/' + I18n.lang + '.json').then(function (r) { return r.json(); }).then(function (d) {
        dict = d; document.documentElement.lang = I18n.lang;
      });
    },
    t: function (key, vars) {
      var s = Object.prototype.hasOwnProperty.call(dict, key) ? dict[key] : key;
      if (vars) Object.keys(vars).forEach(function (k) { s = s.split('{' + k + '}').join(vars[k]); });
      return s;
    },
    // Tlumaczy elementy z data-i18n (tresc) i data-i18n-attr="atrybut:klucz".
    apply: function (root) {
      (root || document).querySelectorAll('[data-i18n]').forEach(function (el) { el.textContent = I18n.t(el.dataset.i18n); });
      (root || document).querySelectorAll('[data-i18n-attr]').forEach(function (el) {
        var p = el.dataset.i18nAttr.split(':'); el.setAttribute(p[0], I18n.t(p[1]));
      });
    }
  };
  window.I18n = I18n;
  window.t = I18n.t;
})();
