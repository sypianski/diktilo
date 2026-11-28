# Diktilo UI (okno Tauri)

Frontend okna Diktilo na Linuksie/Steam Decku (PC-002, TASK-51). Czysty HTML/CSS/JS, **bez bundlera i bez npm**
(klasyczne skrypty, brak kroku budowania; Tauri ładuje katalog `ui/` jako `frontendDist`). Układ i paleta odtwarzają aplikację macOS
(pasek boczny 220 px + treść, motyw C "Taśma").

## Uruchomienie z mockiem (przeglądarka)

```bash
cd linux/ui
python3 -m http.server 8765 --bind 127.0.0.1
# otwórz http://127.0.0.1:8765/  (brak window.__TAURI__ => automatycznie MOCK)
```

Skrót do ekranu: `#start`, `#history`, `#modes`, `#settings`. Nie uruchamiaj serwera na publicznym interfejsie.

## Struktura

| Plik | Rola |
|---|---|
| `index.html` | szkielet, sprite ikon SVG (inline), CSP `default-src 'self'` |
| `css/fonts.css` | `@font-face` dla lokalnych woff2 (`fonts/`, licencje OFL w `fonts/OFL-*.txt`) |
| `css/tokens.css` | **tokeny**: paleta jasna/ciemna, typografia, promienie, rozmiary |
| `css/components.css` | przyciski, karty, pola, przełączniki, segmenty, listy, paski, fokus |
| `css/app.css` | układ okna (sidebar + treść), ekrany, responsywność |
| `i18n/pl.json` | wszystkie teksty UI (klucz -> tekst, `{zmienna}`); nowy język = nowy plik + wpis w `I18n.available` (`js/i18n.js`) |
| `js/bridge.js` | warstwa UI <-> backend: implementacja Tauri albo MOCK |
| `js/validate.js` | walidacja i drobna logika po stronie UI (port `Config::validate`, `validate_target`, `fold`, `slug`, `render_filename`); używa jej też MOCK jako „backend” |
| `js/mock.js` | MOCK w kształcie rdzenia Rust: config, `ModesFile` (6 trybów, 3 cele), 5000 wpisów historii, symulowany strumień zdarzeń |
| `js/components.js` | helpery DOM (`UI.h`, przełącznik, segmenty, toast) i `UI.featureGate` (funkcje schowane, TASK-63.11) |
| `js/features.js` | rejestr funkcji schowanych `Features` (flagi `modes`, `saveTargets`, `dictionary`, migracje raz, detektory) |
| `js/dict.js`, `css/dict.css` | Słownik i zamiany (TASK-59.9): `Dict.create({data, hasLlm, onOpenModes})` — komponent osadzany przez `view-modes.js` za bramką `dictionary` |
| `js/icons.js` | dodatkowe symbole SVG (wstrzykiwane; wspólne dla `index.html` i `recorder.html`) |
| `js/recorder-ui.js` | wspólne klocki nagrywania: fala poziomu (`RecUI.wave`), licznik, chipy skrótów |
| `css/recorder.css` | styl fali i panelu nagrywania |
| `recorder.html` + `js/recorder.js` | **panel nagrywania (mini)** – osobna strona/okno (TASK-52) |
| `js/forms.js` | klocki formularzy (wiersz z podpowiedzią i błędem pola, pola, selecty) |
| `js/views.js` | ekran Start |
| `js/view-settings.js` | Ustawienia: wszystkie pola `Config` (TASK-53) |
| `js/view-modes.js` | Tryby (profile wyjścia) i cele zapisu: lista, edytory, CRUD (TASK-53) |
| `js/view-history.js` | Historia: wirtualna lista, szukanie, podgląd (TASK-54) |
| `css/forms.css` | formularze i Historia |
| `tests/ui_tests.py` | testy walidacji, mapowania bridge, ekranów, funkcji schowanych i wydajności (Playwright, bez npm; `CHROMIUM_PATH=/snap/bin/chromium`, gdy playwright nie ma własnego chromium) |
| `js/app.js` | nawigacja, motyw, nawigacja strzałkami (klawiatura/pad) |
| `js/theme-init.js` | ustawia motyw przed malowaniem (osobny plik przez CSP) |
| `js/theme-follow.js` | tryb Deck + „Auto”: motyw za tłem terminala (komenda `terminal_theme`, odświeżanie co 60 s i przy fokusie; TASK-80) |
| `js/deck-init.js` | tryb układu Deck: klasa `.deck` na `<html>` przed malowaniem (TASK-65.5) |
| `js/deck.js` | klocki trybu Deck: `Deck.paged` (strony), `Deck.tabs` (zakładki sekcji), `Deck.textPager`, `Deck.pagerBar` |
| `css/deck.css` | tokeny i układ trybu Deck (wszystko pod `:root.deck`) |
| `css/keyboard.css` | style wspólnej klawiatury ekranowej `.kbd-*` (+ `.pad-hint`/`.pad-key` wspólne ze ściągawką i Tikety); ładują je `index.html` i `fidbek.html` (TASK-66.6) |
| `fidbek.html`, `css/fidbek.css`, `js/fidbek.js` | osobna strona okna fidbeku — popup na środku ekranu (TASK-90; nie ładuje `padnav.js`/`deck.js`; własna pętla Gamepad API) — sekcja „Fidbek z oknem jako popup” niżej |

## Tryb Deck: 1280x800 bez przewijania (TASK-65.5)

Osobny tryb układu dla Steam Decka w trybie gry (gamescope, okno pełnoekranowe 1280x800); zwykły Linux bez zmian.

- **Włączanie**: `?ui=deck` / `?ui=desktop` w URL (podgląd z mockiem, testy; wygrywa) albo `window.__DIKTILO_UI__ = "deck"` — wstrzykuje go powłoka
  Tauri (skrypt startowy przed skryptami strony), gdy `window::ui_mode` = Deck: `DIKTILO_UI=deck|desktop` jawnie, inaczej automatycznie pod gamescope
  (`GAMESCOPE_WAYLAND_DISPLAY` / `XDG_CURRENT_DESKTOP`). `js/deck-init.js` ustawia `.deck` i `data-ui` na `<html>`, `Deck.on` mówi ekranom, który tryb.
  Powłoka w trybie Deck: okno `main` pełnoekranowe i bez dekoracji, panel `recorder` nigdy się nie pokazuje (nakładkę ma usługa systemd).
- **Tokeny** (`css/deck.css`): typografia 15/17/19/23/32 px, `--hit` 56 px (najmniejszy cel 48 px), sidebar 248 px, pozycje nawigacji 64 px.
- **Bez przewijania**: `.content` i listy mają `overflow:hidden`; długie treści dzielą się na strony (`Deck.paged`: przyciski „‹ Poprzednia / Następna ›”,
  PageUp/PageDown; cięcie tylko na górnej krawędzi elementów z `Deck.BREAK`, elementy `ATOMIC` — wiersz ustawień, karta trybu, wiersz listy — nigdy
  nie są przecięte; fokus na elemencie z innej strony, np. strzałką/padem, sam przełącza stronę). Ekrany: Start = dwie kolumny (bez stron);
  Historia = lista stronicowana z całych wierszy (nagłówek dnia powtarzany u góry strony, „Wpisy a–b z N”, PageDown wybiera pierwszy wiersz następnej
  strony) + podgląd, którego długi tekst dzieli się na strony całych linii (`Deck.textPager`). Historia na Decku (TASK-66.3): nagłówek w jednym wierszu
  (tytuł + licznik | pole szukania 460 px), lista : podgląd = 1 : 1,5, wiersz = 3 linie tekstu bez godziny i podpisu (strona mieści 5 wpisów), metadane
  w podglądzie jako jedna linia mono („tryb · czas · język · słowa”, bez źródła), przełącznik Końcowy/Surowy tylko gdy teksty się różnią, przyciski w jednym
  rzędzie z koszem po prawej (aria-label + title; pierwsze naciśnięcie pokazuje napis „Potwierdź usunięcie”, wygasa po 4 s); Tryby (lista i edytory) w `Deck.paged` z nagłówkiem i
  przyciskami Zapisz/Anuluj stale na ekranie; Ustawienia = pionowe zakładki grup (`Deck.tabs`), każda w `Deck.paged` (opis niżej: „Tryb Deck: ekran Ustawienia”).
