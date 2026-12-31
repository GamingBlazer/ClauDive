//! On-screen indicator: one compact panel (panel.rs), the AI pointer, its target highlight and a
//! click ripple (pointer.rs). Every piece is a small per-pixel-alpha layered window, drawn with
//! Direct2D + DirectWrite and shown only while it has something to say; there is no full-screen
//! layer. Fully transparent pixels do not take clicks. The system cursors are never touched and the
//! real Windows cursor stays visible (input::wake_pointer brings it back when Windows hides it while
//! typing). This thread sleeps in MsgWaitForMultipleObjects; it only draws when something changed.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use crate::sync::Mutex;
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use windows::core::{h, HSTRING, PCWSTR};
use windows_numerics::Vector2;
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_BEGIN_HOLLOW, D2D1_FIGURE_END_CLOSED,
    D2D1_FIGURE_END_OPEN, D2D1_PIXEL_FORMAT, D2D_RECT_F,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateFactory, ID2D1DCRenderTarget, ID2D1Factory1, ID2D1SolidColorBrush,
    D2D1_DRAW_TEXT_OPTIONS_CLIP, D2D1_ELLIPSE, D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1_RENDER_TARGET_PROPERTIES,
    D2D1_ROUNDED_RECT, D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE,
};
use windows::Win32::Graphics::DirectWrite::{
    DWriteCreateFactory, IDWriteFactory, IDWriteTextFormat, DWRITE_FACTORY_TYPE_SHARED, DWRITE_FONT_STRETCH_NORMAL,
    DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL, DWRITE_FONT_WEIGHT_SEMI_BOLD, DWRITE_MEASURING_MODE_NATURAL,
    DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_TEXT_METRICS,
    DWRITE_WORD_WRAPPING_NO_WRAP,
};
use windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleDC, CreateDIBSection, DeleteDC, DeleteObject, GetMonitorInfoW, SelectObject, AC_SRC_ALPHA, AC_SRC_OVER,
    BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION, DIB_RGB_COLORS, HBITMAP, HDC, HGDIOBJ, HMONITOR, MONITORINFO,
};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetWindowDisplayAffinity, LoadCursorW,
    MsgWaitForMultipleObjectsEx, PeekMessageW, PostThreadMessageW, RegisterClassW, SetWindowDisplayAffinity, SetWindowPos,
    ShowWindow, SystemParametersInfoW, TranslateMessage, UpdateLayeredWindow, HWND_TOPMOST, IDC_ARROW, MSG,
    MWMO_INPUTAVAILABLE, PM_NOREMOVE, PM_REMOVE, QS_ALLINPUT, SPI_SETCURSORS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
    SWP_NOZORDER, SW_HIDE, SW_SHOWNA, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, ULW_ALPHA, WDA_EXCLUDEFROMCAPTURE, WM_NULL,
    WNDCLASSW, WNDPROC, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::panel::{Panel, Task};
use crate::pointer::Pointers;
use crate::session;
use crate::win::{self, Rect};

pub use crate::panel::{UiAction, UiState};
pub use crate::pointer::{PointerState, PointerStyle};

pub const STOPPED_TEXT: &str = "■  Stopped  ·  nothing more happens until you say so";
pub const STOP_COLOR: &str = "#e5484d";
pub const DONE_COLOR: &str = "#2fb35a";

pub enum Msg {
    Show,
    Status(String),
    Place(Rect),
    /// the connected client changed: new accent colour and title text
    Style(String, String),
    Ripple(i32, i32),
    End(String, String, u64),
    Pointer(i32, i32, PointerState),
    PointerTarget(Option<Rect>),
    PointerHide,
    PointerStyle(PointerStyle),
    /// overlay-demo only: open or close the panel without a click
    Expand(bool),
    /// overlay-demo only: print the visible windows' rectangles under this name
    Report(&'static str),
}

static TX: Mutex<Option<Sender<Msg>>> = Mutex::new(None);
static READY: AtomicBool = AtomicBool::new(false);
static THREAD: AtomicU32 = AtomicU32::new(0);
/// The latest voice UI state not yet drawn (latest wins).
static UI: Mutex<Option<UiState>> = Mutex::new(None);
static ON_ACTION: Mutex<Option<fn(UiAction)>> = Mutex::new(None);
/// overlay-demo shows the working state without a task.
static DEMO: AtomicBool = AtomicBool::new(false);

fn wake() {
    let id = THREAD.load(Ordering::Acquire);
    if id != 0 {
        unsafe {
            let _ = PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0));
        }
    }
}

