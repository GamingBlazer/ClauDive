//! The AI pointer (a swept arrowhead of its own, never the Windows cursor), the outline of its target
//! and the click ripple: three small click-through windows, hidden whenever they have nothing to show.
//! The arrowhead keeps its shape; a badge at its heel says what it is about to use (a button, a text
//! field, a list ...) and in the end what became of it. All coordinates are physical screen pixels.
//! It never holds the work up: actions run on their own thread and the pointer catches up.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorInfo, LoadCursorW, CURSORINFO, IDC_HAND, IDC_IBEAM, IDC_SIZENESW, IDC_SIZENS, IDC_SIZENWSE, IDC_SIZEWE,
};

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;

use crate::overlay::{color, millis, passive_class, scale_at, slow, smooth, travel, Font, Gfx, Painter, Surface, DONE_COLOR, STOP_COLOR};
use crate::win::Rect;

/// Where the pointer is in an action.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PointerState {
    /// on its way, or at work there
    Preview,
    /// the action was sent; its result is not known (paler)
    Dispatched,
    /// verified (green, check mark)
    Done,
    /// failed (red, cross)
    Failed,
}

/// What the pointer is used on or for: the badge at its heel.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PointerKind {
    /// nothing in particular: no badge
    Plain,
    /// not known: taken from the shape Windows gives the real cursor there
    Auto,
    Button,
    Link,
    Text,
    Check,
    Item,
    Dropdown,
    Slider,
    /// quarter turns clockwise from up
    Scroll(u8),
    Drag,
    /// degrees clockwise from horizontal: 0, 45, 90, 135
    Resize(u8),
    Keys,
    Look,
}

impl PointerKind {
    /// From a UI Automation control type name.
    pub fn of_control(ctype: &str) -> PointerKind {
        match ctype {
            "Button" => PointerKind::Button,
            "Hyperlink" => PointerKind::Link,
            "Edit" | "Document" | "Spinner" => PointerKind::Text,
            "CheckBox" | "RadioButton" => PointerKind::Check,
            "MenuItem" | "TabItem" | "ListItem" | "TreeItem" | "DataItem" | "HeaderItem" => PointerKind::Item,
            "ComboBox" | "SplitButton" => PointerKind::Dropdown,
            "Slider" | "ScrollBar" => PointerKind::Slider,
            "Thumb" => PointerKind::Drag,
            _ => PointerKind::Auto,
        }
    }

