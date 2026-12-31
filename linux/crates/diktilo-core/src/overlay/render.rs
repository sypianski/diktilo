//! Drawing the overlay pill into a pixel buffer (pure Rust: `tiny-skia` + `ab_glyph`).
//!
//! The layout recreates the "Notch" panel from the Mac client (`NotchRecorderView`): a dark pill
//! attached to the top edge; in the main row on the left a state dot with a counter,
//! on the right 15 wave bars (pattern from `AudioVisualizer`: `amp^0.7 · sin(8t + 0.4i)` with
//! a boosted centre); below a dashed line (the "Tape" perforation) and up to three lines of
//! live text, older ones faded at the top. Colours from `AppTheme.Palette`: charcoal `1E1B18`,
//! ink `F3ECE0`, amber `FDAE2C`.
//!
//! Dimensions are given for a screen 1920 px wide (what Xwayland of gamescope reports on
//! the Deck) and scaled proportionally to the screen width.

use std::collections::HashMap;
use std::time::Instant;

use ab_glyph::{point, Font, FontVec, PxScale, ScaleFont};
use tiny_skia::{
    FillRule, LineCap, Paint, PathBuilder, Pixmap, Stroke, StrokeDash, Transform,
};

use crate::lang::tr;

use super::anchor::Field;
use super::model::{Model, NoteKind, NoteView, Phase, ReviewView};
use super::theme::{self, Theme};

const FONT_BYTES: &[u8] = include_bytes!("../../assets/AlegreyaSans-Medium.otf");

// --- base dimensions (px on a 1920-wide screen) ---
pub const PILL_W: f32 = 700.0;
const MAIN_H: f32 = 76.0;
const RULE_H: f32 = 4.0;
const SIDE_PAD: f32 = 30.0;
const BADGE_D: f32 = 28.0;
const LABEL_SIZE: f32 = 30.0;
const TEXT_SIZE: f32 = 30.0;
const LINE_H: f32 = 40.0;
const TEXT_PAD_TOP: f32 = 12.0;
const TEXT_PAD_BOTTOM: f32 = 18.0;
pub const MAX_LINES: usize = 3;
/// Feedback panel: width and number of message lines (a longer one ends with an ellipsis).
const NOTE_W: f32 = 760.0;
/// Panel without text (recording a note, waiting, hold progress bar): a narrow pill, so as not to cover the screen.
const NOTE_COMPACT_W: f32 = 520.0;
const NOTE_MAX_LINES: usize = 4;
/// Suggestions review panel: width, list row height, small text size, lines of the selected item's description.
const REVIEW_W: f32 = 940.0;
const REVIEW_ROW_H: f32 = 50.0;
const REVIEW_SMALL: f32 = 24.0;
const REVIEW_DESC_LINES: usize = 3;
/// Hint of the shoulder buttons under the list.
/// R5/L5 on the Deck, R4/L4 (small buttons) on the 8BitDo.
const REVIEW_HINT: &str = "R5/R4 dalej, długo = zatwierdź · L5/L4 zaznacz, długo = odrzuć";
/// Field in Herdr: how many rows of text (excluding the two lines) it can show after growing upward.
const MAX_FIELD_LINES: usize = 8;
/// Columns reserved on the right side of the field for the counter.
const FIELD_ZONE: usize = 7;
const BOTTOM_RADIUS: f32 = 30.0;
const BARS: usize = 15;
const BAR_W: f32 = 6.0;
const BAR_GAP: f32 = 4.0;
const BAR_MIN: f32 = 8.0;
const BAR_MAX: f32 = 52.0;

// --- colours (R, G, B) ---
// Charcoal, ink, amber, line and the recording dot depend on the application — see `theme.rs`;
// the check mark and the error are fixed.
const INK_SECONDARY: [u8; 3] = [0xB5, 0xAA, 0x9C];
const GREEN: [u8; 3] = [0x3D, 0xD6, 0x8C];
const ORANGE: [u8; 3] = [0xF0, 0x65, 0x3A];
/// The pill is fully opaque — it should look like part of the application window.
const PILL_ALPHA: u8 = 0xFF;
/// Upper bound on the font file size (Nerd Fonts are several MB).
const MAX_FONT_BYTES: u64 = 32 * 1024 * 1024;

/// A ready piece of image to send to the X window.
#[derive(Debug, Clone)]
pub struct Frame {
    /// Left edge in screen pixels.
    pub x: i16,
    /// Top edge in screen pixels (pill at the top: 0; field in Herdr: elsewhere).
    pub y: i16,
    pub width: u16,
    pub height: u16,
    /// BGRA (ARGB32 little-endian), premultiplied alpha.
    pub bgra: Vec<u8>,
}

pub struct Renderer {
    /// Built-in Alegreya Sans — the default and fallback typeface.
    default_font: FontVec,
    /// Fonts loaded from disk per `Theme::font` (`None` = loading failed; remembered
    /// so as not to repeat `fc-list` on every frame).
    loaded: HashMap<String, Option<FontVec>>,
    /// Key in `loaded` for the current frame (`None` = the default typeface).
    active: Option<String>,
    /// Rectangle of the previous frame (x, y, width, height) — that much must be overwritten when
    /// the pill shrinks or moves.
    prev: Option<(i32, i32, u32, u32)>,
}

/// A drawn piece of the screen before packing into [`Frame`]: the first `h` rows of `pm`.
struct Drawn {
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pm: Pixmap,
}

impl Renderer {
    pub fn new() -> Option<Self> {
        let default_font = FontVec::try_from_vec(FONT_BYTES.to_vec()).ok()?;
        Some(Self {
            default_font,
            loaded: HashMap::new(),
            active: None,
            prev: None,
        })
    }

    fn font(&self) -> &FontVec {
        self.active
            .as_ref()
            .and_then(|k| self.loaded.get(k))
            .and_then(Option::as_ref)
            .unwrap_or(&self.default_font)
    }

    /// Chooses the typeface for the following frames: the theme's font (loaded once) or the default.
    pub fn use_font(&mut self, spec: Option<&str>) {
        let Some(spec) = spec else {
            self.active = None;
            return;
        };
        if !self.loaded.contains_key(spec) {
            let font = load_font(spec);
            if font.is_none() {
                tracing::warn!("nakładka: nie wczytano czcionki „{spec}” — zostaje Alegreya");
            }
            self.loaded.insert(spec.to_owned(), font);
        }
        self.active = Some(spec.to_owned());
    }

