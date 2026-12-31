//! The compact panel: one small dark pill near the bottom of the monitor being worked on.
//! Without a voice host it is the task's status line and a Stop button (and the end banner); with
//! one it shows the voice states, the microphone level, the controls and, expanded, the transcript.
//! It is draggable and never takes the focus. Layout and text fitting are plain functions.

use std::cell::RefCell;
use std::time::{Duration, Instant};

use windows::core::{HSTRING, PCWSTR};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::UI::Input::KeyboardAndMouse::{ReleaseCapture, SetCapture};
use windows::Win32::UI::Input::{GetCurrentInputMessageSource, IMO_HARDWARE, INPUT_MESSAGE_SOURCE};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, GetCursorPos, MA_NOACTIVATE, WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEACTIVATE,
    WM_MOUSEMOVE,
};

use crate::overlay::{color, register_class, scale_at, work_area, Font, Gfx, Mode, Painter, Surface, STOP_COLOR};
use crate::win::{self, Rect};

/// The voice host's state, replaced as a whole by `overlay::ui`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiState {
    pub visible: bool,
    pub listening: bool,
    pub thinking: bool,
    pub executing: bool,
    pub speaking: bool,
    pub paused: bool,
    pub mic_muted: bool,
    pub speaker_muted: bool,
    /// microphone level, 0 to 1
    pub level: f32,
    pub transcript: String,
    /// the transcript is not final yet (drawn dimmer)
    pub partial: bool,
    pub assistant: String,
    pub task: String,
    pub app: String,
    /// non-empty: an error or a lost connection
    pub error: String,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum UiAction {
    Stop,
    PauseResume,
    ToggleMic,
    ToggleSpeaker,
    Settings,
}

// ---------- layout (DIPs) ----------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Hit {
    Action(UiAction),
    Expand,
    /// anywhere else on the panel: drags it
    Body,
}

