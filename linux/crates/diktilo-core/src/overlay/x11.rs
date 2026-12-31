//! The overlay window in gamescope: fullscreen, transparent (ARGB 32), marked as
//! `GAMESCOPE_EXTERNAL_OVERLAY`. The pill image reaches it via `PutImage` (only
//! the pill rectangle, not the whole screen).
//!
//! The window accepts neither touch nor keys (an empty input region from the SHAPE extension), so
//! even if someone enabled the overlay outside gamescope, it would not block clicks.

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
        // no SHAPE is no problem: gamescope does not pass input to the overlay anyway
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

    /// Shows the window (if hidden) and pastes the frame. Large images go in row chunks,
    /// because a single X request has a length limit.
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

    /// Destroys the window and closes the connection. `unmap` alone is not enough: gamescope left on
    /// the screen the last image of the removed `GAMESCOPE_EXTERNAL_OVERLAY` window; a destroyed one disappears.
    pub fn close(self) {
        let _ = self.conn.destroy_window(self.win);
        let _ = self.conn.flush();
    }
}