    /// The names overlay-demo takes.
    pub(crate) fn parse(name: &str) -> Option<PointerKind> {
        Some(match name {
            "plain" => PointerKind::Plain,
            "button" => PointerKind::Button,
            "link" => PointerKind::Link,
            "text" => PointerKind::Text,
            "check" => PointerKind::Check,
            "item" => PointerKind::Item,
            "dropdown" => PointerKind::Dropdown,
            "slider" => PointerKind::Slider,
            "scroll-up" => PointerKind::Scroll(0),
            "scroll-right" => PointerKind::Scroll(1),
            "scroll-down" => PointerKind::Scroll(2),
            "scroll-left" => PointerKind::Scroll(3),
            "drag" => PointerKind::Drag,
            "resize" => PointerKind::Resize(0),
            "keys" => PointerKind::Keys,
            "look" => PointerKind::Look,
            _ => return None,
        })
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PointerStyle {
    /// "animated" (flies, at most half a second), "instant" or "hidden"
    pub mode: String,
    /// "#rrggbb"; anything else follows the client's accent colour
    pub color: String,
    /// length in pixels at 96 DPI (12 to 96)
    pub size: f32,
    /// 0 to 1
    pub opacity: f32,
    /// a small "Claude" tag next to the pointer
    pub label: bool,
    /// outline the target given to pointer_target
    pub highlight: bool,
}

pub(crate) const DEFAULT_SIZE: f32 = 44.0;

impl Default for PointerStyle {
    fn default() -> Self {
        PointerStyle { mode: "animated".into(), color: String::new(), size: DEFAULT_SIZE, opacity: 1.0, label: false, highlight: true }
    }
}

const LINGER: Duration = Duration::from_secs(4);
/// How long a stop stays before the next one when several are waiting.
const DWELL_MS: f32 = 150.0;
/// Stops waiting to be shown; older ones are skipped.
const MAX_WAITING: usize = 5;
const PRESS_MS: f32 = 320.0;
/// The part of a press that goes in; the rest comes back out.
const PRESS_IN: f32 = 0.32;
const BADGE_MS: f32 = 280.0;
const TINT_MS: f32 = 240.0;
const APPEAR_MS: f32 = 240.0;
const LEAVE_MS: f32 = 260.0;
const OUTLINE_MS: f32 = 240.0;
const CATCH_UP_MS: f32 = 280.0;
/// Following the real mouse ends by itself after this, whatever happens to the action.
const RIDE_MAX: Duration = Duration::from_secs(3);
const AUTO_WATCH: Duration = Duration::from_millis(400);
const RIPPLE_MS: f32 = 560.0;
const RIPPLE_BOX: f32 = 64.0;
const TRAIL_MS: f32 = 85.0;
const TRAIL_MAX: f32 = 80.0;
const LABEL: Font = Font(11.0, true);
const LABEL_W: f32 = 46.0;
const LABEL_H: f32 = 17.0;
const HIGHLIGHT_PAD: f32 = 5.0;
const INK: &str = "#171923";

/// The drawing is laid out in a 32 x 32 box; this point of it is the exact target.
const HOT: (f32, f32) = (4.0, 4.0);
/// The badge: its centre and radius in the same box.
const BADGE: (f32, f32) = (26.5, 26.5);
const BADGE_R: f32 = 8.6;

fn valid_color<'a>(configured: &'a str, accent: &'a str) -> &'a str {
    let ok = configured.len() == 7 && configured.starts_with('#') && configured[1..].bytes().all(|b| b.is_ascii_hexdigit());
    if ok { configured } else { accent }
}

/// The size of the arrowhead during a press: softly in, softly out and a touch beyond before it rests.
fn press_size(t: f32) -> f32 {
    if t < PRESS_IN {
        return 1.0 - 0.16 * smooth(t / PRESS_IN);
    }
    let u = ((t - PRESS_IN) / (1.0 - PRESS_IN)).min(1.0);
    0.84 + 0.16 * smooth(u * 1.25) + 0.035 * swell((u - 0.35) / 0.65)
}

/// The size of a sign growing in: a little beyond full size, then back.
fn pop(t: f32) -> f32 {
    smooth(t * 1.3) + 0.08 * swell((t - 0.4) / 0.6)
}

/// 0 to 1 and back to 0 with soft ends, for t from 0 to 1.
fn swell(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    16.0 * t * t * (1.0 - t) * (1.0 - t)
}

fn mix(a: D2D1_COLOR_F, b: D2D1_COLOR_F, t: f32) -> D2D1_COLOR_F {
    let f = |a: f32, b: f32| a + (b - a) * t;
    D2D1_COLOR_F { r: f(a.r, b.r), g: f(a.g, b.g), b: f(a.b, b.b), a: f(a.a, b.a) }
}

fn lerp(a: (i32, i32), b: (i32, i32), t: f32) -> (i32, i32) {
    let f = |a: i32, b: i32| a + ((b - a) as f32 * t).round() as i32;
    (f(a.0, b.0), f(a.1, b.1))
}

/// Whether an AI pointer of this size (pixels) and the mouse arrow would be drawn over each other. Both lie to
/// the lower right of their tips; the badge makes the AI pointer half as long again.
fn covers(ai: (i32, i32), mouse: (i32, i32), size: f32) -> bool {
    let near = |d: i32| (d as f32) > -0.7 * size && (d as f32) < 1.5 * size;
    near(mouse.0 - ai.0) && near(mouse.1 - ai.1)
}

/// Half the side of the pointer's square window in DIPs, the target in its middle: room for the
/// turned arrowhead, its badge, the trail and the tag.
fn half_box(size: f32, label: bool) -> f32 {
    let k = size.clamp(12.0, 96.0) / 32.0;
    let body = 47.0 * k + 6.0;
    let tag = if label { 38.0 * k + LABEL_W + 4.0 } else { 0.0 };
    body.max(tag).max(TRAIL_MAX + 14.0)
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

/// Flight time in ms for a distance in DIPs; shorter when more stops are waiting.
fn flight_ms(d: f32, waiting: bool) -> f32 {
    let ms = (190.0 + 0.32 * d).clamp(210.0, 500.0);
    if waiting { ms.min(240.0) } else { ms }
}

/// A slightly bowed path from `a` to `b` (bowed upwards, or to the left when it runs straight up or down).
fn on_curve(a: (i32, i32), b: (i32, i32), bow: f32, e: f32) -> (i32, i32) {
    let (ax, ay, dx, dy) = (a.0 as f32, a.1 as f32, (b.0 - a.0) as f32, (b.1 - a.1) as f32);
    let d = (dx * dx + dy * dy).sqrt();
    if d < 1.0 || e >= 1.0 {
        return b;
    }
    let (mut nx, mut ny) = (dy / d, -dx / d);
    if ny > 0.0 || (ny.abs() < 0.05 && nx > 0.0) {
        (nx, ny) = (-nx, -ny);
    }
    let u = 1.0 - e;
    let (w1, w2, w3) = (3.0 * u * u * e, 3.0 * u * e * e, e * e * e);
    let along = w1 * 0.32 + w2 * 0.68 + w3;
    let off = (w1 + w2) * bow;
    ((ax + dx * along + nx * off).round() as i32, (ay + dy * along + ny * off).round() as i32)
}

/// How far the arrowhead (which points up and left) turns into its direction of travel, in radians.
fn lean(dx: f32, dy: f32) -> f32 {
    if dx * dx + dy * dy < 1.0 {
        return 0.0;
    }
    let mut a = dy.atan2(dx).to_degrees() + 135.0;
    if a > 180.0 {
        a -= 360.0;
    }
    a.clamp(-18.0, 18.0).to_radians()
}

/// The kind the real cursor's shape gives away: a hand, a text beam, a resize arrow.
fn cursor_kind() -> PointerKind {
    let mut ci = CURSORINFO { cbSize: std::mem::size_of::<CURSORINFO>() as u32, ..Default::default() };
    if unsafe { GetCursorInfo(&mut ci) }.is_err() {
        return PointerKind::Plain;
    }
    let shapes = [
        (IDC_HAND, PointerKind::Link),
        (IDC_IBEAM, PointerKind::Text),
        (IDC_SIZEWE, PointerKind::Resize(0)),
        (IDC_SIZENWSE, PointerKind::Resize(45)),
        (IDC_SIZENS, PointerKind::Resize(90)),
        (IDC_SIZENESW, PointerKind::Resize(135)),
    ];
    shapes
        .into_iter()
        .find(|(id, _)| unsafe { LoadCursorW(None, *id) }.is_ok_and(|c| c == ci.hCursor))
        .map(|(_, k)| k)
        .unwrap_or(PointerKind::Plain)
}

/// One stop of the pointer.
#[derive(Clone, Copy, PartialEq, Debug)]
struct Stop {
    at: (i32, i32),
    kind: PointerKind,
    state: PointerState,
    outline: Option<Rect>,
    /// a press happens there: shown on arrival
    press: bool,
    /// the real mouse is on its way there: stay on it instead of flying alone
    ride: bool,
    /// the real mouse has arrived
    landed: bool,
}

/// What the badge shows.
#[derive(Clone, Copy, PartialEq, Debug)]
enum Sign {
    None,
    Of(PointerKind),
    Done,
    Failed,
}

/// The badge's change from one sign to the next.
#[derive(Clone, Copy)]
struct Badge {
    was: Sign,
    now: Sign,
    since: Instant,
}

struct Shown {
    stop: Stop,
    from: (i32, i32),
    /// None: arrived
    started: Option<Instant>,
    ms: f32,
    arrived: Instant,
    /// the kind in use; Auto until the cursor's shape has told
    kind: PointerKind,
    pressed: Option<Instant>,
}

pub(crate) struct Pointers {
    pointer: Surface,
    highlight: Surface,
    /// the outline before this one, fading away
    faded: Surface,
    outlined: Option<(Rect, String, f32)>,
    ripple: Surface,
    badge: Badge,
    /// the arrowhead's colour: from, to, since
    tint: (D2D1_COLOR_F, D2D1_COLOR_F, Instant),
    born: Instant,
    style: PointerStyle,
    accent: String,
    shown: Option<Shown>,
    waiting: VecDeque<Stop>,
    next_outline: Option<Option<Rect>>,
    trail: VecDeque<((i32, i32), Instant)>,
    last_update: Instant,
    /// the last time the AI took the lead (hooks clock): a mouse movement of the user after it brings their arrow back
    lead_us: u64,
    rippling: Option<((i32, i32), f32, Instant)>,
    dirty: bool,
}

impl Pointers {
    pub(crate) fn new(accent: &str) -> windows::core::Result<Pointers> {
        Ok(Pointers {
            faded: Surface::new(passive_class(), true)?,
            highlight: Surface::new(passive_class(), true)?,
            outlined: None,
            badge: Badge { was: Sign::None, now: Sign::None, since: Instant::now() },
            tint: (color(accent, 1.0), color(accent, 1.0), Instant::now()),
            born: Instant::now(),
            ripple: Surface::new(passive_class(), true)?,
            pointer: Surface::new(passive_class(), true)?,
            style: PointerStyle::default(),
            accent: accent.to_string(),
            shown: None,
            waiting: VecDeque::new(),
            next_outline: None,
            trail: VecDeque::new(),
            last_update: Instant::now(),
            lead_us: 0,
            rippling: None,
            dirty: false,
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

    /// The next stop, or news about the one it is at or on its way to. `kind` None keeps the kind.
    pub(crate) fn point(&mut self, gfx: &Gfx, at: (i32, i32), kind: Option<PointerKind>, state: PointerState, ride: bool) {
        if self.style.mode == "hidden" {
            return;
        }
        self.last_update = Instant::now();
        if kind.is_some() {
            self.lead_us = crate::hooks::now_us(); // a new action; news about the last one takes no lead
        }
        let outline = self.next_outline.take();
        let current = self.waiting.back_mut().or(self.shown.as_mut().map(|s| &mut s.stop));
        if let Some(s) = current.filter(|s| s.at == at) {
            s.state = state;
            if s.ride && !ride {
                s.landed = true; // it finishes catching up, now towards a fixed point
            }
            s.ride |= ride;
            if let Some(k) = kind {
                s.kind = k;
            }
            if let Some(o) = outline {
                s.outline = o;
            }
            self.dirty = true;
        } else {
            let stop = Stop { at, kind: kind.unwrap_or(PointerKind::Auto), state, outline: outline.flatten(), press: false, ride, landed: false };
            if ride {
                self.waiting.clear(); // the real mouse is moving now
            } else if self.waiting.len() >= MAX_WAITING {
                self.waiting.pop_front();
            }
            self.waiting.push_back(stop);
            if ride || self.style.mode != "animated" {
                self.next();
            }
        }
        self.tick(gfx);
        self.pointer.raise();
    }

    /// News about the current stop only.
    pub(crate) fn state(&mut self, gfx: &Gfx, state: PointerState) {
        if let Some(at) = self.waiting.back().or(self.shown.as_ref().map(|s| &s.stop)).map(|s| s.at) {
            self.point(gfx, at, None, state, false);
        }
    }

    /// The outline that belongs to the next stop.
    pub(crate) fn target(&mut self, r: Option<Rect>) {
        self.next_outline = Some(r);
    }

    pub(crate) fn hide(&mut self) {
        self.shown = None;
        self.waiting.clear();
        self.next_outline = None;
        self.trail.clear();
        self.rippling = None;
        self.leave();
    }

    /// Time for an animation: none unless the pointer is animated.
    fn ms(&self, ms: f32) -> f32 {
        if self.style.mode == "animated" { ms } else { 0.0 }
    }

    fn leave(&mut self) {
        let ms = self.ms(LEAVE_MS);
        self.outlined = None;
        for s in [&mut self.pointer, &mut self.highlight, &mut self.faded, &mut self.ripple] {
            s.fade_to(0.0, ms);
        }
    }

    pub(crate) fn ripple(&mut self, x: i32, y: i32) {
        if self.style.mode == "hidden" {
            return;
        }
        if let Some(s) = self.waiting.back_mut().filter(|s| s.at == (x, y)) {
            s.press = true;
        } else if let Some(s) = self.shown.as_mut().filter(|s| s.stop.at == (x, y)) {
            s.stop.press = true;
        } else {
            self.rippling = Some(((x, y), scale_at(x, y), Instant::now()));
        }
    }

    pub(crate) fn animating(&self) -> bool {
        let fading = [&self.pointer, &self.highlight, &self.faded, &self.ripple].iter().any(|s| s.fading());
        fading
            || self.rippling.is_some()
            || millis(self.badge.since) < BADGE_MS + 20.0
            || millis(self.tint.2) < TINT_MS + 20.0
            || millis(self.born) < APPEAR_MS + 20.0
            || !self.waiting.is_empty()
            || self.shown.as_ref().is_some_and(|s| {
                s.started.is_some() || s.pressed.is_some() || s.stop.press || (s.stop.kind == PointerKind::Auto && s.arrived.elapsed() < AUTO_WATCH)
            })
    }

    /// The AI pointer is on the real mouse, or taking it along: the arrow below it would only be in the way.
    /// Never when the user has used the mouse since.
    pub(crate) fn on_the_mouse(&self) -> bool {
        let Some(s) = &self.shown else { return false };
        if crate::hooks::user_mouse_at_us() > self.lead_us {
            return false;
        }
        let riding = s.stop.ride && s.started.is_some();
        // flying past the arrow does not count, that would make it flicker
        riding || s.started.is_none() && covers(s.stop.at, crate::input::cursor_pos(), self.style.size.clamp(12.0, 96.0) * scale_at(s.stop.at.0, s.stop.at.1))
    }

    /// Where the pointer is at this moment.
    fn position(s: &Shown) -> (i32, i32) {
        let Some(start) = s.started else { return s.stop.at };
        let t = millis(start);
        if s.stop.ride {
            let to = if s.stop.landed { s.stop.at } else { crate::input::cursor_pos() };
            return lerp(s.from, to, travel(t / CATCH_UP_MS));
        }
        let (dx, dy) = ((s.stop.at.0 - s.from.0) as f32, (s.stop.at.1 - s.from.1) as f32);
        on_curve(s.from, s.stop.at, (0.08 * (dx * dx + dy * dy).sqrt()).min(46.0), travel(t / s.ms))
    }

    /// Start towards the next waiting stop.
    fn next(&mut self) {
        let Some(stop) = self.waiting.pop_front() else { return };
        // from where it is now, when it is on screen; otherwise it appears at the target
        let from = match &self.shown {
            Some(s) if self.pointer.visible() && self.style.mode == "animated" => Self::position(s),
            _ if stop.ride => crate::input::cursor_pos(),
            _ => stop.at,
        };
        let (dx, dy) = ((stop.at.0 - from.0) as f32, (stop.at.1 - from.1) as f32);
        let d = (dx * dx + dy * dy).sqrt() / scale_at(stop.at.0, stop.at.1);
        let now = Instant::now();
        self.trail.clear();
        if self.shown.is_none() || !self.pointer.visible() {
            // it appears: small and faint first
            let ms = self.ms(APPEAR_MS);
            self.pointer.fade_in(ms);
            self.born = now;
            self.badge = Badge { was: Sign::None, now: Sign::None, since: now };
            let c = color(valid_color(&self.style.color, &self.accent), 1.0);
            self.tint = (c, c, now);
        }
        // until the cursor's shape has told what is there, the last badge stays
        self.shown = Some(Shown {
            started: (stop.ride || from != stop.at).then_some(now),
            stop,
            from,
            ms: flight_ms(d, !self.waiting.is_empty()),
            arrived: now,
            kind: if stop.kind == PointerKind::Auto { PointerKind::Plain } else { stop.kind },
            pressed: None,
        });
        self.last_update = now;
        self.dirty = true;
    }

    pub(crate) fn tick(&mut self, gfx: &Gfx) {
        for s in [&mut self.pointer, &mut self.highlight, &mut self.faded, &mut self.ripple] {
            s.step();
        }
        let dwell = self.ms(DWELL_MS);
        let free = match &self.shown {
            None => true,
            Some(s) => s.started.is_none() && !s.stop.press && millis(s.arrived) >= dwell && s.pressed.is_none_or(|p| millis(p) >= dwell),
        };
        let mut outline_changed = false;
        if free && !self.waiting.is_empty() {
            self.next();
            outline_changed = true;
        }
        let mut frame = false;
        if let Some(s) = &mut self.shown {
            if let Some(start) = s.started {
                frame = true;
                let over = if s.stop.ride { start.elapsed() >= RIDE_MAX || s.stop.landed && millis(start) >= CATCH_UP_MS } else { s.stop.at == s.from || millis(start) >= s.ms };
                if over || self.style.mode != "animated" && (!s.stop.ride || s.stop.landed) {
                    s.started = None;
                    s.arrived = Instant::now();
                    outline_changed = true; // the outline shows the result from here on, too
                    self.trail.clear();
                }
            }
            // the shape Windows shows there tells what it is, once the real mouse has arrived
            if s.stop.kind == PointerKind::Auto && (s.started.is_some() || s.arrived.elapsed() < AUTO_WATCH) {
                let c = crate::input::cursor_pos();
                if (c.0 - s.stop.at.0).abs() <= 2 && (c.1 - s.stop.at.1).abs() <= 2 {
                    s.kind = cursor_kind();
                }
            } else if s.stop.kind != PointerKind::Auto {
                s.kind = s.stop.kind;
            }
            if s.stop.press && s.started.is_none() {
                s.stop.press = false;
                s.pressed = Some(Instant::now());
                // the ring sets off when the press is at its deepest
                let from = Instant::now() + Duration::from_millis((PRESS_MS * PRESS_IN * 0.8) as u64) * slow();
                self.rippling = Some((s.stop.at, scale_at(s.stop.at.0, s.stop.at.1), from));
            }
            if s.pressed.is_some_and(|p| millis(p) >= PRESS_MS) {
                s.pressed = None;
                frame = true;
            }
            frame |= s.pressed.is_some();
            // what became of it is not shown before the pointer is there
            let state = if s.started.is_some() { PointerState::Preview } else { s.stop.state };
            let sign = match (state, s.kind) {
                (PointerState::Done, _) => Sign::Done,
                (PointerState::Failed, _) => Sign::Failed,
                (_, PointerKind::Plain | PointerKind::Auto) => Sign::None,
                (_, k) => Sign::Of(k),
            };
            let now = Instant::now();
            if sign != self.badge.now {
                self.badge = Badge { was: self.badge.now, now: sign, since: now };
            }
            let base = valid_color(&self.style.color, &self.accent);
            let tint = match state {
                PointerState::Done => color(DONE_COLOR, 1.0),
                PointerState::Failed => color(STOP_COLOR, 1.0),
                PointerState::Dispatched => color(base, 0.78),
                PointerState::Preview => color(base, 1.0),
            };
            if tint != self.tint.1 {
                self.tint = (mix(self.tint.0, self.tint.1, smooth(millis(self.tint.2) / TINT_MS)), tint, now);
            }
            frame |= millis(self.badge.since) < BADGE_MS + 40.0 || millis(self.tint.2) < TINT_MS + 40.0 || millis(self.born) < APPEAR_MS + 40.0;
        }
        if frame || self.dirty {
            outline_changed |= self.dirty;
            self.dirty = false;
            self.draw_pointer(gfx);
        }
        if outline_changed {
            self.draw_highlight(gfx);
        }
        self.draw_ripple(gfx);
        if self.shown.is_some() && self.waiting.is_empty() && self.last_update.elapsed() >= LINGER * slow() {
            self.shown = None;
            self.leave();
        }
    }

    fn draw_ripple(&mut self, gfx: &Gfx) {
        let Some((at, scale, start)) = self.rippling else { return };
        if Instant::now() < start {
            return;
        }
        let t = millis(start) / RIPPLE_MS;
        if t >= 1.0 {
            self.rippling = None;
            self.ripple.hide();
            return;
        }
        let c = valid_color(&self.style.color, &self.accent).to_string();
        let mid = RIPPLE_BOX / 2.0;
        self.ripple.fade_to(1.0, 0.0);
        let _ = self.ripple.draw(gfx, origin_for(at, (mid, mid), scale), RIPPLE_BOX, RIPPLE_BOX, scale, self.style.opacity, |p| {
            // quickly out, slower and slower, thinner and fainter; it fades in, too
            let out = 1.0 - (1.0 - t).powi(4);
            let fade = (1.0 - smooth(t)) * smooth(t * 8.0);
            let r = 3.0 + 21.0 * out;
            p.dot(mid, mid, r, color(&c, 0.16 * fade));
            p.ring(mid, mid, r, 2.4 - 1.4 * out, color(&c, 0.8 * fade));
        });
        self.pointer.raise(); // the ripple stays behind the arrowhead
    }

    fn draw_pointer(&mut self, gfx: &Gfx) {
        let Some(s) = &self.shown else { return };
        let at = Self::position(s);
        let scale = scale_at(at.0, at.1);
        let size = self.style.size.clamp(12.0, 96.0);
        let half = half_box(size, self.style.label);
        let label = self.style.label;

        let (mut turn, mut stretch, mut heading) = (0.0f32, 0.0f32, 0.0f32);
        let mut trail: Vec<(f32, f32)> = Vec::new();
        if let (Some(start), true) = (s.started, self.style.mode == "animated") {
            let now = Instant::now();
            self.trail.push_back((at, now));
            while self.trail.front().is_some_and(|(_, t)| millis(*t) > TRAIL_MS) {
                self.trail.pop_front();
            }
            let (dx, dy) = ((s.stop.at.0 - s.from.0) as f32, (s.stop.at.1 - s.from.1) as f32);
            let whole = (dx * dx + dy * dy).sqrt();
            let (lx, ly) = ((s.stop.at.0 - at.0) as f32, (s.stop.at.1 - at.1) as f32);
            // by the way left, so it also fits the real mouse's own pace; upright again on arrival
            let done = if whole < 24.0 { 1.0 } else { (1.0 - (lx * lx + ly * ly).sqrt() / whole).clamp(0.0, 1.0) };
            let swing = (std::f32::consts::PI * smooth(done)).sin().max(0.0) * smooth(millis(start) / 90.0);
            (turn, stretch, heading) = (lean(dx, dy) * swing, 0.10 * swing, dy.atan2(dx));
            trail = self.trail.iter().map(|(p, _)| ((p.0 - at.0) as f32 / scale, (p.1 - at.1) as f32 / scale)).filter(|p| (p.0 * p.0 + p.1 * p.1).sqrt() <= TRAIL_MAX).collect();
        }
        let press = s.pressed.map(|p| (millis(p) / PRESS_MS).min(1.0)).map(press_size).unwrap_or(1.0) * (0.7 + 0.3 * smooth(millis(self.born) / self.ms(APPEAR_MS).max(1.0)));
        let (badge_ms, tint_ms) = (self.ms(BADGE_MS).max(1.0), self.ms(TINT_MS).max(1.0));
        let look = Look {
            k: size / 32.0,
            turn,
            stretch,
            heading,
            press,
            fill: mix(self.tint.0, self.tint.1, smooth(millis(self.tint.2) / tint_ms)),
            badge: self.badge,
            grown: (millis(self.badge.since) / badge_ms).min(1.0),
            trail,
        };
        let drawn = self.pointer.draw(gfx, origin_for(at, (half, half), scale), half * 2.0, half * 2.0, scale, self.style.opacity, |p| {
            swift(p, (half, half), &look);
            if label {
                let (lx, ly) = (half + (BADGE.0 + BADGE_R - HOT.0) * look.k + 4.0, half + (BADGE.1 - HOT.1) * look.k - LABEL_H / 2.0);
                p.fill_round(lx, ly, LABEL_W, LABEL_H, LABEL_H / 2.0, color(INK, 0.95));
                p.stroke_round(lx, ly, LABEL_W, LABEL_H, LABEL_H / 2.0, 1.0, color("#ffffff", 0.35));
                p.text("Claude", LABEL, lx, ly, LABEL_W, LABEL_H - 1.0, color("#ffffff", 0.95), true);
            }
        });
        if let Err(e) = drawn {
            eprintln!("overlay: pointer: {e}");
        }
    }

    fn draw_highlight(&mut self, gfx: &Gfx) {
        let stop = self.shown.as_ref().map(|s| (s.stop.outline, s.stop.state, s.started.is_some()));
        let Some((Some(r), state, flying)) = stop.filter(|_| self.style.highlight && self.style.mode != "hidden") else {
            self.outlined = None;
            let ms = self.ms(OUTLINE_MS);
            self.highlight.fade_to(0.0, ms);
            return;
        };
        let scale = scale_at(r.left + r.width / 2, r.top + r.height / 2);
        let b = highlight_box(r, scale);
        let (w, h) = (b.width as f32 / scale, b.height as f32 / scale);
        let base = valid_color(&self.style.color, &self.accent).to_string();
        let (c, a) = match state {
            _ if flying => (base.as_str(), 0.95),
            PointerState::Done => (DONE_COLOR, 0.95),
            PointerState::Failed => (STOP_COLOR, 0.95),
            PointerState::Dispatched => (base.as_str(), 0.6),
            PointerState::Preview => (base.as_str(), 0.95),
        };
        let wanted = Some((r, c.to_string(), a));
        if self.outlined == wanted {
            return;
        }
        self.outlined = wanted;
        // the old outline fades away while the new one (another place or another colour) fades in
        let ms = self.ms(OUTLINE_MS);
        std::mem::swap(&mut self.highlight, &mut self.faded);
        self.faded.fade_to(0.0, ms);
        self.highlight.hide();
        self.highlight.fade_in(ms);
        let drawn = self.highlight.draw(gfx, (b.left, b.top), w, h, scale, self.style.opacity, |p| {
            p.stroke_round(2.0, 2.0, w - 4.0, h - 4.0, 5.0, 3.25, color(INK, 0.30 * a));
            p.stroke_round(2.0, 2.0, w - 4.0, h - 4.0, 5.0, 1.75, color(c, a));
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

/// Everything about one drawing of the pointer.
struct Look {
    /// DIPs per unit of the 32 x 32 box
    k: f32,
    turn: f32,
    stretch: f32,
    heading: f32,
    press: f32,
    fill: D2D1_COLOR_F,
    badge: Badge,
    /// 0 to 1: how far the badge has changed
    grown: f32,
    /// the last positions relative to the current one, oldest first (DIPs)
    trail: Vec<(f32, f32)>,
}

/// A quadratic curve in a few straight pieces (without its first point).
fn quad(a: (f32, f32), c: (f32, f32), b: (f32, f32)) -> impl Iterator<Item = (f32, f32)> {
    (1..=6).map(move |i| {
        let t = i as f32 / 6.0;
        let u = 1.0 - t;
        (u * u * a.0 + 2.0 * u * t * c.0 + t * t * b.0, u * u * a.1 + 2.0 * u * t * c.1 + t * t * b.1)
    })
}

/// The arrowhead in the 32 x 32 box, its tip on HOT.
fn body() -> Vec<(f32, f32)> {
    let mut v = vec![HOT, (23.6, 11.6)];
    v.extend(quad((23.6, 11.6), (25.4, 12.7), (23.6, 13.9)));
    v.push((15.6, 15.6));
    v.push((13.9, 23.6));
    v.extend(quad((13.9, 23.6), (12.7, 25.4), (11.6, 23.6)));
    v
}

/// The pointer itself: trail, arrowhead, badge. `hot` is the target in the window.
fn swift(p: &Painter, hot: (f32, f32), l: &Look) {
    let (sin, cos) = l.turn.sin_cos();
    let (hs, hc) = l.heading.sin_cos();
    // box coordinates to window DIPs: about the tip, pressed, stretched along the way, turned
    let place = |(x, y): (f32, f32)| {
        let (x, y) = ((x - HOT.0) * l.k * l.press, (y - HOT.1) * l.k * l.press);
        let (x, y) = (x * cos - y * sin, x * sin + y * cos);
        let (along, across) = ((x * hc + y * hs) * (1.0 + l.stretch), (y * hc - x * hs) * (1.0 - 0.6 * l.stretch));
        (hot.0 + along * hc - across * hs, hot.1 + along * hs + across * hc)
    };

    if l.trail.len() > 1 {
        // a tapering streak behind the middle of the arrowhead
        let mid = place((13.0, 13.0));
        let way: Vec<_> = l.trail.iter().map(|q| (mid.0 + q.0, mid.1 + q.1)).collect();
        let long = l.trail[0].0.hypot(l.trail[0].1);
        p.streak(&way, 11.0 * l.k, D2D1_COLOR_F { a: 0.42 * smooth(long / 40.0), ..l.fill });
    }

    let shape: Vec<_> = body().into_iter().map(place).collect();
    let thin = l.k.max(0.7);
    p.outline(&shape, true, 5.0 * thin, color(INK, 0.30));
    p.outline(&shape, true, 3.6 * thin, color("#ffffff", 1.0));
    p.path(&shape, true, 0.0, l.fill);

    // the badge stays upright; too small to read below 20 DIPs
    let (was, now) = (l.badge.was, l.badge.now);
    if l.k * 32.0 < 20.0 || now == Sign::None && (was == Sign::None || l.grown >= 1.0) {
        return;
    }
    let (cx, cy) = place(BADGE);
    let u = l.k * l.press;
    // the disc grows in, shrinks away or just changes its colour; its sign makes way for the next one
    let disc = match (was, now) {
        (Sign::None, _) => pop(l.grown),
        (_, Sign::None) => 1.0 - smooth(l.grown * 1.6),
        _ => 1.0,
    };
    if disc < 0.03 {
        return;
    }
    let back = |s: Sign| match s {
        Sign::Done => color(DONE_COLOR, 1.0),
        Sign::Failed => color(STOP_COLOR, 1.0),
        _ => color(INK, 1.0),
    };
    let fill = match (was, now) {
        (Sign::None, s) | (s, Sign::None) => back(s),
        (a, b) => mix(back(a), back(b), smooth(l.grown)),
    };
    p.dot(cx, cy, (BADGE_R * u + 1.3 * thin) * disc, color(INK, 0.30));
    p.dot(cx, cy, (BADGE_R * u + 0.8 * thin) * disc, color("#ffffff", 1.0));
    p.dot(cx, cy, (BADGE_R * u - 0.4 * thin) * disc, fill);
    if was != Sign::None {
        let away = 1.0 - smooth(l.grown * 2.4);
        glyph(p, (cx, cy), u * disc * (0.5 + 0.5 * away), away, was);
    }
    let come = if was == Sign::None { l.grown } else { (l.grown - 0.25) / 0.75 };
    glyph(p, (cx, cy), u * disc * (0.5 + 0.5 * pop(come)), smooth(come * 1.5), now);
}

/// The badge's sign in white; coordinates are box units from the badge's centre.
fn glyph(p: &Painter, (cx, cy): (f32, f32), u: f32, alpha: f32, sign: Sign) {
    if alpha <= 0.01 {
        return;
    }
    let white = color("#ffffff", alpha);
    let w = 1.7 * u;
    let at = |x: f32, y: f32| (cx + x * u, cy + y * u);
    let line = |pts: &[(f32, f32)]| p.outline(&pts.iter().map(|&(x, y)| at(x, y)).collect::<Vec<_>>(), false, w, white);
    let rect = |x: f32, y: f32, rw: f32, rh: f32, r: f32| {
        let (x, y) = at(x, y);
        p.stroke_round(x, y, rw * u, rh * u, r * u, w, white);
    };
    let dot = |x: f32, y: f32, r: f32| {
        let (x, y) = at(x, y);
        p.dot(x, y, r * u, white);
    };
    let kind = match sign {
        Sign::None => return,
        Sign::Done => return line(&[(-4.0, 0.4), (-1.2, 3.2), (4.0, -2.8)]),
        Sign::Failed => {
            line(&[(-3.0, -3.0), (3.0, 3.0)]);
            return line(&[(3.0, -3.0), (-3.0, 3.0)]);
        }
        Sign::Of(k) => k,
    };
    match kind {
        PointerKind::Plain | PointerKind::Auto => {}
        PointerKind::Button => {
            rect(-4.9, -3.4, 9.8, 6.8, 1.8);
            line(&[(-1.8, 0.0), (1.8, 0.0)]);
        }
        PointerKind::Link => {
            rect(-5.6, -1.9, 5.4, 3.8, 1.9);
            rect(0.2, -1.9, 5.4, 3.8, 1.9);
            line(&[(-2.0, 0.0), (2.0, 0.0)]);
        }
        PointerKind::Text => {
            line(&[(0.0, -4.4), (0.0, 4.4)]);
            line(&[(-2.4, -4.6), (2.4, -4.6)]);
            line(&[(-2.4, 4.6), (2.4, 4.6)]);
        }
        PointerKind::Check => {
            rect(-4.1, -4.1, 8.2, 8.2, 1.6);
            line(&[(-1.9, 0.1), (-0.4, 1.7), (2.1, -1.6)]);
        }
        PointerKind::Item => {
            for y in [-3.2, 0.0, 3.2] {
                dot(-4.0, y, 0.95);
                line(&[(-1.4, y), (4.4, y)]);
            }
        }
        PointerKind::Dropdown => line(&[(-3.8, -1.8), (0.0, 2.2), (3.8, -1.8)]),
        PointerKind::Slider => {
            line(&[(-5.0, 0.0), (5.0, 0.0)]);
            dot(1.4, 0.0, 2.7);
        }
        PointerKind::Scroll(q) => {
            let turned = |x: f32, y: f32| match q % 4 {
                0 => (x, y),
                1 => (-y, x),
                2 => (-x, -y),
                _ => (y, -x),
            };
            line(&[turned(0.0, 4.4), turned(0.0, -4.2)]);
            line(&[turned(-3.2, -1.2), turned(0.0, -4.4), turned(3.2, -1.2)]);
        }
        PointerKind::Drag => {
            for (x, y) in [(-2.1, -3.2), (2.1, -3.2), (-2.1, 0.0), (2.1, 0.0), (-2.1, 3.2), (2.1, 3.2)] {
                dot(x, y, 1.15);
            }
        }
        PointerKind::Resize(deg) => {
            let (s, c) = (deg as f32).to_radians().sin_cos();
            let t = |x: f32, y: f32| (x * c - y * s, x * s + y * c);
            line(&[t(-4.8, 0.0), t(4.8, 0.0)]);
            line(&[t(-2.6, -2.5), t(-5.0, 0.0), t(-2.6, 2.5)]);
            line(&[t(2.6, -2.5), t(5.0, 0.0), t(2.6, 2.5)]);
        }
        PointerKind::Keys => {
            rect(-5.6, -3.6, 11.2, 7.2, 1.4);
            for x in [-2.9, 0.0, 2.9] {
                dot(x, -1.0, 0.8);
            }
            line(&[(-1.9, 1.5), (1.9, 1.5)]);
        }
        PointerKind::Look => {
            let lid = |s: f32| {
                let mut v = vec![(-5.6, 0.0)];
                v.extend(quad((-5.6, 0.0), (0.0, 7.0 * s), (5.6, 0.0)));
                v
            };
            line(&lid(-1.0));
            line(&lid(1.0));
            dot(0.0, 0.0, 1.7);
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
    fn motion_starts_and_ends_softly() {
        for f in [smooth as fn(f32) -> f32, travel] {
            assert_eq!((f(0.0), f(1.0), f(7.0), f(-1.0)), (0.0, 1.0, 1.0, 0.0));
            // hardly any way in the first and the last moments, never backwards
            assert!(f(0.05) < 0.005 && f(0.97) > 0.995);
            assert!((0..100).all(|i| f((i + 1) as f32 / 100.0) >= f(i as f32 / 100.0)));
        }
        assert!(travel(0.5) > 0.5); // the longer part is the landing
        assert_eq!(lerp((-1920, 10), (100, -500), 1.0), (100, -500));
        assert_eq!(lerp((-100, 0), (100, 0), 0.5), (0, 0));
    }

    #[test]
    fn a_press_and_a_new_sign_have_no_jumps() {
        for (f, from) in [(press_size as fn(f32) -> f32, 1.0f32), (pop, 0.0)] {
            assert!((f(0.0) - from).abs() < 0.001 && (f(1.0) - 1.0).abs() < 0.001);
            assert!((0..200).all(|i| (f((i + 1) as f32 / 200.0) - f(i as f32 / 200.0)).abs() < 0.02));
        }
        assert!(press_size(PRESS_IN) < 0.85);
    }

    #[test]
    fn flights_stay_short_and_end_on_the_target() {
        for d in [0.0, 30.0, 400.0, 6000.0] {
            assert!((210.0..=500.0).contains(&flight_ms(d, false)));
            assert!(flight_ms(d, true) <= 240.0);
        }
        let (a, b) = ((-1500, 40), (900, 700));
        assert_eq!(on_curve(a, b, 46.0, 1.0), b);
        assert_eq!(on_curve(a, b, 46.0, 0.0), a);
        assert_eq!(on_curve(b, b, 40.0, 0.3), b);
        // bowed upwards, whichever way it goes
        assert!(on_curve((0, 0), (1000, 0), 40.0, 0.5).1 < 0);
        assert!(on_curve((1000, 0), (0, 0), 40.0, 0.5).1 < 0);
    }

    #[test]
    fn it_leans_a_little_and_never_spins() {
        for (dx, dy) in [(1.0f32, 0.0f32), (-1.0, 0.0), (0.0, 1.0), (0.0, -1.0), (1.0, 1.0), (1.0, -1.0)] {
            assert!(lean(dx * 100.0, dy * 100.0).abs() <= 18.1f32.to_radians());
        }
        assert_eq!(lean(0.0, 0.0), 0.0);
        assert!(lean(-100.0, -100.0).abs() < 0.01); // the way it already points
    }

    #[test]
    fn hotspot_lands_on_the_target_at_any_dpi_and_on_negative_coordinates() {
        for scale in [1.0f32, 1.25, 1.5, 2.0] {
            let half = half_box(DEFAULT_SIZE, false);
            let o = origin_for((-1500, -20), (half, half), scale);
            assert_eq!(o.0 + (half * scale).round() as i32, -1500);
            assert_eq!(o.1 + (half * scale).round() as i32, -20);
        }
        assert_eq!(body()[0], HOT);
    }

    #[test]
    fn the_window_has_room_for_badge_and_tag() {
        for size in [12.0f32, 36.0, 96.0, 1000.0] {
            let k = size.min(96.0) / 32.0;
            let corner = (BADGE.0 - HOT.0) * std::f32::consts::SQRT_2 + BADGE_R + 1.5;
            assert!(half_box(size, false) >= corner * k, "{size}");
            assert!(half_box(size, true) >= (BADGE.0 + BADGE_R - HOT.0) * k + 4.0 + LABEL_W, "{size}");
        }
    }

    #[test]
    fn controls_have_their_sign() {
        assert_eq!(PointerKind::of_control("Button"), PointerKind::Button);
        assert_eq!(PointerKind::of_control("Edit"), PointerKind::Text);
        assert_eq!(PointerKind::of_control("Hyperlink"), PointerKind::Link);
        assert_eq!(PointerKind::of_control("ComboBox"), PointerKind::Dropdown);
        assert_eq!(PointerKind::of_control("text"), PointerKind::Auto); // OCR: not known
        assert_eq!(PointerKind::parse("scroll-down"), Some(PointerKind::Scroll(2)));
        assert_eq!(PointerKind::parse("nonsense"), None);
    }

    #[test]
    fn one_pointer_where_two_would_overlap() {
        assert!(covers((500, 500), (500, 500), 44.0));
        assert!(covers((500, 500), (540, 550), 44.0)); // under the badge
        assert!(covers((500, 500), (480, 480), 44.0)); // the arrow reaches into the arrowhead
        assert!(!covers((500, 500), (440, 500), 44.0));
        assert!(!covers((500, 500), (500, 580), 44.0));
        assert!(!covers((500, 500), (1200, 90), 44.0));
    }

    #[test]
    fn highlight_is_padded_by_dpi() {
        let r = highlight_box(Rect { left: -200, top: 50, width: 100, height: 0 }, 1.5);
        assert_eq!(r, Rect { left: -208, top: 42, width: 116, height: 17 });
    }
}