fn send(m: Msg) {
    if let Some(tx) = TX.lock().unwrap().as_ref() {
        let _ = tx.send(m);
        wake();
    }
}

pub fn status(text: &str) {
    send(Msg::Status(text.to_string()));
}
pub fn show() {
    send(Msg::Show);
}
pub fn sync_monitor() {
    let mons = win::monitors();
    let i = win::follow(&mons);
    send(Msg::Place(mons[i].rect));
}
pub fn place(r: Rect) {
    send(Msg::Place(r));
}
pub fn ripple(x: i32, y: i32) {
    send(Msg::Ripple(x, y));
}
pub fn end(text: &str, color: &str) {
    end_for(text, color, 2000);
}
/// The ending banner, kept on screen for `ms` milliseconds.
pub fn end_for(text: &str, color: &str, ms: u64) {
    send(Msg::End(text.to_string(), color.to_string(), ms));
}
pub fn ready() -> bool {
    READY.load(Ordering::Relaxed)
}

pub fn accent() -> String {
    crate::client::accent()
}
/// The connected AI client changed: recolour the indicator and rename its title.
pub fn set_style(accent: &str, title: &str) {
    send(Msg::Style(accent.to_string(), title.to_string()));
}
pub fn string(key: &str, default: &str) -> String {
    crate::config().pointer(&format!("/strings/{key}")).and_then(|v| v.as_str()).unwrap_or(default).to_string()
}

pub fn start() {
    let (tx, rx) = mpsc::channel();
    *TX.lock().unwrap() = Some(tx);
    std::thread::Builder::new()
        .name("overlay".into())
        .spawn(move || {
            if let Err(e) = run(rx) {
                eprintln!("overlay: {e}");
            }
        })
        .expect("overlay thread");
}

/// Reload the user's cursor scheme from the registry (SPI_SETCURSORS). This server never changes
/// the system cursors any more; the call is run once at start-up to repair a system that an older
/// build (which swapped them for a blank cursor) left with invisible cursors.
pub fn restore_cursors() {
    unsafe {
        let _ = SystemParametersInfoW(SPI_SETCURSORS, 0, None, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0));
    }
}

/// `desktop-control --cursor-manager <pid>`: the watchdog of older builds. It is a no-op now apart
/// from reloading the cursor scheme, so a stale invocation can never leave anything hidden.
pub fn cursor_manager(_pid: u32) {
    restore_cursors();
}

// ---------- AI pointer and voice panel ----------

/// Move / show the AI pointer at a physical screen pixel. Never moves the system cursor.
pub fn pointer(x: i32, y: i32, state: PointerState) {
    send(Msg::Pointer(x, y, state));
}
/// Outline the intended target (physical pixels), or remove the outline.
pub fn pointer_target(rect: Option<Rect>) {
    send(Msg::PointerTarget(rect));
}
pub fn pointer_hide() {
    send(Msg::PointerHide);
}
pub fn set_pointer_style(s: PointerStyle) {
    send(Msg::PointerStyle(s));
}
/// Replace the whole voice panel state. Bursts coalesce: only the latest one is drawn.
pub fn ui(state: UiState) {
    let had = UI.lock().unwrap().replace(state).is_some();
    if !had {
        wake();
    }
}
/// The panel's buttons call `f` on the overlay thread. Until then, Stop raises the user's stop.
pub fn on_ui_action(f: fn(UiAction)) {
    *ON_ACTION.lock().unwrap() = Some(f);
}
fn act(a: UiAction) {
    let f = *ON_ACTION.lock().unwrap();
    match f {
        Some(f) => f(a),
        None if a == UiAction::Stop => crate::hooks::raise_stop(),
        None => {}
    }
}

