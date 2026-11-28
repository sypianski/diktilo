// Rejestr funkcji schowanych w ekranach (TASK-63.11): odpowiednik AdvancedFeatures.swift z macOS.
// Dwa rodzaje schowania (komponent UI.featureGate): "wylacznik" (funkcja zawieszona, ustawienia zachowane - PC-005)
// i "zwiniete" (funkcja dziala, schowane tylko szczegoly). Tu zyja tylko flagi wylacznikow: modes, saveTargets i dictionary (Slownik, TASK-59.9).
// Flagi sa na razie CZYSTO po stronie UI (localStorage); trwalosc w rdzeniu to osobna sprawa.
// Domyslnie wszystko wylaczone; migracja (raz) wlacza funkcje, gdy plik trybow ma konfiguracje niedomyslna.
(function () {
  var PREFIX = 'diktilo.feature.', MIGRATED = 'diktilo.features.migrated.v1', MIGRATED_CFG = 'diktilo.features.migrated.cfg.v1';
  var NAMES = ['modes', 'saveTargets'];
  var mem = {};   // zapas, gdy localStorage rzuca (tryb prywatny, zablokowane dane)

  function get(k) {
    var v = null;
    try { v = localStorage.getItem(k); } catch (e) { /* ignoruj */ }
    if (v == null && Object.prototype.hasOwnProperty.call(mem, k)) v = mem[k];
    return v;
  }
  function set(k, v) {
    mem[k] = v;
    try { localStorage.setItem(k, v); } catch (e) { /* ignoruj */ }
  }

  // ---- detektory: CZYSTE funkcje ModesFile {default_mode, modes[], targets[]} -> bool ----
  // Tryb "niezmieniony" = wbudowany tryb "Wklej" z OutputProfile::builtin_paste() (modes.rs): wyjscie paste, enhance=true,
  // bez promptu, jezyka i celu zapisu. Nazwa i ikona sie nie licza (kosmetyka, nie funkcja).
  function modeChanged(m) {
    return m.output !== 'paste' || m.enhance === false || !!m.llm_prompt || !!m.language || !!m.save_target;
  }
  // Tryby: jest wiecej niz jeden tryb albo jedyny tryb jest zmieniony.
  function modesInUse(file) {
    var ms = (file && file.modes) || [];
    if (!ms.length) return false;
    return ms.length > 1 || modeChanged(ms[0]);
  }
  // Cele zapisu: istnieje choc jeden cel albo jakis tryb ma wyjscie "cel" (file/command/url).
  function saveTargetsInUse(file) {
    var ms = (file && file.modes) || [];
    return ((file && file.targets) || []).length > 0 || ms.some(function (m) { return m.output === 'file' || m.output === 'command' || m.output === 'url'; });
  }

  // Slownik i zamiany (TASK-59.9): detektor dziala na Config (nie na ModesFile). Niedomyslna konfiguracja = sa zamiany albo terminy
  // (lista wypelniaczy ma niepuste wartosci domyslne, wiec jej nie liczymy).
  var CONFIG_NAMES = ['dictionary'];
  function dictionaryInUse(cfg) {
    return !!cfg && ((cfg.replacements || []).length > 0 || (cfg.vocabulary || []).length > 0);
  }

  var Features = {
    names: NAMES,
    configNames: CONFIG_NAMES,
    detectors: { modes: modesInUse, saveTargets: saveTargetsInUse },
    configDetectors: { dictionary: dictionaryInUse },
    hasExplicit: function (name) { return get(PREFIX + name) != null; },
    isEnabled: function (name) { return get(PREFIX + name) === '1'; },
    setEnabled: function (name, on) { set(PREFIX + name, on ? '1' : '0'); },
    // Jednorazowo wlacza funkcje, dla ktorych detektor widzi niedomyslna konfiguracje; nigdy nie nadpisuje jawnej wartosci.
    // Zwraca liste wlaczonych nazw. Wolac po pierwszym pobraniu pliku trybow, przed renderem ekranu Tryby.
    runMigrationOnce: function (file, detectors) {
      if (get(MIGRATED) === '1') return [];
      var d = detectors || Features.detectors, on = [];
      NAMES.forEach(function (n) {
        if (Features.hasExplicit(n) || !d[n] || d[n](file) !== true) return;
        Features.setEnabled(n, true); on.push(n);
      });
      set(MIGRATED, '1');
      return on;
    },
    // To samo dla funkcji zaleznych od Config (Slownik): osobny znacznik migracji, bo config nadchodzi osobno od pliku trybow.
    runConfigMigrationOnce: function (cfg, detectors) {
      if (get(MIGRATED_CFG) === '1') return [];
      var d = detectors || Features.configDetectors, on = [];
      CONFIG_NAMES.forEach(function (n) {
        if (Features.hasExplicit(n) || !d[n] || d[n](cfg) !== true) return;
        Features.setEnabled(n, true); on.push(n);
      });
      set(MIGRATED_CFG, '1');
      return on;
    },
    // Pomocnik testow: kasuje flagi i znacznik migracji (pamiec + localStorage).
    reset: function () {
      mem = {};
      try { Object.keys(localStorage).filter(function (k) { return k.indexOf('diktilo.feature') === 0; }).forEach(function (k) { localStorage.removeItem(k); }); } catch (e) { /* ignoruj */ }
    }
  };
  window.Features = Features;
})();