- **Pasek stanu usługi** (TASK-65.1): `#status-slot` w sidebarze (nad Ustawieniami) — pusty nie zajmuje miejsca, w trybie Deck ma gotowy styl karty. Wypełnia go `js/service.js` (opis niżej, „Okno jako interfejs usługi”).
- **Pad**: obsługa kontrolerem — sekcja niżej („Tryb Deck: obsługa padem”).
- Testy: `tests/ui_tests.py` (sekcja „tryb Deck”): włączanie i desktop bez zmian, każdy ekran/zakładka/strona w 1280x800 — `scrollHeight <= clientHeight`
  dla html/body/main i każdego kontenera `overflow: auto|scroll`, brak elementów przeciętych granicą strony, przyciski w oknie. `DIKTILO_DECK_SHOTS=<katalog>`
  zapisuje zrzut PNG każdej sprawdzanej strony.

## Tryb Deck: obsługa padem (TASK-65.6)

Cały interfejs w trybie Deck obsługuje się samym kontrolerem (Deck, 8BitDo) albo klawiaturą; desktop bez zmian (moduł nic nie robi bez `.deck`,
`app.js` zostawia wtedy strzałki modułowi).

- **Jeden moduł fokusu**: `js/padnav.js` (`window.PadNav`). Wejście = akcje abstrakcyjne `up/down/left/right/activate/back/prevScreen/nextScreen/prevPage/nextPage`.
  `PadNav.dispatch(akcja, źródło)` wysyła syntetyczny `keydown` z klawiszem akcji na element z fokusem — najpierw obsługują go widoki (lista Historii,
  Escape edytora trybu, PageUp/PageDown w `Deck.paged`), dopiero bez `preventDefault` moduł. Klawiatura i pad idą więc tą samą ścieżką (testy klawiaturą = testy pada).
- **Mapowanie**:

  | Akcja | Pad (standard) | Klawiatura |
  |---|---|---|
  | kierunki (fokus przestrzenny) | d-pad (12–15), lewy drążek (martwa strefa 0,5) | strzałki |
  | A — aktywuj | A (0) | Enter, Spacja |
  | B — wstecz | B (1) | Escape, Backspace (poza polem tekstowym) |
  | poprzedni/następny ekran (Start, Historia, Tryby, Ustawienia, z zawijaniem) | L1/R1 (4/5) | `[` `]` albo Q/E |
  | poprzednia/następna strona | L2/R2 (6/7) | PageUp/PageDown |

  Nieużywane celowo: View/Menu (8/9 — domyślne „przytrzymaj i mów” usługi), L3/R3 (10/11 — fidbek na zwykłym padzie), Steam (16). X/Y (2/3) działają
  tylko przy otwartej klawiaturze ekranowej (X usuń, Y spacja); poza nią nic nie robią.
  Przytrzymany kierunek powtarza się po 400 ms co 120 ms. Pętla `requestAnimationFrame` działa tylko w trybie Deck, gdy okno jest widoczne i ma fokus,
  i tylko gdy `getGamepads()` zwraca pad (start na `gamepadconnected`/`focus`/`visibilitychange`); przycisk trzymany w chwili startu pętli nie odpala akcji.
- **Fokus przestrzenny**: kandydat musi leżeć w kierunku; najpierw „wiązka” (rzut w poprzek nakłada się na element z fokusem — ta sama kolumna/wiersz,
  np. kolumna paska bocznego), potem reszta; wynik = odstęp krawędzi + 3 × odstęp rzutów + 0,3 × różnica środków. Liczą się tylko elementy widoczne na
  bieżącej stronie. `Deck.paged`: w dół, gdy fokus opuściłby stronicowany blok (z pagera, ze stałych akcji) = następna strona (fokus na jej pierwszym
  elemencie); w górę z treści strony > 1 = poprzednia (fokus na ostatnim). Pager i akcje są osiągalne w dół z końca strony.
- **A**: przycisk/przełącznik/segment/wiersz = klik (dokładnie raz — natywna aktywacja Enter/Spacji jest wstrzymana); pozycja paska bocznego = ekran + fokus
  na pierwszym sensownym elemencie (Nagrywaj, wybrany wiersz Historii, wybrana zakładka Ustawień, `[data-autofocus]`, inaczej pierwszy widoczny);
  **pole tekstowe**: A z pada otwiera wspólną **klawiaturę ekranową** (niżej); Enter ze zwykłej klawiatury i samo pisanie na fokusie pola włączają
  edycję w polu (`.pad-editing`; strzałki ruszają karetkę, kierunek z pada i B/Escape/Enter w `input` kończą edycję bez utraty wartości — `blur` daje
  natywne `change`, czyli zapis jak przy wyjściu z pola); **`<select>`** = własna lista wyboru `.pad-picker` (kierunki, A ustawia i wysyła `input`+`change`, B anuluje). Natywny popup
  `<select>` w WebKitGTK to osobne okno GTK — pod gamescope niepewne i nietestowalne, a strzałki na zamkniętym selekcie zmieniałyby wartość zamiast ruszać fokus.
- **B**: lista wyboru → zamknij; edycja pola → koniec edycji; podgląd Historii → wybrany wiersz listy; ekran podrzędny (edytor trybu/celu) → Wróć
  (Escape w edytorze = Anuluj jak dotąd); pole sekcji Ustawień → jej zakładka; inna treść → pozycja ekranu w pasku bocznym; pasek boczny → nic.
  W trybie Deck Escape w wyszukiwarce Historii nie czyści zapytania.
- **Klawiatura ekranowa** (`js/keyboard.js`, `window.Keyboard`, TASK-66): jedna nakładka dla wszystkich pól `input`/`textarea` (zamiast Steam+X). Dolna
  nakładka na całą szerokość (ok. 440 px): echo pola z kursorem (pole pod nakładką może być niewidoczne; hasło jako •), rząd polskich liter ą ć ę ł ń ó ś ź ż,
  QWERTY, rząd z Shift i ⌫, dolny rząd (123/ABC, `,`, spacja, `.`, ⏎ tylko w `textarea`, kursor ◀ ▶, Gotowe). Klawisze funkcyjne niosą w rogu swój przycisk pada
  (⇧ L1, ⌫ X, 123 R1, spacja Y, ◀ ▶ L2/R2, Gotowe B albo `doneKey`); rząd podpowiedzi pod klawiaturą jest tylko z `opts.extraHint` (Tikety). Moduł jest samodzielny (własna
  siatka klawiszy i nawigacja po środkach klawiszy); `padnav.js` tylko kieruje do niego akcje, gdy jest otwarty. Pad: d-pad ruch, A wpisz, X usuń, Y spacja,
  L1 wielka litera na jedną literę, R1 litery ↔ cyfry i znaki, L2/R2 kursor, B albo Gotowe zamyka. Pola `number`/`tel` otwierają się na cyfrach. Zamknięcie
  wysyła jedno `change`, gdy wartość się zmieniła (każdy klawisz wysyła `input`); dotyk/mysz na klawiszu działa, dotknięcie poza nakładką zamyka, zmiana ekranu
  zamyka. Zwykła klawiatura przy otwartej nakładce pisze do pola (Spacja = A).
  Style leżą w `css/keyboard.css` (nie w `deck.css`); nakładkę używa też `fidbek.html` (rozstrzygnięcie 7a: Steam + X przestaje być wskazówką, `Keyboard.open`
  zależy od `UI.h` z `js/components.js` i `I18n` — fidbek.html dołącza `i18n.js` + `components.js` i wczytuje `i18n/pl.json` przed pierwszym otwarciem).
- **Zakładki Ustawień**: wybór podąża za fokusem (kierunki od razu pokazują sekcję, w prawo = jej pola).
- **Widoczny fokus** (`css/deck.css`): obrys 3 px `--focus-ring` w środku elementu (nie ucina go okno strony) + poświata `--accent-fill-strong`; na
  elementach z bursztynowym tłem obrys `--on-amber`. `.padnav` na `<html>` = ostatnie wejście z pada/klawiatury (programowy `focus()` też widać), znika
  przy dotyku/myszy. Tylko outline/box-shadow — układ się nie przesuwa.
