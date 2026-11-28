#!/usr/bin/env python3
"""Tikety na Decku: skrót non-Steam w Bibliotece (tryb gry) i układ pada „Tikety” (diktilo TASK-86, decyzja PC-013).

Skrót uruchamia `~/.local/bin/diktilo-okno-box --tikety` (wrapper okna Diktilo w distroboksie przekazuje argumenty,
ustawia tryb tylko-interfejs i `DIKTILO_UI=deck`). Układ pada wysyła klawisze, które rozumie `ui/js/tikety.js`
(Enter = A, Escape = B, F4 = X, F6 = Y, F7/F8 = L1/R1, F2 = L2, F9 = R2, F5 = View, F10 = ≡, strzałki = D-pad),
więc nic nie trzeba ustawiać w samej aplikacji. Klocki układu są wspólne z kodi-deck i vivaldi-deck
(`~/aparati/steamdeck/wspolne/steaminput.py`, `vdf.py`; ścieżkę można podać w `STEAMDECK_WSPOLNE`).

L4/R4/L5/R5 BEZ akcji: pojedyncze L4/R4 przełączają aplikacje (saltilo-deck), L4+R4 razem to skrót fidbeku (diktilo).
Akord View+≡ jest wyciszony (usługa diktilo czyta go z hidraw jako dyktowanie; w oknie dyktuje L2).
B ZAWSZE wychodzi z aplikacji: Escape ze Steam Input + niezależne przytrzymanie B 1,5 s czytane w Rust z pada.

Steam zapisuje shortcuts.vdf przy wyjściu, więc skrót dodajemy przy zamkniętym Steamie. TEN SKRYPT NIE JEST WGRYWANY
NA DECKA w ramach TASK-86 — tylko `--dry-run` i `--print-layout`. Wgranie (restart Steama!) po zgodzie usera, jak kodi-deck/install.sh.
    python3 tikety_deck.py [--uninstall] [--dry-run] [--print-layout [typ]]
"""
import argparse
import os
import pathlib
import shutil
import subprocess
import sys
import time

HERE = pathlib.Path(__file__).resolve().parent
for cand in (os.environ.get('STEAMDECK_WSPOLNE'), HERE.parent / 'wspolne', pathlib.Path.home() / 'aparati/steamdeck/wspolne',
             pathlib.Path.home() / 'wspolne'):
    if cand and pathlib.Path(cand, 'steaminput.py').is_file():
        sys.path.insert(0, str(cand))
import vdf  # noqa: E402
from steaminput import (CHORD_MENU, CHORD_VIEW, PAD_TYPES, activator, group, inp, key,  # noqa: E402
                        on_release, pad_configsets, with_chord)

NAME = 'Tikety'
EXE_REL = '.local/bin/diktilo-okno-box'
LAUNCH = '--tikety'
TPL_GAME = 'controller_neptune_tikety.vdf'
TPL_PAD = 'controller_{}_tikety.vdf'  # zwykłe pady, per typ kontrolera
# klawisze, które czyta ui/js/tikety.js (zmiana tu = zmiana w KEYS tamtego pliku)
KEYS = {'a': 'RETURN', 'b': 'ESCAPE', 'x': 'F4', 'y': 'F6', 'l1': 'F7', 'r1': 'F8', 'l2': 'F2', 'r2': 'F9', 'view': 'F5', 'menu': 'F10'}


def exe():
    return f'"{pathlib.Path.home() / EXE_REL}"'


# --- układ Steam Input -------------------------------------------------------

def tikety_groups(base):
    """Grupy zestawu „Tikety”. Zwraca (lista grup, group_source_bindings)."""
    # powtarzanie dopiero po 400 ms jak na klawiaturze (strzałki: lista, klawiatura ekranowa)
    repeat = {'hold_repeats': 1, 'repeat_rate': 120, 'delay_start': 400, 'interruptable': 0}

    def arrows():
        return {f'dpad_{d}': inp(key(k), full_settings=repeat)
                for d, k in (('north', 'UP_ARROW'), ('south', 'DOWN_ARROW'), ('west', 'LEFT_ARROW'), ('east', 'RIGHT_ARROW'))}

    defs = [
        ('button_diamond', 'four_buttons', {
            'button_a': inp(key(KEYS['a'], label='Zatwierdź / popraw')),
            'button_b': inp(key(KEYS['b'], label='Wstecz / przytrzymaj: wyjście')),
            'button_x': inp(key(KEYS['x'], label='Popraw')),
            'button_y': inp(key(KEYS['y'], label='Zrzut')),
        }, None),
        ('dpad', 'dpad', arrows(), {'requires_click': 0}),
        ('joystick', 'dpad', arrows(), {'requires_click': 0}),
        ('left_trigger', 'trigger', {'edge': inp(key(KEYS['l2'], label='Dyktuj'))}, None),
        ('right_trigger', 'trigger', {'edge': inp(key(KEYS['r2'], label='Zaznacz'))}, None),
        ('switch', 'switches', {
            # button_escape = ≡ (Menu), button_menu = View (nazwy Steam Input; jak w kodi-deck). Akcje na puszczeniu + akord View+≡
            # bez własnej akcji: usługa diktilo czyta ten akord z hidraw jako dyktowanie, a w oknie dyktuje L2.
            'button_escape': with_chord(on_release(inp(key(KEYS['menu'], label='Zapisz / zatwierdź'))), CHORD_VIEW),
            'button_menu': with_chord(on_release(inp(key(KEYS['view'], label='Odśwież / wróć'))), CHORD_MENU),
            'left_bumper': inp(key(KEYS['l1'], label='Poprzednia uwaga')),
            'right_bumper': inp(key(KEYS['r1'], label='Następna uwaga')),
            # L4/R4/L5/R5 celowo bez wiązań (patrz docstring modułu)
            'button_capture': inp(['controller_action system_key_1']),
        }, None),
    ]
    groups, sources = [], []
    for i, (src, mode, inputs, settings) in enumerate(defs):
        gid = base + i
        groups.append(['group', group(gid, mode, inputs, settings)])
        sources.append([str(gid), f'{src} active'])
    return groups, sources


