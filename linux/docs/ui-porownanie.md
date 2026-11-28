# Porównanie UI: Linux (Tauri) vs macOS (TASK-51)

Zrzuty w `ui-zrzuty/` (1280x800, Chromium headless, backend MOCK). Referencja macOS: klatki animacji ze strony
(`web/frames/mini-rec-2.webp`, `mini-text-pl-2.webp`; skopiowane jako `ui-zrzuty/ref-mac-*.webp`) oraz kod SwiftUI
(`AppTheme.swift`, `AppSidebar.swift`, `DashboardHeroCard.swift`). Zrzut działającej aplikacji z Maka **nie powstał**:
`ssh mac` dał timeout połączenia (Mac nieosiągalny z VPS w trakcie pracy) — porównanie opiera się więc na (1) i kodzie.

## Zrzuty

| Ekran | Jasny | Ciemny |
|---|---|---|
| Start (stan gotowy) | ![](ui-zrzuty/ui-start-light.png) | ![](ui-zrzuty/ui-start-dark.png) |
| Historia | ![](ui-zrzuty/ui-history-light.png) | ![](ui-zrzuty/ui-history-dark.png) |
| Tryby | ![](ui-zrzuty/ui-modes-light.png) | ![](ui-zrzuty/ui-modes-dark.png) |
| Ustawienia | ![](ui-zrzuty/ui-settings-light.png) | ![](ui-zrzuty/ui-settings-dark.png) |

Dodatkowo: fokus (ciemny) `ui-zrzuty/ui-focus-dark.png`; 1920x1080 `ui-zrzuty/ui-start-1920-light.png`.

Panel nagrywania: u góry referencja macOS (mini-rec), u dołu nasza karta w trakcie nagrywania.

![jasny](ui-zrzuty/porownanie-rec-light.png)
![ciemny](ui-zrzuty/porownanie-rec-dark.png)

Referencja z tekstem (PL): ![](ui-zrzuty/ref-mac-mini-text-pl.webp)

## Wnioski

Zgodne z macOS (z kodu `AppTheme.swift`): paleta papier/węgiel/bursztyn z tymi samymi wartościami hex, pasek boczny 220 px z pigułką
w kolorze bursztynu bez kolorowych kafelków, tekst na bursztynie zawsze ciemny (`onAmber`, 7,9:1), akcent jako tekst = `amberInk`,
promienie 14/12/22, hero z perforowaną linią (przerywana 1,5 px), metadane i liczby w mono, wersja w mono pod paskiem bocznym,
nagłówek hero 28 pt z podkreśleniem (zakreśleniem) wyróżnionej wartości.

Świadomie inne:
- **Czcionki**: macOS używa SF (system); tu Alegreya/Alegreya Sans (decyzja zadania, spójność z sypian.ski), offline. Jacquard 12 pominięta (nie występuje w UI macOS).
- **Zakres sekcji**: macOS ma 8 pozycji (Dashboard, Tryby, Transkrypcja pliku, Historia, Słownik, Modele, Audio, Ustawienia); tu 4 (Start, Historia, Tryby, Ustawienia) wg zakresu PC-002.
- **Ikony**: własny zestaw SVG zamiast SF Symbols (licencja, offline); kształty zbliżone (gauge, doc, keyboard, suwaki).
- **Panel nagrywania** jest tu kartą na ekranie Start (poziom + tekst na żywo + przyciski), a nie osobnym pływającym panelem/notchem z kształtem fali i chipami skrótów jak w mini-rec; pływający panel to osobne zadanie okna (poza TASK-51).
- **Kontrolki**: natywne kontrolki macOS (Toggle, Picker) zastąpione własnymi z tokenów; przełącznik ma wyraźniejszy kontur (kontrast).
- **ink-2 w jasnym motywie** `#675F55` zamiast `#6F675D` (kontrast na `chip` >= 4,5:1).
- Brak wykresów dashboardu (tygodniowy wykres, godziny szczytu) i tła `momentum-hero-bg` — brak danych/zakres.
- Okno bez własnego paska tytułu macOS (dekoracje zależą od Tauri/KDE).

## Weryfikacja

- **Sieć** (Playwright/Chromium, ładowanie `index.html`): 24 żądania, wszystkie do `127.0.0.1` (index.html, 4 CSS, 7 JS, `assets/icon-128.png`, `i18n/pl.json`, 11 woff2 z `fonts/`). Zero CDN i hostów zewnętrznych; CSP `default-src 'self'`; konsola bez błędów/ostrzeżeń.
- **Kontrast** (liczone ze zmiennych): jasny — ink/paper 12,0; ink-2/paper 5,1; ink-2/sidebar 4,7; amber-ink/paper 5,0; on-amber/amber 7,9; danger/raised 6,4. Ciemny — wszystkie >= 6,3. (ink-2/chip jasny: 4,49 przed korektą; po zmianie na `#675F55` >= 4,5.)
- **Klawiatura**: ArrowDown w pasku bocznym -> Tryby -> Ustawienia -> ArrowRight do przycisków w treści; Enter przełącza ekran.
- Brak poziomego przewijania przy 1280 i 1920 (`scrollWidth <= innerWidth`).