- **Ściągawka zamiast legendy** (`js/sciagawka.js`, `css/sciagawka.css`; wybór usera z serii elektilo „diktilo-sciagawka-ux”, 2026-11-24; konstytucja UI
  Decka §2a pkt 3a, wyjątek od §2b pkt 4): dawnej legendy `.pad-legend` na dole okna nie ma. Na ekranie zostaje podpis „≡ przytrzymane: skróty” w prawym
  dolnym rogu treści (Deck; `.content` ma na niego 32 px dolnego marginesu, fokus padem go pomija) albo „F1: skróty” w pasku bocznym (komputer). Ściągawka to
  karta na przyciemnionym tle: zakładki Start, Historia, Tryby, Ustawienia, Klawiatura (tylko Deck), Wszędzie; otwiera się na zakładce bieżącego ekranu
  (albo Klawiatury, gdy jest otwarta klawiatura ekranowa) ze znacznikiem „· tu jesteś”; bez paska podstaw i bez stopki — podstawy i skróty globalne
  (dyktowanie usługi z `hotkey_label`, ściągawka, fidbek L4 + R4) są w zakładce „Wszędzie”. Wiersz = opis z lewej, przyciski z prawej, > 5 wierszy = dwie
  kolumny. Deck pokazuje przyciski pada, komputer klawisze; wiersze bez odpowiednika na danym urządzeniu znikają. Treść: tabela `SKROTY` w `sciagawka.js`.
  Otwiera i zamyka: ≡ przytrzymane ≥ 400 ms bez View (`padnav.js`, Gamepad API; View + ≡ i krótkie ≡ nic) albo F1, a poza polem tekstowym także `?`; B, Esc,
  Backspace i klik obok zamykają; L1/R1, `[` `]`, Q/E i ←/→ zmieniają zakładkę. Przy otwartej ściągawce akcje pada i klawisze nie docierają do okna pod spodem;
  po zamknięciu fokus wraca tam, gdzie był. Druga droga przełączenia (F1 z układu Steam Input) w ciągu 700 ms od pierwszej jest pomijana.
  Podpis skrótu pod kartą nagrywania na Starcie jest tylko na komputerze. Pasek boczny jest w pionie zamkniętą kolumną (z Ustawień w dół fokus nie ucieka
  do treści).
- **Diagnostyka** (test na Decku): przy pierwszym odczycie pada `console.info("pad: <id> mapping=<mapping>")`, toast „Pad: <id>” (z dopiskiem przy
  mapowaniu niestandardowym), `data-pad="standard|other"` na `<html>`. WebKitGTK w Tauri (wry 0.57) nie przekazuje konsoli na stdout (`enable-write-console-messages-to-stdout`
  nieustawione), więc w logu okna tego nie ma — dowodem jest toast albo devtools.
- **Zapasowe źródła** bez zmian w module: Steam Input może mapować pad na klawiaturę z tabeli wyżej (szablon dla skrótu non-Steam), a rdzeń może kiedyś
  emitować zdarzenie `nav {action}` — `PadNav.connectCore()` podpina `Bridge.on('nav', PadNav.fromCore)` (dziś nikt go nie emituje i nikt tego nie woła).
- Testy (`tests/ui_tests.py`, `pad_tests`; sam pad + Deck: `DIKTILO_UI_ONLY=pad`): BFS po strzałkach z elementu startowego na każdym ekranie, w edytorze
  trybu i przez wszystkie zakładki Ustawień (każda kontrolka osiągalna), Enter/Esc (przełącznik raz, podgląd Historii, edytor, edycja pola, lista wyboru),
  L1/R1, PageUp/PageDown, fałszywe Gamepad API (`navigator.getGamepads` z mapowaniem standard: d-pad, drążek z martwą strefą, powtarzanie, A/B/L1/R1/L2/R2,
  View/Menu/Steam/L3/R3 bez skutku, pętla stoi przy ukrytym oknie), obrys fokusu na 13 typach elementów, desktop bez pętli. Ściągawka: `sciag_tests`
  (`DIKTILO_UI_ONLY=sciag`); wszystkie sekcje okna bez testów desktopu: `DIKTILO_UI_ONLY=deck`.
  `DIKTILO_PAD_SHOTS=<katalog>` zapisuje zrzuty z fokusem.

## Tryb Deck: ekran Tryby (TASK-66.4)

Tylko pod `:root.deck`; desktop zostaje bez zmian (karty z przełącznikiem LLM, bramka z opisem, edytor jednokolumnowy).

- **Nagłówek = jeden wiersz** (pierwszy wiersz fokusu): poziome zakładki **Tryby | Cele zapisu | Słownik** (`Deck.tabs(sekcje, {horizontal, external, titles, key})`; trzecia zakładka, Słownik z TASK-59.9, to dopisana sekcja i tytuł), po prawej przełącznik **„Własne tryby”** (`#gate-modes`, logika `Features.modes` bez zmian) i **„Nowy tryb”**. Karty z opisem funkcji na tym ekranie nie ma (teksty `feat.modes.*` zostają w i18n; opis jest tylko `aria-describedby` przełącznika). Przy wyłączonych trybach: tytuł, przełącznik i notka „Wyłączone — ustawienia zachowane”.
- **Zakładki padem**: ←/→ na zakładce przełącza zakładki (fokus przestrzenny trafia na sąsiednią zakładkę, a handler `focusin` w `padnav.js` włącza jej panel); z ostatniej zakładki w prawo fokus idzie dalej, do przełącznika. L1/R1 nadal zmieniają ekran, L2/R2 strony. Legenda na zakładce pokazuje „Zakładka”.
- **Kafle**: 2 w rzędzie, `<button class="mode-tile">` bez przycisków w środku — ikona, nazwa, wyjście (+ cel zapisu), chip „LLM: włączony/wyłączony”, język, znacznik „Domyślny”. A na kaflu otwiera edytor; po powrocie fokus wraca na ten kafel (lub wiersz celu), a zakładka jest zapamiętana.
- **Edytor trybu**: dwie kolumny w 1280x800 na jednej stronie. Lewa: nazwa, wyjście, cel zapisu, język. Prawa: **ikona (tylko 10 gotowych, siatka 5x2, bez pola tekstowego)**, przełącznik LLM, prompt, „Ustaw jako domyślny” i kolejność (góra/dół; działają od razu, tylko dla istniejącego trybu), identyfikator drobnym drukiem (pole ukryte, wartość liczona z nazwy). Pola tekstowe otwierają wspólną klawiaturę ekranową (A). Edytor celu zapisu zostaje jak był (strony `Deck.paged`).

## Słownik i zamiany (TASK-59.9, wybór UX 66.8 `wybor/slownik-linux`)

Trzecia zakładka ekranu Tryby na Decku (**Tryby | Cele zapisu | Słownik**, ←/→ na pasku) i dodatkowa sekcja pod celami zapisu na desktopie; oba za bramką `UI.featureGate`
(`#gate-dict`, flaga `Features.dictionary`). Logika w `js/dict.js`, widok osadza `view-modes.js` (dane `dictData` wczytuje razem z trybami przez `Bridge.getConfig`).

- **Dane**: tylko `Bridge.getConfig/setConfig` — pola `replacements` (pary `[oryginał, zamiennik]`), `vocabulary` (terminy) i `filler_words`. `vocabulary_file` jest chronione (nieruszane). Zapis idzie od razu przy
  każdym dodaniu/edycji/usunięciu i niesie **patch jednego pola** (`Bridge.setConfig` scala go ze świeżym configiem, klucze API `"***"` zostają); błąd z rdzenia pokazuje się przy polu, a lista wraca do poprzedniego stanu.
  Gdy `get_config` się nie powiedzie, ekran pokazuje błąd i niczego nie zapisuje (zapis z pustej listy skasowałby dane).
- **Jedna lista „Słowa i zamiany”** bez nagłówków sekcji, z odznaką rodzaju (`zamiana` / `termin`): wiersz zamiany = „oryginał → zamiennik” + ✎, wiersz terminu = termin + ✕ (usuwa od razu). Zamiany idą w kolejności z configu,
  potem terminy. **Pierwszy wiersz = pola dodawania** (oryginał | zamiennik): zamiennik **pusty = termin** (przycisk zmienia się na „Dodaj termin” / „Dodaj zamianę”), niepusty = zamiana.
  **A / klik na wierszu = edycja w miejscu** (te same pola w wierszu, Zapisz / Anuluj / Usuń; Enter i Esc działają przy zwykłej klawiaturze). Pole **„Szukaj w słowniku”** filtruje po oryginale, zamienniku i terminie bez względu na
  wielkość liter i diakrytyki (`Validate.fold`), z licznikiem „Pokazano n z m”.
