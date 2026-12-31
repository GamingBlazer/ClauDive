//! The AI pointer (a diamond of its own, never the Windows cursor), the outline of its target and
//! the click ripple: three small click-through windows, hidden whenever they have nothing to show.
//! All coordinates are physical screen pixels.

use std::time::{Duration, Instant};

use crate::overlay::{color, passive_class, scale_at, Font, Gfx, Painter, Surface, DONE_COLOR, STOP_COLOR};
use crate::win::Rect;

/// Where the pointer is in an action.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PointerState {
    /// the intended target (corners only, hollow centre)
    Preview,
    /// the action was sent (closed outline, filled centre)
    Dispatched,
    /// verified (check mark)
    Done,
    /// failed (cross)
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PointerStyle {
    /// "animated" (ease of at most 180 ms), "instant" or "hidden"
    pub mode: String,
    /// "#rrggbb"; anything else follows the client's accent colour
    pub color: String,
    /// diameter in pixels at 96 DPI (12 to 96)
    pub size: f32,
    /// 0 to 1
    pub opacity: f32,
    /// a small "Claude" tag next to the pointer
    pub label: bool,
    /// outline the target given to pointer_target
    pub highlight: bool,
}

impl Default for PointerStyle {
    fn default() -> Self {
        PointerStyle { mode: "animated".into(), color: String::new(), size: 28.0, opacity: 0.95, label: false, highlight: true }
    }
}

const LINGER: Duration = Duration::from_secs(4);
const MOVE_MS: f32 = 160.0;
const RIPPLE_MS: f32 = 450.0;
const RIPPLE_BOX: f32 = 72.0;
const MARGIN: f32 = 8.0;
const LABEL: Font = Font(11.0, true);
const LABEL_W: f32 = 48.0;
const LABEL_H: f32 = 18.0;
const HIGHLIGHT_PAD: f32 = 4.0;