#[derive(Clone, Copy, PartialEq, Debug)]
struct Area {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

impl Area {
    fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
    fn center(&self) -> (f32, f32) {
        (self.x + self.w / 2.0, self.y + self.h / 2.0)
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Form {
    /// status text and Stop
    Status { text_w: f32 },
    /// the end banner
    Banner { text_w: f32 },
    Voice { expanded: bool },
}

#[derive(Clone, PartialEq, Debug)]
struct Layout {
    w: f32,
    h: f32,
    radius: f32,
    /// top of the 48 DIP control row
    row_y: f32,
    /// where the status text or the state labels go
    text: Area,
    level: Option<Area>,
    buttons: Vec<(Hit, Area)>,
}

const ROW_H: f32 = 48.0;
const VOICE_W: f32 = 600.0;
const EXPANDED_EXTRA: f32 = 104.0;
const BTN: f32 = 30.0;
const STOP_W: f32 = 66.0;

fn layout(form: Form) -> Layout {
    let btn = |x: f32, y: f32, w: f32| Area { x, y, w, h: BTN };
    match form {
        Form::Status { text_w } => {
            let w = (34.0 + text_w.ceil() + 14.0 + STOP_W + 9.0).clamp(220.0, 640.0);
            let stop = btn(w - 9.0 - STOP_W, 9.0, STOP_W);
            Layout {
                w,
                h: ROW_H,
                radius: ROW_H / 2.0,
                row_y: 0.0,
                text: Area { x: 34.0, y: 0.0, w: stop.x - 14.0 - 34.0, h: ROW_H },
                level: None,
                buttons: vec![(Hit::Action(UiAction::Stop), stop)],
            }
        }
        Form::Banner { text_w } => {
            let w = (34.0 + text_w.ceil() + 20.0).clamp(200.0, 720.0);
            Layout { w, h: ROW_H, radius: ROW_H / 2.0, row_y: 0.0, text: Area { x: 34.0, y: 0.0, w: w - 34.0 - 16.0, h: ROW_H }, level: None, buttons: Vec::new() }
        }
        Form::Voice { expanded } => {
            let row_y = if expanded { EXPANDED_EXTRA } else { 0.0 };
            let y = row_y + 9.0;
            let chevron = btn(VOICE_W - 9.0 - BTN, y, BTN);
            let stop = btn(chevron.x - 6.0 - STOP_W, y, STOP_W);
            let pause = btn(stop.x - 8.0 - BTN, y, BTN);
            let speaker = btn(pause.x - 4.0 - BTN, y, BTN);
            let mic = btn(speaker.x - 4.0 - BTN, y, BTN);
            let level = Area { x: mic.x - 8.0 - 44.0, y: row_y + 22.0, w: 44.0, h: 4.0 };
            let mut buttons = vec![
                (Hit::Action(UiAction::ToggleMic), mic),
                (Hit::Action(UiAction::ToggleSpeaker), speaker),
                (Hit::Action(UiAction::PauseResume), pause),
                (Hit::Action(UiAction::Stop), stop),
                (Hit::Expand, chevron),
            ];
            if expanded {
                buttons.push((Hit::Action(UiAction::Settings), btn(VOICE_W - 9.0 - BTN, 70.0, BTN)));
            }
            Layout {
                w: VOICE_W,
                h: row_y + ROW_H,
                radius: if expanded { 18.0 } else { ROW_H / 2.0 },
                row_y,
                text: Area { x: 18.0, y: row_y, w: level.x - 10.0 - 18.0, h: ROW_H },
                level: Some(level),
                buttons,
            }
        }
    }
}

/// What a point (DIPs, from the panel's top left) is on. Outside the rounded shape: nothing.
fn hit_test(l: &Layout, x: f32, y: f32) -> Option<Hit> {
    if let Some((h, _)) = l.buttons.iter().find(|(_, a)| a.contains(x, y)) {
        return Some(*h);
    }
    if x < 0.0 || y < 0.0 || x >= l.w || y >= l.h {
        return None;
    }
    let r = l.radius;
    let dx = (r - x).max(x - (l.w - r)).max(0.0);
    let dy = (r - y).max(y - (l.h - r)).max(0.0);
    (dx * dx + dy * dy <= r * r).then_some(Hit::Body)
}

// ---------- position (physical pixels) ----------

/// Where the panel was put, as fractions of the work area: horizontal centre, gap below it.
type Anchor = (f32, f32);

/// Top left of a `size` panel: the remembered anchor (else bottom centre), kept inside the work area.
fn place(work: Rect, size: (i32, i32), anchor: Option<Anchor>, scale: f32) -> (i32, i32) {
    let (fx, gap) = match anchor {
        Some((fx, fg)) => (fx, (fg * work.height as f32).round() as i32),
        None => (0.5, (12.0 * scale).round() as i32),
    };
    let x = work.left + (fx * work.width as f32).round() as i32 - size.0 / 2;
    let y = work.top + work.height - gap - size.1;
    (x.min(work.left + work.width - size.0).max(work.left), y.min(work.top + work.height - size.1).max(work.top))
}

fn anchor_of(work: Rect, panel: Rect) -> Anchor {
    let w = work.width.max(1) as f32;
    let h = work.height.max(1) as f32;
    (
        ((panel.left - work.left) as f32 + (panel.width / 2) as f32) / w,
        (work.top + work.height - (panel.top + panel.height)) as f32 / h,
    )
}

/// Where the panel goes while the AI acts where it normally sits: the top of the work area (or the
/// bottom, when it sits at the top).
fn aside(work: Rect, size: (i32, i32), home: (i32, i32), scale: f32) -> (i32, i32) {
    let gap = (12.0 * scale).round() as i32;
    let top = work.top + gap;
    let bottom = work.top + work.height - gap - size.1;
    (home.0, if home.1 > work.top + work.height / 2 - size.1 / 2 { top } else { bottom })
}

fn near(r: Rect, x: i32, y: i32, margin: i32) -> bool {
    x >= r.left - margin && x < r.left + r.width + margin && y >= r.top - margin && y < r.top + r.height + margin
}

// ---------- text ----------

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Cut at the end with "…" so that it measures at most `max`.
fn truncate_end(text: &str, max: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(text) <= max {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().take(600).collect();
    let cut = |n: usize| format!("{}…", chars[..n].iter().collect::<String>().trim_end());
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if measure(&cut(mid)) <= max { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

/// Keep the end (the latest words of a live transcript) and cut the start with "…".
fn truncate_start(text: &str, max: f32, measure: &dyn Fn(&str) -> f32) -> String {
    if measure(text) <= max {
        return text.to_string();
    }
    let mut chars: Vec<char> = text.chars().rev().take(600).collect();
    chars.reverse();
    let cut = |n: usize| format!("…{}", chars[chars.len() - n..].iter().collect::<String>().trim_start());
    let (mut lo, mut hi) = (0usize, chars.len());
    while lo < hi {
        let mid = (lo + hi + 1) / 2;
        if measure(&cut(mid)) <= max { lo = mid } else { hi = mid - 1 }
    }
    cut(lo)
}

/// Word wrap into at most `lines` lines; the last one is truncated.
fn wrap(text: &str, max: f32, lines: usize, measure: &dyn Fn(&str) -> f32) -> Vec<String> {
    let text = one_line(text);
    let mut out = Vec::new();
    let mut rest = text.as_str();
    while !rest.is_empty() && out.len() < lines {
        if out.len() + 1 == lines || measure(rest) <= max {
            out.push(truncate_end(rest, max, measure));
            break;
        }
        // the longest run of whole words that fits
        let mut end = 0;
        for (i, _) in rest.match_indices(' ') {
            if measure(&rest[..i]) > max {
                break;
            }
            end = i;
        }
        if end == 0 {
            out.push(truncate_end(rest, max, measure)); // one word wider than the line
            break;
        }
        out.push(rest[..end].to_string());
        rest = &rest[end + 1..];
    }
    out
}

/// The states that are on: long label, short label, colour ("" = accent).
fn state_labels(s: &UiState) -> Vec<(&'static str, &'static str, &'static str)> {
    [
        (s.listening, "Listening", "Listen", ""),
        (s.thinking, "Thinking", "Think", "#a78bfa"),
        (s.executing, "Executing", "Act", "#f5a524"),
        (s.speaking, "Speaking", "Speak", "#38bdf8"),
        (s.paused, "Paused", "Paused", "#9ca3af"),
    ]
    .into_iter()
    .filter(|x| x.0)
    .map(|x| (x.1, x.2, x.3))
    .collect()
}

fn level_width(level: f32, full: f32) -> f32 {
    if level.is_finite() { full * level.clamp(0.0, 1.0) } else { 0.0 }
}

// ---------- the window ----------

enum Event {
    Down { x: i32, y: i32, injected: bool },
    Move,
    Up { x: i32, y: i32 },
    Lost,
}

thread_local! {
    /// filled by the window procedure, drained by the overlay loop
    static EVENTS: RefCell<Vec<Event>> = const { RefCell::new(Vec::new()) };
}

fn push(e: Event) {
    EVENTS.with(|q| q.borrow_mut().push(e));
}

/// Was the current mouse message made by software (SendInput, or posted to the window)? Only what surely comes from a
/// device counts as the user's.
fn injected() -> bool {
    let mut src = INPUT_MESSAGE_SOURCE::default();
    !(unsafe { GetCurrentInputMessageSource(&mut src) }.is_ok() && src.originId == IMO_HARDWARE)
}

unsafe extern "system" fn panel_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    let x = (l.0 & 0xffff) as u16 as i16 as i32;
    let y = ((l.0 >> 16) & 0xffff) as u16 as i16 as i32;
    match m {
        // never activated, never focused: the user's window keeps the keyboard
        WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
        WM_LBUTTONDOWN => {
            SetCapture(h);
            push(Event::Down { x, y, injected: injected() });
        }
        WM_MOUSEMOVE => push(Event::Move),
        WM_LBUTTONUP => {
            push(Event::Up { x, y });
            let _ = ReleaseCapture();
        }
        WM_CAPTURECHANGED => push(Event::Lost),
        _ => return DefWindowProcW(h, m, w, l),
    }
    LRESULT(0)
}

fn class() -> PCWSTR {
    static NAME: std::sync::OnceLock<HSTRING> = std::sync::OnceLock::new();
    PCWSTR(NAME.get_or_init(|| register_class("ClaudeDesktopControlPanel", Some(panel_proc))).as_ptr())
}

/// What the overlay loop knows about the task.
#[derive(Clone, PartialEq)]
pub(crate) struct Task<'a> {
    pub mode: Mode,
    /// the task's monitor has been chosen
    pub placed: bool,
    pub status: &'a str,
    pub title: &'a str,
    pub banner: Option<&'a (String, String)>,
    pub stopped: bool,
    pub accent: &'a str,
}

#[derive(Clone, PartialEq)]
struct Drawn {
    mode: Mode,
    placed: bool,
    status: String,
    title: String,
    banner: Option<(String, String)>,
    stopped: bool,
    accent: String,
}

impl Drawn {
    fn same(&self, t: &Task) -> bool {
        self.mode == t.mode
            && self.placed == t.placed
            && self.status == t.status
            && self.title == t.title
            && self.banner.as_ref() == t.banner
            && self.stopped == t.stopped
            && self.accent == t.accent
    }
}

struct Press {
    hit: Hit,
    injected: bool,
    /// cursor position relative to the panel's top left, and where the drag began
    grab: (i32, i32),
    start: POINT,
    dragged: bool,
}

const FADE_MS: f32 = 200.0;
const ASIDE: Duration = Duration::from_millis(2500);

const BODY: Font = Font(13.5, false);
const BODY_BOLD: Font = Font(13.5, true);
const SMALL: Font = Font(11.5, false);
const LABEL: Font = Font(12.0, true);

pub(crate) struct Panel {
    pub(crate) surface: Surface,
    pub(crate) expanded: bool,
    state: Option<UiState>,
    monitor: Rect,
    anchor: Option<Anchor>,
    aside_until: Option<Instant>,
    press: Option<Press>,
    layout: Option<Layout>,
    scale: f32,
    dirty: bool,
    drawn: Option<Drawn>,
    /// on its way back to its usual place
    returning: bool,
}

impl Panel {
    pub(crate) fn new() -> windows::core::Result<Panel> {
        let monitor = win::monitors().first().map(|m| m.rect).unwrap_or(Rect { left: 0, top: 0, width: 1920, height: 1080 });
        Ok(Panel {
            surface: Surface::new(class(), false)?,
            expanded: false,
            state: None,
            monitor,
            anchor: None,
            aside_until: None,
            press: None,
            layout: None,
            scale: 1.0,
            dirty: true,
            drawn: None,
            returning: false,
        })
    }

    /// After the windows were rebuilt for a new display layout.
    pub(crate) fn carry_over(&mut self, old: &Panel) {
        self.expanded = old.expanded;
        self.state = old.state.clone();
        self.anchor = old.anchor;
    }

    pub(crate) fn set_state(&mut self, s: UiState) {
        if self.state.as_ref() != Some(&s) {
            self.state = Some(s);
            self.dirty = true;
        }
    }

    pub(crate) fn set_monitor(&mut self, r: Rect) {
        self.monitor = r;
        self.dirty = true;
    }

    pub(crate) fn set_expanded(&mut self, on: bool) {
        self.expanded = on;
        self.dirty = true;
    }

    pub(crate) fn raise(&mut self) {
        if self.surface.visible() {
            self.surface.raise();
        }
    }

    /// The AI is about to act at this point: if the panel covers it, get out of the way at once,
    /// so that the click reaches the app underneath.
    pub(crate) fn dodge(&mut self, x: i32, y: i32) {
        if !self.surface.visible() {
            return;
        }
        let r = self.surface.rect();
        let margin = (8.0 * self.scale) as i32;
        if self.aside_until.is_some() {
            // already aside; stay there as long as the AI keeps working around the usual spot
            let work = self.work();
            let home = place(work, (r.width, r.height), self.anchor, self.scale);
            if near(Rect { left: home.0, top: home.1, ..r }, x, y, margin) {
                self.aside_until = Some(Instant::now() + ASIDE);
            }
        }
        if near(r, x, y, margin) {
            let to = aside(self.work(), (r.width, r.height), (r.left, r.top), self.scale);
            // away at once (the click must reach the app), then softly back into view there
            self.surface.move_to(to.0, to.1);
            self.surface.fade_in(FADE_MS);
            self.aside_until = Some(Instant::now() + ASIDE);
        }
    }

    pub(crate) fn expire(&mut self) {
        if self.aside_until.is_some_and(|t| Instant::now() >= t) {
            self.aside_until = None;
            self.returning = true;
            self.dirty = true;
        }
    }

    fn work(&self) -> Rect {
        work_area(self.monitor.left + self.monitor.width / 2, self.monitor.top + self.monitor.height / 2)
    }

    /// Handle clicks and drags; returns the button actions.
    pub(crate) fn input(&mut self) -> Vec<UiAction> {
        let events = EVENTS.with(|q| std::mem::take(&mut *q.borrow_mut()));
        let mut out = Vec::new();
        for e in events {
            match e {
                Event::Down { x, y, injected } => {
                    let Some(hit) = self.layout.as_ref().and_then(|l| hit_test(l, x as f32 / self.scale, y as f32 / self.scale)) else { continue };
                    let mut start = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut start);
                    }
                    self.press = Some(Press { hit, injected, grab: (x, y), start, dragged: false });
                    self.dirty = true;
                }
                Event::Move => {
                    let Some(p) = self.press.as_mut().filter(|p| p.hit == Hit::Body) else { continue };
                    let mut at = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut at);
                    }
                    let slack = (4.0 * self.scale) as i32;
                    p.dragged |= (at.x - p.start.x).abs() > slack || (at.y - p.start.y).abs() > slack;
                    if p.dragged {
                        self.surface.move_to(at.x - p.grab.0, at.y - p.grab.1);
                    }
                }
                Event::Up { x, y } => {
                    let released = self.layout.as_ref().and_then(|l| hit_test(l, x as f32 / self.scale, y as f32 / self.scale));
                    let Some(p) = self.press.take() else { continue };
                    self.dirty = true;
                    if p.dragged {
                        self.dropped();
                    } else if released == Some(p.hit) {
                        match p.hit {
                            // Stop only ever takes something away, so software may press it too;
                            // the others are the user's alone (the agent must not unpause itself)
                            Hit::Action(a) if a == UiAction::Stop || !p.injected => out.push(a),
                            Hit::Expand if !p.injected => self.expanded = !self.expanded,
                            _ => {}
                        }
                    }
                }
                Event::Lost => {
                    if let Some(p) = self.press.take() {
                        self.dirty = true;
                        if p.dragged {
                            self.dropped();
                        }
                    }
                }
            }
        }
        out
    }