- **Słowa wypełniające**: sekcja pod listą (chipy z ✕ — usuwa od razu — i pole dodawania).
- **Walidacja przy polu** (`Validate.termError / replacementError / fillerError`, `Forms.errorSlot` = komunikat + `aria-invalid`): limity jak `Config::validate` (zamiany ≤ 1000, oryginał ≤ 500, zamiennik ≤ 2000 znaków;
  wypełniacze ≤ 1000, słowo ≤ 100; terminy ≤ 2000, każdy niepusty, bez znaków sterujących, ≤ 80 znaków) plus duplikaty (bez wielkości liter i diakrytyków). `Validate.validateConfig` sprawdza też `vocabulary`;
  test UI porównuje limity i komunikat ze źródłem Rust (`config.rs`, `vocabulary.rs`).
- **Pasek ostrzeżenia** nad listą **tylko gdy żaden tryb nie ma włączonego LLM** (`file.modes`): „termin pomaga poprawiać pisownię tylko przy włączonym LLM”, przycisk **Otwórz Tryby** (Deck: zakładka Tryby z fokusem na pasku; desktop: karty trybów).
- **Klawiatura ekranowa** (pole z A → `js/keyboard.js`) zasłania dół okna, więc na czas edycji pola (`.pad-editing`) reszta ekranu chowa się (`.dict[data-typing=add|search|row|fill]`, `.feature-gate.dict-typing`): wiersz pól
  jest wtedy u góry, nad klawiaturą (echo pola w nakładce i tak jest); po „Gotowe” wszystko wraca.
- **Bramka (TASK-63.11)**: przełącznik z opisem „co to jest”; `Features.dictionary` włącza się sam (`Features.runConfigMigrationOnce(config)`, osobny znacznik `diktilo.features.migrated.cfg.v1`), gdy config ma zamiany albo terminy
  (wypełniacze mają niepuste wartości domyślne, więc się nie liczą). **Uwaga**: flaga jest tylko po stronie UI (jak `modes`/`saveTargets`) — wyłączenie ukrywa ekran, ale **nie zawiesza** zapisanych zamian i terminów w demonie;
  notka na wyłączonej bramce mówi to wprost. Prawdziwe zawieszenie wymaga pola w configu (Rust).
- Stronicowanie `Deck.paged` (wiersz = `.list > li`, niepodzielny), pad: każda kontrolka osiągalna kierunkami; test `PAD_BFS` w `tests/ui_tests.py`.

## Tryb Deck: ekran Ustawienia (TASK-66.5)

Tylko pod `:root.deck`; desktop zostaje bez zmian (karty sekcji, podpowiedzi zawsze widoczne, hasła jako pola, „Przechwyć”, `audio_device` w karcie skrótu).

- **Grupy = pionowe zakładki z pełnymi nazwami** (`Deck.tabs`, tablist 280 px): **Wygląd**, **Serwer**, **Skrót i nagrywanie**, **Wklejanie i sygnalizacja**, **Zaawansowane**. Każda w `Deck.paged`.
  „Zaawansowane” to długa grupa (LLM, przetwarzanie tekstu, opis „Własne tryby”, dodatkowe/chronione/nieznane pola) z podtytułami `.sub-title`
  (element graniczny stron, `Deck.BREAK`/`ATOMIC`; podtytuł nie zostaje sam na dole strony — „keep with next” w `Deck.paged`). Reguła zakładek bez zmian: wybór podąża za fokusem, w prawo = do pól grupy.
- **Podpowiedzi**: przy nazwie pola przycisk „?” (`Forms.row(…, {help:true})`, 48 px, `aria-label` „Podpowiedź: <nazwa>”, `aria-expanded`, `aria-controls`); treść jest zwinięta, A rozwija ją pod nazwą (fokus zostaje na „?”),
  drugie A zwija. „?” leży w kolumnie nazw, więc strzałka w lewo z pola prowadzi do „?”, a w dół z pola do pola następnego wiersza. Wiersze bez podpowiedzi nie mają „?”.
- **Zapis i błąd**: w nagłówku ekranu stale `role="status"`: „✓ Wszystkie zmiany zapisane” (po zapisie z godziną „, HH:MM”) albo „✕ N pól nie zapisanych” (liczone po polach z błędem — także błąd z pisania na żywo);
  błąd pola nadal pod polem, a zwinięty blok z błędem sam się rozwija. Toast „Zapisano ustawienia” jest tylko na desktopie. Zapis pole po polu (`commit`) bez zmian.
- **Klucze API** (`speaches_api_key`, `llm_api_key`): stan słowem „Klucz zapisany” / „Brak klucza” + przyciski „Zmień” (przy braku klucza „Dodaj klucz”) i „Usuń klucz”.
  Pole do wklejenia pojawia się dopiero po A na „Zmień”: to wspólna klawiatura ekranowa (`Keyboard.open` na ukrytym polu hasła, echo zamaskowane, B = gotowe = zapis). „Usuń klucz” wymaga drugiego A
  („Potwierdź usunięcie”, wygasa po 4 s albo po zmianie fokusu). Semantyka jak na desktopie: wartość idzie przez `commit` (walidacja UI, potem `set_config`), po zapisie klucz to `"***"`, rdzeń przy `"***"` zachowuje
  zapisany klucz, a zmiana adresu przy `"***"` jest odrzucana po stronie rdzenia („Klucz przypięty do adresu”, `linux/CLAUDE.md`). Sekretu nie ma w DOM.
- **Skrót i nagrywanie**: widoczne **skrót** (pole `hotkey` + podpis `hotkey_label` z rdzenia, odświeżany po zmianie `hotkey`/`hotkey_backend`; bez „Przechwyć”), **tryb** (`hotkey_mode`) i **metoda** (`hotkey_backend`), **Mikrofon**;
  reszta (`hotkey_max_recording_secs`, `hotkey_debounce_ms`) pod zwijanym „Zaawansowane nagrywanie ▾” (`aria-expanded`).
- **Mikrofon** (decyzja 7a): z `Bridge.caps.audio` wiersz „Mikrofon” to przycisk z nazwą bieżącego urządzenia i „›” (puste `audio_device` = „Domyślny mikrofon”); A otwiera okienko pośrodku
  (`PadNav.openDialog` — ta sama obsługa co lista wyboru: zakres fokusu, B zamyka, fokus wraca na wiersz): lista urządzeń (`list_audio_devices` → `[{id, name}]`, `id` trafia do `audio_device`), miernik poziomu (`role="meter"`,
  zdarzenia `level` podczas testu) i **Testuj** (`mic_test {device}` → po ~2,5 s `{ok, peak}`); A na urządzeniu zapisuje je od razu, „Gotowe”/B zamyka. **Bez `caps.audio`** (Tauri, dopóki rdzeń nie ma tych komend) wiersz jest zwykłym
  polem tekstowym `audio_device` (placeholder „Domyślny mikrofon”, A = klawiatura ekranowa, walidacja `isSafeAudioDevice` bez zmian), bez listy i miernika.
- **Opis „Własne tryby”** (`feat.modes.summary`/`info`, po zdjęciu karty z ekranu Tryby w 66.4): widoczny tekst w „Zaawansowane” → „Własne tryby” + wskazówka, że przełącznik jest na ekranie Tryby.
- Testy: `deck_settings_tests` w `tests/ui_tests.py` (szybki przebieg: `DIKTILO_UI_ONLY=settings`): zakładki i zawartość grup, „?”, nagłówek stanu, klucze, mikrofon (z `caps.audio` i bez), zwijany blok, opis trybów, desktop bez zmian, BFS strzałkami.
  Przyciski pagera w BFS mają klucz z numerem strony (`@pN`) i `restore()` przechodzi na tę stronę (blok „Zaawansowane” ma kilka stron).

## Funkcje schowane w ekranach (TASK-63.11)

Wzorzec 1:1 z macOS (`FeatureGateSection`, `AdvancedFeatures.swift`); nowe funkcje (tryby, wyzwalacze, cele zapisu, słownik z TASK-59.5–59.9) budujemy od razu za nim, nie chowamy po fakcie.