    fn text_width(&self, size: f32, text: &str) -> f32 {
        let scale = PxScale::from(size);
        let sf = self.font().as_scaled(scale);
        let mut w = 0.0;
        let mut prev = None;
        for c in text.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                w += sf.kern(p, id);
            }
            w += sf.h_advance(id);
            prev = Some(id);
        }
        w
    }

    /// Wraps text by words to `max_w`; returns all lines.
    pub fn wrap(&self, size: f32, max_w: f32, text: &str) -> Vec<String> {
        wrap_lines(text, max_w, |s| self.text_width(size, s))
    }

    /// A transparent frame covering the last drawn area (after the pill disappears).
    /// `None` when nothing was drawn.
    pub fn clear_frame(&mut self, _screen_w: u32) -> Option<Frame> {
        let (x, y, w, h) = self.prev.take()?;
        Some(Frame {
            x: x as i16,
            y: y as i16,
            width: w as u16,
            height: h as u16,
            bgra: vec![0; (w * h * 4) as usize],
        })
    }

    /// Draws the overlay for the current model (assumes `model.visible()`): on the Herdr text
    /// field when the model has `field`, otherwise a pill at the top of the screen.
    pub fn render(&mut self, model: &Model, now: Instant, screen_w: u32) -> Option<Frame> {
        let drawn = match (&model.review, &model.note, &model.field) {
            (Some(v), _, _) => self.draw_review(model, v, now, screen_w)?,
            (None, Some(n), _) => self.draw_note(model, n, now, screen_w)?,
            (None, None, Some(f)) => self.draw_field(model, now, f, screen_w)?,
            (None, None, None) => self.draw_pill(model, now, screen_w)?,
        };
        Some(self.commit(drawn))
    }

    /// Packs the drawn piece into a frame that also covers the previous rectangle (transparent),
    /// so that an overlay that shrank or moved leaves no traces.
    fn commit(&mut self, d: Drawn) -> Frame {
        let (mut x0, mut y0) = (d.x, d.y);
        let (mut x1, mut y1) = (d.x + d.w as i32, d.y + d.h as i32);
        if let Some((px, py, pw, ph)) = self.prev {
            x0 = x0.min(px);
            y0 = y0.min(py);
            x1 = x1.max(px + pw as i32);
            y1 = y1.max(py + ph as i32);
        }
        let (uw, uh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let mut bgra = vec![0u8; uw * uh * 4];
        let src = d.pm.data();
        for row in 0..d.h as usize {
            let dst = ((d.y - y0) as usize + row) * uw * 4 + (d.x - x0) as usize * 4;
            let from = row * d.w as usize * 4;
            for (o, px) in bgra[dst..dst + d.w as usize * 4]
                .chunks_exact_mut(4)
                .zip(src[from..from + d.w as usize * 4].chunks_exact(4))
            {
                // premultiplied RGBA (tiny-skia) → BGRA for X
                o.copy_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        }
        self.prev = Some((d.x, d.y, d.w, d.h));
        Frame { x: x0 as i16, y: y0 as i16, width: uw as u16, height: uh as u16, bgra }
    }

    fn draw_pill(&mut self, model: &Model, now: Instant, screen_w: u32) -> Option<Drawn> {
        let s = scale_for(screen_w);
        let (w, max_h) = pill_size(s);
        let t = model.clock(now);
        let th = &model.theme;
        self.use_font(th.font.as_deref());

        // text: older lines stay outside the field, the last MAX_LINES are visible
        let (panel_text, panel_color) = match &model.phase {
            Phase::Error { message, .. } => (message.as_str(), ORANGE),
            _ => (model.text.as_str(), th.ink),
        };
        let text_w = w as f32 - 2.0 * SIDE_PAD * s;
        let lines = if panel_text.trim().is_empty() {
            Vec::new()
        } else {
            self.wrap(TEXT_SIZE * s, text_w, panel_text)
        };
        let shown: &[String] = &lines[lines.len().saturating_sub(MAX_LINES)..];
        let faded_top = lines.len() > MAX_LINES;

        let panel_h = if shown.is_empty() {
            0.0
        } else {
            RULE_H * s + (TEXT_PAD_TOP + TEXT_PAD_BOTTOM + LINE_H * shown.len() as f32) * s
        };
        let pill_h = ((MAIN_H * s + panel_h).ceil() as u32).min(max_h);
        let mut pm = Pixmap::new(w, max_h)?;

        let (wf, r) = (w as f32, BOTTOM_RADIUS * s);
        fill_notch(&mut pm, wf, pill_h as f32, r, th.background);

        // main row
        let cy = MAIN_H * s / 2.0;
        let bx = (SIDE_PAD + BADGE_D / 2.0) * s;
        self.draw_badge(&mut pm, &model.phase, th, bx, cy, BADGE_D * s / 2.0, t, s, None);
        let label = match &model.phase {
            Phase::Recording { since } => {
                let secs = now.saturating_duration_since(*since).as_secs();
                format!("{}:{:02}", secs / 60, secs % 60)
            }
            Phase::Processing => tr("Przetwarzam…", "Processing…").into(),
            Phase::Done { .. } => tr("Gotowe", "Done").into(),
            Phase::Error { .. } => tr("Błąd", "Error").into(),
            Phase::Hidden => String::new(),
        };
        let lx = (SIDE_PAD + BADGE_D + 16.0) * s;
        let baseline = cy + LABEL_SIZE * s * 0.33;
        self.draw_text(&mut pm, LABEL_SIZE * s, lx, baseline, th.ink, 1.0, &label);

        let bars_w = (BARS as f32 * BAR_W + (BARS as f32 - 1.0) * BAR_GAP) * s;
        let bars_x = wf - SIDE_PAD * s - bars_w;
        draw_bars(&mut pm, &model.phase, th, model.level, t, bars_x, cy, s);

        // perforation + text
        if !shown.is_empty() {
            let ry = MAIN_H * s + RULE_H * s / 2.0;
            let mut pb = PathBuilder::new();
            pb.move_to(SIDE_PAD * s * 0.6, ry);
            pb.line_to(wf - SIDE_PAD * s * 0.6, ry);
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color_rgba8(th.rule[0], th.rule[1], th.rule[2], 0xFF);
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: 2.5 * s,
                    dash: StrokeDash::new(vec![10.0 * s, 8.0 * s], 0.0),
                    ..Stroke::default()
                };
                pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            let top = MAIN_H * s + RULE_H * s + TEXT_PAD_TOP * s;
            for (i, line) in shown.iter().enumerate() {
                let alpha = if faded_top && i == 0 { 0.45 } else { 0.92 };
                let base = top + LINE_H * s * (i as f32 + 0.72);
                self.draw_text(
                    &mut pm,
                    TEXT_SIZE * s,
                    SIDE_PAD * s,
                    base,
                    panel_color,
                    alpha,
                    line,
                );
            }
        }

        Some(Drawn { x: pill_x(screen_w, w), y: 0, w, h: pill_h, pm })
    }

    /// Feedback panel: the same pill at the top of the screen (in every application), but with the label "Fidbek" (feedback)
    /// and a message in up to four lines: recording, sent, ticket or error.
    fn draw_note(&mut self, model: &Model, n: &NoteView, now: Instant, screen_w: u32) -> Option<Drawn> {
        let s = scale_for(screen_w);
        let compact = n.text.trim().is_empty();
        let w = ((if compact { NOTE_COMPACT_W } else { NOTE_W }) * s).round() as u32;
        let t = model.clock(now);
        let th = &model.theme;
        self.use_font(th.font.as_deref());

        let text_w = w as f32 - 2.0 * SIDE_PAD * s;
        let mut lines = if n.text.trim().is_empty() { Vec::new() } else { self.wrap(TEXT_SIZE * s, text_w, &n.text) };
        if lines.len() > NOTE_MAX_LINES {
            if n.kind == NoteKind::Ticket {
                // live text: the end of the utterance is visible (as in the dictation pill), the beginning is cut off at the front
                let skip = lines.len() - NOTE_MAX_LINES;
                lines.drain(..skip);
                if let Some(first) = lines.first_mut() {
                    first.insert(0, '…');
                }
            } else {
                lines.truncate(NOTE_MAX_LINES);
                if let Some(last) = lines.last_mut() {
                    last.push('…');
                }
            }
        }
        let panel_h = if lines.is_empty() {
            0.0
        } else {
            RULE_H * s + (TEXT_PAD_TOP + TEXT_PAD_BOTTOM + LINE_H * lines.len() as f32) * s
        };
        let h = (MAIN_H * s + panel_h).ceil() as u32;
        let mut pm = Pixmap::new(w, h)?;
        let (wf, r) = (w as f32, BOTTOM_RADIUS * s);
        fill_notch(&mut pm, wf, h as f32, r, th.background);

        let phase = match n.kind {
            NoteKind::Recording | NoteKind::Ticket => Phase::Recording { since: n.since },
            NoteKind::Waiting | NoteKind::Hold => Phase::Processing,
            NoteKind::Ok => Phase::Done { until: now },
            NoteKind::Error => Phase::Error { until: now, message: String::new() },
        };
        let cy = MAIN_H * s / 2.0;
        self.draw_badge(&mut pm, &phase, th, (SIDE_PAD + BADGE_D / 2.0) * s, cy, BADGE_D * s / 2.0, t, s, None);
        let label = match n.kind {
            NoteKind::Recording => {
                let secs = now.saturating_duration_since(n.since).as_secs();
                // without text = recording a ticket note (toggle mode), not a regular dictation
                let name = if compact { "Uwaga do tiketu" } else { "Fidbek" };
                format!("{name} {}:{:02}", secs / 60, secs % 60)
            }
            NoteKind::Ticket => {
                let secs = now.saturating_duration_since(n.since).as_secs();
                format!("Uwaga do tiketu {}:{:02}", secs / 60, secs % 60)
            }
            NoteKind::Hold => "Przegląd tiketów".into(),
            _ => "Fidbek".into(),
        };
        let lx = (SIDE_PAD + BADGE_D + 16.0) * s;
        self.draw_text(&mut pm, LABEL_SIZE * s, lx, cy + LABEL_SIZE * s * 0.33, th.ink, 1.0, &label);
        if n.kind == NoteKind::Hold {
            // hold progress bar: from the end of the label to the right margin, fills up to `until`
            let frac = hold_fraction(n, now);
            let bx = lx + self.text_width(LABEL_SIZE * s, &label) + 24.0 * s;
            let bw = wf - SIDE_PAD * s - bx;
            if bw > 20.0 * s {
                fill_bar(&mut pm, bx, cy - 6.0 * s, bw, 12.0 * s, th.rule, 0xFF);
                fill_bar(&mut pm, bx, cy - 6.0 * s, bw * frac, 12.0 * s, th.accent, 0xFF);
            }
        } else {
            let bars_w = (BARS as f32 * BAR_W + (BARS as f32 - 1.0) * BAR_GAP) * s;
            draw_bars(&mut pm, &phase, th, model.level, t, wf - SIDE_PAD * s - bars_w, cy, s);
        }

        if !lines.is_empty() {
            let ry = MAIN_H * s + RULE_H * s / 2.0;
            let mut pb = PathBuilder::new();
            pb.move_to(SIDE_PAD * s * 0.6, ry);
            pb.line_to(wf - SIDE_PAD * s * 0.6, ry);
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color_rgba8(th.rule[0], th.rule[1], th.rule[2], 0xFF);
                paint.anti_alias = true;
                let stroke = Stroke {
                    width: 2.5 * s,
                    dash: StrokeDash::new(vec![10.0 * s, 8.0 * s], 0.0),
                    ..Stroke::default()
                };
                pm.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
            }
            let color = if n.kind == NoteKind::Error { ORANGE } else { th.ink };
            let top = MAIN_H * s + RULE_H * s + TEXT_PAD_TOP * s;
            for (i, line) in lines.iter().enumerate() {
                let base = top + LINE_H * s * (i as f32 + 0.72);
                self.draw_text(&mut pm, TEXT_SIZE * s, SIDE_PAD * s, base, color, 0.92, line);
            }
        }
        Some(Drawn { x: pill_x(screen_w, w), y: 0, w, h, pm })
    }

    /// Skraca `text` do `max_w` pikseli (z wielokropkiem).
    fn fit(&self, size: f32, max_w: f32, text: &str) -> String {
        if self.text_width(size, text) <= max_w {
            return text.to_owned();
        }
        let mut out: String = text.to_owned();
        while !out.is_empty() && self.text_width(size, &format!("{out}…")) > max_w {
            out.pop();
        }
        format!("{}…", out.trim_end())
    }

    /// Ticket suggestions review panel: header, list with checkboxes and a cursor, description of the selected
    /// item and a hint of the shoulder buttons (L4/R4/L5/R5 — applications do not use them).
    fn draw_review(&mut self, model: &Model, v: &ReviewView, now: Instant, screen_w: u32) -> Option<Drawn> {
        let s = scale_for(screen_w);
        let w = (REVIEW_W * s).round() as u32;
        let th = &model.theme;
        self.use_font(th.font.as_deref());
        let wf = w as f32;
        let text_w = wf - 2.0 * SIDE_PAD * s;

        let chosen = v.items.iter().filter(|i| i.selected).count();
        let desc_lines = match v.items.get(v.cursor) {
            Some(it) if !it.description.trim().is_empty() => {
                let mut l = self.wrap(REVIEW_SMALL * s, text_w, &it.description);
                if l.len() > REVIEW_DESC_LINES {
                    l.truncate(REVIEW_DESC_LINES);
                    if let Some(last) = l.last_mut() {
                        last.push('…');
                    }
                }
                l
            }
            _ => Vec::new(),
        };
        let rows = v.items.len().max(1) as f32;
        let small_h = REVIEW_SMALL * 1.4;
        let body_h = RULE_H + 8.0 + REVIEW_ROW_H * rows
            + if desc_lines.is_empty() { 0.0 } else { 10.0 + small_h * desc_lines.len() as f32 }
            + 14.0 + small_h + TEXT_PAD_BOTTOM;
        let h = ((MAIN_H + body_h) * s).ceil() as u32;
        let mut pm = Pixmap::new(w, h)?;
        fill_notch(&mut pm, wf, h as f32, BOTTOM_RADIUS * s, th.background);

        let cy = MAIN_H * s / 2.0;
        let t = model.clock(now);
        self.draw_badge(&mut pm, &Phase::Done { until: now }, th, (SIDE_PAD + BADGE_D / 2.0) * s, cy, BADGE_D * s / 2.0, t, s, None);
        let head = if v.items.is_empty() {
            "Przegląd tiketów".to_owned()
        } else {
            format!("Przegląd tiketów · zaznaczone {chosen}/{}", v.items.len())
        };
        let lx = (SIDE_PAD + BADGE_D + 16.0) * s;
        self.draw_text(&mut pm, LABEL_SIZE * s, lx, cy + LABEL_SIZE * s * 0.33, th.ink, 1.0, &head);

        let mut y = MAIN_H * s;
        fill_bar(&mut pm, SIDE_PAD * s * 0.6, y, wf - SIDE_PAD * s * 1.2, RULE_H * s * 0.6, th.rule, 0xFF);
        y += (RULE_H + 8.0) * s;

        if v.items.is_empty() {
            let base = y + REVIEW_ROW_H * s * 0.64;
            self.draw_text(&mut pm, TEXT_SIZE * s, SIDE_PAD * s, base, INK_SECONDARY, 1.0, &v.status);
            y += REVIEW_ROW_H * s;
        }
        for (i, it) in v.items.iter().enumerate() {
            let rh = REVIEW_ROW_H * s;
            let at_cursor = i == v.cursor;
            if at_cursor {
                fill_bar(&mut pm, SIDE_PAD * s * 0.5, y, wf - SIDE_PAD * s, rh, th.rule, 0x70);
                fill_bar(&mut pm, SIDE_PAD * s * 0.5, y, 6.0 * s, rh, th.accent, 0xFF);
            }
            // checkbox: outline + fill when selected
            let bx = SIDE_PAD * s + 8.0 * s;
            let bs = 26.0 * s;
            let by = y + (rh - bs) / 2.0;
            fill_bar(&mut pm, bx, by, bs, bs, if it.selected { th.accent } else { th.ink }, 0xFF);
            fill_bar(&mut pm, bx + 3.0 * s, by + 3.0 * s, bs - 6.0 * s, bs - 6.0 * s, th.background, 0xFF);
            if it.selected {
                fill_bar(&mut pm, bx + 7.0 * s, by + 7.0 * s, bs - 14.0 * s, bs - 14.0 * s, th.accent, 0xFF);
            }
            let kind = match it.kind.as_str() {
                "blad" => "Błąd",
                "pomysl" => "Pomysł",
                _ => "Uwaga",
            };
            let kw = self.text_width(REVIEW_SMALL * s, kind);
            let tx = bx + bs + 18.0 * s;
            let title = self.fit(TEXT_SIZE * s, wf - SIDE_PAD * s - kw - 24.0 * s - tx, &format!("{}. {}", i + 1, it.title));
            let color = if it.selected { th.ink } else { INK_SECONDARY };
            self.draw_text(&mut pm, TEXT_SIZE * s, tx, y + rh * 0.66, color, 1.0, &title);
            self.draw_text(&mut pm, REVIEW_SMALL * s, wf - SIDE_PAD * s - kw, y + rh * 0.64, INK_SECONDARY, 1.0, kind);
            y += rh;
        }
        if !desc_lines.is_empty() {
            y += 10.0 * s;
            for l in &desc_lines {
                self.draw_text(&mut pm, REVIEW_SMALL * s, SIDE_PAD * s, y + small_h * s * 0.72, INK_SECONDARY, 1.0, l);
                y += small_h * s;
            }
        }
        y += 14.0 * s;
        let (hint, hint_color) = if v.items.is_empty() {
            ("przytrzymaj L5: zamknij", th.accent)
        } else if !v.status.is_empty() {
            (v.status.as_str(), ORANGE)
        } else {
            (REVIEW_HINT, th.accent)
        };
        let hint = self.fit(REVIEW_SMALL * s, text_w, hint);
        let hw = self.text_width(REVIEW_SMALL * s, &hint);
        self.draw_text(&mut pm, REVIEW_SMALL * s, (wf - hw) / 2.0, y + small_h * s * 0.72, hint_color, 1.0, &hint);
        Some(Drawn { x: pill_x(screen_w, w), y: 0, w, h, pm })
    }

    /// Overlay on the Claude Code text field: background in the terminal's colour and typeface, two
    /// `────` lines (dimmed accent, like old text in the field) as in Claude Code, a state marker in the `❯` column, live text in the grid of the
    /// terminal (font size chosen so that a character has the width of a cell), on the right
    /// the counter and wave. When the text does not fit, the field grows upward (the bottom stays in place).
    fn draw_field(&mut self, model: &Model, now: Instant, f: &Field, screen_w: u32) -> Option<Drawn> {
        let th = &model.theme;
        self.use_font(th.font.as_deref());
        let (cw, ch) = (f.cell_w, f.cell_h);
        // The field is computed fractionally (terminal grid), but the window has integer pixels: the image covers
        // it rounded outward, and `dx`/`dy` is the fractional offset of the grid in the image
        // — so nothing underneath (the line ends) sticks out, and the characters lie in cells.
        let x_exact = f.x.max(0.0);
        let cols = (((f.w.min(screen_w as f32 - x_exact)) / cw).floor() as usize).max(4);
        let span = cols as f32 * cw;
        let x_px = x_exact.floor();
        let dx = x_exact - x_px;
        let w = (dx + span).ceil() as u32;

        let unit = self.text_width(100.0, "M");
        let size = if unit > 0.0 { 100.0 * cw / unit } else { ch * 0.9 };
        let (asc, desc) = {
            let sf = self.font().as_scaled(PxScale::from(size));
            (sf.ascent(), sf.descent())
        };
        // Konsole puts the text baseline on an integer pixel (Deck: 17 px from the top of the cell, the formula
        // gives 17.5): without rounding the characters would lie half a pixel lower, with a blurred edge
        let base_off = ((ch - (asc - desc)) / 2.0 + asc).floor();

        let text_cols = cols.saturating_sub(2 + FIELD_ZONE).max(4);
        // live text (or an error message) in the terminal's accent colour; before we
        // hear anything — a short state label, so that the field does not look empty
        let (panel_text, panel_color, placeholder) = match &model.phase {
            Phase::Error { message, .. } => (message.as_str(), ORANGE, false),
            Phase::Recording { .. } if model.text.trim().is_empty() => (tr("Słucham…", "Listening…"), th.accent, true),
            Phase::Processing if model.text.trim().is_empty() => (tr("Przetwarzam…", "Processing…"), th.accent, true),
            _ => (model.text.as_str(), th.accent, false),
        };
        // the text the user already had in the field stays (in a dimmed accent, while the new one is
        // in full — both in one hue, the old one less vivid); the state label
        // would then be appended to their text, so there is none
        let typed: &[String] = &model.typed;
        let panel_text = if placeholder && !typed.is_empty() { "" } else { panel_text };
        let max_w = text_cols as f32 * cw;
        let dictated = if panel_text.trim().is_empty() {
            Vec::new()
        } else if let Some(last) = typed.last() {
            // the dictated text starts after a space, in the same row as the end of the typed text
            let used = self.text_width(size, &format!("{last} "));
            wrap_after(used, panel_text, max_w, |t| self.text_width(size, t))
        } else {
            self.wrap(size, max_w, panel_text)
        };
        // row = (typed part, dictated part)
        let mut lines: Vec<(String, String)> = typed.iter().map(|t| (t.clone(), String::new())).collect();
        let mut dictated = dictated.into_iter();
        if let Some(row) = lines.last_mut() {
            if let Some(first) = dictated.next() {
                row.1 = first;
            }
        }
        lines.extend(dictated.map(|d| (String::new(), d)));

        let base_inner = ((f.h / ch).round() as usize).saturating_sub(2).max(1);
        let max_inner = (base_inner + f.grow_rows as usize).min(MAX_FIELD_LINES.max(base_inner));
        let inner = lines.len().clamp(base_inner, max_inner);
        let shown: &[(String, String)] = &lines[lines.len().saturating_sub(inner)..];
        let faded_top = lines.len() > inner;

        let h_exact = (inner + 2) as f32 * ch;
        let y_exact = (f.y + f.h - h_exact).max(0.0);
        let y_px = y_exact.floor();
        let dy = y_exact - y_px;
        let h = (dy + h_exact).ceil() as u32;
        let mut pm = Pixmap::new(w, h)?;
        let t = model.clock(now);

        // background exactly as in the terminal (covers the text underneath); only the ink colour stands out
        let mut paint = Paint::default();
        paint.set_color_rgba8(th.background[0], th.background[1], th.background[2], PILL_ALPHA);
        pm.fill_rect(
            tiny_skia::Rect::from_xywh(0.0, 0.0, w as f32, h as f32)?,
            &paint,
            Transform::identity(),
            None,
        );

        // lines above and below the field, as in Claude Code; Konsole draws `─` with a font glyph, so
        // the position and thickness are taken from that glyph (without it: the middle of the cell)
        let (rule_up, rule_w) = self
            .rule_glyph(size)
            .unwrap_or((base_off - ch / 2.0, (ch / 14.0).max(1.0)));
        let rule_rgb = th.dimmed();
        for row in [0, inner + 1] {
            let ry = dy + row as f32 * ch + base_off - rule_up;
            let mut pb = PathBuilder::new();
            pb.move_to(0.0, ry);
            pb.line_to(w as f32, ry);
            if let Some(path) = pb.finish() {
                let mut p = Paint::default();
                p.set_color_rgba8(rule_rgb[0], rule_rgb[1], rule_rgb[2], 0xFF);
                let st = Stroke { width: rule_w, ..Stroke::default() };
                pm.stroke_path(&path, &p, &st, Transform::identity(), None);
            }
        }

        // state marker in the `❯` column of the first row of the field, in its middle like the glyph itself
        let r = ch * 0.3;
        let row1 = dy + ch * 1.5;
        let s = r / (BADGE_D / 2.0);
        self.draw_badge(&mut pm, &model.phase, th, dx + cw * 0.5, row1, r, t, s, Some(model.level));

        // counter at the right edge of the first row (no wave: in silence it gave little dashes);
        // when the text in the first row reaches the counter, there is no counter
        if let Phase::Recording { since } = &model.phase {
            let secs = now.saturating_duration_since(*since).as_secs();
            let label = format!("{}:{:02}", secs / 60, secs % 60);
            let lw = self.text_width(size, &label);
            let counter_x = dx + span - cw - lw;
            let row0_end = shown.first().map_or(0.0, |(ink, acc)| {
                let whole = match (ink.is_empty(), acc.is_empty()) {
                    (_, true) => ink.clone(),
                    (true, false) => acc.clone(),
                    (false, false) => format!("{ink} {acc}"),
                };
                dx + 2.0 * cw + self.text_width(size, &whole)
            });
            if row0_end + cw <= counter_x {
                self.draw_text(&mut pm, size, counter_x, dy + ch + base_off, th.accent, 0.9, &label);
            }
        }

        for (i, (ink, acc)) in shown.iter().enumerate() {
            let faded = faded_top && i == 0;
            let acc_alpha = if faded {
                0.45
            } else if placeholder {
                0.7
            } else {
                1.0
            };
            let base = dy + (1 + i) as f32 * ch + base_off;
            let x0 = dx + 2.0 * cw;
            if !ink.is_empty() {
                self.draw_text(&mut pm, size, x0, base, th.dimmed(), if faded { 0.45 } else { 1.0 }, ink);
            }
            if !acc.is_empty() {
                let off = if ink.is_empty() { 0.0 } else { self.text_width(size, &format!("{ink} ")) };
                self.draw_text(&mut pm, size, x0 + off, base, panel_color, acc_alpha, acc);
            }
        }
        Some(Drawn { x: x_px as i32, y: y_px as i32, w, h, pm })
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_badge(
        &self,
        pm: &mut Pixmap,
        phase: &Phase,
        th: &Theme,
        cx: f32,
        cy: f32,
        r: f32,
        t: f32,
        s: f32,
        level: Option<f32>,
    ) {
        let fill = |pm: &mut Pixmap, c: [u8; 3], a: u8, rad: f32| {
            let mut pb = PathBuilder::new();
            pb.push_circle(cx, cy, rad);
            if let Some(p) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color_rgba8(c[0], c[1], c[2], a);
                paint.anti_alias = true;
                pm.fill_path(&p, &paint, FillRule::Winding, Transform::identity(), None);
            }
        };
        let stroke_path = |pm: &mut Pixmap, pts: &[(f32, f32)], c: [u8; 3], w: f32| {
            let mut pb = PathBuilder::new();
            pb.move_to(pts[0].0, pts[0].1);
            for p in &pts[1..] {
                pb.line_to(p.0, p.1);
            }
            if let Some(path) = pb.finish() {
                let mut paint = Paint::default();
                paint.set_color_rgba8(c[0], c[1], c[2], 0xFF);
                paint.anti_alias = true;
                let st = Stroke { width: w, line_cap: LineCap::Round, ..Stroke::default() };
                pm.stroke_path(&path, &paint, &st, Transform::identity(), None);
            }
        };
        match phase {
            Phase::Recording { .. } => {
                let (pulse, k) = match level {
                    // in the field the dot breathes with the voice (no wave here): smaller and dimmed in silence,
                    // full when speaking; a slight pulse stays so that silence does not look like a freeze
                    Some(l) => {
                        let amp = l.clamp(0.0, 1.0).powf(0.7);
                        ((0.55 + 0.45 * amp) * (0.93 + 0.07 * (t * 5.0).sin()), 0.8 + 0.2 * amp)
                    }
                    None => (0.7 + 0.3 * (t * 5.0).sin(), 1.0),
                };
                fill(pm, th.rec, (255.0 * pulse) as u8, r * k);
            }
            Phase::Processing => {
                // a rotating 270° arc in amber
                let n = 24;
                let a0 = t * 6.0;
                let pts: Vec<(f32, f32)> = (0..=n)
                    .map(|i| {
                        let a = a0 + (i as f32 / n as f32) * std::f32::consts::PI * 1.5;
                        (cx + r * 0.85 * a.cos(), cy + r * 0.85 * a.sin())
                    })
                    .collect();
                stroke_path(pm, &pts, th.accent, 3.5 * s);
            }
            Phase::Done { .. } => {
                fill(pm, GREEN, 0xFF, r);
                stroke_path(
                    pm,
                    &[(cx - r * 0.45, cy + r * 0.02), (cx - r * 0.1, cy + r * 0.38), (cx + r * 0.5, cy - r * 0.34)],
                    th.background,
                    3.2 * s,
                );
            }
            Phase::Error { .. } => {
                fill(pm, ORANGE, 0xFF, r);
                stroke_path(pm, &[(cx, cy - r * 0.5), (cx, cy + r * 0.12)], th.background, 3.4 * s);
                stroke_path(pm, &[(cx, cy + r * 0.5), (cx, cy + r * 0.5)], th.background, 3.6 * s);
            }
            Phase::Hidden => {}
        }
    }

    /// Centre and thickness of the horizontal `─` line (U+2500) in the current font at size `size`:
    /// `(height of the centre above the baseline, thickness)`; `None` when the font lacks this glyph.
    fn rule_glyph(&self, size: f32) -> Option<(f32, f32)> {
        let font = self.font();
        let id = font.glyph_id('─');
        if id.0 == 0 {
            return None;
        }
        let b = font
            .outline_glyph(id.with_scale_and_position(PxScale::from(size), point(0.0, 0.0)))?
            .px_bounds();
        let thick = b.max.y - b.min.y;
        (thick > 0.0).then(|| (-(b.min.y + b.max.y) / 2.0, thick.max(1.0)))
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &self,
        pm: &mut Pixmap,
        size: f32,
        x: f32,
        baseline: f32,
        rgb: [u8; 3],
        alpha: f32,
        text: &str,
    ) {
        let font = self.font();
        let scale = PxScale::from(size);
        let sf = font.as_scaled(scale);
        let (pw, ph) = (pm.width() as i32, pm.height() as i32);
        let data = pm.data_mut();
        let mut caret = x;
        let mut prev = None;
        for c in text.chars() {
            let id = sf.glyph_id(c);
            if let Some(p) = prev {
                caret += sf.kern(p, id);
            }
            let glyph = id.with_scale_and_position(scale, point(caret, baseline));
            caret += sf.h_advance(id);
            prev = Some(id);
            if let Some(og) = font.outline_glyph(glyph) {
                let b = og.px_bounds();
                og.draw(|gx, gy, cov| {
                    let px = b.min.x as i32 + gx as i32;
                    let py = b.min.y as i32 + gy as i32;
                    if px < 0 || py < 0 || px >= pw || py >= ph {
                        return;
                    }
                    let a = (cov * alpha).clamp(0.0, 1.0);
                    let i = ((py * pw + px) * 4) as usize;
                    for k in 0..3 {
                        let src = rgb[k] as f32 * a;
                        data[i + k] = (src + data[i + k] as f32 * (1.0 - a)).min(255.0) as u8;
                    }
                    data[i + 3] = (255.0 * a + data[i + 3] as f32 * (1.0 - a)).min(255.0) as u8;
                });
            }
        }
        let _ = INK_SECONDARY; // second text colour reserved for helper labels
    }
}