    /// Remember where the user put it.
    fn dropped(&mut self) {
        let r = self.surface.rect();
        let mons = win::monitors();
        if let Some(m) = mons.get(win::monitor_at(r.left + r.width / 2, r.top + r.height / 2, &mons)) {
            self.monitor = m.rect;
        }
        self.anchor = Some(anchor_of(self.work(), r));
        self.aside_until = None;
    }

    /// Draw, move or hide the panel when anything it shows has changed.
    pub(crate) fn render(&mut self, gfx: &Gfx, task: &Task) {
        if !self.dirty && self.drawn.as_ref().is_some_and(|d| d.same(task)) {
            return;
        }
        self.dirty = false;
        self.drawn = Some(Drawn {
            mode: task.mode,
            placed: task.placed,
            status: task.status.to_string(),
            title: task.title.to_string(),
            banner: task.banner.cloned(),
            stopped: task.stopped,
            accent: task.accent.to_string(),
        });
        let voice = self.state.clone().filter(|s| s.visible);
        let banner = task.banner.filter(|_| task.mode == Mode::Ending);
        let working = task.mode == Mode::Working && task.placed;
        if voice.is_none() && banner.is_none() && !working {
            self.surface.fade_to(0.0, FADE_MS);
            self.layout = None;
            self.press = None;
            self.aside_until = None;
            return;
        }
        let status = if task.stopped {
            "■  Stopped"
        } else if task.status.is_empty() {
            task.title
        } else {
            task.status
        };
        let status = one_line(status);
        let form = match (&voice, banner) {
            (Some(_), _) => Form::Voice { expanded: self.expanded },
            (None, Some((text, _))) => Form::Banner { text_w: gfx.measure(text, BODY_BOLD) + 2.0 },
            (None, None) => Form::Status { text_w: gfx.measure(&status, BODY) + 2.0 },
        };
        let l = layout(form);
        let work = self.work();
        let scale = scale_at(work.left + work.width / 2, work.top + work.height / 2);
        let size = ((l.w * scale).ceil() as i32, (l.h * scale).ceil() as i32);
        let origin = if self.press.as_ref().is_some_and(|p| p.dragged) {
            let r = self.surface.rect();
            (r.left, r.top)
        } else {
            let home = place(work, size, self.anchor, scale);
            if self.aside_until.is_some() { aside(work, size, home, scale) } else { home }
        };
        self.scale = scale;
        let pressed = self.press.as_ref().map(|p| p.hit);
        let expanded = self.expanded;
        if !self.surface.visible() || std::mem::take(&mut self.returning) {
            self.surface.fade_in(FADE_MS);
        } else {
            self.surface.fade_to(1.0, FADE_MS);
        }
        let drawn = self.surface.draw(gfx, origin, l.w, l.h, scale, 1.0, |p| {
            let error = voice.as_ref().is_some_and(|s| !s.error.is_empty());
            p.fill_round(0.0, 0.0, l.w, l.h, l.radius, color("#17181b", 0.97));
            let edge = if error { color(STOP_COLOR, 0.8) } else { color("#ffffff", 0.14) };
            p.stroke_round(0.5, 0.5, l.w - 1.0, l.h - 1.0, l.radius - 0.5, 1.0, edge);
            let t = l.text;
            let mid = l.row_y + ROW_H / 2.0;
            let fit = |text: &str, font: Font, w: f32| truncate_end(text, w, &|s| gfx.measure(s, font));
            match (&voice, banner) {
                (None, Some((text, col))) => {
                    p.dot(20.0, mid, 5.0, color(col, 1.0));
                    p.text(&fit(text, BODY_BOLD, t.w), BODY_BOLD, t.x, t.y, t.w + 1.0, t.h - 2.0, color("#ffffff", 0.95), false);
                }
                (None, None) => {
                    let dot = if task.stopped { STOP_COLOR } else { task.accent };
                    p.dot(20.0, mid, 5.0, color(dot, 1.0));
                    p.text(&fit(&status, BODY, t.w), BODY, t.x, t.y, t.w + 1.0, t.h - 2.0, color("#ffffff", 0.92), false);
                }
                (Some(s), banner) => {
                    if let Some((text, col)) = banner {
                        p.dot(t.x + 4.0, mid, 4.0, color(col, 1.0));
                        p.text(&fit(text, BODY_BOLD, t.w - 16.0), BODY_BOLD, t.x + 16.0, t.y, t.w - 15.0, t.h - 2.0, color("#ffffff", 0.95), false);
                    } else if error {
                        p.dot(t.x + 4.0, mid, 4.0, color(STOP_COLOR, 1.0));
                        p.text(&fit(&one_line(&s.error), BODY, t.w - 16.0), BODY, t.x + 16.0, t.y, t.w - 15.0, t.h - 2.0, color("#ffb4b6", 1.0), false);
                    } else {
                        states(p, gfx, s, t, mid, task.accent, if working { &status } else { "Ready" });
                    }
                    if expanded {
                        details(p, gfx, s, &l, task, if working { &status } else { "" });
                    }
                    if let Some(a) = l.level {
                        p.fill_round(a.x, a.y, a.w, a.h, 2.0, color("#ffffff", 0.14));
                        let w = level_width(s.level, a.w);
                        if w > 0.0 {
                            p.fill_round(a.x, a.y, w.max(a.h), a.h, 2.0, color(task.accent, 1.0));
                        }
                    }
                }
            }
            for (hit, a) in &l.buttons {
                button(p, *hit, *a, voice.as_ref(), expanded, pressed == Some(*hit), task.accent);
            }
        });
        match drawn {
            Ok(()) => self.layout = Some(l),
            Err(e) => eprintln!("overlay: panel: {e}"),
        }
    }
}