- **Dwa rodzaje** (`UI.featureGate`): `mode: 'toggle'` = wyłącznik (funkcja zawieszona, ustawienia zachowane; notka „Wyłączone — ustawienia zachowane”) i `mode: 'collapsible'` = zwijanie (funkcja działa, schowane szczegóły; notka „Aktywne — szczegóły zwinięte”, domyślnie zwinięte). Każda bramka ma opis „co to jest” (`summary`), opcjonalną podpowiedź (`info`) i treść budowaną leniwie, dopiero po odsłonięciu. Dostępność: `role=switch` (`UI.switchEl`) albo `<button aria-expanded>`.
- **Rejestr** `Features` (`js/features.js`): `isEnabled`, `setEnabled`, `hasExplicit`, `runMigrationOnce(file, detectors)` (tryby/cele), `runConfigMigrationOnce(config, detectors)` (Słownik, TASK-59.9); klucze `diktilo.feature.<nazwa>` w `localStorage` (zapas w pamięci, gdy storage rzuca). Domyślnie wyłączone: **Tryby**, **Cele zapisu** i **Słownik** (ten włącza się sam przy niepustych zamianach/terminach); wyzwalacze (59.8) mają być `collapsible`, zwinięte.
- **Migracja raz** (`diktilo.features.migrated.v1`, po pierwszym pobraniu pliku trybów, przed renderem ekranu): funkcja włącza się sama, gdy plik ma konfigurację niedomyślną (Tryby: >1 tryb albo jedyny tryb różni się od wbudowanego „Wklej”; Cele zapisu: istnieje cel albo tryb z wyjściem file/command/url). Nigdy nie nadpisuje jawnie ustawionej wartości. Detektory to czyste funkcje `ModesFile -> bool` (`Features.detectors`).
- **PC-005**: wyłączone = ustawienia zachowane; wyłączenie nie zmienia ani nie kasuje niczego w pliku trybów, a edytory trybu/celu działają niezależnie od bramek.
- Flagi są na razie **tylko po stronie UI** (`localStorage`); warstwa demona jeszcze nie stosuje trybów w potoku, a trwałość flag w rdzeniu to osobna sprawa.

## Tokeny (Motyw C "Taśma")

Wartości 1:1 z `macos/VoiceInk/Views/Common/AppTheme.swift`. Jasny = papier, ciemny = węglowa szczelina, akcent bursztyn `#FDAE2C`.

| Token | Jasny | Ciemny |
|---|---|---|
| `--paper` (tło okna) | `#FBF4E8` | `#1E1B18` |
| `--sidebar` | `#F3EBDD` | `#25211D` |
| `--raised` (karty) | `#FFFCF5` | `#2A2622` |
| `--chip` (kontrolki) | `#EFE6D6` | `#2D2925` |
| `--rule` (ramki) | `#D3C8B5` | `#3A3531` |
| `--ink` / `--ink-2` | `#33302C` / `#675F55`* | `#F3ECE0` / `#B5AA9C` |
| `--amber-ink` (akcent jako tekst) | `#9A5B00` | `#FDAE2C` |
| `--amber`, `--on-amber` | `#FDAE2C`, `#2B2724` (oba motywy) | |

\* o odcień ciemniejszy niż macOS (`#6F675D`), by `--ink-2` na `--chip` miał >= 4,5:1.

Motyw: `prefers-color-scheme` + przełącznik w Ustawieniach (Systemowy/Jasny/Ciemny; `localStorage` `diktilo.theme`, atrybut `data-theme` na `<html>`).

**Deck, „Auto” (TASK-80):** pod gamescope `prefers-color-scheme` w WebKitGTK zawsze mówi „jasny”, więc w trybie Deck „Auto” nie patrzy na system, tylko na tło terminala:
`js/theme-follow.js` pyta rdzeń (`Bridge.terminalTheme()` → `{dark: true|false|null}`), który czyta domyślny profil Konsole (`konsolerc` → `<profil>.profile` → `ColorScheme=` → tło schematu;
`theme::default_terminal_is_dark`). Ten profil przestawia `sunilo` o wschodzie i zachodzie słońca (`~/aparati/steamdeck/sunilo-deck`), więc okno zmienia się razem z Konsole, Herdrem i nakładką.
Odświeżanie: start, co 60 s, przy powrocie fokusu/widoczności i po wyborze „Auto” w Ustawieniach. Ostatnia odpowiedź jest w `localStorage` (`diktilo.termdark`), żeby `theme-init.js` ustawił motyw przed pierwszym
malowaniem. `null` (brak Konsole, brak schematu, MOCK) = zostaje motyw systemowy. Jawny Jasny/Ciemny zawsze wygrywa. Podgląd w przeglądarce: `?ui=deck&term=dark|light`.

## Kontrakt bridge (`window.Bridge`)

MOCK mówi **komendami rdzenia Rust** (TASK-47, `Core::*`), więc cała adaptacja UI <-> Rust mieszka w `js/bridge.js`. Mutacje zwracają
`{ok, errors:[{field,message}], message, file}` (`file` = `ModesFile`); błędy `CommandError` (`{kind:'invalid', detail:[…]}`, `not_found`, `failed`)
są zamieniane na `ok:false`. Metody UI -> komendy Tauri:

| Bridge | Komenda Tauri (argumenty) | Uwagi |
|---|---|---|
| `getConfig()` | `get_config` | klucze `*_api_key`: `"***"` albo `null`, nigdy jawnie |
| `setConfig(patch)` | `get_config` + `set_config {config}` | UI wysyła tylko zmienione pola; bridge scala je z bieżącym configiem (klucze `"***"` = zachowaj; `null` = usuń klucz) |
| `listModes()` | `list_modes` | `ModesFile {default_mode, modes[], targets[]}` |
| `addMode(p)` / `updateMode(p)` | `add_mode {profile}` / `update_mode {profile}` | `OutputProfile {id,name,icon,output,save_target?,enhance,llm_prompt?,language?}` |
| `removeMode(id)` / `setDefaultMode(id)` | `remove_mode {id}` / `set_default_mode {id}` | |
| `listTargets()` | `list_targets` | |
| `addTarget(t)` / `updateTarget(t)` / `removeTarget(id)` | `add_target {target}` / `update_target {target}` / `remove_target {id}` | `SaveTarget {id,name,icon,type:file\|command\|url,…}`; usunięcie używanego celu = błąd pola |
| `historyList({offset,limit,query})` | `history_list {offset,limit}` albo `history_search {query,offset,limit}` | `{items,total}`; wpis `{id,time,raw_text,final_text,mode(id\|null),duration_secs,language,source}` |
| `historyCount(query)` | `history_count` albo `history_search` (total) | rdzeń nie ma zliczania z zapytaniem |
| `historyDelete(id)` | `history_delete {id}` | |
| `start/stop/cancelRecording`, `getState` | `start_recording`, `stop_recording`, `cancel_recording`, `get_state` | `get_state` nie istnieje w `Core` — w Tauri zwraca ostatni stan ze zdarzeń (`diktilo-tauri-glue`, TASK-55); w trybie interfejsu usługi start/stop/anuluj idą do FIFO `ctl` mostu (TASK-65.1) |
| `getService`, `startService` | `get_service`, `start_service` | TASK-65.1: stan usługi `diktilo.service` (`{interface, forced, running, starting, pid, activity, bridge, control, message, apply, apply_message}`; `interface: false` = okno z własnym demonem) i start przez D-Bus systemd; zmiany idą zdarzeniem `service` |

Nazwy kluczy argumentów (`config`, `profile`, `target`, `id`, `query`, `offset`, `limit`) to założenie dla warstwy komend Tauri (TASK-46); przy innych nazwach
zmienia się tylko `bridge.js` (jest test mapowania z atrapą `__TAURI__`: `tests/ui_tests.py`).
Zdarzenia (`Bridge.on(nazwa, cb)` zwraca funkcję wyrejestrowującą): `state{state}`, `live_text{text}`, `level{rms}`,
`result{raw,final,source,duration_s,mode}`, `error{message}` (kształt z TASK-52; rdzeń wysyła `Result{raw_text,text,duration_secs,…}` — mapowanie robi `crates/diktilo-tauri-glue/src/events.rs`, TASK-55; tam też syntetyczne `idle` po `done`/`error`).