/// Pill background: a straight top edge, rounded bottom corners (like NotchShape).
fn fill_notch(pm: &mut Pixmap, wf: f32, hf: f32, r: f32, rgb: [u8; 3]) {
    let mut pb = PathBuilder::new();
    pb.move_to(0.0, 0.0);
    pb.line_to(wf, 0.0);
    pb.line_to(wf, hf - r);
    pb.quad_to(wf, hf, wf - r, hf);
    pb.line_to(r, hf);
    pb.quad_to(0.0, hf, 0.0, hf - r);
    pb.close();
    if let Some(path) = pb.finish() {
        let mut paint = Paint::default();
        paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], PILL_ALPHA);
        paint.anti_alias = true;
        pm.fill_path(&path, &paint, FillRule::Winding, Transform::identity(), None);
    }
}

/// Loads the font indicated in the theme (a family name or a path); `None` when the file does not
/// exist, is too large or cannot be parsed.
fn load_font(spec: &str) -> Option<FontVec> {
    let path = theme::font_file(spec)?;
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FONT_BYTES {
        return None;
    }
    FontVec::try_from_vec(std::fs::read(path).ok()?).ok()
}

/// Wave bars (pattern from `AudioVisualizer.swift`): recording = movement depending on the level,
/// other states = flat, dimmed.
/// Hold progress 0..1 (from the moment the message is shown to its `until`).
fn hold_fraction(n: &NoteView, now: Instant) -> f32 {
    match n.until {
        Some(u) => {
            let total = u.saturating_duration_since(n.since).as_secs_f32().max(0.001);
            (now.saturating_duration_since(n.since).as_secs_f32() / total).clamp(0.0, 1.0)
        }
        None => 0.0,
    }
}

