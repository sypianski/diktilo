//! Dopasowanie nakładki do pola tekstowego Claude Code w Herdrze działającym w Konsole.
//!
//! Trzy kawałki układanki: siatka terminala (rozmiar komórki w pikselach, z `TIOCGWINSZ`
//! pty Konsole), układ Herdra (prostokąt pane'u w komórkach, wiersze pola `❯` — patrz
//! [`super::herdr`]) i przesunięcie „chromu” Herdra (panel boczny, pasek) między oknem
//! terminala a obszarem pane'ów. Z nich [`field_for`] liczy prostokąt pola w pikselach ekranu.
//!
//! Przesunięcie chromu domyślnie wynika z różnicy między siatką terminala a obszarem pane'ów
//! (panel po lewej, pasek u góry); `overlay_herdr_chrome` w configu je nadpisuje.

use std::path::PathBuf;

use crate::focus::CommandRunner;

/// Siatka terminala w pikselach ekranu.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub origin_x: f32,
    pub origin_y: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols: u32,
    pub rows: u32,
}

/// Prostokąt w komórkach.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Pole tekstowe w pikselach ekranu: `x/y/w/h` obejmują oba rzędy linii (`────`) i wiersze
/// między nimi; `grow_rows` to ile rzędów pane'u leży nad polem (tyle nakładka może urosnąć
/// w górę, gdy tekst się nie mieści).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Field {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub grow_rows: u32,
}

impl Field {
    /// Czy `other` to to samo miejsce na ekranie (z tolerancją 1 px na zaokrąglenia siatki):
    /// ten sam prostokąt, ta sama komórka i tyle samo rzędów do urośnięcia w górę. Służy kontroli
    /// pola w trakcie nagrania — inne miejsce = trzeba przyjąć nowe albo wrócić do pigułki.
    pub fn same_place(&self, other: &Field) -> bool {
        let near = |a: f32, b: f32| (a - b).abs() <= 1.0;
        near(self.x, other.x)
            && near(self.y, other.y)
            && near(self.w, other.w)
            && near(self.h, other.h)
            && (self.cell_w - other.cell_w).abs() < 0.01
            && (self.cell_h - other.cell_h).abs() < 0.01
            && self.grow_rows == other.grow_rows
    }
}

/// Prostokąt pola z układu Herdra. `input` = pierwszy i ostatni wiersz pola w pane'ie
/// (włącznie z liniami), liczone od 0. `chrome` = przesunięcie w komórkach (kolumny, rzędy)
/// obszaru pane'ów względem siatki terminala; `None` = z różnicy rozmiarów.
pub fn field_for(
    grid: &Grid,
    pane: CellRect,
    area: CellRect,
    input: (u32, u32),
    chrome: Option<[u32; 2]>,
) -> Option<Field> {
    let (first, last) = input;
    if last < first || last >= pane.h || pane.w == 0 || grid.cell_w <= 0.0 || grid.cell_h <= 0.0 {
        return None;
    }
    let [cx, cy] = chrome.unwrap_or([
        grid.cols.saturating_sub(area.w),
        grid.rows.saturating_sub(area.h),
    ]);
    let col = cx + area.x + pane.x;
    let row = cy + area.y + pane.y + first;
    Some(Field {
        x: grid.origin_x + col as f32 * grid.cell_w,
        y: grid.origin_y + row as f32 * grid.cell_h,
        w: pane.w as f32 * grid.cell_w,
        h: (last - first + 1) as f32 * grid.cell_h,
        cell_w: grid.cell_w,
        cell_h: grid.cell_h,
        grow_rows: first,
    })
}

/// Wynik `TIOCGWINSZ`: rzędy, kolumny, piksele (szerokość, wysokość).
type WinSize = (u32, u32, u32, u32);

