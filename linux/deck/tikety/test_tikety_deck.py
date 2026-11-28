#!/usr/bin/env python3
"""Testy generatora układu Tikety (bez Steama i bez Decka): python3 test_tikety_deck.py"""
import os, pathlib, re, subprocess, sys, tempfile, unittest

HERE = pathlib.Path(__file__).resolve().parent
sys.path.insert(0, str(HERE))
import tikety_deck as T  # noqa: E402

JS = (HERE.parent.parent / 'ui/js/tikety.js').read_text()


class Layout(unittest.TestCase):
    def text(self, typ='neptune'):
        drop = T.PAD_DROP_INPUTS if typ != 'neptune' else ()
        return T.vdf.dumps(T.layout(typ, drop))

    def test_round_trip(self):
        t = self.text()
        self.assertEqual(T.vdf.dumps(T.vdf.loads(t)), t)

    def test_keys_match_ui(self):
        # każdy klawisz układu jest obsłużony w tikety.js (KEYS / Enter / Escape / strzałki)
        for k in ('F4', 'F6', 'F7', 'F8', 'F2', 'F9', 'F5', 'F10'):
            self.assertIn(k + ':', JS, k)
        self.assertIn("e.key === 'Escape'", JS)
        t = self.text()
        for k in T.KEYS.values():
            self.assertIn(f'key_press {k}', t)

    def test_back_buttons_unbound(self):
        t = self.text()
        for b in ('button_back_left', 'button_back_right', 'button_back_left_upper', 'button_back_right_upper'):
            self.assertNotIn(b, t)   # L4/R4/L5/R5: saltilo i fidbek diktilo czytają je z hidraw

    def test_b_is_escape_without_long_press(self):
        t = self.text()
        i = t.index('"button_b"')
        self.assertIn('key_press ESCAPE', t[i:i + 400])
        self.assertNotIn('Long_Press', t[i:i + 400])

    def test_chord_view_menu_muted(self):
        t = self.text()
        self.assertEqual(t.count('"Chord"'), 2)

    def test_pad_layout_has_no_back_buttons(self):
        self.assertNotIn('button_back', self.text('ps5'))
        self.assertIn('controller_ps5', self.text('ps5'))


class DryRun(unittest.TestCase):
    def fake_home(self):
        h = pathlib.Path(tempfile.mkdtemp())
        acc = h / '.local/share/Steam/steamapps/common/Steam Controller Configs/1234/config'
        acc.mkdir(parents=True)
        (h / '.local/share/Steam/userdata/1234/config').mkdir(parents=True)
        return h

    def run_gen(self, h, *args):
        env = dict(os.environ, HOME=str(h), STEAMDECK_WSPOLNE=os.path.dirname(T.vdf.__file__))
        return subprocess.run([sys.executable, str(HERE / 'tikety_deck.py'), *args], env=env, capture_output=True, text=True)

    def test_dry_run_writes_nothing(self):
        h = self.fake_home()
        before = sorted(p for p in h.rglob('*'))
        r = self.run_gen(h, '--dry-run')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertEqual(before, sorted(p for p in h.rglob('*')))
        self.assertIn('[dry-run] zapis', r.stdout)
        self.assertIn('shortcuts.vdf', r.stdout)

    def test_install_and_uninstall_in_fake_home(self):
        h = self.fake_home()
        r = self.run_gen(h)
        self.assertEqual(r.returncode, 0, r.stderr)
        sc = h / '.local/share/Steam/userdata/1234/config/shortcuts.vdf'
        raw = sc.read_bytes()
        self.assertIn(b'Tikety', raw)
        self.assertIn(b'--tikety', raw)
        self.assertIn(b'diktilo-okno-box', raw)
        self.assertTrue((h / '.local/share/Steam/controller_base/templates/controller_neptune_tikety.vdf').is_file())
        r = self.run_gen(h, '--uninstall')
        self.assertEqual(r.returncode, 0, r.stderr)
        self.assertNotIn(b'Tikety', sc.read_bytes())


if __name__ == '__main__':
    unittest.main()
