//! Fitting the overlay to the Claude Code text field in Herdr running in Konsole.
//!
//! Three pieces of the puzzle: the terminal grid (cell size in pixels, from `TIOCGWINSZ`
//! of the Konsole pty), the Herdr layout (the pane rectangle in cells, the rows of the `❯` field — see
//! [`super::herdr`]) and the offset of the Herdr "chrome" (side panel, bar) between the terminal
//! window and the pane area. From them [`field_for`] computes the field rectangle in screen pixels.
//!
//! The chrome offset by default results from the difference between the terminal grid and the pane area
//! (panel on the left, bar at the top); `overlay_herdr_chrome` in the config overrides it.

use std::path::PathBuf;

use crate::focus::CommandRunner;

/// Terminal grid in screen pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Grid {
    pub origin_x: f32,
    pub origin_y: f32,
    pub cell_w: f32,
    pub cell_h: f32,
    pub cols: u32,
    pub rows: u32,
}

/// Rectangle in cells.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CellRect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// Text field in screen pixels: `x/y/w/h` cover both line rows (`────`) and the rows
/// between them; `grow_rows` is how many pane rows lie above the field (the overlay can grow
/// upward by that much when the text does not fit).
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
    /// Whether `other` is the same place on the screen (with a 1 px tolerance for grid rounding):
    /// the same rectangle, the same cell and the same number of rows to grow upward. Used to check
    /// the field during recording — a different place = a new one has to be accepted or we return to the pill.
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

/// Field rectangle from the Herdr layout. `input` = first and last row of the field in the pane
/// (including the lines), counted from 0. `chrome` = offset in cells (columns, rows)
/// of the pane area relative to the terminal grid; `None` = from the size difference.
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

/// Result of `TIOCGWINSZ`: rows, columns, pixels (width, height).
type WinSize = (u32, u32, u32, u32);

/// Terminal grid of the focused window on `display` (Konsole under gamescope: `:1`): window
/// geometry from `xdotool`, grid and cell size from the window process's pty. `origin` = manual correction
/// of the grid origin (pixels), added to the position resulting from centering.
pub fn probe_grid(runner: &dyn CommandRunner, display: &str, origin: Option<[i32; 2]>) -> Option<Grid> {
    // the overlay draws on Steam's display, while the grid is measured on the application's display; when they have
    // different sizes (e.g. a different game resolution than the screen), the conversion is uncertain → no field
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
    // grid larger than the window = the pty size does not match this window (old session, another window)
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

/// Whether the `columns × rows` grid with `cell` cells fits in the window `win` (2 px tolerance for
/// rounding the cell up in [`snap_grid`]).
pub fn grid_fits_window(size: (u32, u32), cell: (f32, f32), win: (u32, u32)) -> bool {
    size.0 as f32 * cell.0 <= win.0 as f32 + 2.0 && size.1 as f32 * cell.1 <= win.1 as f32 + 2.0
}

/// `xdotool getdisplaygeometry` → `W H`.
pub fn parse_display_geometry(out: &str) -> Option<(u32, u32)> {
    let mut it = out.split_whitespace().map(|x| x.parse::<u32>().ok());
    let (w, h) = (it.next()??, it.next()??);
    (w > 0 && h > 0).then_some((w, h))
}

/// Whether Steam's display (`:0`, where the overlay draws) has the same size as the application's display
/// (`app`, where the terminal is). An unknown size of either = we do not block (as before).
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

/// Konsole cell and grid origin: `(cell_w, cell_h, offset_x, offset_y)`.
///
/// A terminal cell has an integer number of pixels (Deck: 11×22), and the `columns × cell` grid
/// is centered in the window (`TerminalCenter=true`; the remainder is split equally between the margins,
/// rounded down). `TIOCGWINSZ`, however, reports the size of the content area, which still contains
/// that remainder, so `pixels / columns` comes out too large (1258/114 = 11.035, 779/35 =
/// 22.257), and the error grows with the column and row number: at the bottom of the field it was about 4 px. The remainder is
/// smaller than a cell, so integer division always hits (+1 px of slack for pixel truncation
/// in ioctl).
/// No pixels in ioctl (not every emulator provides them) → we compute from the window size.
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

/// Offset of a grid of size `grid_w × grid_h` px centered in a window `win_w × win_h`.
pub fn centered_offset(win_w: u32, win_h: u32, grid_w: u32, grid_h: u32) -> (f32, f32) {
    (
        win_w.saturating_sub(grid_w) as f32 / 2.0,
        win_h.saturating_sub(grid_h) as f32 / 2.0,
    )
}

/// `X=…\nY=…\nWIDTH=…\nHEIGHT=…` from `xdotool getwindowgeometry --shell`.
pub fn parse_geometry(out: &str) -> Option<(i32, i32, u32, u32)> {
    let get = |key: &str| -> Option<i32> {
        out.lines()
            .find_map(|l| l.strip_prefix(key)?.strip_prefix('=')?.trim().parse().ok())
    };
    let (w, h) = (get("WIDTH")?, get("HEIGHT")?);
    (w > 0 && h > 0).then(|| (get("X").unwrap_or(0), get("Y").unwrap_or(0), w as u32, h as u32))
}

/// Pty sizes of all descendants of the window process that have a terminal (shells in Konsole:
/// each tab has its own pty, and after the window is resized not all of them get the new size at once).
fn pty_candidates(pid: u32) -> Vec<WinSize> {
    let mut found = Vec::new();
    let mut frontier = vec![pid];
    for _ in 0..4 {
        let mut next = Vec::new();
        for p in frontier {
            for child in children(p) {
                match pts_of(child).and_then(|tty| winsize(&tty)) {
                    // descendants of this process share its pty — we do not descend further
                    Some(ws) => found.push(ws),
                    None => next.push(child),
                }
            }
        }
        frontier = next;
    }
    found
}

/// Chooses the pty size matching the window `win`: among those with pixels, the one closest to the window size
/// (fitting in it with a 2 px tolerance). Pixels exist but none fits in the window = a stale
/// size → `None` (then a plain pill). No pixels at all (the emulator does not provide them) →
/// the first pty, and the grid is computed from the window (see [`snap_grid`]).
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
    // SAFETY: `ws` is a valid `winsize` structure, and the descriptor lives until the end of the call.
    let rc = unsafe { libc::ioctl(f.as_raw_fd(), libc::TIOCGWINSZ, &mut ws) };
    (rc == 0).then_some((ws.ws_row as u32, ws.ws_col as u32, ws.ws_xpixel as u32, ws.ws_ypixel as u32))
}