/// Siatka terminala okna z fokusem na `display` (Konsole pod gamescope: `:1`): geometria
/// okna z `xdotool`, rozmiar siatki i komórki z pty procesu okna. `origin` = ręczna korekta
/// początku siatki (piksele), dodawana do położenia wynikającego z centrowania.
pub fn probe_grid(runner: &dyn CommandRunner, display: &str, origin: Option<[i32; 2]>) -> Option<Grid> {
    // nakładka rysuje na wyświetlaczu Steama, a siatkę mierzymy na wyświetlaczu aplikacji; gdy mają
    // różny rozmiar (np. inna rozdzielczość gry niż ekranu), przeliczenie jest niepewne → brak pola
    if !displays_match(runner, display) {
        return None;
    }
    let geom = runner.run("xdotool", &["getwindowfocus", "getwindowgeometry", "--shell"], Some(display))?;
    let (wx, wy, ww, wh) = parse_geometry(&geom)?;
    let pid: u32 = runner
        .run("xdotool", &["getwindowfocus", "getwindowpid"], Some(display))?
        .trim()
        .parse()
        .ok()?;
    let (rows, cols, xpx, ypx) = pick_winsize(&pty_candidates(pid), (ww, wh))?;
    if rows == 0 || cols == 0 {
        return None;
    }
    let (cell_w, cell_h, cx, cy) = snap_grid((ww, wh), (xpx, ypx), cols, rows);
    // siatka większa od okna = rozmiar z pty nie pasuje do tego okna (stara sesja, inne okno)
    if !grid_fits_window((cols, rows), (cell_w, cell_h), (ww, wh)) {
        tracing::info!("nakładka: siatka {cols}×{rows} po {cell_w}×{cell_h} px nie mieści się w oknie {ww}×{wh}");
        return None;
    }
    let [ox, oy] = origin.unwrap_or([0, 0]);
    Some(Grid {
        origin_x: wx as f32 + cx + ox as f32,
        origin_y: wy as f32 + cy + oy as f32,
        cell_w,
        cell_h,
        cols,
        rows,
    })
}

/// Czy siatka `kolumny × rzędy` o komórkach `cell` mieści się w oknie `win` (2 px tolerancji na
/// zaokrąglenie komórki w górę w [`snap_grid`]).
pub fn grid_fits_window(size: (u32, u32), cell: (f32, f32), win: (u32, u32)) -> bool {
    size.0 as f32 * cell.0 <= win.0 as f32 + 2.0 && size.1 as f32 * cell.1 <= win.1 as f32 + 2.0
}

/// `xdotool getdisplaygeometry` → `W H`.
pub fn parse_display_geometry(out: &str) -> Option<(u32, u32)> {
    let mut it = out.split_whitespace().map(|x| x.parse::<u32>().ok());
    let (w, h) = (it.next()??, it.next()??);
    (w > 0 && h > 0).then_some((w, h))
}

/// Czy wyświetlacz Steama (`:0`, tu rysuje nakładka) ma ten sam rozmiar co wyświetlacz aplikacji
/// (`app`, tu stoi terminal). Nieznany rozmiar któregoś = nie blokujemy (jak dotąd).
fn displays_match(runner: &dyn CommandRunner, app: &str) -> bool {
    let size = |d: &str| {
        runner
            .run("xdotool", &["getdisplaygeometry"], Some(d))
            .and_then(|o| parse_display_geometry(&o))
    };
    match (size(crate::focus::STEAM_DISPLAY), size(app)) {
        (Some(a), Some(b)) if a != b => {
            tracing::info!("nakładka: wyświetlacz Steama {a:?} ≠ wyświetlacz aplikacji {b:?}, pole pominięte");
            false
        }
        _ => true,
    }
}

/// Komórka i początek siatki Konsole: `(cell_w, cell_h, offset_x, offset_y)`.
///
/// Komórka terminala ma całkowitą liczbę pikseli (Deck: 11×22), a siatka `kolumny × komórka`
/// leży wycentrowana w oknie (`TerminalCenter=true`; resztę dzielą po równo marginesy,
/// zaokrąglona w dół). `TIOCGWINSZ` podaje natomiast rozmiar obszaru treści, w którym mieści się
/// jeszcze ta reszta, więc `piksele / kolumny` wychodzi za duże (1258/114 = 11,035, 779/35 =
/// 22,257), a błąd rośnie z numerem kolumny i rzędu: na dole pola wynosił ok. 4 px. Reszta jest
/// mniejsza niż komórka, więc dzielenie całkowite trafia zawsze (+1 px zapasu na obcięcie
/// pikseli w ioctl).
/// Brak pikseli w ioctl (nie każdy emulator je podaje) → liczymy od rozmiaru okna.
pub fn snap_grid(win: (u32, u32), px: (u32, u32), cols: u32, rows: u32) -> (f32, f32, f32, f32) {
    let (aw, ah) = if px.0 > 0 && px.1 > 0 { px } else { win };
    let cell = |area: u32, n: u32| ((area + 1) / n).max(1) as f32;
    let (cell_w, cell_h) = (cell(aw, cols), cell(ah, rows));
    let (ox, oy) = centered_offset(
        win.0,
        win.1,
        (cols as f32 * cell_w) as u32,
        (rows as f32 * cell_h) as u32,
    );
    (cell_w, cell_h, ox.floor(), oy.floor())
}

