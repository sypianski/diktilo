//! Okno nakładki w gamescope: pełnoekranowe, przezroczyste (ARGB 32), oznaczone jako
//! `GAMESCOPE_EXTERNAL_OVERLAY`. Obraz pigułki trafia do niego przez `PutImage` (tylko
//! prostokąt pigułki, nie cały ekran).
//!
//! Okno nie przyjmuje dotyku ani klawiszy (pusty region wejścia z rozszerzenia SHAPE), więc
//! nawet gdyby ktoś włączył nakładkę poza gamescope, nie zasłoni kliknięć.

use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{
    AtomEnum, ClipOrdering, ColormapAlloc, ConnectionExt as _, CreateGCAux, CreateWindowAux,
    ImageFormat, PropMode, VisualClass, WindowClass,
};
use x11rb::rust_connection::RustConnection;
use x11rb::wrapper::ConnectionExt as _;

use super::render::Frame;

type Res<T> = Result<T, Box<dyn std::error::Error>>;

pub struct Window {
    conn: RustConnection,
    win: u32,
    gc: u32,
    mapped: bool,
    screen_w: u32,
}

impl Window {
    pub fn open(display: &str) -> Res<Self> {
        let (conn, screen_num) = RustConnection::connect(Some(display))?;
        let screen = &conn.setup().roots[screen_num];
        let visual = screen
            .allowed_depths
            .iter()
            .filter(|d| d.depth == 32)
            .flat_map(|d| d.visuals.iter())
            .find(|v| v.class == VisualClass::TRUE_COLOR)
            .ok_or("brak 32-bitowego wizuala ARGB")?
            .visual_id;
        let (w, h) = (screen.width_in_pixels, screen.height_in_pixels);
        let cmap = conn.generate_id()?;
        conn.create_colormap(ColormapAlloc::NONE, cmap, screen.root, visual)?;
        let win = conn.generate_id()?;
        let aux = CreateWindowAux::new()
            .background_pixel(0)
            .border_pixel(0)
            .override_redirect(1)
            .colormap(cmap);
        conn.create_window(
            32,
            win,
            screen.root,
            0,
            0,
            w,
            h,
            0,
            WindowClass::INPUT_OUTPUT,
            visual,
            &aux,
        )?;
        let overlay = conn.intern_atom(false, b"GAMESCOPE_EXTERNAL_OVERLAY")?.reply()?.atom;
        conn.change_property32(PropMode::REPLACE, win, overlay, AtomEnum::CARDINAL, &[1])?;
        let opacity = conn.intern_atom(false, b"_NET_WM_WINDOW_OPACITY")?.reply()?.atom;
        conn.change_property32(PropMode::REPLACE, win, opacity, AtomEnum::CARDINAL, &[u32::MAX])?;
        // brak SHAPE nie przeszkadza: gamescope i tak nie przekazuje wejścia do overlayu
        let _ = conn.shape_rectangles(SO::SET, SK::INPUT, ClipOrdering::UNSORTED, win, 0, 0, &[]);
        let gc = conn.generate_id()?;
        conn.create_gc(gc, win, &CreateGCAux::new())?;
        conn.flush()?;
        Ok(Self {
            conn,
            win,
            gc,
            mapped: false,
            screen_w: w as u32,
        })
    }

    pub fn screen_width(&self) -> u32 {
        self.screen_w
    }

    /// Pokazuje okno (jeśli ukryte) i wkleja klatkę. Wielkie obrazy idą kawałkami wierszy,
    /// bo pojedyncze żądanie X ma limit długości.
    pub fn put(&mut self, frame: &Frame) -> Res<()> {
        if !self.mapped {
            self.conn.map_window(self.win)?;
            self.mapped = true;
        }
        let row_bytes = frame.width as usize * 4;
        let max_req = self.conn.maximum_request_bytes().saturating_sub(64);
        let rows_per = (max_req / row_bytes.max(1)).clamp(1, frame.height as usize);
        let mut y = 0usize;
        while y < frame.height as usize {
            let rows = rows_per.min(frame.height as usize - y);
            self.conn.put_image(
                ImageFormat::Z_PIXMAP,
                self.win,
                self.gc,
                frame.width,
                rows as u16,
                frame.x,
                frame.y + y as i16,
                0,
                32,
                &frame.bgra[y * row_bytes..(y + rows) * row_bytes],
            )?;
            y += rows;
        }
        self.conn.flush()?;
        Ok(())
    }

    /// Niszczy okno i zamyka połączenie. Samo `unmap` nie wystarcza: gamescope zostawiał na
    /// ekranie ostatni obraz zdjętego okna `GAMESCOPE_EXTERNAL_OVERLAY`; zniszczone znika.
    pub fn close(self) {
        let _ = self.conn.destroy_window(self.win);
        let _ = self.conn.flush();
    }
}