DESCRIPTION = ('Tikety: D-pad i lewa gałka = wpis/uwaga, L1/R1 = poprzednia/następna uwaga, R2 = zaznacz propozycję, A = zatwierdź/popraw, '
               'X = popraw, L2 = dyktuj, Y = podgląd zrzutu, View = odśwież/wróć, ≡ = odrzuć uwagę (w edycji: zapisz), B = wstecz, przytrzymane = wyjście z aplikacji. '
               'L4/R4/L5/R5 bez akcji')


def layout(ctype, drop_inputs=()):
    groups, sources = tikety_groups(0)
    for g in groups:
        inputs = vdf.get(g[1], 'inputs')
        inputs[:] = [i for i in inputs if i[0] not in drop_inputs]
    return [['controller_mappings', [
        ['version', '3'], ['revision', '1'],
        ['title', 'Tikety'],
        ['description', DESCRIPTION],
        ['controller_type', f'controller_{ctype}'],
        ['actions', [['Default', [['title', 'Tikety'], ['legacy_set', '1']]]]],
        ['action_layers', []],
        *groups,
        ['preset', [['id', '0'], ['name', 'Default'], ['group_source_bindings', sources]]],
        ['settings', [['left_trackpad_mode', '0'], ['right_trackpad_mode', '0']]],
    ]]]


# zwykłe pady nie mają tylnych przycisków
PAD_DROP_INPUTS = {'button_back_left_upper', 'button_back_right_upper', 'button_back_left', 'button_back_right'}


# --- zapis plików ------------------------------------------------------------

class Ctx:
    def __init__(self, home, dry):
        self.home, self.dry = home, dry
        self.steam = home / '.local/share/Steam'
        self.templates = self.steam / 'controller_base/templates'
        self.backup = home / '.local/share/tikety-deck/backup' / f'{time.strftime("%Y%m%d-%H%M%S")}-{os.getpid()}'
        self._backed = set()

    def write(self, path, data):
        path = pathlib.Path(path)
        if self.dry:
            print(f'  [dry-run] zapis {path} ({len(data)} B)')
            return
        if path.exists() and path not in self._backed:
            dst = self.backup / path.relative_to(self.home)
            dst.parent.mkdir(parents=True, exist_ok=True)
            shutil.copy2(path, dst)
            self._backed.add(path)
        path.parent.mkdir(parents=True, exist_ok=True)
        tmp = path.with_name(path.name + '.tikety-tmp')
        tmp.write_bytes(data if isinstance(data, bytes) else data.encode('utf-8'))
        os.replace(tmp, path)

    def remove(self, path):
        path = pathlib.Path(path)
        if not path.exists():
            return
        if self.dry:
            print(f'  [dry-run] usunięcie {path}')
            return
        dst = self.backup / path.relative_to(self.home)
        dst.parent.mkdir(parents=True, exist_ok=True)
        shutil.move(path, dst)


def steam_running():
    return subprocess.run(['pgrep', '-x', 'steam'], capture_output=True).returncode == 0


def shortcut_entry(idx, appid_signed, icon):
    return [0x00, str(idx), [
        [0x02, 'appid', appid_signed],
        [0x01, 'AppName', NAME],
        [0x01, 'Exe', exe()],
        [0x01, 'StartDir', f'"{pathlib.Path.home()}"'],
        [0x01, 'icon', icon],
        [0x01, 'ShortcutPath', ''],
        [0x01, 'LaunchOptions', LAUNCH],
        [0x02, 'IsHidden', 0],
        [0x02, 'AllowDesktopConfig', 1],
        [0x02, 'AllowOverlay', 1],
        [0x02, 'OpenVR', 0],
        [0x02, 'Devkit', 0],
        [0x01, 'DevkitGameID', ''],
        [0x02, 'DevkitOverrideAppID', 0],
        [0x02, 'LastPlayTime', 0],
        [0x00, 'tags', []],
    ]]