## TASK-52: ekran Start i panel nagrywania (mini)

Zrzuty 2x w `ui-zrzuty/` (Chromium headless, MOCK, okno 520x190, tło przezroczyste -> w zrzutach biel/ciemność kanwy).
Referencja: `web/frames/mini-rec-2`, `mini-text-pl-2`, `mini-busy-pl` (klatki z macOS) oraz kod `MiniRecorderView/AudioVisualizer/RecorderComponents/RecorderDestinationHUDView.swift`.

| Faza | Jasny | Ciemny |
|---|---|---|
| nagrywam (fala, czas, tekst, chipy) | ![](ui-zrzuty/panel-recording-light.webp) | ![](ui-zrzuty/panel-recording-dark.webp) |
| przetwarzam | ![](ui-zrzuty/panel-processing-light.webp) | ![](ui-zrzuty/panel-processing-dark.webp) |
| gotowe | ![](ui-zrzuty/panel-done-light.webp) | ![](ui-zrzuty/panel-done-dark.webp) |
| błąd | ![](ui-zrzuty/panel-error-light.webp) | ![](ui-zrzuty/panel-error-dark.webp) |

`prefers-reduced-motion` (statyczny wskaźnik zamiast fali): `ui-zrzuty/panel-reduced-motion.webp`.
Start w trakcie nagrywania (1280x800): `ui-zrzuty/ui-start-recording-light.webp`, `ui-zrzuty/ui-start-recording-dark.webp`.

Porównanie obok siebie (góra macOS, dół Linux):
![](ui-zrzuty/porownanie-panel-nagrywanie.webp)
![](ui-zrzuty/porownanie-panel-tekst.webp)
![](ui-zrzuty/porownanie-panel-przetwarzanie.webp)

### Wnioski
Zgodne z macOS: kapsuła papierowa z ramką i cieniem, bursztynowy przycisk stopu z ciemną obwódką i kwadratem, fala 15 słupków 3 px (grubsza
w środku, ten sam algorytm: faza 0,4, wzmocnienie `pow(rms,.7)`), kreskowana perforacja między sekcjami, pasek chipów (ikona + skrót w mono, pigułka),
przycisk trybu po prawej, kompaktowa kapsuła z łukiem i 5 kropkami w trakcie przetwarzania, układ tekst -> pasek -> chipy, 460/184 px.

Świadomie inne:
- **Skróty**: etykiety `Ctrl+Alt+C`, `Super+Enter` zamiast symboli `^⌥⌘`; bez odstępów wokół `+`, bo mono 10,5 px + 5 chipów ledwo mieści się w 460 px (macOS 10 pt ma więcej miejsca dzięki SF Mono i symbolom jednoznakowym). Ikony własne (SVG), nie SF Symbols.
- **Czas nagrania**: dodany przy przycisku (macOS go nie pokazuje; wymaganie zadania).
- **Czcionka**: Alegreya Sans (jak reszta UI) zamiast SF; tekst na żywo w sans, nie w systemowym.
- **Etykieta przetwarzania**: jedna („Przetwarzam”); macOS rozróżnia „Transkrybuję” i „Poprawiam” — kontrakt `state` ma jedno `processing`.
- **Faza „gotowe” i „błąd”**: w macOS to komunikaty statusu w pasku HUD (`RecorderStatusMessageCenter`); tu własny pasek z ikoną (ptaszek/ostrzeżenie) i `role=alert`.
- **Łuk w przycisku**: macOS cieniuje ring w jednym kolorze; tu obracający się łuk 270° (w reduced-motion nieruchomy).
- Okno na Waylandzie: zawsze-na-wierzchu i pozycja mogą być ignorowane (opis i degradacja w `ui/README.md`).

### Weryfikacja TASK-52
Playwright/Chromium, `python3 -m http.server --bind 127.0.0.1` (port 18911, wyłączony po pracy): 88 żądań (index + recorder, oba motywy), wszystkie do 127.0.0.1;
0 błędów i ostrzeżeń konsoli; brak poziomego scrolla (panel 520 px i Start 1280x800, jasny/ciemny); `aria-live` otrzymał „Błąd. …” po symulowanym błędzie;
po cyklu panel wraca do `is-hidden`; przy `reduced_motion=reduce` fala ma klasę `is-static`.

## TASK-53: Ustawienia, Tryby i cele zapisu