#[cfg(test)]
mod tests {
    use super::*;

    // measured on a Deck screenshot (`gamescopectl screenshot`): cell 11×22 px, grid
    // 114×35 centered in a 1280×800 window → origin (13; 15)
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
        // side panel 114−77 = 37 columns, bar 35−34 = 1 row; field in rows 30–32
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
        // Deck: window 1280×800, grid 114×11 = 1254 and 35×22 = 770 px → 13 px on the left, 15 at the top
        assert_eq!(centered_offset(1280, 800, 1254, 770), (13.0, 15.0));
        assert_eq!(centered_offset(100, 100, 120, 120), (0.0, 0.0), "siatka większa niż okno");
    }

    #[test]
    fn deck_cells_are_whole_pixels_and_the_grid_sits_where_konsole_draws_it() {
        // ioctl reports 1258×779 (area with the remainder), not 1254×770 (the grid alone)
        let (cw, ch, ox, oy) = snap_grid((1280, 800), (1258, 779), 114, 35);
        assert_eq!((cw, ch, ox, oy), (CW, CH, 13.0, 15.0));
        // Claude Code cursor in the screenshot: column 43 at x = 486..496, row 31 at y = 697..718
        assert_eq!(ox + 43.0 * cw, 486.0);
        assert_eq!(oy + 31.0 * ch, 697.0);
        // the old `pixels / columns` formula drifted by a few px at the bottom of the field
        let (old_w, old_h) = (1258.0 / 114.0, 779.0 / 35.0);
        assert!((10.5 + 31.0 * old_h) - (oy + 31.0 * ch) > 3.0);
        assert!((11.0 + 114.0 * old_w) - (ox + 114.0 * cw) > 1.5);
    }

    #[test]
    fn grid_without_pixels_in_the_ioctl_falls_back_to_the_window() {
        // window with margins and a remainder: 1280/114 = 11.23 → 11, 800/35 = 22.86 → 22
        assert_eq!(snap_grid((1280, 800), (0, 0), 114, 35), (CW, CH, 13.0, 15.0));
        // pixel truncation in ioctl (1 px too little) does not lower the cell
        assert_eq!(snap_grid((1280, 800), (1253, 769), 114, 35).0, CW);
        assert_eq!(snap_grid((1280, 800), (1253, 769), 114, 35).1, CH);
        // odd remainder: rounding down as in Qt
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
        // Deck: window 1280×800; two sessions of almost the same size → the one closer to the window
        let a: WinSize = (32, 105, 1260, 768);
        let b: WinSize = (32, 105, 1261, 778);
        assert_eq!(pick_winsize(&[a, b], (1280, 800)), Some(b));
        // a session from the old, larger window does not fit this window
        let stale: WinSize = (35, 114, 1920, 1080);
        assert_eq!(pick_winsize(&[stale, b], (1280, 800)), Some(b));
        // only stale sizes = doubt, no field
        assert_eq!(pick_winsize(&[stale], (1280, 800)), None);
        // emulator without pixels: the first pty, grid from the window
        let bare: WinSize = (35, 114, 0, 0);
        assert_eq!(pick_winsize(&[bare], (1280, 800)), Some(bare));
        assert_eq!(pick_winsize(&[], (1280, 800)), None);
    }

    #[test]
    fn grid_bigger_than_the_window_is_rejected() {
        assert!(grid_fits_window((114, 35), (11.0, 22.0), (1280, 800)));
        assert!(grid_fits_window((105, 32), (12.0, 24.0), (1280, 800)));
        // cells from the pixels of the larger window, and the window smaller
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