/// The dots and labels of the states that are on.
fn states(p: &Painter, gfx: &Gfx, s: &UiState, t: Area, mid: f32, accent: &str, idle: &str) {
    let on = state_labels(s);
    if on.is_empty() {
        p.dot(t.x + 4.0, mid, 4.0, color("#6b7280", 1.0));
        let text = truncate_end(idle, t.w - 16.0, &|s| gfx.measure(s, BODY));
        p.text(&text, BODY, t.x + 16.0, t.y, t.w - 15.0, t.h - 2.0, color("#ffffff", 0.6), false);
        return;
    }
    let width = |label: &str| 12.0 + gfx.measure(label, LABEL).ceil();
    let long = on.iter().map(|x| width(x.0)).sum::<f32>() + 10.0 * (on.len() - 1) as f32 <= t.w;
    let mut x = t.x;
    for (full, short, hex) in on {
        let label = if long { full } else { short };
        let w = width(label);
        p.dot(x + 4.0, mid, 4.0, color(if hex.is_empty() { accent } else { hex }, 1.0));
        p.text(label, LABEL, x + 12.0, t.y, w - 10.0, t.h - 2.0, color("#ffffff", 0.92), false);
        x += w + if long { 10.0 } else { 7.0 };
    }
}

/// The part above the control row: transcript, assistant text, task and app.
fn details(p: &Painter, gfx: &Gfx, s: &UiState, l: &Layout, task: &Task, status: &str) {
    let (x, w) = (18.0, l.w - 36.0);
    let said = one_line(&s.transcript);
    if said.is_empty() {
        p.text("No speech yet", BODY, x, 10.0, w, 20.0, color("#ffffff", 0.35), false);
    } else {
        let said = truncate_start(&said, w, &|t| gfx.measure(t, BODY));
        p.text(&said, BODY, x, 10.0, w + 1.0, 20.0, color("#ffffff", if s.partial { 0.55 } else { 0.95 }), false);
    }
    for (i, line) in wrap(&s.assistant, w, 2, &|t| gfx.measure(t, BODY)).iter().enumerate() {
        p.text(line, BODY, x, 32.0 + 18.0 * i as f32, w + 1.0, 18.0, color(task.accent, 1.0), false);
    }
    let what = one_line(if s.task.is_empty() { status } else { &s.task });
    let app = one_line(&s.app);
    let line = [what, app].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("  ·  ");
    let line = truncate_end(&line, w - 40.0, &|t| gfx.measure(t, SMALL));
    p.text(&line, SMALL, x, 74.0, w - 39.0, 22.0, color("#ffffff", 0.6), false);
    p.line((14.0, l.row_y + 0.5), (l.w - 14.0, l.row_y + 0.5), 1.0, color("#ffffff", 0.1));
}