// ---------- colours and drawing ----------

pub(crate) fn rgb(hex: &str) -> (u8, u8, u8) {
    let p = |i: usize| u8::from_str_radix(hex.get(i..i + 2).unwrap_or("00"), 16).unwrap_or(0);
    (p(1), p(3), p(5))
}
pub(crate) fn color(hex: &str, a: f32) -> D2D1_COLOR_F {
    let (r, g, b) = rgb(hex);
    D2D1_COLOR_F { r: r as f32 / 255.0, g: g as f32 / 255.0, b: b as f32 / 255.0, a }
}
fn v2(x: f32, y: f32) -> Vector2 {
    Vector2 { X: x, Y: y }
}
fn rectf(x: f32, y: f32, w: f32, h: f32) -> D2D_RECT_F {
    D2D_RECT_F { left: x, top: y, right: x + w, bottom: y + h }
}

/// Shared Direct2D / DirectWrite objects of the overlay thread.
pub(crate) struct Gfx {
    d2d: ID2D1Factory1,
    dwrite: IDWriteFactory,
}

/// The font sizes in use (DIPs); `true` = semi-bold.
#[derive(Clone, Copy)]
pub(crate) struct Font(pub f32, pub bool);

impl Gfx {
    fn new() -> windows::core::Result<Gfx> {
        let d2d: ID2D1Factory1 = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None)? };
        let dwrite: IDWriteFactory = unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED)? };
        Ok(Gfx { d2d, dwrite })
    }

    fn format(&self, f: Font, center: bool) -> windows::core::Result<IDWriteTextFormat> {
        unsafe {
            let t = self.dwrite.CreateTextFormat(
                h!("Segoe UI"),
                None,
                if f.1 { DWRITE_FONT_WEIGHT_SEMI_BOLD } else { DWRITE_FONT_WEIGHT_NORMAL },
                DWRITE_FONT_STYLE_NORMAL,
                DWRITE_FONT_STRETCH_NORMAL,
                f.0,
                h!("en-us"),
            )?;
            let _ = t.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER);
            let _ = t.SetTextAlignment(if center { DWRITE_TEXT_ALIGNMENT_CENTER } else { DWRITE_TEXT_ALIGNMENT_LEADING });
            let _ = t.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP);
            Ok(t)
        }
    }

    pub(crate) fn measure(&self, text: &str, font: Font) -> f32 {
        let Ok(format) = self.format(font, false) else { return 0.0 };
        unsafe {
            let wide: Vec<u16> = text.encode_utf16().collect();
            let Ok(layout) = self.dwrite.CreateTextLayout(&wide, &format, 8192.0, 256.0) else { return 0.0 };
            let mut m = DWRITE_TEXT_METRICS::default();
            let _ = layout.GetMetrics(&mut m);
            m.widthIncludingTrailingWhitespace
        }
    }
}

/// Drawing calls in DIPs on a surface.
pub(crate) struct Painter<'a> {
    gfx: &'a Gfx,
    rt: &'a ID2D1DCRenderTarget,
}

