# Diktilo for Linux / Steam Deck

*[Polski](README.pl.md)*

Dictation for the Steam Deck: tap **View**, speak, tap **View** again, and the text is typed into the field you are
in. It works in Gaming mode and in Desktop mode. Speech is recognised on the Deck itself (Whisper, on the GPU) or
on your own server. No account is needed.

## Install on the Steam Deck

You need SteamOS 3, about 900 MB of free space and an internet connection for the first setup. No `sudo`, no
developer mode; SteamOS updates do not remove it, because everything is in your home directory.

1. Switch to Desktop mode (Steam → Power → Switch to Desktop) and open **Konsole**.
2. Download the package and its checksum from the
   [releases page](https://github.com/sypianski/diktilo/releases) (`diktilo-deck-…-x86_64.tar.gz` and `.sha256`),
   then:

   ```bash
   cd ~/Downloads
   sha256sum -c diktilo-deck-*-x86_64.tar.gz.sha256
   tar xzf diktilo-deck-*-x86_64.tar.gz
   cd diktilo-deck-*-x86_64/
   ./install.sh
   ```

3. Answer three questions: where speech is recognised, which model to download, and the language you dictate in.
   - **On this device**: recordings never leave the Deck (what stays on its disk: [Your data](#your-data)). The model (574 MB) is downloaded once from Hugging Face.
   - **On my own server**: give the address of an OpenAI-compatible server, for example
     [speaches](https://github.com/speaches-ai/speaches) in your home network or VPN.

The service starts immediately and with every session.

## Use

Put the cursor in a text field, **tap View** (shorter than 0.4 s), speak, **tap View** again. A bar at the top of the
screen shows that the Deck is listening, and then the text. Holding View does nothing, so it stays usable in games.

- The first dictation after a break takes a few seconds longer, because the model has to be loaded.
- In Desktop mode text is typed only into X11 (XWayland) windows.
- A game that treats letters as controls will receive them as key presses. Dictate only in text fields.
- Test the microphone: `diktilo record-test 5`. Test recognition: `diktilo transcribe /tmp/diktilo-test.wav`.
- Log: `journalctl --user -u diktilo -f`.

If `diktilo` is not found, use the full path: `~/.local/bin/diktilo`.

## Settings

`diktilo setup --force` asks the questions again (the old file is kept). All settings are in
`~/.config/diktilo/config.toml`, described in [config.example.toml](docs/config.example.toml) (in Polish); after a
change run `systemctl --user restart diktilo`.

Correcting the text with a language model is off. To turn it on, set `llm_endpoint`, `llm_model` and `llm_api_key`:
the recognised text is then sent to that address.

## Your data

Diktilo keeps on the disk, readable only by you:

- `~/.local/share/diktilo/historia.jsonl`: every dictated text;
- `~/.local/state/diktilo-gui/`: a recording that could not be recognised (`nagranie-*.wav`) or a text that could not
  be typed (`tekst-*.txt`), so that nothing is lost. They stay until you delete them;
- `~/.local/share/diktilo/nagrania/`: voice recordings, only if you turn this on: with `recordings_keep = 10` in the
  settings the last 10 stay (at most 60 MB) and can be recognised again with `diktilo retranscribe`.

A new installation keeps no voice recordings other than the failed ones. Diktilo installed before version 0.2.58 kept
the last 10 and still does after an update; to stop, set `recordings_keep = 0` and delete `nagrania/`.

The log (`journalctl`) contains no dictated text.

## Update and remove

Update: download the new package and run its `./install.sh`. Settings and the model stay.

Remove: `~/.local/lib/diktilo/uninstall.sh`. It stops the service. Settings, the history of
dictated texts and any voice recordings stay on the disk; `--purge` removes them too. The model stays
in `~/.cache/huggingface`, shared with other programs, and the script prints its path.

## Another Linux computer

The same package works on x86_64 Linux with PipeWire, Vulkan (`libvulkan.so.1`) and glibc 2.34 or newer. The default
shortcut there is holding **F9**. Reading the keyboard needs either the GlobalShortcuts portal (KDE, GNOME) or
membership in the `input` group; typing needs `xdotool` (X11) or `wtype` / `ydotool` (Wayland).

## Build

```bash
cargo test --workspace
scripts/build-public.sh     # diktilo + whisper-server for x86_64 (macOS or Linux, needs zig, cmake, ninja, glslc)
scripts/package-deck.sh     # dist/release/*.tar.gz + SHA-256 (Linux, in a git clone)
```

The window (`src-tauri/`, in Polish) is a separate program and is not part of the package.

## Licence

GPL-3.0, like the rest of Diktilo: parts of this client are ports of code from the macOS app, a fork of
[VoiceInk](https://github.com/Beingpax/VoiceInk). Licences of the included software: `THIRD-PARTY-NOTICES.txt` in
the package.
