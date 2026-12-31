// Registry of features hidden in screens (TASK-63.11): the counterpart of AdvancedFeatures.swift from macOS.
// Two kinds of hiding (the UI.featureGate component): "wylacznik" (switch: the feature is suspended, settings preserved - PC-005)
// and "zwiniete" (collapsed: the feature works, only details are hidden). Only the switch flags live here: modes, saveTargets and dictionary (Slownik, TASK-59.9).
// The flags are for now PURELY on the UI side (localStorage); persistence in the core is a separate matter.
// By default everything is off; a migration (once) turns features on when the modes file has a non-default configuration.
(function () {
  var PREFIX = 'diktilo.feature.', MIGRATED = 'diktilo.features.migrated.v1', MIGRATED_CFG = 'diktilo.features.migrated.cfg.v1';
  var NAMES = ['modes', 'saveTargets'];
  var mem = {};   // a fallback when localStorage throws (private mode, blocked data)

  function get(k) {
    var v = null;
    try { v = localStorage.getItem(k); } catch (e) { /* ignore */ }
    if (v == null && Object.prototype.hasOwnProperty.call(mem, k)) v = mem[k];
    return v;
  }
  function set(k, v) {
    mem[k] = v;
    try { localStorage.setItem(k, v); } catch (e) { /* ignore */ }
  }

  // ---- detectors: PURE functions of ModesFile {default_mode, modes[], targets[]} -> bool ----
  // A mode is "unchanged" = the built-in mode "Wklej" (Paste) from OutputProfile::builtin_paste() (modes.rs): output paste, enhance=true,
  // no prompt, language or save target. The name and icon do not count (cosmetics, not a feature).
  function modeChanged(m) {
    return m.output !== 'paste' || m.enhance === false || !!m.llm_prompt || !!m.language || !!m.save_target;
  }
  // Modes: there is more than one mode or the only mode is changed.
  function modesInUse(file) {
    var ms = (file && file.modes) || [];
    if (!ms.length) return false;
    return ms.length > 1 || modeChanged(ms[0]);
  }
  // Save targets: at least one target exists or some mode has the output "cel" (target) (file/command/url).
  function saveTargetsInUse(file) {
    var ms = (file && file.modes) || [];
    return ((file && file.targets) || []).length > 0 || ms.some(function (m) { return m.output === 'file' || m.output === 'command' || m.output === 'url'; });
  }

  // Vocabulary and replacements (TASK-59.9): the detector works on Config (not on ModesFile). A non-default configuration = there are replacements or terms
  // (the fillers list has non-empty defaults, so we do not count it).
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
    // Once turns on the features for which the detector sees a non-default configuration; never overwrites an explicit value.
    // Returns the list of enabled names. Call after the first fetch of the modes file, before rendering the Modes screen.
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
    // The same for features depending on Config (Vocabulary): a separate migration marker, because the config arrives separately from the modes file.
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
    // Test helper: clears the flags and the migration marker (memory + localStorage).
    reset: function () {
      mem = {};
      try { Object.keys(localStorage).filter(function (k) { return k.indexOf('diktilo.feature') === 0; }).forEach(function (k) { localStorage.removeItem(k); }); } catch (e) { /* ignore */ }
    }
  };
  window.Features = Features;
})();