impl Painter<'_> {
    fn brush(&self, c: D2D1_COLOR_F) -> Option<ID2D1SolidColorBrush> {
        unsafe { self.rt.CreateSolidColorBrush(&c, None).ok() }
    }
    pub(crate) fn fill_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, c: D2D1_COLOR_F) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.FillRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rectf(x, y, w, h), radiusX: r, radiusY: r }, &b) }
        }
    }
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn stroke_round(&self, x: f32, y: f32, w: f32, h: f32, r: f32, width: f32, c: D2D1_COLOR_F) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.DrawRoundedRectangle(&D2D1_ROUNDED_RECT { rect: rectf(x, y, w, h), radiusX: r, radiusY: r }, &b, width, None) }
        }
    }
    pub(crate) fn dot(&self, cx: f32, cy: f32, r: f32, c: D2D1_COLOR_F) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.FillEllipse(&D2D1_ELLIPSE { point: v2(cx, cy), radiusX: r, radiusY: r }, &b) }
        }
    }
    pub(crate) fn ring(&self, cx: f32, cy: f32, r: f32, width: f32, c: D2D1_COLOR_F) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.DrawEllipse(&D2D1_ELLIPSE { point: v2(cx, cy), radiusX: r, radiusY: r }, &b, width, None) }
        }
    }
    pub(crate) fn line(&self, a: (f32, f32), z: (f32, f32), width: f32, c: D2D1_COLOR_F) {
        if let Some(b) = self.brush(c) {
            unsafe { self.rt.DrawLine(v2(a.0, a.1), v2(z.0, z.1), &b, width, None) }
        }
    }
    /// A polyline; `fill` closes and fills it, otherwise it is stroked with `width`.
    pub(crate) fn path(&self, pts: &[(f32, f32)], fill: bool, width: f32, c: D2D1_COLOR_F) {
        let Some(b) = self.brush(c) else { return };
        unsafe {
            let Ok(geo) = self.gfx.d2d.CreatePathGeometry() else { return };
            let Ok(sink) = geo.Open() else { return };
            let Some(first) = pts.first() else { return };
            sink.BeginFigure(v2(first.0, first.1), if fill { D2D1_FIGURE_BEGIN_FILLED } else { D2D1_FIGURE_BEGIN_HOLLOW });
            for p in &pts[1..] {
                sink.AddLine(v2(p.0, p.1));
            }
            sink.EndFigure(if fill { D2D1_FIGURE_END_CLOSED } else { D2D1_FIGURE_END_OPEN });
            if sink.Close().is_err() {
                return;
            }
            if fill {
                self.rt.FillGeometry(&geo, &b, None);
            } else {
                self.rt.DrawGeometry(&geo, &b, width, None);
            }
        }
    }
    /// One line of text, vertically centred in the box (clipped to it).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn text(&self, text: &str, font: Font, x: f32, y: f32, w: f32, h: f32, c: D2D1_COLOR_F, center: bool) {
        let (Some(b), Ok(format)) = (self.brush(c), self.gfx.format(font, center)) else { return };
        let wide: Vec<u16> = text.encode_utf16().collect();
        unsafe { self.rt.DrawText(&wide, &format, &rectf(x, y, w, h), &b, D2D1_DRAW_TEXT_OPTIONS_CLIP, DWRITE_MEASURING_MODE_NATURAL) }
    }
}

// ---------- layered windows ----------

/// A small per-pixel-alpha layered window: hidden until drawn, gone from the screen when hidden.
pub(crate) struct Surface {
    pub(crate) hwnd: HWND,
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    px: (i32, i32),
    rt: Option<ID2D1DCRenderTarget>,
    origin: Cell<(i32, i32)>,
    visible: bool,
}

/// Window class of the click-through pieces (the panel registers its own).
pub(crate) fn passive_class() -> PCWSTR {
    static NAME: OnceLock<HSTRING> = OnceLock::new();
    PCWSTR(NAME.get_or_init(|| register_class("ClaudeDesktopControlOverlay", Some(passive_proc))).as_ptr())
}