/// Przesunięcie siatki o rozmiarze `grid_w × grid_h` px wycentrowanej w oknie `win_w × win_h`.
pub fn centered_offset(win_w: u32, win_h: u32, grid_w: u32, grid_h: u32) -> (f32, f32) {
    (
        win_w.saturating_sub(grid_w) as f32 / 2.0,
        win_h.saturating_sub(grid_h) as f32 / 2.0,
    )
}

/// `X=…\nY=…\nWIDTH=…\nHEIGHT=…` z `xdotool getwindowgeometry --shell`.
pub fn parse_geometry(out: &str) -> Option<(i32, i32, u32, u32)> {
    let get = |key: &str| -> Option<i32> {
        out.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('=')?.trim().parse().ok())
    };
    let (w, h) = (get("WIDTH")?, get("HEIGHT")?);
    (w > 0 && h > 0).then(|| (get("X").unwrap_or(0), get("Y").unwrap_or(0), w as u32, h as u32))
}

/// Rozmiary pty wszystkich potomków procesu okna, które mają terminal (powłoki w Konsole:
/// każda karta ma własny pty, a po zmianie rozmiaru okna nie wszystkie od razu go dostają).
fn pty_candidates(pid: u32) -> Vec<WinSize> {
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    for _ in 0..4 {
        let mut next = Vec::new();
        for p in frontier {
            for child in children(p) {
                match pts_of(child).and_then(|tty| winsize(&tty)) {
                    // potomkowie tego procesu dzielą jego pty — nie schodzimy niżej
                    Some(ws) => found.push(ws),
                    None => next.push(child),
                }
            }
        }
        frontier = next;
    }
    found
}

/// Wybiera rozmiar pty pasujący do okna `win`: spośród tych z pikselami najbliższy rozmiarowi okna
/// (mieszczący się w nim z tolerancją 2 px). Są piksele, ale żaden nie mieści się w oknie = rozmiar
/// nieaktualny → `None` (wtedy zwykła pigułka). Brak pikseli w ogóle (emulator ich nie podaje) →
/// pierwszy pty, a siatkę liczymy od okna (patrz [`snap_grid`]).
pub fn pick_winsize(cands: &[WinSize], win: (u32, u32)) -> Option<WinSize> {
    let with_px = || cands.iter().copied().filter(|c| c.2 > 0 && c.3 > 0);
    let fitting = with_px()
        .filter(|c| c.2 <= win.0 + 2 && c.3 <= win.1 + 2)
        .min_by_key(|c| win.0.saturating_sub(c.2) + win.1.saturating_sub(c.3));
    match fitting {
        Some(best) => Some(best),
        None if with_px().next().is_some() => None,
        None => cands.first().copied(),
    }
}

fn children(pid: u32) -> Vec<u32> {
    let mut out = Vec::new();
    if let Ok(tasks) = std::fs::read_dir(format!("/proc/{pid}/task")) {
        for t in tasks.flatten() {
            if let Ok(s) = std::fs::read_to_string(t.path().join("children")) {
                out.extend(s.split_whitespace().filter_map(|x| x.parse::<u32>().ok()));
            }
        }
    }
    out
}

fn pts_of(pid: u32) -> Option<PathBuf> {
    let link = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
    link.starts_with("/dev/pts/").then_some(link)
}

