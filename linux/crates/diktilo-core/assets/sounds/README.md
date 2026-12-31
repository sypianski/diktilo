# Dźwięki sygnałowe klienta Linux

Gotowe WAV-y (44,1 kHz, mono, 16 bit, bez ciszy wstępnej, RMS ok. −24 dBFS) osadzane w
`app/beep.rs` przez `include_bytes!`. Cichy lead-in (`LEAD_IN_MS`) dokłada kod przy
zapisie plików dla odtwarzacza.

Źródło: generator `design/sounds/make_sounds.py` w repo głównym diktilo (wyniki w
`design/sounds/out/`). Wybór usera z serii Aspektilo „diktilo-dzwieki” (1 XII 2026):

| plik | zdarzenie | brzmienie |
|---|---|---|
| `start.wav` | początek nagrywania | dziś (dotychczasowa melodia sinusowa 660→880 Hz, ściszona) |
| `stop.wav` | koniec nagrywania | kropla |
| `cancel.wav` | przerwanie nagrywania | tknięcie |
| `gotowe.wav` | tekst gotowy | tknięcie |
| `blad.wav` | błąd / cisza | kropla |
| `limit-blisko.wav` | zbliża się limit | kropla |
| `limit.wav` | stop z powodu limitu | marimba |

Zmiana brzmienia = nowy plik pod tą samą nazwą (rozmiar pliku wymusza ponowny zapis w
katalogu stanu); nazwy odpowiadają `Sound::file_name()`.