/// Rectangle (progress bar).
fn fill_bar(pm: &mut Pixmap, x: f32, y: f32, w: f32, h: f32, c: [u8; 3], a: u8) {
    if w < 1.0 {
        return;
    }
    if let Some(rect) = tiny_skia::Rect::from_xywh(x, y, w, h) {
        let mut paint = Paint::default();
        paint.set_color_rgba8(c[0], c[1], c[2], a);
        paint.anti_alias = true;
        pm.fill_rect(rect, &paint, Transform::identity(), None);
    }
}

fn draw_bars(pm: &mut Pixmap, phase: &Phase, th: &Theme, level: f32, t: f32, x0: f32, cy: f32, s: f32) {
    let active = matches!(phase, Phase::Recording { .. });
    let amp = level.clamp(0.0, 1.0).powf(0.7);
    for i in 0..BARS {
        let h = if active {
            let wave = (t * 8.0 + i as f32 * 0.4).sin() * 0.5 + 0.5;
            let center = (i as f32 - BARS as f32 / 2.0).abs() / (BARS as f32 / 2.0);
            let boost = 1.0 - center * 0.4;
            BAR_MIN + amp * wave * boost * (BAR_MAX - BAR_MIN)
        } else {
            BAR_MIN
        } * s;
        let x = x0 + (i as f32 * (BAR_W + BAR_GAP) + BAR_W / 2.0) * s;
        let mut pb = PathBuilder::new();
        pb.move_to(x, cy - h / 2.0 + BAR_W * s / 2.0);
        pb.line_to(x, cy + h / 2.0 - BAR_W * s / 2.0);
        if let Some(path) = pb.finish() {
            let mut paint = Paint::default();
            let a = if active { 0xE0 } else { 0x70 };
            paint.set_color_rgba8(th.accent[0], th.accent[1], th.accent[2], a);
            paint.anti_alias = true;
            let st = Stroke { width: BAR_W * s, line_cap: LineCap::Round, ..Stroke::default() };
            pm.stroke_path(&path, &paint, &st, Transform::identity(), None);
        }
    }
}