pub(crate) fn register_class(name: &str, proc: WNDPROC) -> HSTRING {
    let name = HSTRING::from(name);
    unsafe {
        let wc = WNDCLASSW {
            lpfnWndProc: proc,
            lpszClassName: PCWSTR(name.as_ptr()),
            hInstance: windows::Win32::System::LibraryLoader::GetModuleHandleW(None).unwrap_or_default().into(),
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        RegisterClassW(&wc);
    }
    name
}

unsafe extern "system" fn passive_proc(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    DefWindowProcW(h, m, w, l)
}

impl Surface {
    pub(crate) fn new(class: PCWSTR, click_through: bool) -> windows::core::Result<Surface> {
        let capturable = std::env::var("DESKTOP_CONTROL_CAPTURABLE").map(|v| v == "1").unwrap_or(false);
        let mut ex = WS_EX_LAYERED | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        if click_through {
            ex |= WS_EX_TRANSPARENT;
        }
        unsafe {
            // created hidden: see set_hidden
            let hwnd = CreateWindowExW(ex, class, PCWSTR::null(), WS_POPUP, 0, 0, 1, 1, None, None, None, None)?;
            if !capturable {
                let _ = SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE);
            }
            let dc = CreateCompatibleDC(None);
            Ok(Surface { hwnd, dc, bitmap: HBITMAP::default(), old: HGDIOBJ::default(), px: (0, 0), rt: None, origin: Cell::new((0, 0)), visible: false })
        }
    }

    fn resize(&mut self, w: i32, h: i32) -> windows::core::Result<()> {
        if self.px == (w, h) {
            return Ok(());
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER { biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32, biWidth: w, biHeight: -h, biPlanes: 1, biBitCount: 32, ..Default::default() },
            ..Default::default()
        };
        unsafe {
            let mut bits: *mut c_void = std::ptr::null_mut();
            let bitmap = CreateDIBSection(Some(self.dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)?;
            let previous = SelectObject(self.dc, bitmap.into());
            if self.bitmap.is_invalid() {
                self.old = previous;
            } else {
                let _ = DeleteObject(self.bitmap.into());
            }
            self.bitmap = bitmap;
        }
        self.px = (w, h);
        Ok(())
    }

    /// Draw `w` x `h` DIPs at `scale` with the window's top left at physical `origin`, then show it.
    pub(crate) fn draw(&mut self, gfx: &Gfx, origin: (i32, i32), w: f32, h: f32, scale: f32, alpha: f32, paint: impl FnOnce(&Painter)) -> windows::core::Result<()> {
        let (pw, ph) = ((w * scale).ceil().max(1.0) as i32, (h * scale).ceil().max(1.0) as i32);
        self.resize(pw, ph)?;
        let rt = match &self.rt {
            Some(rt) => rt.clone(),
            None => {
                let props = D2D1_RENDER_TARGET_PROPERTIES {
                    pixelFormat: D2D1_PIXEL_FORMAT { format: DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
                    ..Default::default()
                };
                let rt = unsafe { gfx.d2d.CreateDCRenderTarget(&props)? };
                self.rt = Some(rt.clone());
                rt
            }
        };
        unsafe {
            rt.BindDC(self.dc, &RECT { left: 0, top: 0, right: pw, bottom: ph })?;
            rt.SetDpi(96.0 * scale, 96.0 * scale);
            rt.BeginDraw();
            rt.Clear(Some(&D2D1_COLOR_F { r: 0.0, g: 0.0, b: 0.0, a: 0.0 }));
            rt.SetTextAntialiasMode(D2D1_TEXT_ANTIALIAS_MODE_GRAYSCALE); // ClearType needs an opaque background
            paint(&Painter { gfx, rt: &rt });
            if let Err(e) = rt.EndDraw(None, None) {
                self.rt = None; // device lost: rebuild on the next draw
                return Err(e);
            }
            let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: (alpha.clamp(0.0, 1.0) * 255.0) as u8, AlphaFormat: AC_SRC_ALPHA as u8 };
            UpdateLayeredWindow(
                self.hwnd,
                None,
                Some(&POINT { x: origin.0, y: origin.1 }),
                Some(&SIZE { cx: pw, cy: ph }),
                Some(self.dc),
                Some(&POINT::default()),
                COLORREF(0),
                Some(&blend),
                ULW_ALPHA,
            )?;
            self.origin.set(origin);
            if !self.visible {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                self.visible = true;
                self.raise();
            }
        }
        Ok(())
    }

    pub(crate) fn raise(&self) {
        unsafe {
            let _ = SetWindowPos(self.hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE);
        }
    }

    pub(crate) fn move_to(&self, x: i32, y: i32) {
        self.origin.set((x, y));
        unsafe {
            let _ = SetWindowPos(self.hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
        }
    }

    /// Unmap the window, not merely make it transparent: an idle overlay, even a capture-excluded
    /// one, can make older GDI screenshot tools (Lightshot, BitBlt) capture black.
    pub(crate) fn hide(&mut self) {
        if self.visible {
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.visible = false;
        }
    }

    pub(crate) fn visible(&self) -> bool {
        self.visible
    }

    /// The window's rectangle in physical pixels.
    pub(crate) fn rect(&self) -> Rect {
        let (left, top) = self.origin.get();
        Rect { left, top, width: self.px.0, height: self.px.1 }
    }

    pub(crate) fn report(&self, name: &str, phase: &str) {
        if !self.visible {
            return;
        }
        let r = self.rect();
        let mut affinity = 0u32;
        unsafe {
            let _ = GetWindowDisplayAffinity(self.hwnd, &mut affinity);
        }
        println!("rect {phase} {name} {} {} {} {} affinity={affinity}", r.left, r.top, r.width, r.height);
    }
}

impl Drop for Surface {
    fn drop(&mut self) {
        // surfaces are rebuilt when the display layout changes: never leave a stale window behind
        unsafe {
            let _ = DestroyWindow(self.hwnd);
            if !self.bitmap.is_invalid() {
                SelectObject(self.dc, self.old);
                let _ = DeleteObject(self.bitmap.into());
            }
            let _ = DeleteDC(self.dc);
        }
    }
}

// ---------- monitors ----------

/// The display layout the windows were built for: each monitor's rectangle and effective DPI.
/// A manual resolution or scale change alters it, and the windows are then rebuilt.
fn layout() -> Vec<(Rect, u32)> {
    win::monitors().iter().map(|m| (m.rect, monitor_dpi(HMONITOR(m.handle as *mut c_void)))).collect()
}

fn monitor_dpi(m: HMONITOR) -> u32 {
    let (mut x, mut y) = (96u32, 96u32);
    unsafe {
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
    }
    x
}

/// DPI scale (1.0 = 96 DPI) of the monitor at or nearest to a physical point.
pub(crate) fn scale_at(x: i32, y: i32) -> f32 {
    monitor_dpi(win::monitor_handle_at(x, y)) as f32 / 96.0
}

/// The work area (without the taskbar) of the monitor at or nearest to a point.
pub(crate) fn work_area(x: i32, y: i32) -> Rect {
    let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe {
        let _ = GetMonitorInfoW(win::monitor_handle_at(x, y), &mut info);
    }
    let r = info.rcWork;
    Rect { left: r.left, top: r.top, width: r.right - r.left, height: r.bottom - r.top }
}

// ---------- the overlay thread ----------

#[derive(PartialEq, Clone, Copy)]
pub(crate) enum Mode {
    Hidden,
    Working,
    Ending,
}

/// Everything on screen.
struct Screen {
    panel: Panel,
    pointers: Pointers,
}

impl Screen {
    fn new(accent: &str) -> windows::core::Result<Screen> {
        Ok(Screen { panel: Panel::new()?, pointers: Pointers::new(accent)? })
    }
}

fn run(rx: Receiver<Msg>) -> windows::core::Result<()> {
    let mut msg = MSG::default();
    unsafe {
        let _ = windows::Win32::System::Com::CoInitializeEx(None, windows::Win32::System::Com::COINIT_APARTMENTTHREADED);
        let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE); // create the queue before others post to it
        THREAD.store(GetCurrentThreadId(), Ordering::Release);
    }
    let gfx = Gfx::new().map_err(|e| { eprintln!("overlay: Gfx::new failed: {e}"); e })?;
    let mut accent = accent();
    let mut title_text = crate::client::using_text();
    let mut built_for = layout();
    let mut screen = Screen::new(&accent)?;
    READY.store(true, Ordering::Relaxed);

    let mut mode = Mode::Hidden;
    let mut placed = false; // the task's monitor is known
    let mut last_place: Option<Rect> = None;
    let mut status_text = "thinking…".to_string();
    let mut end_pill: Option<(String, String)> = None; // the banner shown while Ending
    let mut until = Instant::now();
    let mut last_poll = Instant::now();
    let mut stopped = false;
    loop {
        unsafe {
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        loop {
            let m = match rx.try_recv() {
                Ok(m) => m,
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Ok(()),
            };
            match m {
                Msg::Show => {
                    if mode == Mode::Hidden {
                        placed = false;
                    }
                    mode = Mode::Working;
                }
                Msg::Status(s) => status_text = s,
                Msg::Place(r) => {
                    // a panel the user dragged elsewhere stays there until the work moves
                    if last_place != Some(r) {
                        last_place = Some(r);
                        screen.panel.set_monitor(r);
                    }
                    placed = true;
                    if mode == Mode::Working {
                        screen.panel.raise();
                    }
                }
                Msg::Style(a, t) => {
                    accent = a;
                    title_text = t;
                    screen.pointers.set_accent(&accent);
                }
                Msg::Ripple(x, y) => {
                    screen.panel.dodge(x, y);
                    screen.pointers.ripple(x, y);
                }
                Msg::End(text, col, ms) => {
                    end_pill = Some((text.chars().take(90).collect(), col));
                    mode = Mode::Ending;
                    until = Instant::now() + Duration::from_millis(ms);
                    screen.pointers.hide();
                    screen.panel.raise();
                }
                Msg::Pointer(x, y, state) => {
                    screen.panel.dodge(x, y);
                    screen.pointers.point(&gfx, x, y, state);
                }
                Msg::PointerTarget(r) => screen.pointers.target(&gfx, r),
                Msg::PointerHide => screen.pointers.hide(),
                Msg::PointerStyle(s) => screen.pointers.set_style(&gfx, s),
                Msg::Expand(on) => screen.panel.set_expanded(on),
                Msg::Report(phase) => {
                    screen.panel.render(&gfx, &Task { mode, placed, status: &status_text, title: &title_text, banner: end_pill.as_ref(), stopped, accent: &accent });
                    screen.panel.surface.report("panel", phase);
                    screen.pointers.report(phase);
                    println!("phase {phase}");
                    let _ = std::io::Write::flush(&mut std::io::stdout());
                }
            }
        }
        if let Some(state) = UI.lock().unwrap().take() {
            screen.panel.set_state(state);
        }
        // clicks and drags on the panel
        for a in screen.panel.input() {
            act(a);
        }
        // idle / turn-ended bookkeeping (every 100 ms), like the Python indicator
        if last_poll.elapsed() >= Duration::from_millis(100) {
            last_poll = Instant::now();
            crate::hooks::poll_stop();
            // the user changed the resolution, scale or monitor set: rebuild the windows to fit
            let now_layout = layout();
            if now_layout != built_for && !now_layout.is_empty() {
                match Screen::new(&accent) {
                    Ok(mut fresh) => {
                        fresh.panel.carry_over(&screen.panel);
                        fresh.pointers.carry_over(&screen.pointers);
                        screen = fresh; // the old windows drop here
                        built_for = now_layout;
                        let mons = win::monitors();
                        let r = mons[win::follow(&mons).min(mons.len() - 1)].rect;
                        screen.panel.set_monitor(r);
                    }
                    // mid-change the display can refuse new windows: retry on the next tick
                    Err(e) => eprintln!("overlay: rebuild after display change failed: {e}"),
                }
            }
            if mode == Mode::Working && !DEMO.load(Ordering::Relaxed) {
                // the task is over when the turn ended (like finish) or after 30 s without a call
                if let Some(ended) = session::poll_end() {
                    if ended.reason == session::Reason::Idle {
                        mode = Mode::Hidden;
                        screen.pointers.hide();
                    }
                    // the switch back to VS Code can take a moment: off the overlay thread
                    let _ = std::thread::Builder::new().name("complete".into()).spawn(move || {
                        session::complete(ended, None);
                    });
                } else if !session::TASK.lock().unwrap().active {
                    // ended some other way (the user's stop): just hide
                    mode = Mode::Hidden;
                    screen.pointers.hide();
                    crate::capture::release();
                }
            } else if mode == Mode::Ending && Instant::now() > until {
                mode = Mode::Hidden;
                screen.pointers.hide();
            }
            stopped = crate::hooks::STOP.load(Ordering::Relaxed);
            screen.panel.expire();
        }
        screen.panel.render(&gfx, &Task { mode, placed, status: &status_text, title: &title_text, banner: end_pill.as_ref(), stopped, accent: &accent });
        screen.pointers.tick(&gfx);
        let wait = if screen.pointers.animating() { 10 } else { 100 };
        unsafe {
            MsgWaitForMultipleObjectsEx(None, wait, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
        }
    }
}

// ---------- overlay-demo ----------

/// `desktop-control.exe overlay-demo`: step through every state. Sends no input, starts no task and
/// never moves the cursor.
pub fn demo() {
    DEMO.store(true, Ordering::Relaxed);
    for _ in 0..100 {
        if ready() {
            break;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    if !ready() {
        eprintln!("overlay-demo: the overlay thread did not start");
        std::process::exit(1);
    }
    let wait = |ms| std::thread::sleep(Duration::from_millis(ms));
    // Report prints the rectangles; the pause after it leaves time to capture them
    let step = |name: &'static str, ms: u64| {
        wait(350);
        send(Msg::Report(name));
        wait(ms);
    };
    let mons = win::monitors();
    let m = mons[win::follow(&mons).min(mons.len() - 1)].rect;
    let (x, y) = (m.left + m.width / 2, m.top + m.height / 2);

    println!("phase hidden-start");
    wait(3000);
    status("Reading the screen…");
    show();
    place(m);
    step("status", 900);
    pointer_target(Some(Rect { left: x - 90, top: y - 30, width: 180, height: 60 }));
    pointer(x, y, PointerState::Preview);
    step("preview", 700);
    pointer(x + 40, y + 8, PointerState::Dispatched);
    ripple(x + 40, y + 8);
    wait(120);
    send(Msg::Report("ripple"));
    step("dispatched", 700);
    pointer(x + 40, y + 8, PointerState::Done);
    step("done", 700);
    set_pointer_style(PointerStyle { label: true, size: 36.0, ..PointerStyle::default() });
    pointer(x, y, PointerState::Failed);
    step("failed-label", 900);
    pointer_hide();
    end_for(STOPPED_TEXT, STOP_COLOR, 1200);
    step("banner", 900);
    let voice = UiState {
        visible: true,
        listening: true,
        thinking: true,
        level: 0.6,
        transcript: "open the quarterly report and check the totals on the second sheet".into(),
        partial: true,
        assistant: "Sure. I am opening the report now and will read the totals back to you once the sheet has loaded completely.".into(),
        task: "Checking the quarterly totals".into(),
        app: "Excel".into(),
        ..UiState::default()
    };
    ui(voice.clone());
    step("voice-collapsed", 900);
    send(Msg::Expand(true));
    step("voice-expanded", 900);
    ui(UiState { listening: true, thinking: true, executing: true, speaking: true, paused: true, mic_muted: true, speaker_muted: true, level: 0.0, partial: false, ..voice.clone() });
    step("voice-all-states", 900);
    send(Msg::Expand(false));
    ui(UiState { visible: true, error: "Voice host disconnected. Trying to reconnect…".into(), ..UiState::default() });
    step("voice-error", 900);
    println!("phase static-start");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    wait(5000);
    println!("phase static-end");
    ui(UiState::default());
    wait(500);
    println!("phase hidden-end");
    let _ = std::io::Write::flush(&mut std::io::stdout());
    wait(4000);
    println!("phase exit");
}