fn button(p: &Painter, hit: Hit, a: Area, s: Option<&UiState>, expanded: bool, pressed: bool, accent: &str) {
    let (cx, cy) = a.center();
    let ink = color("#ffffff", 0.92);
    if hit == Hit::Action(UiAction::Stop) {
        p.fill_round(a.x, a.y, a.w, a.h, 15.0, color(if pressed { "#b8383c" } else { STOP_COLOR }, 1.0));
        p.fill_round(a.x + 13.0, cy - 5.0, 10.0, 10.0, 2.0, color("#ffffff", 1.0));
        p.text("Stop", BODY_BOLD, a.x + 29.0, a.y, a.w - 31.0, a.h - 2.0, color("#ffffff", 1.0), false);
        return;
    }
    let muted_mic = s.is_some_and(|s| s.mic_muted);
    let muted_speaker = s.is_some_and(|s| s.speaker_muted);
    let paused = s.is_some_and(|s| s.paused);
    let off = match hit {
        Hit::Action(UiAction::ToggleMic) => muted_mic,
        Hit::Action(UiAction::ToggleSpeaker) => muted_speaker,
        _ => false,
    };
    let fill = if off {
        color(STOP_COLOR, 0.28)
    } else if hit == Hit::Action(UiAction::PauseResume) && paused {
        color(accent, 0.35)
    } else {
        color("#ffffff", if pressed { 0.2 } else { 0.08 })
    };
    p.fill_round(a.x, a.y, a.w, a.h, 15.0, fill);
    match hit {
        Hit::Action(UiAction::ToggleMic) => {
            p.fill_round(cx - 3.0, cy - 8.0, 6.0, 10.0, 3.0, ink);
            let cup = [(cx - 5.5, cy - 1.5), (cx - 4.5, cy + 2.5), (cx - 2.0, cy + 4.5), (cx + 2.0, cy + 4.5), (cx + 4.5, cy + 2.5), (cx + 5.5, cy - 1.5)];
            p.path(&cup, false, 1.5, ink);
            p.line((cx, cy + 4.5), (cx, cy + 8.0), 1.5, ink);
        }
        Hit::Action(UiAction::ToggleSpeaker) => {
            let cone = [(cx - 8.0, cy - 3.0), (cx - 4.5, cy - 3.0), (cx, cy - 7.0), (cx, cy + 7.0), (cx - 4.5, cy + 3.0), (cx - 8.0, cy + 3.0)];
            p.path(&cone, true, 0.0, ink);
            if !muted_speaker {
                p.path(&[(cx + 2.5, cy - 3.0), (cx + 4.0, cy), (cx + 2.5, cy + 3.0)], false, 1.5, ink);
                p.path(&[(cx + 5.0, cy - 5.5), (cx + 7.5, cy), (cx + 5.0, cy + 5.5)], false, 1.5, ink);
            }
        }
        Hit::Action(UiAction::PauseResume) => {
            if paused {
                p.path(&[(cx - 4.0, cy - 6.0), (cx + 6.0, cy), (cx - 4.0, cy + 6.0)], true, 0.0, ink);
            } else {
                p.fill_round(cx - 5.0, cy - 6.0, 3.5, 12.0, 1.0, ink);
                p.fill_round(cx + 1.5, cy - 6.0, 3.5, 12.0, 1.0, ink);
            }
        }
        Hit::Action(UiAction::Settings) => {
            p.ring(cx, cy, 4.5, 2.0, ink);
            for i in 0..8 {
                let (sin, cos) = (i as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                p.line((cx + 5.5 * cos, cy + 5.5 * sin), (cx + 8.0 * cos, cy + 8.0 * sin), 2.0, ink);
            }
        }
        Hit::Expand => {
            // the panel grows upward
            let d = if expanded { 3.0 } else { -3.0 };
            p.path(&[(cx - 6.0, cy - d), (cx, cy + d), (cx + 6.0, cy - d)], false, 2.0, ink);
        }
        Hit::Action(UiAction::Stop) | Hit::Body => {}
    }
    if off {
        p.line((cx - 8.0, cy + 8.0), (cx + 8.0, cy - 8.0), 2.0, color("#ff8a8d", 1.0));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 10 units per character
    fn m(s: &str) -> f32 {
        s.chars().count() as f32 * 10.0
    }

    fn forms() -> [Form; 4] {
        [Form::Status { text_w: 80.0 }, Form::Status { text_w: 5000.0 }, Form::Voice { expanded: false }, Form::Voice { expanded: true }]
    }

    #[test]
    fn buttons_are_at_least_28_inside_the_panel_and_apart() {
        for f in forms() {
            let l = layout(f);
            for (i, (hit, a)) in l.buttons.iter().enumerate() {
                assert!(a.w >= 28.0 && a.h >= 28.0, "{hit:?}");
                assert!(a.x >= 0.0 && a.y >= 0.0 && a.x + a.w <= l.w && a.y + a.h <= l.h, "{hit:?}");
                let (cx, cy) = a.center();
                assert_eq!(hit_test(&l, cx, cy), Some(*hit));
                for (_, b) in &l.buttons[i + 1..] {
                    assert!(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y);
                }
            }
            assert!(l.buttons.iter().any(|b| b.0 == Hit::Action(UiAction::Stop)));
            assert!(l.text.w > 0.0 && l.text.x + l.text.w <= l.buttons.iter().filter(|b| b.1.y >= l.row_y).map(|b| b.1.x).fold(l.w, f32::min));
        }
        assert!(layout(Form::Banner { text_w: 300.0 }).buttons.is_empty());
    }

    #[test]
    fn outside_the_rounded_shape_is_nothing() {
        let l = layout(Form::Voice { expanded: false });
        for (x, y) in [(0.5, 0.5), (l.w - 0.5, 0.5), (0.5, l.h - 0.5), (-1.0, 10.0), (10.0, l.h)] {
            assert_eq!(hit_test(&l, x, y), None, "{x},{y}");
        }
        assert_eq!(hit_test(&l, 100.0, 24.0), Some(Hit::Body));
        assert_eq!(hit_test(&l, 1.0, l.h / 2.0), Some(Hit::Body));
    }

    #[test]
    fn default_place_is_bottom_centre_at_any_dpi_on_negative_monitors() {
        let work = Rect { left: -2560, top: -300, width: 2560, height: 1400 };
        assert_eq!(place(work, (900, 72), None, 1.5), (-2560 + 1280 - 450, -300 + 1400 - 18 - 72));
    }

    #[test]
    fn a_dragged_place_is_remembered_and_kept_on_screen() {
        let work = Rect { left: -1920, top: 0, width: 1920, height: 1040 };
        let at = Rect { left: -1700, top: 200, width: 600, height: 48 };
        assert_eq!(place(work, (600, 48), Some(anchor_of(work, at)), 1.0), (-1700, 200));
        // grows upward: the bottom edge stays
        assert_eq!(place(work, (600, 152), Some(anchor_of(work, at)), 1.0), (-1700, 96));
        let off = Rect { left: 500, top: 2000, width: 600, height: 48 };
        assert_eq!(place(work, (600, 48), Some(anchor_of(work, off)), 1.0), (-600, 992));
    }

    #[test]
    fn steps_aside_to_the_other_edge() {
        let work = Rect { left: 0, top: 0, width: 1920, height: 1040 };
        assert_eq!(aside(work, (600, 48), (660, 980), 1.0), (660, 12));
        assert_eq!(aside(work, (600, 48), (660, 10), 1.0), (660, 980));
        assert!(near(Rect { left: 10, top: 10, width: 5, height: 5 }, 8, 8, 4));
        assert!(!near(Rect { left: 10, top: 10, width: 5, height: 5 }, 30, 10, 4));
    }

    #[test]
    fn truncation_keeps_the_start_or_the_end() {
        assert_eq!(truncate_end("abcdef", 100.0, &m), "abcdef");
        assert_eq!(truncate_end("abcdefgh", 50.0, &m), "abcd…");
        assert_eq!(truncate_start("abcdefgh", 50.0, &m), "…efgh");
        assert_eq!(truncate_end("ééééééé", 30.0, &m), "éé…");
        assert_eq!(truncate_end("abc", 0.0, &m), "…");
    }

    #[test]
    fn wrapping_stops_at_the_line_limit() {
        assert_eq!(wrap("one two three four five", 90.0, 2, &m), ["one two", "three fo…"]);
        assert_eq!(wrap("short\n text", 200.0, 2, &m), ["short text"]);
        assert!(wrap("", 90.0, 2, &m).is_empty());
        assert_eq!(wrap("abcdefghijklmnop x", 50.0, 2, &m), ["abcd…"]);
    }

    #[test]
    fn several_states_can_be_on() {
        let s = UiState { listening: true, executing: true, paused: true, ..UiState::default() };
        assert_eq!(state_labels(&s).iter().map(|x| x.0).collect::<Vec<_>>(), ["Listening", "Executing", "Paused"]);
        assert!(state_labels(&UiState::default()).is_empty());
    }

    #[test]
    fn level_bar_is_flat_without_a_level() {
        assert_eq!(level_width(0.0, 44.0), 0.0);
        assert_eq!(level_width(f32::NAN, 44.0), 0.0);
        assert_eq!(level_width(7.0, 44.0), 44.0);
        assert_eq!(level_width(0.5, 44.0), 22.0);
    }
}