/// Scale factor relative to a 1920 px screen.
pub fn scale_for(screen_w: u32) -> f32 {
    (screen_w as f32 / 1920.0).clamp(0.5, 2.5)
}

/// Pixmap size of the pill: width and maximum height (3 lines of text).
pub fn pill_size(s: f32) -> (u32, u32) {
    let w = (PILL_W * s).round() as u32;
    let h = (MAIN_H + RULE_H + TEXT_PAD_TOP + TEXT_PAD_BOTTOM + LINE_H * MAX_LINES as f32) * s;
    (w, h.ceil() as u32)
}

fn pill_x(screen_w: u32, pill_w: u32) -> i32 {
    (screen_w as i32 - pill_w as i32) / 2
}

/// Wrapping dictated text that starts `offset` pixels from the left (after the text already
/// typed in the row). The first returned row lies in the same row as the typed text and may
/// be empty (nothing fit); the following ones wrap to the full width `max_w`.
pub fn wrap_after(offset: f32, text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> Vec<String> {
    let mut words = text.split_whitespace().peekable();
    let mut first = String::new();
    while let Some(word) = words.peek() {
        let candidate = if first.is_empty() { (*word).to_string() } else { format!("{first} {word}") };
        if offset + measure(&candidate) > max_w {
            break;
        }
        first = candidate;
        words.next();
    }
    let rest: Vec<&str> = words.collect();
    let mut lines = vec![first];
    lines.extend(wrap_lines(&rest.join(" "), max_w, &measure));
    lines
}

/// Word wrapping; a word longer than the line is broken by characters.
pub fn wrap_lines(text: &str, max_w: f32, measure: impl Fn(&str) -> f32) -> Vec<String> {
    let mut lines: Vec<String> = Vec::new();
    let mut cur = String::new();
    for word in text.split_whitespace() {
        let candidate = if cur.is_empty() {
            word.to_string()
        } else {
            format!("{cur} {word}")
        };
        if measure(&candidate) <= max_w {
            cur = candidate;
            continue;
        }
        if !cur.is_empty() {
            lines.push(std::mem::take(&mut cur));
        }
        if measure(word) <= max_w {
            cur = word.to_string();
        } else {
            for ch in word.chars() {
                let mut next = cur.clone();
                next.push(ch);
                if measure(&next) > max_w && !cur.is_empty() {
                    lines.push(std::mem::take(&mut cur));
                    cur.push(ch);
                } else {
                    cur = next;
                }
            }
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{Event, RecordingState};
    use std::time::Duration;
    use super::super::model::Note;

    fn rec_model(now: Instant) -> Model {
        let mut m = Model::new(now);
        m.apply(&Event::State { state: RecordingState::Recording }, now);
        m
    }

    #[test]
    fn wrap_splits_on_words_and_breaks_long_words() {
        let m = |s: &str| s.chars().count() as f32;
        assert_eq!(wrap_lines("ala ma kota", 7.0, m), vec!["ala ma", "kota"]);
        assert_eq!(wrap_lines("abcdefghij", 4.0, m), vec!["abcd", "efgh", "ij"]);
        assert!(wrap_lines("   ", 10.0, m).is_empty());
    }

    #[test]
    fn real_font_measures_polish_text_wider_than_empty() {
        let r = Renderer::new().expect("czcionka się ładuje");
        let w = r.text_width(30.0, "Zażółć gęślą jaźń");
        assert!(w > 100.0 && w < 600.0, "{w}");
        let lines = r.wrap(30.0, 300.0, "Herdr i KOReader działają na Steam Decku bez klawiatury");
        assert!(lines.len() >= 2);
        assert!(lines.iter().all(|l| r.text_width(30.0, l) <= 300.0 + 1.0));
    }

    #[test]
    fn frame_has_expected_geometry_and_visible_pixels() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.apply(&Event::Level { rms: 0.1 }, t0);
        let f = r.render(&m, t0 + Duration::from_secs(3), 1920).unwrap();
        assert_eq!(f.width as f32, PILL_W);
        assert_eq!(f.x, ((1920.0 - PILL_W) / 2.0) as i16);
        assert_eq!(f.height as f32, MAIN_H);
        assert_eq!(f.bgra.len(), f.width as usize * f.height as usize * 4);
        // the top left corner is the pill background (straight top edge), so opaque
        assert!(f.bgra[3] > 200);
        // the rounded bottom left corner stays transparent
        let corner = ((f.height as usize - 1) * f.width as usize) * 4;
        assert_eq!(f.bgra[corner + 3], 0);
    }

    #[test]
    fn note_panel_replaces_the_pill_and_caps_its_lines() {
        use super::super::model::Note;
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.apply(&Event::LiveText { text: "tekst dyktowania".into() }, t0);
        let pill = r.render(&m, t0, 1920).unwrap();
        m.apply_note(&Note::Show { kind: NoteKind::Waiting, text: "Wysłano — czekam na tiket".into(), ttl: None }, t0);
        let short = r.render(&m, t0, 1920).unwrap();
        assert_eq!(short.width as f32, NOTE_W, "panel ma własną szerokość, nie szerokość pigułki");
        assert_ne!(short.width, pill.width);
        let long = "bardzo długi komunikat o błędzie serwera ".repeat(30);
        m.apply_note(&Note::Show { kind: NoteKind::Error, text: long, ttl: None }, t0);
        let capped = r.render(&m, t0, 1920).unwrap();
        let max = (MAIN_H + RULE_H + TEXT_PAD_TOP + TEXT_PAD_BOTTOM + LINE_H * NOTE_MAX_LINES as f32).ceil();
        assert_eq!(capped.height as f32, max, "najwyżej {NOTE_MAX_LINES} linie");
        m.apply_note(&Note::Hide, t0);
        let back = r.render(&m, t0, 1920).unwrap();
        assert_eq!(back.width as f32, PILL_W.max(NOTE_W), "klatka obejmuje poprzedni prostokąt");
    }

    #[test]
    fn ticket_note_is_compact_without_text_and_shows_the_tail_of_a_long_one() {
        use super::super::model::Note;
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = Model::new(t0);
        let show = |text: String| Note::Show { kind: NoteKind::Ticket, text, ttl: None };
        m.apply_note(&show(String::new()), t0);
        let compact = r.render(&m, t0, 1920).unwrap();
        assert_eq!(compact.width as f32, NOTE_COMPACT_W, "bez tekstu wąska pigułka „Uwaga do tiketu”");
        assert_eq!(compact.height as f32, MAIN_H);
        m.apply_note(&show("dyktuję uwagę do tiketu o aplikacji".into()), t0);
        let with_text = r.render(&m, t0, 1920).unwrap();
        assert_eq!(with_text.width as f32, NOTE_W, "z tekstem na żywo szerszy panel");
        assert!(with_text.height as f32 > MAIN_H);
        // long text: at most NOTE_MAX_LINES lines, and drawing does not blow up
        m.apply_note(&show("bardzo długa uwaga dyktowana na żywo ".repeat(40)), t0);
        let capped = r.render(&m, t0, 1920).unwrap();
        let max = (MAIN_H + RULE_H + TEXT_PAD_TOP + TEXT_PAD_BOTTOM + LINE_H * NOTE_MAX_LINES as f32).ceil();
        assert_eq!(capped.height as f32, max);
    }

    #[test]
    fn live_text_grows_panel_up_to_three_lines() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.apply(&Event::LiveText { text: "krótki tekst".into() }, t0);
        let h1 = r.render(&m, t0, 1920).unwrap().height;
        assert!(h1 as f32 > MAIN_H);
        let long = "to jest bardzo długi fragment dyktowanego tekstu ".repeat(12);
        m.apply(&Event::LiveText { text: long }, t0);
        let h3 = r.render(&m, t0, 1920).unwrap().height;
        let (_, max_h) = pill_size(1.0);
        assert_eq!(h3 as u32, max_h, "maksymalnie {MAX_LINES} linie");
        assert!(h3 > h1);
    }

    #[test]
    fn shrinking_pill_still_clears_previous_rows_then_goes_transparent() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.apply(&Event::LiveText { text: "tekst ".repeat(40) }, t0);
        let tall = r.render(&m, t0, 1920).unwrap().height;
        m.apply(&Event::State { state: RecordingState::Recording }, t0); // clears the text
        let f = r.render(&m, t0, 1920).unwrap();
        assert_eq!(f.height, tall, "zmniejszona pigułka nadpisuje stary obszar");
        let f2 = r.render(&m, t0, 1920).unwrap();
        assert_eq!(f2.height as f32, MAIN_H);
        let clear = r.clear_frame(1920).unwrap();
        assert!(clear.bgra.iter().all(|b| *b == 0));
        assert!(r.clear_frame(1920).is_none());
    }

    #[test]
    fn pill_is_fully_opaque() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let m = rec_model(t0);
        let f = r.render(&m, t0, 1920).unwrap();
        // the middle of the pill and its top left corner: full alpha, not 0xEB
        let mid = ((f.height as usize / 2) * f.width as usize + f.width as usize / 2) * 4;
        assert_eq!(f.bgra[3], 0xFF);
        assert_eq!(f.bgra[mid + 3], 0xFF);
    }

    #[test]
    fn font_from_file_is_loaded_and_missing_one_falls_back() {
        let asset = concat!(env!("CARGO_MANIFEST_DIR"), "/assets/AlegreyaSans-Medium.otf");
        let mut r = Renderer::new().unwrap();
        let base = r.text_width(30.0, "Zażółć gęślą");
        r.use_font(Some(asset));
        assert!(matches!(r.loaded.get(asset), Some(Some(_))), "czcionka z pliku wczytana");
        assert!((r.text_width(30.0, "Zażółć gęślą") - base).abs() < 0.01, "ta sama czcionka = ta sama miara");
        r.use_font(Some("/nie/ma/takiej/czcionki.ttf"));
        assert!(matches!(r.loaded.get("/nie/ma/takiej/czcionki.ttf"), Some(None)));
        assert!((r.text_width(30.0, "Zażółć gęślą") - base).abs() < 0.01, "brak pliku = Alegreya");
        r.use_font(None);
        assert!(r.active.is_none());
    }

    #[test]
    fn pill_takes_its_colours_from_the_theme() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.apply(&Event::Level { rms: 0.2 }, t0);
        let at = t0 + Duration::from_millis(500);
        let warm = r.render(&m, at, 1920).unwrap();
        // theme with an explicit blue accent (the built-in Tokyo Night has orange), so that the test
        // checks only taking over the colours from the theme
        m.theme = Theme { accent: [0x7A, 0xA2, 0xF7], ..Theme::TOKYO_NIGHT };
        let blue = r.render(&m, at, 1920).unwrap();
        // top left corner = pill background (BGRA, premultiplied at alpha 0xEB)
        let bg = |f: &Frame| (f.bgra[2], f.bgra[0]);
        let (warm_r, warm_b) = bg(&warm);
        let (blue_r, blue_b) = bg(&blue);
        assert!(warm_r > warm_b, "domyślne tło jest ciepłe");
        assert!(blue_b > blue_r, "tło Tokyo Night jest granatowe");
        // the bars have the theme's accent colour (blue here), not the default amber
        // (amber has G ≈ 0xAE, the red recording dot only 0x48 — it does not count)
        let amber = |f: &Frame| f.bgra.chunks_exact(4).filter(|p| p[3] > 200 && p[2] > 0xC0 && p[1] > 0x80 && p[0] < 0x60).count();
        let bluish = |f: &Frame| f.bgra.chunks_exact(4).filter(|p| p[3] > 200 && p[0] > 0xA0 && p[2] < 0xA0 && p[0] > p[2]).count();
        assert!(amber(&warm) > 0 && amber(&blue) == 0);
        assert!(bluish(&blue) > bluish(&warm));
    }

    #[test]
    fn bars_move_only_while_recording_and_follow_level() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut quiet = rec_model(t0);
        let mut loud = rec_model(t0);
        loud.apply(&Event::Level { rms: 0.2 }, t0);
        quiet.tick(t0);
        let a = r.render(&quiet, t0 + Duration::from_millis(500), 1920).unwrap();
        let b = r.render(&loud, t0 + Duration::from_millis(500), 1920).unwrap();
        let lit = |f: &Frame| f.bgra.chunks_exact(4).filter(|p| p[3] > 200 && p[2] > 0xC0 && p[0] < 0x60).count();
        assert!(lit(&b) > lit(&a), "głośniej = więcej bursztynowych pikseli");
    }
    fn deck_field() -> Field {
        // field in rows 30–32 of the 77×34 pane in Konsole 114×35 (cell 11×22 px, grid from
        // (13; 15) — measured on a screenshot), chrome 37 cols × 1 row
        let (cw, ch) = (11.0, 22.0);
        Field { x: 13.0 + 37.0 * cw, y: 15.0 + 31.0 * ch, w: 77.0 * cw, h: 3.0 * ch, cell_w: cw, cell_h: ch, grow_rows: 30 }
    }

    #[test]
    fn field_frame_sits_exactly_on_the_field() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.field = Some(deck_field());
        let f = r.render(&m, t0 + Duration::from_secs(3), 1280).unwrap();
        let fld = deck_field();
        // the image covers the fractional field rectangle entirely (rounded outward) and does not
        // stick out beyond it by more than a pixel — otherwise the line ends from underneath stay
        let (l, r) = (f.x as f32, f.x as f32 + f.width as f32);
        let (t, b) = (f.y as f32, f.y as f32 + f.height as f32);
        assert!(l <= fld.x && fld.x - l < 1.0, "lewa krawędź {l} vs {}", fld.x);
        assert!(r >= fld.x + fld.w && r - (fld.x + fld.w) < 1.0, "prawa krawędź {r}");
        assert!(t <= fld.y && fld.y - t < 1.0, "góra {t}");
        assert!(b >= fld.y + fld.h && b - (fld.y + fld.h) < 1.0, "dół {b}");
        assert_eq!(f.bgra.len(), f.width as usize * f.height as usize * 4);
        assert!(f.bgra.chunks_exact(4).all(|p| p[3] > 0), "pole zakrywa tekst pod spodem w całości");
    }

    #[test]
    fn field_grows_upwards_keeping_its_bottom_edge() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.field = Some(deck_field());
        let one = r.render(&m, t0, 1280).unwrap();
        let bottom = one.y as i32 + one.height as i32;
        m.apply(&Event::LiveText { text: "to jest długi dyktowany tekst ".repeat(12) }, t0);
        let tall = r.render(&m, t0, 1280).unwrap();
        assert!(tall.y < one.y, "rośnie w górę");
        assert_eq!(tall.y as i32 + tall.height as i32, bottom, "dół zostaje na linii pola");
        let lines = ((tall.height as f32 / deck_field().cell_h).round() as usize).saturating_sub(2);
        assert!(lines <= MAX_FIELD_LINES);
    }

    #[test]
    fn leaving_the_field_for_the_pill_clears_the_old_place() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = rec_model(t0);
        m.field = Some(deck_field());
        let on_field = r.render(&m, t0, 1280).unwrap();
        m.field = None;
        let pill = r.render(&m, t0, 1280).unwrap();
        assert!(pill.y <= 0 && pill.y as i32 + pill.height as i32 >= on_field.y as i32 + on_field.height as i32,
            "klatka przejścia obejmuje i pigułkę, i stare pole");
        let off = ((on_field.y - pill.y) as usize * pill.width as usize + (on_field.x - pill.x) as usize) * 4;
        // the centre of the old field in the transition frame is transparent (the pill is elsewhere)
        let mid = off + (on_field.height as usize / 2 * pill.width as usize + 10) * 4;
        assert_eq!(pill.bgra[mid + 3], 0);
    }

    fn px(f: &Frame, x: usize, y: usize) -> [u8; 4] {
        let i = (y * f.width as usize + x) * 4;
        [f.bgra[i + 2], f.bgra[i + 1], f.bgra[i], f.bgra[i + 3]]
    }

    fn tokyo_field(t0: Instant) -> Model {
        let mut m = rec_model(t0);
        m.theme = Theme::TOKYO_NIGHT;
        m.field = Some(deck_field());
        m
    }

    #[test]
    fn field_has_no_wave_and_keeps_the_terminal_background() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = tokyo_field(t0);
        m.apply(&Event::Level { rms: 0.2 }, t0);
        let f = r.render(&m, t0 + Duration::from_secs(5), 1280).unwrap();
        let cw = deck_field().cell_w;
        let row1 = (deck_field().cell_h * 1.5) as usize;
        let th = Theme::TOKYO_NIGHT;
        let bg = th.background;
        // the empty centre of the field has exactly the terminal background colour (no accent tint)
        assert_eq!(px(&f, f.width as usize / 2, row1)[..3], bg);
        // on the right, past the counter, there are no wave strokes: just the field colour
        for x in (f.width as usize - cw as usize)..f.width as usize {
            assert_eq!(px(&f, x, row1)[..3], bg, "x={x}");
        }
    }

    #[test]
    fn field_rules_use_the_dimmed_accent_colour() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let f = r.render(&tokyo_field(t0), t0, 1280).unwrap();
        let ry = (deck_field().cell_h / 2.0) as usize;
        let acc = Theme::TOKYO_NIGHT.dimmed();
        // the line has a fractional thickness and centre (from the `─` glyph), so a pixel is sometimes only partly
        // covered: we look for the one closest to the accent and require it to be closer to it than to the background
        let dist = |p: [u8; 4], c: [u8; 3]| (0..3).map(|i| (p[i] as i32 - c[i] as i32).abs()).sum::<i32>();
        let best = (ry - 3..=ry + 3).map(|y| dist(px(&f, 40, y), acc)).min().unwrap();
        let bg = Theme::TOKYO_NIGHT.background;
        let bg_to_acc = dist([bg[0], bg[1], bg[2], 255], acc);
        assert!(best < bg_to_acc / 2, "linia w przygaszonym akcencie przy rzędzie {ry}, odległość {best} z {bg_to_acc}");
    }

    #[test]
    fn recording_dot_sits_in_the_arrow_column_in_the_theme_red() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let f = r.render(&tokyo_field(t0), t0, 1280).unwrap();
        let (cw, ch) = (deck_field().cell_w, deck_field().cell_h);
        // centre of the `❯` column (column 0) in the first row of the field: the theme's red, not amber
        let dot = px(&f, (cw / 2.0) as usize, (ch * 1.5) as usize);
        let bg = Theme::TOKYO_NIGHT.background;
        assert!(dot[0] > bg[0] + 60 && dot[0] > dot[1] + 40 && dot[0] > dot[2] + 20, "kropka {dot:?}");
        // column 1 (the gap before the text) lies outside the dot and stays background
        assert_eq!(px(&f, (1.5 * cw) as usize, (ch * 1.5) as usize)[..3], bg);
    }

    #[test]
    fn recording_dot_breathes_with_the_voice() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let quiet = tokyo_field(t0);
        let mut loud = tokyo_field(t0);
        loud.apply(&Event::Level { rms: 0.2 }, t0);
        let (cw, ch) = (deck_field().cell_w, deck_field().cell_h);
        let centre = |f: &Frame| px(f, (cw / 2.0) as usize, (ch * 1.5) as usize)[0];
        let (a, b) = (r.render(&quiet, t0, 1280).unwrap(), r.render(&loud, t0, 1280).unwrap());
        assert!(centre(&b) > centre(&a), "przy głosie kropka jest jaśniejsza niż w ciszy");
    }

    // accent orange: R clearly above B; terminal text: light and not orange
    fn orange(p: [u8; 4]) -> bool {
        p[0] as i32 - p[2] as i32 > 40
    }
    fn whitish_or_blue(p: [u8; 4]) -> bool {
        p[0] as i32 + p[1] as i32 + p[2] as i32 > 330 && p[0] as i32 <= p[2] as i32
    }
    /// Pixels x of the first text row of the field in columns `c0..c1` that satisfy `pred`.
    fn xs(f: &Frame, c0: f32, c1: f32, pred: fn([u8; 4]) -> bool) -> Vec<usize> {
        let (cw, ch) = (deck_field().cell_w, deck_field().cell_h);
        ((c0 * cw) as usize..(c1 * cw) as usize)
            .filter(|&x| (ch as usize..2 * ch as usize).any(|y| pred(px(f, x, y))))
            .collect()
    }

    /// Full accent (dictated text, counter): Tokyo Night `FF9E64`.
    fn strong(p: [u8; 4]) -> bool {
        p[0] >= 225 && p[0] as i32 - p[2] as i32 > 40
    }
    /// Dimmed accent (text that was in the field): the same hue, clearly darker.
    fn muted(p: [u8; 4]) -> bool {
        (140..=200).contains(&p[0]) && p[0] as i32 - p[2] as i32 > 40
    }

    #[test]
    fn typed_text_is_the_dimmed_accent_and_dictation_follows_in_the_full_accent() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = tokyo_field(t0);
        m.typed = vec!["Ala ma kota".into()];
        m.apply(&Event::LiveText { text: "i psa".into() }, t0);
        let f = r.render(&m, t0, 1280).unwrap();
        // (column 0 is the state dot, so we look from column 2; the test does not assume a typeface:
        // the tests have proportional Alegreya, on the Deck the terminal font)
        let cw = deck_field().cell_w as usize;
        let (old, new) = (xs(&f, 2.0, 77.0, muted), xs(&f, 2.0, 77.0, strong));
        assert!(!old.is_empty() && !new.is_empty(), "jest i tekst wpisany, i dyktowany");
        assert!(*old.first().unwrap() >= 2 * cw, "wpisany tekst od kolumny 2");
        assert!(old.first().unwrap() < new.first().unwrap(), "dyktowany tekst jest po wpisanym");
        // between them a space: two adjacent columns without any orange dot
        let orange_cols = xs(&f, 2.0, 77.0, orange);
        let (lo, hi) = (*old.first().unwrap(), *new.first().unwrap());
        assert!(
            (hi.saturating_sub(8).max(lo)..hi).any(|x| !orange_cols.contains(&x) && !orange_cols.contains(&(x + 1))),
            "między nimi spacja"
        );
        assert!(xs(&f, 2.0, 77.0, whitish_or_blue).is_empty(), "nic nie jest barwą tekstu terminala");
    }

    #[test]
    fn typed_text_has_the_dimmed_accent_colour() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = tokyo_field(t0);
        m.typed = vec!["Ala ma kota MMMM".into()];
        let f = r.render(&m, t0, 1280).unwrap();
        let (cw, ch) = (deck_field().cell_w, deck_field().cell_h);
        // the brightest text pixel in the field row (full glyph coverage = the text colour)
        let brightest = ((2.0 * cw) as usize..(40.0 * cw) as usize)
            .flat_map(|x| (ch as usize..2 * ch as usize).map(move |y| (x, y)))
            .map(|(x, y)| px(&f, x, y))
            .max_by_key(|p| p[0])
            .unwrap();
        let (dim, full) = (m.theme.dimmed(), m.theme.accent);
        assert!(brightest[0] <= dim[0].saturating_add(2), "stary tekst nie jaśniejszy niż przygaszony akcent");
        assert!(brightest[0] >= dim[0].saturating_sub(30), "ale to ten przygaszony akcent, nie szarość");
        assert!(dim[0] + 40 < full[0], "i wyraźnie ciemniejszy od pełnego akcentu na ciemnym tle");
    }

    #[test]
    fn typed_text_without_dictation_gets_no_state_label() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = tokyo_field(t0);
        m.typed = vec!["Ala ma kota".into()];
        let f = r.render(&m, t0, 1280).unwrap();
        assert!(!xs(&f, 2.0, 60.0, muted).is_empty());
        assert!(xs(&f, 2.0, 60.0, strong).is_empty(), "„Słucham…” nie dopisuje się do cudzego tekstu");
    }

    #[test]
    fn counter_steps_aside_when_the_typed_text_reaches_it() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut short = tokyo_field(t0);
        short.typed = vec!["krótko".into()];
        assert!(!xs(&r.render(&short, t0, 1280).unwrap(), 70.0, 77.0, strong).is_empty(), "licznik jest");
        // "M" in the test font has the width of a cell, so 72 characters reach column 74
        let mut long = tokyo_field(t0);
        long.typed = vec!["M".repeat(72)];
        let f = r.render(&long, t0, 1280).unwrap();
        assert!(!xs(&f, 2.0, 70.0, muted).is_empty());
        assert!(xs(&f, 70.0, 77.0, strong).is_empty(), "licznik nie nachodzi na tekst");
    }

    #[test]
    fn wrap_after_continues_the_last_typed_line() {
        let m = |s: &str| s.chars().count() as f32;
        assert_eq!(wrap_after(5.0, "aaa bbb ccc ddd", 12.0, m), ["aaa bbb", "ccc ddd"]);
        assert_eq!(wrap_after(10.0, "bbbb", 12.0, m), ["", "bbbb"], "nic się nie mieści: nowy wiersz");
        assert_eq!(wrap_after(0.0, "", 12.0, m), [""]);
    }

    #[test]
    fn empty_field_shows_a_state_label_in_the_text_column() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = tokyo_field(t0);
        let f = r.render(&m, t0, 1280).unwrap();
        let (cw, ch) = (deck_field().cell_w, deck_field().cell_h);
        let th = Theme::TOKYO_NIGHT;
        let bg: Vec<i32> = th.background.iter().map(|&c| c as i32).collect();
        // text = a pixel clearly lighter than the field background
        let has_text = |f: &Frame, col0: f32, col1: f32| {
            (ch as usize..2 * ch as usize).any(|y| {
                ((col0 * cw) as usize..(col1 * cw) as usize)
                    .any(|x| (0..3).map(|c| (px(f, x, y)[c] as i32 - bg[c]).abs()).sum::<i32>() > 120)
            })
        };
        assert!(has_text(&f, 2.0, 12.0), "etykieta zaczyna się w kolumnie 2, jak tekst Claude Code");
        assert!(!has_text(&f, 14.0, 60.0), "reszta wiersza pusta");
        // when there is live text, the label disappears and the text stands in the same columns
        m.apply(&Event::LiveText { text: "Tekst".into() }, t0);
        let f2 = r.render(&m, t0, 1280).unwrap();
        assert!(has_text(&f2, 2.0, 8.0));
    }

    fn review_view(n: usize, cursor: usize) -> ReviewView {
        use super::super::model::ReviewItem;
        ReviewView {
            items: (0..n)
                .map(|i| ReviewItem {
                    title: format!("Propozycja numer {} z dość długim tytułem, który nie mieści się w jednym wierszu panelu przeglądu", i + 1),
                    description: "Opis zaznaczonej propozycji: kilka zdań, które muszą się zawinąć do trzech linii i nie wyjść poza panel.".into(),
                    kind: ["blad", "pomysl", "uwaga"][i % 3].into(),
                    selected: i % 2 == 0,
                })
                .collect(),
            cursor,
            status: String::new(),
        }
    }

    #[test]
    fn review_panel_is_centered_taller_than_pill_and_grows_with_items() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = Model::new(t0);
        m.apply_note(&Note::Review(review_view(2, 0)), t0);
        assert!(m.visible(), "sam panel przeglądu wystarcza, żeby nakładka była widoczna");
        let f2 = r.render(&m, t0, 1920).unwrap();
        assert_eq!(f2.width as f32, REVIEW_W);
        assert_eq!(f2.x, ((1920.0 - REVIEW_W) / 2.0) as i16);
        assert!(f2.height as f32 > MAIN_H * 2.0);
        assert!(f2.bgra.chunks_exact(4).any(|p| p[3] == 0xFF && p[..3] != [0, 0, 0]), "panel ma widoczne piksele");
        m.apply_note(&Note::Review(review_view(5, 3)), t0);
        let f5 = r.render(&m, t0, 1920).unwrap();
        assert!(f5.height > f2.height, "więcej propozycji = wyższy panel ({} vs {})", f5.height, f2.height);
        // after Hide the panel disappears
        m.apply_note(&Note::Hide, t0);
        assert!(!m.visible());
    }

    #[test]
    fn review_panel_before_proposals_shows_waiting_state() {
        let t0 = Instant::now();
        let mut r = Renderer::new().unwrap();
        let mut m = Model::new(t0);
        m.apply_note(
            &Note::Review(ReviewView { items: Vec::new(), cursor: 0, status: "Czekam na propozycje…".into() }),
            t0,
        );
        let f = r.render(&m, t0, 1920).expect("rysuje się także bez propozycji");
        assert!(f.height as f32 > MAIN_H);
    }
}