**Braki backendu** (`Bridge.caps`; w Tauri przyciski są wtedy ukryte, w MOCK działają):
- `caps.reorder`: kolejność trybów — brak komendy (`reorder_modes(ids)`); potrzebna zmiana kolejności `ModesFile.modes`.
- `caps.paste`: „Wklej ponownie” z Historii — brak komendy `paste_text(text)`.
- `caps.audio`: wybór mikrofonu z listy, miernik i test (Ustawienia, tryb Deck, TASK-66.5) — brak komend `list_audio_devices` → `[{id, name}]` i `mic_test {device}` (≈ 2,5 s nagrania ze zdarzeniami `level`, wynik `{ok, peak}`). Bez nich pole `audio_device` jest zwykłym polem tekstowym.
- `caps.clipboard`: „Kopiuj tekst” w oknie fidbeku (błąd serwera, TASK-66.6) — brak komendy `copy_to_clipboard {text}`. `Bridge.copyToClipboard(text)` woła ją tylko z `caps.clipboard`
  (MOCK; przy błędzie komendy też wraca do Web API), a w Tauri bez caps używa `navigator.clipboard.writeText` — w WebView może być niedostępny: wtedy komunikat „Nie udało się skopiować”, tekst zaznaczony w polu.
  Komenda jest na liście `UNSUPPORTED_COMMANDS` (glue); prawdziwa implementacja w Rust = osobny etap.
- `get_config` w Tauri dokłada `version`, `finish_chips` (TASK-55) oraz `hotkey_label` (tekst) i `hotkey_kind` (`pad`/`key`/`none`) — podpowiedź skrótu zależna od `hotkey_backend` (TASK-65.3; `set_config` je pomija, mock liczy je w `maskedConfig`); `finish_chips` jest pusta — rdzeń Linuksa nie ma skrótów zakończeń.

Wybór implementacji: jest `window.__TAURI__.core` i `.event` -> Tauri, inaczej MOCK (`document.body.dataset.bridge`).
**Wymaga `app.withGlobalTauri: true` w `tauri.conf.json`** (inaczej brak globalnego `__TAURI__`).

## Fidbek z oknem jako popup (`fidbek.html`, TASK-66.6, popup TASK-90)

Protokół komend (`fidbek_pending`/`fidbek_send`/`fidbek_close`; w przeglądzie `fidbek_reply`/`fidbek_approve`/`fidbek_dismiss`) opisuje `linux/CLAUDE.md`. Od TASK-90 okno to **popup**, nie ekran na całą
wysokość: dawny formularz zasłaniał aplikację i nie dawał się zamknąć, a po wysyłce wisiał na ekranie, czekając na tiket.
- **Kształt**: karta na środku. **Deck** (`html.deck`; gamescope i tak daje aplikacji z fokusem cały ekran): karta 920 px na **przyciemnionym zrzucie aplikacji**, z której wywołano uwagę (`#fb-backdrop`,
  `img#fb-bg` = ten sam `podglad` co miniatura, krycie 38 %; bez zrzutu ciemne tło), więc wygląda jak okienko nad nią. **Pulpit**: powłoka zmniejsza okno do 900×640, stawia je na środku i na wierzchu (`main.rs`
  `show_fidbek_form`), a karta wypełnia je bez tła; po formularzu okno wraca do poprzedniego rozmiaru.
- **Formularz**: tytuł „Uwaga do tiketu” + odznaka „<widok> · <aplikacja>”, pole tekstu na szerokość karty, **zrzut** (miniatura 128 px z odznaką **Y „Podgląd”** + przełącznik „Załącz zrzut ekranu: tak/nie”;
  bez zrzutu przełącznik wyłączony na „nie”, wysyłka działa tak samo), **„Od razu uruchom sesję w projekcie <aplikacja>”** (przełącznik, domyślnie wyłączony; `sesja: true` w prośbie — serwer po założeniu tiketu
  uruchamia sesję Claude Code w repo aplikacji), **cztery przyciski**: X Pisz, View+≡ Dyktuj, ≡ Wyślij, B Anuluj; dolna linia 18 px: „Wysyłka idzie w tle, wynik przyjdzie w powiadomieniu · Y podgląd zrzutu”.
  Skróty z klawiatury (Esc, Ctrl+Enter, F2) są w `title` przycisków.
- **Wysyłka w tle**: ≡ → `fidbek_send {text, with_shot, sesja}` (zwykły fidbek, bez `tryb: propozycje` — serwer od razu zakłada tikety) → na chwilę „✓ Wysłano · Wynik przyjdzie w powiadomieniu” (0,9 s) →
  `fidbek_close`. Na odpowiedź serwera czeka **demon** (znacznik `fidbek-okno-wyslane-<id>`, który zostawia Rust) i pokazuje ją krótkim powiadomieniem. Błąd zapisu prośby (za krótka uwaga, brak folderu biblioteki)
  zostaje w oknie jako komunikat, tekst w polu, można poprawić albo anulować.
- **Wyjście zawsze**: **B** (i Esc) = Anuluj w każdym stanie (przy otwartej klawiaturze / podglądzie najpierw je zamyka), także w trakcie wysyłki. Niezależnie od strony powłoka zamyka formularz po **przytrzymaniu B
  przez 1,5 s czytanym z pada w Rust** i gdy oczekująca uwaga zniknie (wygasła po 10 min, wysłana, skasowana) — więc martwe Gamepad API pod gamescope nie zostawi popupu na ekranie.
- **Dyktowanie**: tekst na żywo (`live_text`) szarą kursywą w polu — kopia pola `.fb-ghost` z dotychczasowym tekstem i fragmentem na żywo; po `result` wraca zwykłe pismo, a wynik jest dopisany (Deck) albo wklejony przez usługę (pulpit).
- **Pad** (TASK-77; własna pętla rAF, mapowanie jak `padnav.js` + View/Menu): **A** = to, co ma fokus (w polu otwiera klawiaturę, na przełączniku przełącza, w propozycjach przełącza wiersz); **B** = Anuluj/Odrzuć/Zamknij;
  **X** = Pisz (klawiatura ekranowa od razu, z dowolnego miejsca); **Y** = podgląd zrzutu (w propozycjach: zaznacz/odznacz wszystko); **≡ Menu** = Wyślij / Załóż tikety — odpala się **po puszczeniu** i tylko, gdy w trakcie nie wciśnięto View
  (więc akord nie wysyła uwagi, także gdy Menu wciśnięto przed View); **View+≡** = dyktowanie, przełącznik (start/stop, tylko tryb Deck; okno samo zaczyna nagranie przez most `start plik`, a kombinacja usługi dla klasy
  `diktilo-okno` zostaje wyłączona w `przyciski.json`, żeby nie było dubla). Fokus startowy: pole tekstowe. D-pad: pole → zrzut (miniatura, przełącznik; lewo/prawo) → sesja → przyciski. Przy otwartej klawiaturze przyciski pada
  idą do `Keyboard.handle` (d-pad/drążek, A wpisz, X usuń, Y spacja, B zamknij, L1/R1/L2/R2), X powtarza się tylko jako „usuń” (po 400 ms co 120 ms); ≡ jest wtedy ignorowane, View+≡ nadal dyktuje, Esc zamyka najpierw klawiaturę.
  Klawiatura zajmuje dół ekranu, więc karta przesuwa się wtedy do góry i chowa opcje oraz przyciski (`#fb[data-kb=open]`). **Diagnostyka**: L3+R3 przełącza pasek „Przyciski: <numery>” (**niezweryfikowane na Decku**).
  Fokus: obrys 4 px, odstęp 2 px (jak `deck.css`; `.padnav` na `<html>`).
- **Podgląd zrzutu** (TASK-74, TASK-77): **Y** (albo dotyk miniatury / A na niej) otwiera `#fb-preview` na cały ekran (obraz `contain`); w podglądzie **A przełącza „Załącz do uwagi: tak/nie”**, **B / Y / Esc / dotyk zamykają**
  i oddają fokus miniaturze; reszta pada (≡, X, d-pad) w podglądzie nic nie robi.
- **Tryb przeglądu (TASK-79, `?fidbek=przeglad` w makiecie)**: `fidbek_pending` niesie `tryb: "przeglad"` — karta bez formularza (`#fb[data-mode=review]`, tytuł „Przegląd tiketów”), czeka na propozycje uwagi `id`
  wysłanej wcześniej przez demona i pokazuje listę wierszy z polem wyboru (wszystkie zaznaczone): **A** przełącza wiersz, **Y** zaznacza/odznacza wszystko, pod listą pole sesji, **≡ „Załóż tikety (N)”** wysyła
  `fidbek_approve {id, chosen, sesja}` i czeka pod `<id>-zatw` („✓ Tikety gotowe (N)”, „Zamknij · za 6 s”), **B** woła `fidbek_dismiss {id}` i zamyka okno. Bez zaznaczenia ≡ pokazuje komunikat. Błąd serwera
  albo brak odpowiedzi (90 s) = komunikat i Zamknij. Wcześniejszy ekran akceptacji po wysyłce z formularza (TASK-75) i „Kopiuj tekst” zniknęły razem z czekaniem na tiket w oknie (TASK-90).