fn valid_color<'a>(configured: &'a str, accent: &'a str) -> &'a str {
    let ok = configured.len() == 7 && configured.starts_with('#') && configured[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if ok { configured } else { accent }
}

/// Ease-out cubic of progress 0..1.
fn ease(t: f32) -> f32 {
    let u = 1.0 - t.clamp(0.0, 1.0);
    1.0 - u * u * u
}

fn lerp(a: (i32, i32), b: (i32, i32), t: f32) -> (i32, i32) {
    let f = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
    (f(a.0, b.0), f(a.1, b.1))
}

/// The pointer window in DIPs: its size and where the hotspot (the target point) sits in it.
fn pointer_box(size: f32, label: bool) -> ((f32, f32), (f32, f32)) {
    let d = size.clamp(12.0, 96.0);
    let hot = d / 2.0 + MARGIN;
    let (mut w, mut h) = (d + 2.0 * MARGIN, d + 2.0 * MARGIN);
    if label {
        w += LABEL_W - MARGIN;
        h += LABEL_H - MARGIN;
    }
    ((w, h), (hot, hot))
}

/// The window's top left (physical) that puts its hotspot on the target.
fn origin_for(target: (i32, i32), hot: (f32, f32), scale: f32) -> (i32, i32) {
    (target.0 - (hot.0 * scale).round() as i32, target.1 - (hot.1 * scale).round() as i32)
}

/// The outline window for a target rectangle: padded, never empty.
fn highlight_box(r: Rect, scale: f32) -> Rect {
    let pad = (HIGHLIGHT_PAD * scale).round() as i32;
    Rect { left: r.left - pad, top: r.top - pad, width: r.width.clamp(1, 16384) + 2 * pad, height: r.height.clamp(1, 16384) + 2 * pad }
}

struct Shown {
    at: (i32, i32),
    from: (i32, i32),
    started: Option<Instant>,
    state: PointerState,
}

pub(crate) struct Pointers {
    pointer: Surface,
    highlight: Surface,
    ripple: Surface,
    style: PointerStyle,
    accent: String,
    shown: Option<Shown>,
    target: Option<Rect>,
    last_update: Instant,
    rippling: Option<((i32, i32), f32, Instant)>,
}

impl Pointers {
    pub(crate) fn new(accent: &str) -> windows::core::Result<Pointers> {
        Ok(Pointers {
            highlight: Surface::new(passive_class(), true)?,
            ripple: Surface::new(passive_class(), true)?,
            pointer: Surface::new(passive_class(), true)?,
            style: PointerStyle::default(),
            accent: accent.to_string(),
            shown: None,
            target: None,
            last_update: Instant::now(),
            rippling: None,
        })
    }

    pub(crate) fn carry_over(&mut self, old: &Pointers) {
        self.style = old.style.clone();
    }

    pub(crate) fn set_accent(&mut self, accent: &str) {
        self.accent = accent.to_string();
    }

    pub(crate) fn set_style(&mut self, gfx: &Gfx, style: PointerStyle) {
        self.style = style;
        if self.style.mode == "hidden" {
            self.hide();
            return;
        }
        self.draw_pointer(gfx);
        self.draw_highlight(gfx);
    }

    pub(crate) fn point(&mut self, gfx: &Gfx, x: i32, y: i32, state: PointerState) {
        if self.style.mode == "hidden" {
            return;
        }
        self.last_update = Instant::now();
        // glide from where it is now, when it is on screen; otherwise appear at the target
        let from = match &self.shown {
            Some(s) if self.pointer.visible() && self.style.mode == "animated" => position(s),
            _ => (x, y),
        };
        let started = (from != (x, y)).then(Instant::now);
        self.shown = Some(Shown { at: (x, y), from, started, state });
        self.draw_pointer(gfx);
        self.pointer.raise();
    }

    pub(crate) fn target(&mut self, gfx: &Gfx, r: Option<Rect>) {
        self.last_update = Instant::now();
        self.target = r;
        self.draw_highlight(gfx);
    }

    pub(crate) fn hide(&mut self) {
        self.shown = None;
        self.target = None;
        self.rippling = None;
        self.pointer.hide();
        self.highlight.hide();
        self.ripple.hide();
    }

    pub(crate) fn ripple(&mut self, x: i32, y: i32) {
        if self.style.mode != "hidden" {
            self.rippling = Some(((x, y), scale_at(x, y), Instant::now()));
        }
    }

    pub(crate) fn animating(&self) -> bool {
        self.rippling.is_some() || self.shown.as_ref().is_some_and(|s| s.started.is_some())
    }

    pub(crate) fn tick(&mut self, gfx: &Gfx) {
        if let Some(s) = &mut self.shown {
            if let Some(start) = s.started {
                let ((_, hot), at) = (pointer_box(self.style.size, self.style.label), position(s));
                let o = origin_for(at, hot, scale_at(s.at.0, s.at.1));
                self.pointer.move_to(o.0, o.1);
                if start.elapsed().as_secs_f32() * 1000.0 >= MOVE_MS {
                    s.started = None;
                }
            }
        }
        if let Some((at, scale, start)) = self.rippling {
            let t = start.elapsed().as_secs_f32() * 1000.0 / RIPPLE_MS;
            if t >= 1.0 {
                self.rippling = None;
                self.ripple.hide();
            } else {
                let c = valid_color(&self.style.color, &self.accent).to_string();
                let mid = RIPPLE_BOX / 2.0;
                let origin = origin_for(at, (mid, mid), scale);
                let _ = self.ripple.draw(gfx, origin, RIPPLE_BOX, RIPPLE_BOX, scale, self.style.opacity, |p| {
                    let r = 5.0 + 26.0 * ease(t);
                    p.ring(mid, mid, r, 5.0, color("#000000", 0.25 * (1.0 - t)));
                    p.ring(mid, mid, r, 3.0, color(&c, 0.95 * (1.0 - t)));
                });
            }
        }
        if (self.shown.is_some() || self.target.is_some()) && self.last_update.elapsed() >= LINGER {
            self.shown = None;
            self.target = None;
            self.pointer.hide();
            self.highlight.hide();
        }
    }

    fn draw_pointer(&mut self, gfx: &Gfx) {
        let Some(s) = &self.shown else { return };
        let scale = scale_at(s.at.0, s.at.1);
        let ((w, h), hot) = pointer_box(self.style.size, self.style.label);
        let origin = origin_for(position(s), hot, scale);
        let (state, label, d) = (s.state, self.style.label, self.style.size.clamp(12.0, 96.0));
        let base = valid_color(&self.style.color, &self.accent).to_string();
        let drawn = self.pointer.draw(gfx, origin, w, h, scale, self.style.opacity, |p| {
            reticle(p, hot, d, state, &base);
            if label {
                let (lx, ly) = (hot.0 + d * 0.38, hot.1 + d * 0.38);
                p.fill_round(lx, ly, LABEL_W - 2.0, LABEL_H - 1.0, 8.5, color("#18191c", 0.95));
                p.stroke_round(lx, ly, LABEL_W - 2.0, LABEL_H - 1.0, 8.5, 1.0, color(&base, 0.9));
                p.text("Claude", LABEL, lx, ly, LABEL_W - 2.0, LABEL_H - 2.0, color("#ffffff", 0.95), true);
            }
        });
        if let Err(e) = drawn {
            eprintln!("overlay: pointer: {e}");
        }
    }

    fn draw_highlight(&mut self, gfx: &Gfx) {
        let Some(r) = self.target.filter(|_| self.style.highlight && self.style.mode != "hidden") else {
            self.highlight.hide();
            return;
        };
        let scale = scale_at(r.left + r.width / 2, r.top + r.height / 2);
        let b = highlight_box(r, scale);
        let (w, h) = (b.width as f32 / scale, b.height as f32 / scale);
        let c = valid_color(&self.style.color, &self.accent).to_string();
        let drawn = self.highlight.draw(gfx, (b.left, b.top), w, h, scale, self.style.opacity, |p| {
            p.stroke_round(1.5, 1.5, w - 3.0, h - 3.0, 5.0, 3.0, color("#000000", 0.35));
            p.stroke_round(1.5, 1.5, w - 3.0, h - 3.0, 5.0, 1.75, color(&c, 0.95));
        });
        if let Err(e) = drawn {
            eprintln!("overlay: highlight: {e}");
        }
    }

    pub(crate) fn report(&self, phase: &str) {
        for (name, s) in [("highlight", &self.highlight), ("ripple", &self.ripple), ("pointer", &self.pointer)] {
            s.report(name, phase);
        }
    }
}

fn position(s: &Shown) -> (i32, i32) {
    match s.started {
        Some(start) => lerp(s.from, s.at, ease(start.elapsed().as_secs_f32() * 1000.0 / MOVE_MS)),
        None => s.at,
    }
}

/// The pointer: a small diamond around the exact target. Its outline and centre mark differ per
/// state, so the states read without colour too.
fn reticle(p: &Painter, (cx, cy): (f32, f32), d: f32, state: PointerState, base: &str) {
    let hex = match state {
        PointerState::Done => DONE_COLOR,
        PointerState::Failed => STOP_COLOR,
        _ => base,
    };
    let (c, halo, white) = (color(hex, 1.0), color("#000000", 0.4), color("#ffffff", 0.95));
    let r = d * 0.48;
    let w = (d * 0.09).max(2.0);
    let at = |x: f32, y: f32| (cx + r * x, cy + r * y);
    // Preview: only the four corners; otherwise closed (the seam sits mid-edge, so it does not show)
    let strokes: Vec<Vec<(f32, f32)>> = if state == PointerState::Preview {
        [(0.0f32, -1.0f32), (1.0, 0.0), (0.0, 1.0), (-1.0, 0.0)]
            .iter()
            .map(|&(x, y)| {
                let (sx, sy) = (y.abs(), x.abs()); // across the corner
                let k = 0.34;
                vec![at(x * (1.0 - k) - sx * k, y * (1.0 - k) - sy * k), at(x, y), at(x * (1.0 - k) + sx * k, y * (1.0 - k) + sy * k)]
            })
            .collect()
    } else {
        vec![vec![at(0.5, -0.5), at(1.0, 0.0), at(0.0, 1.0), at(-1.0, 0.0), at(0.0, -1.0), at(0.5, -0.5)]]
    };
    for (width, ink) in [(w + 3.0, halo), (w + 1.5, white), (w, c)] {
        for s in &strokes {
            p.path(s, false, width, ink);
        }
    }
    let m = d * 0.16;
    match state {
        PointerState::Preview => {
            p.ring(cx, cy, d * 0.09, 3.5, white);
            p.ring(cx, cy, d * 0.09, 1.75, c);
        }
        PointerState::Dispatched => {
            p.dot(cx, cy, d * 0.15, color("#ffffff", 0.95));
            p.dot(cx, cy, d * 0.11, c);
        }
        PointerState::Done => {
            let tick = [(cx - m, cy), (cx - m * 0.3, cy + m * 0.7), (cx + m, cy - m * 0.7)];
            p.path(&tick, false, w + 2.5, color("#ffffff", 0.95));
            p.path(&tick, false, w, c);
        }
        PointerState::Failed => {
            for (from, to) in [((-m, -m), (m, m)), ((m, -m), (-m, m))] {
                let (from, to) = ((cx + from.0 * 0.8, cy + from.1 * 0.8), (cx + to.0 * 0.8, cy + to.1 * 0.8));
                p.line(from, to, w + 2.5, color("#ffffff", 0.95));
                p.line(from, to, w, c);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colour_falls_back_to_the_accent() {
        assert_eq!(valid_color("#102030", "#aabbcc"), "#102030");
        for bad in ["", "red", "#12345", "#12345g", "#é2345"] {
            assert_eq!(valid_color(bad, "#aabbcc"), "#aabbcc");
        }
    }

    #[test]
    fn easing_ends_exactly_and_stays_short() {
        assert_eq!(ease(0.0), 0.0);
        assert_eq!(ease(1.0), 1.0);
        assert_eq!(ease(7.0), 1.0);
        assert!(ease(0.5) > 0.5);
        assert!(MOVE_MS <= 180.0);
        assert_eq!(lerp((-1920, 10), (100, -500), 1.0), (100, -500));
        assert_eq!(lerp((-100, 0), (100, 0), 0.5), (0, 0));
    }

    #[test]
    fn hotspot_lands_on_the_target_at_any_dpi_and_on_negative_coordinates() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let (_, hot) = pointer_box(28.0, false);
            let o = origin_for((-1500, -20), hot, scale);
            assert_eq!(o.0 + (hot.0 * scale).round() as i32, -1500);
            assert_eq!(o.1 + (hot.1 * scale).round() as i32, -20);
        }
    }

    #[test]
    fn label_widens_the_window_and_keeps_the_hotspot() {
        let (plain, hot) = pointer_box(28.0, false);
        let (tagged, hot2) = pointer_box(28.0, true);
        assert!(tagged.0 > plain.0 && tagged.1 > plain.1);
        assert_eq!(hot, hot2);
        assert_eq!(pointer_box(1000.0, false), pointer_box(96.0, false));
    }

    #[test]
    fn highlight_is_padded_by_dpi() {
        let r = highlight_box(Rect { left: -200, top: 50, width: 100, height: 0 }, 1.5);
        assert_eq!(r, Rect { left: -206, top: 44, width: 112, height: 13 });
    }
}