def patch_shortcuts(ctx, userdir, uninstall):
    path = userdir / 'config/shortcuts.vdf'
    if path.exists():
        raw = path.read_bytes()
        root = vdf.bloads(raw)
        if vdf.bdumps(root) != raw:
            sys.exit(f'✗ {path}: parser nie odtwarza pliku 1:1 — przerywam, nic nie zmieniam.')
    else:
        root = [[0x00, 'shortcuts', []]]
    items = next(v for t, k, v in root if k == 'shortcuts')
    items[:] = [e for e in items if next((v for t, k, v in e[2] if k.lower() == 'appname'), None) != NAME]
    top, signed = vdf.shortcut_appid(exe(), NAME)
    icon = userdir / 'config/grid' / f'{top}_icon.png'
    if not uninstall:
        items.append(shortcut_entry(0, signed, str(icon)))
    for i, e in enumerate(items):
        e[1] = str(i)
    ctx.write(path, vdf.bdumps(root))
    if uninstall:
        ctx.remove(icon)
    else:
        ctx.write(icon, (HERE.parent / 'icon.png').read_bytes())
    print(f'  skrót: {path} (appid {top})')
    return top


def patch_configset(ctx, f, entries, uninstall):
    root = vdf.loads(f.read_text()) if f.exists() else [['controller_config', []]]
    cc = vdf.get(root, 'controller_config')
    cc[:] = [e for e in cc if e[0] not in entries]
    if not uninstall:
        cc += [[k, [['template', v]]] for k, v in entries.items()]
    ctx.write(f, vdf.dumps(root))
    print(f'  configset: {f.name}')


def deck_configsets(cfg):
    """configset typu neptune + per-serial pliki kontrolera Decka (inne pady mają własne)."""
    files = [cfg / 'configset_controller_neptune.vdf']
    for pref in sorted(cfg.glob('preferences_*.vdf')):
        if '"Steam Deck Controller"' in pref.read_text(errors='ignore'):
            files.append(cfg / f'configset_{pref.name[len("preferences_"):]}')
    return files


def steam_step(ctx, uninstall):
    if not ctx.dry and steam_running():
        sys.exit('✗ Steam działa — zamknij go (z tego skryptu nic go nie restartuje).')
    configs = ctx.steam / 'steamapps/common/Steam Controller Configs'
    accounts = [d for d in configs.iterdir() if d.name.isdigit() and d.name != '0'] if configs.is_dir() else []
    if not accounts:
        sys.exit(f'✗ Brak kont w {configs} — uruchom raz Steam i Steam Input.')
    if uninstall:
        ctx.remove(ctx.templates / TPL_GAME)
        for t in PAD_TYPES:
            ctx.remove(ctx.templates / TPL_PAD.format(t))
    else:
        ctx.write(ctx.templates / TPL_GAME, vdf.dumps(layout('neptune')))
        for t in PAD_TYPES:
            ctx.write(ctx.templates / TPL_PAD.format(t), vdf.dumps(layout(t, PAD_DROP_INPUTS)))
        print(f'✓ szablony: {TPL_GAME} + {len(PAD_TYPES)} typów padów')
    for acc in accounts:
        print(f'• konto {acc.name}')
        userdir = ctx.steam / 'userdata' / acc.name
        top = patch_shortcuts(ctx, userdir, uninstall) if userdir.is_dir() else None
        entries = {NAME.lower(): TPL_GAME}
        if top:
            entries[str(top)] = TPL_GAME
        cfg = acc / 'config'
        for f in deck_configsets(cfg):
            patch_configset(ctx, f, entries, uninstall)
        for typ, files in pad_configsets(cfg).items():
            for f in files:
                if f.exists() or not uninstall:
                    patch_configset(ctx, f, {k: TPL_PAD.format(typ) for k in entries}, uninstall)


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument('--uninstall', action='store_true', help='usuń skrót i układy')
    ap.add_argument('--dry-run', action='store_true', help='pokaż, co zostałoby zapisane (nic nie zmienia)')
    ap.add_argument('--print-layout', nargs='?', const='neptune', metavar='TYP', help='wypisz układ VDF (neptune lub typ zwykłego pada) i zakończ')
    a = ap.parse_args()
    if a.print_layout:
        drop = PAD_DROP_INPUTS if a.print_layout != 'neptune' else ()
        sys.stdout.write(vdf.dumps(layout(a.print_layout, drop)))
        return
    ctx = Ctx(pathlib.Path.home(), a.dry_run)
    steam_step(ctx, a.uninstall)
    if ctx._backed:
        print(f'Kopie zapasowe: {ctx.backup}')


if __name__ == '__main__':
    main()