- **X i Y na Decku** (TASK-72): w trybie Deck WebKitGTK zgłasza je odwrotnie niż standard W3C — przycisk opisany X przychodzi jako indeks 3, Y jako 2 (`fidbek.js`, `padnav.js`; na pulpicie standard). Obserwacja usera, **niezweryfikowana na Decku**.
- **MOCK** (`ui/fidbek.html?ui=deck`, pulpit: `?ui=desktop` w oknie 900×640): `?fidbek=noshot|nolib|przeglad` (`nolib` = `fidbek_send` zawodzi: brak folderu biblioteki; odpowiedzi `propozycje|fail|slow` dotyczą
  już tylko przeglądu); `window.__fbMarkers` = id, dla których Rust zostawiłby znacznik; `window.DIKTILO_FB_TIMEOUT_MS` / `DIKTILO_FB_CLOSE_S` (init script) skracają czasy w testach. Testy: `fidbek_tests`
  w `tests/ui_tests.py` (`DIKTILO_UI_ONLY=fidbek` = sam Fidbek; zrzuty stanów: `DIKTILO_FB_SHOTS=<katalog>`).

## Aplikacja Tikety (`tikety.html`, TASK-86)

Osobna aplikacja pełnoekranowa (`diktilo-okno --tikety`, skrót Steam „Tikety”; patrz `../CLAUDE.md` → „Aplikacja Tikety”). Strona `tikety.html` + `css/tikety.css` + `js/tikety.js`, bez `padnav.js`/`deck.js`: własna pętla Gamepad API i skróty klawiszowe (układ Steam Input wysyła klawisze). 1280×800 bez przewijania (lista pokazuje okno 7 wierszy wokół kursora, wpisy uwagi okno 4), czcionki 22/18 px. Dane przez `Bridge.tikety*` (`tiketyLista`, `tiketyOdswiez`, `tiketyOdpowiedz`, `tiketyZatwierdz`, `tiketyPopraw`, `tiketyZrzut`, `tiketyOdrzuc`, `tiketyAnuluj`, `tiketyPuls`, `tiketyWyjdz`) oraz zdarzenia dyktowania `state`/`live_text`/`result`/`error`.

* Ekrany: lista (lewa kolumna uwagi z odznaką stanu, prawa podgląd zaznaczonej) i edycja (tytuł + opis, klawiatura ekranowa `keyboard.js` z `doneKey: 'View'`, dyktowanie L2 dopisuje do aktywnego pola).
* **B (Escape): stuknięcie = wstecz o krok, przytrzymanie 1,5 s = wyjście** — obsługa przed wszystkim innym (klawiatura, wysyłka, błąd, podgląd, pytanie), pasek `#tk-hold` podczas trzymania; `tiketyWyjdz` + zasłona „Zamykam Tikety…”. **≡ na liście = odrzuć uwagę** (`#tk-confirm`: A tak, View/B nie; `tiketyAnuluj` dla założonych tiketów, potem `tiketyOdrzuc`). Podpowiedzi bez sąsiadujących chipów: „L1 / R1 uwaga”, każdy przycisk z opisem. Dodatkowo Rust: przytrzymanie B 1,5 s z pada i strażnik pulsu (`tiketyPuls` co 5 s).
* Skróty: L1/R1 uwaga, ↑↓ wpis, R2 zaznacz, A zatwierdź/popraw, X popraw, L2 dyktuj, Y zrzut, View odśwież/wróć, ≡ odrzuć uwagę (w edycji zapisz), B wstecz / przytrzymaj = wyjście; klawisze: Enter, Escape (keydown/keyup), F4, F6, F7/F8, F2, F9, F5, F10, strzałki (Ctrl+Enter = zapisz).
* Makieta (`mock.js`): pięć przykładowych uwag (propozycje, założone tikety, błąd serwera, w toku); `?tikety=pusto|blad|wolno|odrzuc-blad`; odrzucone uwagi w `window.__tkDismissed`; wywołania `fidbek_*` zapisuje `window.__tkRequests`.
* Testy: `DIKTILO_UI_ONLY=tikety CHROMIUM_PATH=/snap/bin/chromium python3 tests/ui_tests.py` (przepływy, stuknięcie i przytrzymanie B w każdym stanie, odrzucanie, brak przewijania, pad przez Gamepad API).

## Okno jako interfejs usługi (TASK-65.1/65.4)

Gdy okno nie ma własnego demona (Deck: `DIKTILO_INTERFACE_ONLY=1`; desktop: działa już `diktilo run`), `get_service` zwraca `interface: true`, a `js/service.js` rysuje w `#status-slot`: kropkę i etykietę (`activity`: stopped/idle/recording/processing/done/error, `starting`), przy nie działającej usłudze komunikat + **Uruchom usługę** (`startService`), a pod spodem stan zastosowania zmian ustawień (`apply`: `waiting` → „Zastosuję po zakończeniu nagrania” albo „Zapisano — zastosuję za chwilę”, `applying`, `applied` → „Zmiany zastosowane”, `failed`, `manual`). Ekran Start: zamiast „Gotowy” etykieta usługi (`Service.stateLabel`), a bez działającej usługi albo bez FIFO `ctl` (`control: false`) przycisk Nagrywaj jest ukryty z wyjaśnieniem (`.svc-hint`). Z własnym demonem slot zostaje pusty — desktop bez zmian.

MOCK: `?service=stopped|running|recording|waiting|nobridge` (brak = własny demon); `MockBackend.service({...})` wysyła zdarzenie `service`. Zapis configu/trybów w MOCK przechodzi `waiting` → `applying` → `applied`, ale dopiero gdy symulowane nagranie się skończy (jak `ApplyMachine` w glue). Testy: sekcja „usluga” w `tests/ui_tests.py` (desktop i Deck, Deck bez przewijania); zrzuty stanów: `DIKTILO_SVC_SHOTS=<katalog>`.

## Dostępność

Kontrast WCAG AA (sprawdzone skryptem na tokenach, patrz `docs/ui-porownanie.md`), `:focus-visible` (3 px, bursztyn/ciemny bursztyn),
role ARIA (`tablist/tab/tabpanel`, `switch`, `radiogroup`, `meter`, `list`), cele >= 44 px, link "Przejdź do treści", `prefers-reduced-motion`.
Strzałki przenoszą fokus do najbliższego elementu w danym kierunku (nawigacja przestrzenna w `app.js`), Enter/Spacja aktywują; pad
działa przez Steam Input mapowany na klawiaturę. Nic nie zależy od hovera.

## Czcionki

Alegreya (nagłówki, tekst na żywo) i Alegreya Sans (interfejs), woff2 z `@fontsource` (latin + latin-ext, 400/500/700, kursywa 400 dla Alegreya), OFL.
Jacquard 12 nie jest dołączona: aplikacja macOS używa czcionek systemowych, a Jacquard to znak firmowy strony www. Mono = systemowa.

## Ekran Start (TASK-52)

Stan (`state`), licznik czasu, animowana fala poziomu (`level`), tekst na żywo (`live_text`), komunikat błędu, przycisk
Nagrywaj/Zakończ + Anuluj, podpowiedź skrótu (`hotkey_label` + `hotkey_kind` wyliczone w rdzeniu z backendu — pad: przyciski pada; `hotkey_mode` wybiera dopisek; nie zgadywać z `hotkey` w JS), statystyki i 5 ostatnich transkrypcji
(klik = kopiuj, „Cała historia” = ekran Historia). Tylko w trybie MOCK: wiersz „Narzędzia MOCK” (Symuluj nagranie / Symuluj błąd /
otwarcie panelu w nowej karcie).

**Deck (TASK-66.1)**: dwie kolumny bez stron. Lewa: samo zdanie „Dziś podyktowano N słów” (bez wstępu i perforacji), karta Nagrywaj w jednym wierszu
(kropka + stan + licznik | Anuluj | duży przycisk; fokus startowy `#rec-btn`), pod kartą podpowiedź skrótu i chip trybu, błąd jako osobna karta
(`.start-error`, `role=alert`, bez toastu; znika przy nowym nagraniu albo wyniku), wolne miejsce pod przyszły kafel „Dokończ konfigurację”. Fala i tekst na żywo
(`.rec-live`) są tylko podczas nagrywania. Prawa: „Ostatnie transkrypcje” na całą wysokość, 4 wiersze po 2 linie (bez chipa trybu). Statystyk na Decku nie ma;
stan usługi jest tylko w pasku bocznym i banerze (w karcie zostaje `.svc-hint` wyłącznie przy braku mostu `ctl`). Desktop bez zmian.