Zrzuty 1280x800 (Chromium headless, MOCK z danymi w kształcie rdzenia Rust), WebP w `ui-zrzuty/`.
Referencja macOS: kod SwiftUI `Views/Settings/AudioSetupView.swift`, `SaveTargetsSettingsView.swift`, `Modes/OutputProfileFormView.swift`, `OutputProfile.swift`, `SaveTarget.swift`.
Zrzutu działającej aplikacji z Maka **nie ma**: `ssh mac` odpowiada, ale `screencapture` przez SSH kończy się „could not create image from display” (brak sesji graficznej
dostępnej z SSH), a klatki `web/frames` obejmują tylko panel nagrywania. Porównanie opiera się więc na kodzie i na zrzutach Linuksa.

| Ekran | Jasny | Ciemny |
|---|---|---|
| Ustawienia: serwer, skrót, mikrofon | ![](ui-zrzuty/t53-ustawienia-serwer-light.webp) | ![](ui-zrzuty/t53-ustawienia-serwer-dark.webp) |
| Ustawienia: LLM, tekst (prompt, wypełniacze, zamiany) | ![](ui-zrzuty/t53-ustawienia-llm-light.webp) | ![](ui-zrzuty/t53-ustawienia-llm-dark.webp) |
| Ustawienia: wklejanie, dodatkowe | ![](ui-zrzuty/t53-ustawienia-tekst-light.webp) | ![](ui-zrzuty/t53-ustawienia-tekst-dark.webp) |
| Ustawienia: błąd walidacji pola | ![](ui-zrzuty/t53-ustawienia-blad-light.webp) | ![](ui-zrzuty/t53-ustawienia-blad-dark.webp) |
| Tryby: lista | ![](ui-zrzuty/t53-tryby-lista-light.webp) | ![](ui-zrzuty/t53-tryby-lista-dark.webp) |
| Tryby: cele zapisu | ![](ui-zrzuty/t53-tryby-cele-light.webp) | ![](ui-zrzuty/t53-tryby-cele-dark.webp) |
| Edycja trybu | ![](ui-zrzuty/t53-tryb-edycja-light.webp) | ![](ui-zrzuty/t53-tryb-edycja-dark.webp) |
| Edycja celu zapisu (błąd szablonu) | ![](ui-zrzuty/t53-cel-edycja-blad-light.webp) | ![](ui-zrzuty/t53-cel-edycja-blad-dark.webp) |

Zgodne z macOS: sekcje jako zgrupowane karty z tytułem (`Form .grouped`), wiersz = tytuł + dopisek po lewej, kontrolka po prawej; przełącznik „AI Enhancement” per tryb
(tu „Poprawianie tekstu (LLM)”); wybór „Output” (paste/clipboard/file/command/url jak `OutputMode`) i „Save Target” filtrowany do pasujących celów; edytor celu z sekcjami
Ogólne (nazwa, ikona) i Strategia (rodzaj: plik/polecenie/URL, katalog, szablon nazwy, format, dopisywanie); tryb domyślny (plakietka); stan pusty celów z zachętą do dodania.

Świadomie inne / poza zakresem modelu Rust:
- **Pola macOS bez odpowiednika w `OutputProfile` Rust**: wyzwalacze (aplikacja/strona), dostawca i model AI per tryb, kontekst (zaznaczony tekst/schowek/ekran), „Auto Send”,
  skrót zakończenia, własne ustawienia wklejania per tryb. UI pokazuje tylko to, co niesie `OutputProfile` (id, nazwa, ikona, wyjście, cel, enhance, prompt, język).
- **Ikona**: pole tekstowe z emoji + 10 gotowych (macOS: nazwa symbolu SF i `ModeIconPicker`).
- **Mikrofon**: pole tekstu (nazwa węzła PipeWire) zamiast listy urządzeń z priorytetami — backend nie udostępnia listy urządzeń.
- **Zapis**: macOS zapisuje przyciskiem „Save Changes” w formularzu trybu; Ustawienia tu zapisują się po opuszczeniu pola (jak natywne `@AppStorage`), edytory trybu/celu przyciskiem „Zapisz”.
- **Cele zapisu** są na ekranie Tryby (macOS: Ustawienia → skróty → Save Targets) — mniej przeskakiwania z gamepadem.
- **Klucze API**: wyłącznie pole hasła; wartość nigdy nie wraca z backendu (`"***"`), przycisk „Usuń klucz”.