fn winsize(tty: &std::path::Path) -> Option<WinSize> {
    use std::os::fd::AsRawFd;
    let f = std::fs::File::open(tty).ok()?;
    let mut ws = libc::winsize { ws_row: 0, ws_col: 0, ws_xpixel: 0, ws_ypixel: 0 };
    // SAFETY: `ws` to poprawna struktura `winsize`, a deskryptor żyje do końca wywołania.
    let rc = unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
    (rc == 0).then_some((ws.ws_row as u32, ws.ws_col as u32, ws.ws_xpixel as u32, ws.ws_ypixel as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    // zmierzone na zrzucie ekranu Decka (`gamescopectl screenshot`): komórka 11×22 px, siatka
    // 114×35 wycentrowana w oknie 1280×800 → początek (13; 15)
    const CW: f32 = 11.0;
    const CH: f32 = 22.0;

    fn deck_grid() -> Grid {
        Grid { origin_x: 13.0, origin_y: 15.0, cell_w: CW, cell_h: CH, cols: 114, rows: 35 }
    }

    fn pane() -> CellRect {
        CellRect { x: 0, y: 0, w: 77, h: 34 }
    }

    #[test]
    fn chrome_offset_comes_from_grid_minus_area() {
        // panel boczny 114−77 = 37 kolumn, pasek 35−34 = 1 rząd; pole w wierszach 30–32
        let f = field_for(&deck_grid(), pane(), pane(), (30, 32), None).unwrap();
        assert_eq!(f.x, 13.0 + 37.0 * CW);
        assert_eq!(f.y, 15.0 + 31.0 * CH);
        assert_eq!(f.w, 77.0 * CW);
        assert_eq!(f.h, 3.0 * CH);
        assert_eq!(f.grow_rows, 30);
    }

    #[test]
    fn explicit_chrome_overrides_the_guess() {
        let f = field_for(&deck_grid(), pane(), pane(), (30, 32), Some([40, 0])).unwrap();
        assert_eq!(f.x, 13.0 + 40.0 * CW);
        assert_eq!(f.y, 15.0 + 30.0 * CH);
    }

    #[test]
    fn split_panes_add_their_own_offset() {
        let right = CellRect { x: 40, y: 0, w: 37, h: 34 };
        let area = CellRect { x: 0, y: 0, w: 77, h: 34 };
        let f = field_for(&deck_grid(), right, area, (30, 32), None).unwrap();
        assert_eq!(f.x, 13.0 + (37.0 + 40.0) * CW);
        assert_eq!(f.w, 37.0 * CW);
    }

    #[test]
    fn rows_outside_the_pane_give_no_field() {
        assert!(field_for(&deck_grid(), pane(), pane(), (30, 34), None).is_none());
        assert!(field_for(&deck_grid(), pane(), pane(), (32, 30), None).is_none());
    }

    #[test]
    fn grid_is_centered_in_the_window_like_konsole_does() {
        // Deck: okno 1280×800, siatka 114×11 = 1254 i 35×22 = 770 px → 13 px z lewej, 15 u góry
        assert_eq!(centered_offset(1280, 800, 1254, 770), (13.0, 15.0));
        assert_eq!(centered_offset(100, 100, 120, 120), (0.0, 0.0), "siatka większa niż okno");
    }

    #[test]
    fn deck_cells_are_whole_pixels_and_the_grid_sits_where_konsole_draws_it() {
        // ioctl podaje 1258×779 (obszar z resztą), a nie 1254×770 (sama siatka)
        let (cw, ch, ox, oy) = snap_grid((1280, 800), (1258, 779), 114, 35);
        assert_eq!((cw, ch, ox, oy), (CW, CH, 13.0, 15.0));
        // kursor Claude Code na zrzucie: kolumna 43 w x = 486..496, rząd 31 w y = 697..718
        assert_eq!(ox + 43.0 * cw, 486.0);
        assert_eq!(oy + 31.0 * ch, 697.0);
        // dawny wzór `piksele / kolumny` rozjeżdżał się o kilka px na dole pola
        let (old_w, old_h) = (1258.0 / 114.0, 779.0 / 35.0);
        assert!((10.5 + 31.0 * old_h) - (oy + 31.0 * ch) > 3.0);
        assert!((11.0 + 114.0 * old_w) - (ox + 114.0 * cw) > 1.5);
    }

    #[test]
    fn grid_without_pixels_in_the_ioctl_falls_back_to_the_window() {
        // okno z marginesami i resztą: 1280/114 = 11,23 → 11, 800/35 = 22,86 → 22
        assert_eq!(snap_grid((1280, 800), (0, 0), 114, 35), (CW, CH, 13.0, 15.0));
        // obcięcie pikseli w ioctl (o 1 px za mało) nie obniża komórki
        assert_eq!(snap_grid((1280, 800), (1253, 769), 114, 35).0, CW);
        assert_eq!(snap_grid((1280, 800), (1253, 769), 114, 35).1, CH);
        // nieparzysta reszta: zaokrąglenie w dół jak w Qt
        assert_eq!(snap_grid((1281, 801), (1258, 779), 114, 35).2, 13.0);
    }

    #[test]
    fn geometry_is_parsed_from_xdotool_shell_output() {
        let out = "WINDOW=10485768\nX=0\nY=0\nWIDTH=1280\nHEIGHT=800\nSCREEN=0\n";
        assert_eq!(parse_geometry(out), Some((0, 0, 1280, 800)));
        assert_eq!(parse_geometry("WIDTH=0\nHEIGHT=5\n"), None);
        assert_eq!(parse_geometry("coś innego"), None);
    }

    #[test]
    fn same_place_tolerates_one_pixel_but_not_a_moved_or_resized_field() {
        let f = |x: f32, y: f32, w: f32, h: f32, cw: f32, ch: f32, g: u32| Field { x, y, w, h, cell_w: cw, cell_h: ch, grow_rows: g };
        let base = f(450.0, 697.0, 847.0, 66.0, 11.0, 22.0, 30);
        assert!(base.same_place(&f(450.5, 696.5, 847.0, 66.0, 11.0, 22.0, 30)));
        assert!(!base.same_place(&f(450.0, 719.0, 847.0, 66.0, 11.0, 22.0, 30)), "pole zsunęło się o rząd");
        assert!(!base.same_place(&f(450.0, 697.0, 847.0, 88.0, 11.0, 22.0, 30)), "pole urosło");
        assert!(!base.same_place(&f(450.0, 697.0, 924.0, 66.0, 12.0, 24.0, 30)), "inny rozmiar komórki (czcionka)");
    }

    #[test]
    fn pty_choice_prefers_the_session_that_fits_the_window() {
        // Deck: okno 1280×800; dwie sesje o niemal tym samym rozmiarze → ta bliższa oknu
        let a: WinSize = (32, 105, 1260, 768);
        let b: WinSize = (32, 105, 1261, 778);
        assert_eq!(pick_winsize(&[a, b], (1280, 800)), Some(b));
        // sesja ze starego, większego okna nie pasuje do tego okna
        let stale: WinSize = (35, 114, 1920, 1080);
        assert_eq!(pick_winsize(&[stale, b], (1280, 800)), Some(b));
        // same nieaktualne rozmiary = wątpliwość, brak pola
        assert_eq!(pick_winsize(&[stale], (1280, 800)), None);
        // emulator bez pikseli: pierwszy pty, siatka z okna
        let bare: WinSize = (35, 114, 0, 0);
        assert_eq!(pick_winsize(&[bare], (1280, 800)), Some(bare));
        assert_eq!(pick_winsize(&[], (1280, 800)), None);
    }

    #[test]
    fn grid_bigger_than_the_window_is_rejected() {
        assert!(grid_fits_window((114, 35), (11.0, 22.0), (1280, 800)));
        assert!(grid_fits_window((105, 32), (12.0, 24.0), (1280, 800)));
        // komórki z pikseli większego okna, a okno mniejsze
        assert!(!grid_fits_window((114, 35), (17.0, 31.0), (1280, 800)));
    }

    #[test]
    fn display_geometry_is_parsed_and_mismatch_is_detected() {
        use crate::focus::CommandRunner;
        assert_eq!(parse_display_geometry("1280 800\n"), Some((1280, 800)));
        assert_eq!(parse_display_geometry("0 800"), None);
        assert_eq!(parse_display_geometry("coś"), None);

        struct Fake(&'static str, &'static str);
        impl CommandRunner for Fake {
            fn run(&self, _cmd: &str, _args: &[&str], display: Option<&str>) -> Option<String> {
                Some(if display == Some(":0") { self.0 } else { self.1 }.to_owned())
            }
        }
        assert!(displays_match(&Fake("1280 800", "1280 800"), ":1"));
        assert!(!displays_match(&Fake("1920 1080", "1280 800"), ":1"), "inna rozdzielczość gry niż ekranu");
        struct Mute;
        impl CommandRunner for Mute {
            fn run(&self, _: &str, _: &[&str], _: Option<&str>) -> Option<String> {
                None
            }
        }
        assert!(displays_match(&Mute, ":1"), "nieznany rozmiar nie blokuje");
    }
}