## Panel nagrywania – `recorder.html` (TASK-52)

Odtwarza `MiniRecorderView.swift`: kapsuła 184 px (przetwarzanie) / 460 px (nagrywanie, wynik, błąd), pasek 40 px, promień 20/14, ramka 1 px,
cień `0 2 6 rgba(0,0,0,.18)`, kreskowana perforacja 1,5 px (5/4), 10 px luzu na cień pod kapsułą. Kolejność jak w macOS:
tekst na żywo → pasek (przycisk, fala/etykieta, tryb) → pasek HUD (chipy albo komunikat). Panel przylega do dolnej krawędzi okna.

| Faza (`state`) | Wygląd |
|---|---|
| `idle` | panel ukryty (zanika); okno Tauri ma być wtedy schowane przez backend |
| `recording` | bursztynowy przycisk z kwadratem i ciemną obwódką (klik = stop), czas `m:ss`, fala 15 słupków reagująca na `level`, tekst `live_text` (max 2 linie), chipy zakończeń z `get_config().finish_chips` |
| `processing` | wąska kapsuła: obracający się łuk w przycisku, „Przetwarzam”, 5 kropek postępu |
| `done` | zielony znacznik, „Gotowe”, podgląd `result.final` (2 linie), pasek „Wynik w historii · N słów · X s”; znika gdy backend wyśle `idle` |
| `error` | czerwony kwadrat, „Błąd”, czytelny komunikat z `error.message` (`role=alert`), przycisk „Spróbuj ponownie” |

Chipy: lista `finish_chips: [{id, icon, keys, label}]` w configu (mock: `js/mock.js`). `keys` to etykiety `Ctrl/Alt/Super/Shift` (bez symboli ⌘⌥);
`icon` = nazwa symbolu z `js/icons.js` (`copy`, `paste`, `save`, `receipt`, `enter`, `check`). Maks. 6; nadmiar przewija się poziomo wewnątrz paska.

Parametry URL (podgląd/MOCK): `?demo=1` (pętla cyklu), `?controls=0` (ukrywa przyciski MOCK u góry), `?theme=light|dark`.
W trybie MOCK przyciski „Symuluj nagranie / błąd” wołają `MockBackend.simulate('cycle'|'error')`; cykl: idle → recording (~4,8 s, fala, rosnący
czas, tekst na żywo) → processing (1,4 s) → done (2,8 s) → idle.

### Dostępność panelu
Ukryty `role=status aria-live=polite` zapowiada zmiany stanu („Nagrywanie rozpoczęte”, „Gotowe. <tekst>”, „Błąd. <komunikat>”); tekst na żywo
nie jest czytany na bieżąco (za gadatliwe). Fala ma `role=meter`. Przycisk ma etykietę zależną od stanu i obszar trafienia 45 px. Escape
anuluje nagrywanie. Kontrast: tekst `--text`/`--danger`/`--positive` na `--paper` >= 4,5:1 w obu motywach. `prefers-reduced-motion`: fala
zastąpiona statycznym paskiem poziomu (bez animacji), kropki postępu świecą stale, łuk w przycisku się nie obraca, przejścia wyłączone.

### Ograniczenia platformy i elegancka degradacja (dla TASK-55)
Zalecane okno Tauri: `label: "recorder"`, `url: "recorder.html"`, ok. 500x170 (logicznych px; wysokość >= 10 + 40 + 34 + tekst 2 linie ≈ 150), `decorations: false`,
`transparent: true`, `alwaysOnTop: true`, `skipTaskbar: true`, `resizable: false`, `focus: false`, `visible: false` (pokazuj na `state != idle`),
pozycja: środek poziomo, ok. 24 px nad dolną krawędzią monitora. Treść jest zakotwiczona do dołu okna, więc przesunięcie okna nie psuje układu.
Na **Waylandzie** (KWin/Deck) kompozytor może: ignorować `alwaysOnTop` i pozycję `set_position` (okno ląduje tam, gdzie zdecyduje kompozytor, często
na środku), nie obsługiwać przezroczystości bez kompozycji (tło wtedy czarne/białe prostokąty), wykradać fokus przy pokazaniu. Degradacja: panel
jest w pełni czytelny jako zwykłe małe okno (własne tło `--paper`, ramka, cień wewnątrz okna), nie zależy od hovera ani pozycji, a pełny
stan i wynik zawsze są też w głównym oknie (Start) i w powiadomieniach demona (`notify-send`). Tryb awaryjny: gdy okno nie może być przezroczyste,
ustaw w CSS tło `body` na `--paper` (jedna reguła w `recorder.css`). Reguła KWin „Zawsze na wierzchu”/„Pozycja” dla okna „recorder” to obejście dla użytkownika.
Okno nie powinno brać fokusu (push-to-talk wkleja do aktywnego okna) — na Waylandzie nie zawsze da się to zagwarantować.

## Ustawienia, Tryby, Historia (TASK-53/54)

**Ustawienia** (`view-settings.js`): każde pole z `Config` (`config.rs`) ma wiersz z polskim opisem i podpowiedzią; zapis następuje po opuszczeniu pola
(`change`). Najpierw walidacja UI (`Validate.validateConfig`, te same komunikaty co Rust, pokazywane już podczas pisania), potem `set_config`; błędy pól z rdzenia
trafiają do tego samego wiersza (`aria-invalid` + `aria-describedby`). Klucze API: `input type=password`, pole zawsze puste (placeholder „Zapisany…”), przycisk „Usuń klucz”.
Pola spoza listy znanych (np. `engine`, `pad_enabled`, `local_*`) renderują się generycznie w sekcji „Dodatkowe” wg typu wartości; `feedback` i
`paste_mode = xdotool_gamescope` (TASK-50) są obsłużone. „Przechwyć” skrót = następne naciśnięcie klawiszy staje się wartością `hotkey`.

**Tryby** (`view-modes.js`): karty trybów (przełącznik LLM zapisuje od razu, „Ustaw jako domyślny”, strzałki kolejności gdy `caps.reorder`), edytor trybu
(id z nazwy, rodzaj wyjścia, cel zapisu filtrowany po rodzaju + „Nowy cel” bez utraty szkicu, prompt, język) i edytor celu zapisu (plik: katalog, szablon z przyciskami
`{date}` `{time}` `{datetime}` `{slug}` i podglądem nazwy, format, dopisywanie; polecenie; URL). Usuwanie z potwierdzeniem (drugie kliknięcie). Escape = powrót.
Cele zapisu są na ekranie Tryby (macOS ma je w ustawieniach skrótów).

**Historia** (`view-history.js`): układ lista | podgląd. Lista jest **wirtualna** (stała wysokość wiersza 84 px, nagłówki dat 38 px, w DOM ~25 węzłów niezależnie od liczby wpisów),
strony po 200 doczytują się przy zbliżaniu do końca (`history_list`/`history_search` z `offset/limit`), `role=listbox` z roving tabindex (strzałki, PageUp/Down, Home/End, Enter
przenosi do podglądu, Delete do przycisku usuwania). Szukanie z debouncem 150 ms, bez wielkości liter i diakrytyków (`fold` jak w `util.rs`). Podgląd: karty Końcowy/Surowy,
metadane, Kopiuj, Wklej ponownie (gdy `caps.paste`), Usuń (z potwierdzeniem). Poniżej 900 px podgląd zastępuje listę.

## Testy

```bash
python3 linux/ui/tests/ui_tests.py        # sam podnosi serwer na 127.0.0.1:18951 (argument = port); wymaga Pythona + Playwright (Chromium)
```
`DIKTILO_UI_ONLY=dict` uruchamia tylko Tryby (Deck) i Słownik, `pad` / `fidbek` / `settings` — pozostałe szybkie podzbiory.
Testy: walidacja (config/cel/tryb/szablon/skrót, słownik), komendy MOCK i mapowanie `Bridge` (w tym atrapa `__TAURI__`), przepływy UI (ustawienia, tryby, cele, historia), dostępność (maskowanie kluczy),
`prefers-reduced-motion`, brak poziomego scrolla, pomiar przewijania listy 5000 wpisów.