Weryfikacja (`ui/tests/ui_tests.py` + jednorazowe skany Playwright dla sieci i kontrastu; wszystko przechodzi): 0 żądań poza 127.0.0.1 (skan sieci wszystkich ekranów), 0 błędów/ostrzeżeń konsoli na Ustawieniach, Trybach, Historii; brak poziomego scrolla przy 1280 i 820 px;
kontrast tekstu >= 4,5:1 na wszystkich ekranach w obu motywach (skan wszystkich węzłów tekstowych; jedyny wyjątek to wyłączona kontrolka „Skrót wklejania” — komponenty nieaktywne
są wyjęte spod WCAG 1.4.3, podpowiedź pod nią ma pełny kontrast); `prefers-reduced-motion` zeruje przejścia przycisków i przełączników; fokus `:focus-visible` 3 px; ARIA:
`role=switch`, `radiogroup`, `aria-invalid` + `aria-describedby` na polach z błędem, `role=alert` na błędzie formularza; nawigacja strzałkami/padem przez istniejącą nawigację przestrzenną
(`Escape` = powrót z edytora). Walidacja UI = port `Config::validate`/`validate_target` (te same komunikaty; testy pokrywają: URL, zakresy, skrót, język, `..` w katalogu, katalog starej usługi,
nieznany znacznik szablonu, `/` i `.` w nazwie, URL ftp, id `[a-z0-9_-]{1,64}`, wyjście bez celu / niepasujący cel).

## TASK-54: Historia transkrypcji

| Widok | Jasny | Ciemny |
|---|---|---|
| Lista + podgląd (grupowanie po dacie) | ![](ui-zrzuty/t54-historia-lista-light.webp) | ![](ui-zrzuty/t54-historia-lista-dark.webp) |
| Szukanie („ŻEBY odpisać” znajduje „żeby odpisać”) | ![](ui-zrzuty/t54-historia-szukanie-light.webp) | ![](ui-zrzuty/t54-historia-szukanie-dark.webp) |
| Brak wyników | ![](ui-zrzuty/t54-historia-pusto-light.webp) | ![](ui-zrzuty/t54-historia-pusto-dark.webp) |
| Podgląd surowego tekstu | ![](ui-zrzuty/t54-historia-surowy-fokus-light.webp) | ![](ui-zrzuty/t54-historia-surowy-fokus-dark.webp) |

Referencja macOS: `Views/History/InlineHistoryView.swift` (pole „Search transcriptions…”, pasek akcji Analyze/Export/Delete/Select All, `Form .grouped` z jedną sekcją na wpis,
rozwijana karta z kartami tekstu, przycisk „Load More”, stan pusty z ikoną + „No transcriptions yet” / „No results found” + podpowiedź).

Zgodne: pole szukania u góry, stany puste (osobne dla braku wpisów i braku wyników z podpowiedzią), karta Końcowy/Surowy, kopiuj, usuń, doczytywanie porcjami.
Świadomie inne:
- **Układ lista | podgląd** zamiast kart rozwijanych w miejscu: wirtualizacja wymaga stałej wysokości wiersza, a rozwijane wiersze o zmiennej wysokości psułyby ją i przewijanie. Przy < 900 px podgląd zastępuje listę.
- **Grupowanie po dacie** (Dziś / Wczoraj / „Środa, 7 października”) — macOS pokazuje datę w każdym wierszu; tu nagłówki dnia są lżejsze przy 5000 wpisów.
- **Brak** zaznaczania wielu wpisów, eksportu i „Analyze” (poza zakresem AC; backend ma tylko `history_delete` pojedynczo).
- **Wklej ponownie**: przycisk jest w UI (`caps.paste`), ale rdzeń nie ma komendy `paste_text` — w Tauri przycisk jest ukryty do czasu dodania komendy.

Wydajność (Chromium headless, MOCK z 5000 wpisami, 1280x800, `tests/ui_tests.py`):

| Pomiar | Wynik |
|---|---|
| Pierwszy render (lista + podgląd, 200 wpisów, wraz z `list_modes`) | 64–67 ms |
| Węzłów DOM listy niezależnie od liczby wpisów | ~25 (max 25 przy przewijaniu 600 klatek) |
| Przewijanie 600 klatek (400 w dół, 200 w górę, z doczytywaniem stron) | p50 16,7 ms, p95 17,2 ms, max 19–28 ms (limit odświeżania 60 Hz; brak klatek > 30 ms w typowym przebiegu) |
| Szukanie w 5000 wpisach (od wpisania do odświeżonej listy, w tym 150 ms debounce i 20 ms opóźnienia MOCK) | ~320 ms |
| Doczytanie wszystkich 5000 wpisów przez przewijanie | tak (porcje po 200, `Wczytano N z 5000` w stopce) |

Dostępność: `role=listbox` + `role=option` (`aria-selected`, `aria-posinset`/`aria-setsize` względem całości), roving tabindex, strzałki/Page/Home/End, Enter -> podgląd, Delete -> przycisk usuwania,
komunikat `role=status` o liczbie wyników, karty Końcowy/Surowy jako `radiogroup`, usuwanie z potwierdzeniem, fokus wraca na sąsiedni wiersz po usunięciu.
