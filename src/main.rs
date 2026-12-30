#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

slint::include_modules!();

mod blur;
mod capture;
mod clipboard;
mod config;
mod hotkey;
mod http;
mod shapes;
mod update;

use std::cell::RefCell;
use std::io::Write;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU32, Ordering};
use std::sync::Arc;
use std::time::Instant;

use blur::{BlurKind, BlurSpec};
use capture::Screenshot;
use config::{hotkey_label, Config, HotkeyCfg};
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use shapes::{dist, Point, RectF, ShapeData, ShapeKind, TextStyle};
use slint::{
    CloseRequestResponse, Color, ComponentHandle, Image, ModelRc, PhysicalPosition, PhysicalSize,
    Rgba8Pixel, SharedPixelBuffer, VecModel,
};
use windows::core::{PCWSTR, PWSTR};
use windows::Win32::Foundation::{COLORREF, GetLastError, ERROR_ALREADY_EXISTS, HWND, POINT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromPoint, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::System::Threading::{
    AttachThreadInput, CreateEventW, CreateMutexW, GetCurrentThreadId, OpenEventW, SetEvent,
    WaitForSingleObject, EVENT_MODIFY_STATE, INFINITE,
};
use windows::Win32::UI::Controls::Dialogs::{
    ChooseColorW, GetOpenFileNameW, GetSaveFileNameW, CHOOSECOLORW, CC_FULLOPEN, CC_RGBINIT, OFN_EXPLORER,
    OFN_FILEMUSTEXIST, OFN_NOCHANGEDIR, OFN_OVERWRITEPROMPT, OFN_PATHMUSTEXIST, OPENFILENAMEW,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{SetActiveWindow, SetFocus};
use windows::Win32::UI::WindowsAndMessaging::{
    BringWindowToTop, GetCursorPos, GetForegroundWindow, GetWindowLongPtrW,
    GetWindowThreadProcessId, IsWindow, SetForegroundWindow,
    SetWindowLongPtrW, SetWindowPos, GWL_EXSTYLE, HWND_TOPMOST,
    SWP_FRAMECHANGED, SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, WS_EX_APPWINDOW,
    WS_EX_TOOLWINDOW,
};

const TOOLBAR_H: f32 = 84.0;
const BTN: f32 = 64.0;
const COLOR_W: f32 = 224.0;
const HANDLE_W: f32 = 22.0;
const PAD: f32 = 10.0;
const GAP: f32 = 6.0;
const POPUP_GAP: f32 = 12.0;
const SETTINGS_CONTENT_H: f32 = 670.0;

static OVERLAY_HWND: AtomicIsize = AtomicIsize::new(0);
static CAPTURE_GEN: AtomicU32 = AtomicU32::new(0);
static MODAL_DIALOG_OPEN: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CaptureMode {
    Editor,
    Quick,
    Settings,
}

struct ModalDialogGuard;

impl ModalDialogGuard {
    fn new() -> Self {
        MODAL_DIALOG_OPEN.store(true, Ordering::SeqCst);
        Self
    }
}

impl Drop for ModalDialogGuard {
    fn drop(&mut self) {
        MODAL_DIALOG_OPEN.store(false, Ordering::SeqCst);
    }
}

/// The settings window is scaled 150/125 relative to the toolbar/popup scale,
/// so a 125% toolbar matches 150% settings.
const PANEL_TO_SETTINGS: f32 = 150.0 / 125.0;

/// Base UI scale configured by the slider; it is the scale of the settings window.
fn base_scale(cfg: &Config) -> f32 {
    cfg.ui_scale.clamp(0.5, 3.0)
}

/// Scale of the toolbar, its popups and selection decorations.
fn panel_scale(cfg: &Config) -> f32 {
    base_scale(cfg) / PANEL_TO_SETTINGS
}

const ICON_BRUSH: &[u8] = include_bytes!("../ui/icons/brush.png");
const ICON_TEXT: &[u8] = include_bytes!("../ui/icons/text.png");
const ICON_ERASER: &[u8] = include_bytes!("../ui/icons/eraser.png");
const ICON_TRASH: &[u8] = include_bytes!("../ui/icons/trash.png");
const ICON_UNDO: &[u8] = include_bytes!("../ui/icons/undo.png");
const ICON_REDO: &[u8] = include_bytes!("../ui/icons/redo.png");
const ICON_COPY: &[u8] = include_bytes!("../ui/icons/copy.png");
const ICON_SAVE: &[u8] = include_bytes!("../ui/icons/save.png");
const ICON_SETTINGS: &[u8] = include_bytes!("../ui/icons/settings.png");
const ICON_BLUR: &[u8] = include_bytes!("../ui/icons/blur.png");
const ICON_IMAGE: &[u8] = include_bytes!("../ui/icons/image.png");

fn icon_sources() -> &'static [image::RgbaImage; 11] {
    static SOURCES: std::sync::OnceLock<[image::RgbaImage; 11]> = std::sync::OnceLock::new();
    SOURCES.get_or_init(|| {
        let decode = |bytes: &[u8]| -> image::RgbaImage {
            image::load_from_memory(bytes)
                .map(|img| img.to_rgba8())
                .unwrap_or_else(|_| image::RgbaImage::new(1, 1))
        };
        [
            decode(ICON_BRUSH),
            decode(ICON_TEXT),
            decode(ICON_ERASER),
            decode(ICON_TRASH),
            decode(ICON_UNDO),
            decode(ICON_REDO),
            decode(ICON_COPY),
            decode(ICON_SAVE),
            decode(ICON_SETTINGS),
            decode(ICON_BLUR),
            decode(ICON_IMAGE),
        ]
    })
}

fn load_icon_images(ui: &AppWindow, scale: f32) {
    let size = (36.0 * scale).round().clamp(8.0, 256.0) as u32;
    let src = icon_sources();
    let make = |rgba: &image::RgbaImage| -> Image {
        let resized = image::imageops::resize(rgba, size, size, image::imageops::FilterType::Lanczos3);
        Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(resized.as_raw(), size, size))
    };
    ui.set_icon_brush(make(&src[0]));
    ui.set_icon_text(make(&src[1]));
    ui.set_icon_eraser(make(&src[2]));
    ui.set_icon_trash(make(&src[3]));
    ui.set_icon_undo(make(&src[4]));
    ui.set_icon_redo(make(&src[5]));
    ui.set_icon_copy(make(&src[6]));
    ui.set_icon_save(make(&src[7]));
    ui.set_icon_settings(make(&src[8]));
    ui.set_icon_blur(make(&src[9]));
    ui.set_icon_image(make(&src[10]));
}

thread_local! {
    static MAIN_CTX: RefCell<Option<(slint::Weak<AppWindow>, Rc<RefCell<AppState>>)>> = RefCell::new(None);
}

/// Called from the keyboard hook thread (never blocks): posts an event to the UI thread.
pub fn trigger_from_hook(kind: u8) {
    let _ = slint::invoke_from_event_loop(move || {
        MAIN_CTX.with(|ctx| {
            let borrowed = ctx.borrow();
            if let Some((ui_weak, state)) = borrowed.as_ref() {
                if let Some(ui) = ui_weak.upgrade() {
                    handle_hook_event(&ui, state, kind);
                }
            }
        });
    });
}

#[derive(Clone, Default)]
struct Doc {
    shapes: Vec<ShapeData>,
    blurs: Vec<BlurSpec>,
}

struct TextEdit {
    x: f32,
    y: f32,
    text: String,
}

struct AppState {
    cfg: Config,
    screenshot: Option<Screenshot>,
    doc: Doc,
    undo: Vec<Doc>,
    redo: Vec<Doc>,
    tool: i32,
    color: [u8; 4],
    brush_size: f32,
    state: i32,
    sel: RectF,
    drag_start: Option<Point>,
    drawing: Option<usize>,
    erasing: bool,
    editing_text: Option<TextEdit>,
    toolbar_drag_offset: Option<Point>,
    resizing: Option<usize>,
    screen_w: f32,
    screen_h: f32,
    popup: i32,
    settings_open: bool,
    settings_from_idle: bool,
    update_info: Option<update::UpdateInfo>,
    update_checking: bool,
    update_busy: bool,
    update_last_check: Option<Instant>,
    recording: i32,
    selected_image: Option<usize>,
    image_drag: Option<(usize, Point)>,
    image_resize: Option<(usize, Point, f32, f32, f32, f32)>,
    image_undo_pushed: bool,
    blur_drawing: Option<usize>,
    /// Anchor (press point) for rectangle-like drags (blur rect, rect/ellipse shapes),
    /// so normalizing the rect never loses the original corner while dragging up/left.
    draw_anchor: Option<Point>,
    blur_preview_levels: Vec<Image>,
    blur_preview_scale: f32,
    origin_x: i32,
    origin_y: i32,
    quick_mode: bool,
    erase_undo_pushed: bool,
    settings_monitor: (f32, f32, f32, f32),
    settings_h: f32,
    shown_at: Instant,
    toolbar_x: f32,
    toolbar_y: f32,
    toolbar_w: f32,
    applied_scale: f32,
}

impl AppState {
    fn new(cfg: Config) -> Self {
        let applied_scale = cfg.ui_scale;
        Self {
            color: cfg.color,
            brush_size: cfg.brush_size,
            tool: 0,
            cfg,
            screenshot: None,
            doc: Doc::default(),
            undo: Vec::new(),
            redo: Vec::new(),
            state: 0,
            sel: RectF::default(),
            drag_start: None,
            drawing: None,
            erasing: false,
            editing_text: None,
            toolbar_drag_offset: None,
            resizing: None,
            screen_w: 1920.0,
            screen_h: 1080.0,
            popup: 0,
            settings_open: false,
            settings_from_idle: false,
            update_info: None,
            update_checking: false,
            update_busy: false,
            update_last_check: None,
            recording: 0,
            selected_image: None,
            image_drag: None,
            image_resize: None,
            image_undo_pushed: false,
            blur_drawing: None,
            draw_anchor: None,
            blur_preview_levels: Vec::new(),
            blur_preview_scale: 0.0,
            origin_x: 0,
            origin_y: 0,
            quick_mode: false,
            erase_undo_pushed: false,
            settings_monitor: (0.0, 0.0, 1920.0, 1040.0),
            settings_h: SETTINGS_CONTENT_H,
            shown_at: Instant::now(),
            toolbar_x: 20.0,
            toolbar_y: 20.0,
            toolbar_w: 972.0,
            applied_scale,
        }
    }
}

fn log(msg: &str) {
    let dir = std::env::temp_dir().join("SnippingT");
    let _ = std::fs::create_dir_all(&dir);
    let path = dir.join("debug.log");
    let big = std::fs::metadata(&path).map(|m| m.len() > 512 * 1024).unwrap_or(false);
    let mut opts = std::fs::OpenOptions::new();
    opts.create(true).write(true);
    if big {
        opts.truncate(true);
    } else {
        opts.append(true);
    }
    if let Ok(mut f) = opts.open(&path) {
        let _ = writeln!(f, "{} {}", chrono::Local::now().format("%H:%M:%S%.3f"), msg);
    }
}

// ---------------------------------------------------------------------------
// Win32 window / monitor helpers
// ---------------------------------------------------------------------------

fn current_hwnd() -> HWND {
    let cached = OVERLAY_HWND.load(Ordering::SeqCst);
    if cached != 0 {
        let h = HWND(cached as *mut core::ffi::c_void);
        unsafe {
            if IsWindow(Some(h)).as_bool() {
                return h;
            }
        }
    }
    HWND::default()
}

fn refresh_own_hwnd(ui: &AppWindow) -> HWND {
    let wh = ui.window().window_handle();
    if let Ok(raw) = wh.window_handle() {
        if let RawWindowHandle::Win32(w32) = raw.as_raw() {
            let h = HWND(w32.hwnd.get() as *mut core::ffi::c_void);
            OVERLAY_HWND.store(h.0 as isize, Ordering::SeqCst);
            return h;
        }
    }
    current_hwnd()
}

unsafe fn force_foreground(hwnd: HWND) {
    if hwnd.0 as isize == 0 || !IsWindow(Some(hwnd)).as_bool() {
        return;
    }
    let cur_tid = GetCurrentThreadId();
    let attach_step = |fg: HWND| -> bool {
        if fg.0 as isize == 0 {
            return false;
        }
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let attached = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let _ = SetWindowPos(hwnd, Some(HWND_TOPMOST), 0, 0, 0, 0, SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW);
        let _ = BringWindowToTop(hwnd);
        let _ = SetActiveWindow(hwnd);
        let ok = SetForegroundWindow(hwnd).as_bool();
        let _ = SetFocus(Some(hwnd));
        if attached {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
        ok
    };

    let fg = GetForegroundWindow();
    if fg == hwnd || (attach_step(fg) && GetForegroundWindow() == hwnd) {
        return;
    }

    // Windows foreground-lock workaround: simulate a harmless F24 key press via SendInput so
    // our thread becomes the last input sender and earns the right to set foreground.
    // F24 is not bound by apps or system menus and uses our OWN_INJECT_MAGIC tag so our LL
    // keyboard hook ignores it.
    let inp = [windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
        r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_KEYBOARD,
        Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            ki: windows::Win32::UI::Input::KeyboardAndMouse::KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0x87), // VK_F24
                wScan: 0,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYBD_EVENT_FLAGS(0),
                time: 0,
                dwExtraInfo: 0x534E_4950,
            },
        },
    }, windows::Win32::UI::Input::KeyboardAndMouse::INPUT {
        r#type: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_KEYBOARD,
        Anonymous: windows::Win32::UI::Input::KeyboardAndMouse::INPUT_0 {
            ki: windows::Win32::UI::Input::KeyboardAndMouse::KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(0x87),
                wScan: 0,
                dwFlags: windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP,
                time: 0,
                dwExtraInfo: 0x534E_4950,
            },
        },
    }];
    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SendInput(&inp, std::mem::size_of::<windows::Win32::UI::Input::KeyboardAndMouse::INPUT>() as i32);
    attach_step(GetForegroundWindow());
    if GetForegroundWindow() != hwnd {
        windows::Win32::UI::WindowsAndMessaging::SwitchToThisWindow(hwnd, true);
    }
}

fn monitor_work_screen(x: i32, y: i32) -> (f32, f32, f32, f32) {
    unsafe {
        let pt = POINT { x, y };
        let hmon = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let r = mi.rcWork;
            return (r.left as f32, r.top as f32, (r.right - r.left).max(1) as f32, (r.bottom - r.top).max(1) as f32);
        }
    }
    (0.0, 0.0, 1920.0, 1040.0)
}

/// Work area (excluding taskbar) of the monitor containing local point (lx, ly),
/// converted to overlay-local pixel coordinates.
fn local_work_area(st: &AppState, lx: f32, ly: f32) -> (f32, f32, f32, f32) {
    let sx = (lx + st.origin_x as f32).round() as i32;
    let sy = (ly + st.origin_y as f32).round() as i32;
    let (mx, my, mw, mh) = monitor_work_screen(sx, sy);
    (mx - st.origin_x as f32, my - st.origin_y as f32, mw, mh)
}

fn cursor_local_point(st: &AppState) -> Point {
    let mut pt = POINT::default();
    if unsafe { GetCursorPos(&mut pt) }.is_ok() {
        Point::new(pt.x as f32 - st.origin_x as f32, pt.y as f32 - st.origin_y as f32)
    } else {
        Point::new(st.origin_x as f32, st.origin_y as f32)
    }
}

fn to_slint_color(c: [u8; 4]) -> Color {
    Color::from_argb_u8(c[3], c[0], c[1], c[2])
}

fn norm_rect(a: Point, b: Point) -> RectF {
    RectF {
        x: a.x.min(b.x),
        y: a.y.min(b.y),
        w: (b.x - a.x).abs(),
        h: (b.y - a.y).abs(),
    }
}

fn clamp_rect(r: RectF, w: f32, h: f32) -> RectF {
    let x = r.x.clamp(0.0, w);
    let y = r.y.clamp(0.0, h);
    RectF {
        x,
        y,
        w: r.w.min(w - x),
        h: r.h.min(h - y),
    }
}

fn push_undo(st: &mut AppState) {
    let prev = st.doc.clone();
    st.undo.push(prev);
    st.redo.clear();
}

// ---------------------------------------------------------------------------
// Layout helpers
// ---------------------------------------------------------------------------

fn layout(cfg: &Config) -> (f32, Vec<(&'static str, f32, f32)>) {
    let mut items: Vec<(&'static str, f32, f32)> = Vec::new();
    let mut x = PAD;
    let mut first = true;
    let mut add = |id: &'static str, w: f32| {
        if !first {
            x += GAP;
        }
        items.push((id, x, w));
        x += w;
        first = false;
    };
    if !cfg.fixed_top_center {
        add("handle", HANDLE_W);
    }
    if !cfg.is_hidden("brush") {
        add("brush", BTN);
    }
    if !cfg.is_hidden("text") {
        add("text", BTN);
    }
    if !cfg.is_hidden("eraser") {
        add("eraser", BTN);
    }
    if !cfg.is_hidden("shapes") {
        add("shapes", BTN);
    }
    if !cfg.is_hidden("blur") {
        add("blur", BTN);
    }
    if !cfg.is_hidden("image") {
        add("image", BTN);
    }
    if !cfg.is_hidden("trash") {
        add("trash", BTN);
    }
    if !cfg.is_hidden("color") {
        add("color", COLOR_W);
    }
    if !cfg.is_hidden("undo") {
        add("undo", BTN);
    }
    if !cfg.is_hidden("redo") {
        add("redo", BTN);
    }
    if !cfg.is_hidden("copy") {
        add("copy", BTN);
    }
    if !cfg.is_hidden("save") {
        add("save", BTN);
    }
    if !cfg.is_hidden("settings") {
        add("settings", BTN);
    }
    (x + PAD, items)
}

fn popup_size(popup: i32) -> (f32, f32) {
    match popup {
        1 => (290.0, 196.0),
        2 => (300.0, 218.0),
        3 => (300.0, 256.0),
        4 => (300.0, 170.0),
        5 => (384.0, 356.0),
        _ => (0.0, 0.0),
    }
}

fn popup_anchor_id(popup: i32) -> &'static str {
    match popup {
        1 => "color",
        2 => "shapes",
        3 => "blur",
        4 => "image",
        5 => "text",
        _ => "",
    }
}

fn sync_toolbar_props(ui: &AppWindow, st: &AppState) {
    ui.set_toolbar_x(st.toolbar_x);
    ui.set_toolbar_y(st.toolbar_y);
    ui.set_toolbar_w(st.toolbar_w);
    ui.set_tooltip_above(st.toolbar_y > st.screen_h / 2.0);
}

fn sync_popup(ui: &AppWindow, st: &AppState) {
    ui.set_popup(st.popup);
    if st.popup == 0 {
        return;
    }
    let scale = panel_scale(&st.cfg);
    let (lw, lh) = popup_size(st.popup);
    let pw = lw * scale;
    let ph = lh * scale;
    let (_, items) = layout(&st.cfg);
    let id = popup_anchor_id(st.popup);
    let (bx, bw) = items
        .iter()
        .find(|(i, _, _)| *i == id)
        .map(|(_, x, w)| (*x, *w))
        .unwrap_or((0.0, BTN));
    let (wx, wy, ww, wh) = local_work_area(st, st.toolbar_x + st.toolbar_w / 2.0, st.toolbar_y + TOOLBAR_H * scale / 2.0);
    let anchor_cx = st.toolbar_x + (bx + bw / 2.0) * scale;
    let px = (anchor_cx - pw / 2.0).clamp(wx + 8.0, (wx + ww - pw - 8.0).max(wx + 8.0));
    let gap = POPUP_GAP * scale;
    let above = st.toolbar_y - wy >= ph + gap + 8.0;
    let py = if above {
        (st.toolbar_y - ph - gap).max(wy + 8.0)
    } else {
        (st.toolbar_y + TOOLBAR_H * scale + gap).min((wy + wh - ph - 8.0).max(wy + 8.0))
    };
    ui.set_popup_x(px);
    ui.set_popup_y(py);
}

fn place_toolbar_for_selection(ui: &AppWindow, st: &mut AppState) {
    if st.quick_mode {
        return;
    }
    let scale = panel_scale(&st.cfg);
    let (lw, _) = layout(&st.cfg);
    let tw = lw * scale;
    let th = TOOLBAR_H * scale;
    st.toolbar_w = tw;
    let anchor = if st.sel.w > 0.0 {
        Point::new(st.sel.x + st.sel.w / 2.0, st.sel.y + st.sel.h / 2.0)
    } else {
        cursor_local_point(st)
    };
    let (wx, wy, ww, wh) = local_work_area(st, anchor.x, anchor.y);
    if st.cfg.fixed_top_center {
        st.toolbar_x = (wx + (ww - tw) / 2.0).clamp(wx + 8.0, (wx + ww - tw - 8.0).max(wx + 8.0));
        st.toolbar_y = wy + 12.0 * scale;
    } else {
        let tx = st.sel.x.clamp(wx + 8.0, (wx + ww - tw - 8.0).max(wx + 8.0));
        let mut ty = if st.sel.y - wy > 110.0 * scale {
            st.sel.y - 96.0 * scale
        } else {
            st.sel.y + st.sel.h + 10.0 * scale
        };
        ty = ty.clamp(wy + 8.0, (wy + wh - th - 8.0).max(wy + 8.0));
        st.toolbar_x = tx;
        st.toolbar_y = ty;
    }
    sync_toolbar_props(ui, st);
    sync_popup(ui, st);
}

fn clamp_toolbar(ui: &AppWindow, st: &mut AppState) {
    if st.quick_mode {
        return;
    }
    let scale = panel_scale(&st.cfg);
    let (lw, _) = layout(&st.cfg);
    let tw = lw * scale;
    let th = TOOLBAR_H * scale;
    st.toolbar_w = tw;
    let (wx, wy, ww, wh) = local_work_area(st, st.toolbar_x + tw / 2.0, st.toolbar_y + th / 2.0);
    if st.cfg.fixed_top_center {
        st.toolbar_x = (wx + (ww - tw) / 2.0).clamp(wx + 8.0, (wx + ww - tw - 8.0).max(wx + 8.0));
        st.toolbar_y = wy + 12.0 * scale;
    } else {
        st.toolbar_x = st.toolbar_x.clamp(wx + 8.0, (wx + ww - tw - 8.0).max(wx + 8.0));
        st.toolbar_y = st.toolbar_y.clamp(wy + 8.0, (wy + wh - th - 8.0).max(wy + 8.0));
    }
    sync_toolbar_props(ui, st);
    sync_popup(ui, st);
}

// ---------------------------------------------------------------------------
// UI sync
// ---------------------------------------------------------------------------

fn sync_selection(ui: &AppWindow, st: &AppState) {
    ui.set_sel_x(st.sel.x);
    ui.set_sel_y(st.sel.y);
    ui.set_sel_w(st.sel.w);
    ui.set_sel_h(st.sel.h);
    if st.sel.w > 0.0 && st.sel.h > 0.0 {
        ui.set_sel_size_label(format!("{} × {}", st.sel.w.round() as i32, st.sel.h.round() as i32).into());
        let r = (16.0 * panel_scale(&st.cfg)).min(st.sel.w * 0.5).min(st.sel.h * 0.5);
        let w = st.sel.w;
        let h = st.sel.h;
        let k = 0.5523_f32;
        let rk = r * k;
        let o = 3.0_f32;
        let border = format!(
            "M {a:.2} {o:.2} L {b:.2} {o:.2} C {c1:.2} {o:.2} {wr:.2} {c2:.2} {wr:.2} {a:.2} \
             L {wr:.2} {d:.2} C {wr:.2} {e1:.2} {f1:.2} {hb:.2} {b:.2} {hb:.2} \
             L {a:.2} {hb:.2} C {g1:.2} {hb:.2} {o:.2} {e2:.2} {o:.2} {d:.2} \
             L {o:.2} {a:.2} C {o:.2} {c3:.2} {g2:.2} {o:.2} {a:.2} {o:.2} Z",
            o = o,
            a = o + r,
            b = o + w - r,
            wr = o + w,
            hb = o + h,
            d = o + h - r,
            c1 = o + w - r + rk,
            c2 = o + r - rk,
            c3 = o + r - rk,
            e1 = o + h - r + rk,
            e2 = o + h - r + rk,
            f1 = o + w - r + rk,
            g1 = o + r - rk,
            g2 = o + r - rk,
        );
        ui.set_sel_border_commands(border.into());
        let x0 = w - r;
        let y0 = h - r;
        let corners = format!(
            "M 0 0 L {r:.2} 0 C {r1:.2} 0 0 {r1:.2} 0 {r:.2} Z \
             M {x0:.2} 0 L {w:.2} 0 L {w:.2} {r:.2} C {w:.2} {r1:.2} {x1:.2} 0 {x0:.2} 0 Z \
             M {x0:.2} {y0:.2} L {w:.2} {y0:.2} L {w:.2} {h:.2} L {x0:.2} {h:.2} C {x0:.2} {y1:.2} {x1:.2} {y0:.2} {w:.2} {y0:.2} Z \
             M 0 {y0:.2} L {r:.2} {y0:.2} L {r:.2} {h:.2} C {r1:.2} {h:.2} 0 {y1:.2} 0 {y0:.2} Z",
            r = r,
            r1 = r - rk,
            w = w,
            h = h,
            x0 = x0,
            x1 = x0 + rk,
            y0 = y0,
            y1 = y0 + rk,
        );
        ui.set_sel_corner_commands(corners.into());
    } else {
        ui.set_sel_border_commands("".into());
        ui.set_sel_corner_commands("".into());
        ui.set_sel_size_label("".into());
    }
}

fn sync_shapes(ui: &AppWindow, st: &AppState) {
    let list: Vec<Shape> = st
        .doc
        .shapes
        .iter()
        .enumerate()
        .map(|(idx, s)| {
            let mut x = 0.0;
            let mut y = 0.0;
            let mut w = 0.0;
            let mut h = 0.0;
            let mut text = String::new();
            let mut font_size = 0.0;
            let mut font_family = String::new();
            let mut bold = false;
            let mut italic = false;
            let mut underline = false;
            let mut strike = false;
            let mut image = Image::default();
            let mut path = String::new();
            let mut selected = false;
            match &s.kind {
                ShapeKind::Brush { .. } => {
                    path = s.path_commands(Point::new(0.0, 0.0));
                }
                ShapeKind::Rect { x: rx, y: ry, w: rw, h: rh } => {
                    x = *rx;
                    y = *ry;
                    w = *rw;
                    h = *rh;
                    path = s.path_commands(Point::new(0.0, 0.0));
                }
                ShapeKind::Ellipse { x: rx, y: ry, w: rw, h: rh } => {
                    x = *rx;
                    y = *ry;
                    w = *rw;
                    h = *rh;
                    path = s.path_commands(Point::new(0.0, 0.0));
                }
                ShapeKind::Arrow { x1, y1, x2, y2, .. } => {
                    x = *x1;
                    y = *y1;
                    w = (*x2 - *x1).abs();
                    h = (*y2 - *y1).abs();
                    path = s.path_commands(Point::new(0.0, 0.0));
                }
                ShapeKind::Text { x: tx, y: ty, text: t, font_size: fs, style } => {
                    x = *tx;
                    y = *ty;
                    text = t.clone();
                    font_size = *fs;
                    font_family = style.family.clone();
                    bold = style.bold;
                    italic = style.italic;
                    underline = style.underline;
                    strike = style.strike;
                    w = shapes::text_width(t, *fs, style);
                    h = fs * 1.25;
                }
                ShapeKind::Image { x: ix, y: iy, w: iw, h: ih, .. } => {
                    x = *ix;
                    y = *iy;
                    w = *iw;
                    h = *ih;
                    image = s.image_handle.clone().unwrap_or_default();
                    selected = st.selected_image == Some(idx) && st.tool == 7;
                }
            }
            Shape {
                kind: s.kind_id(),
                x,
                y,
                w,
                h,
                color: to_slint_color(s.color),
                stroke_width: s.stroke_width,
                path: path.into(),
                text: text.into(),
                font_size,
                font_family: font_family.into(),
                bold,
                italic,
                underline,
                strike,
                image,
                selected,
            }
        })
        .collect();
    ui.set_shapes(ModelRc::new(VecModel::from(list)));
    ui.set_can_undo(!st.undo.is_empty());
    ui.set_can_redo(!st.redo.is_empty());
    let mut sel_img: Option<(f32, f32, f32, f32)> = None;
    if st.tool == 7 {
        if let Some(idx) = st.selected_image {
            if let Some(ShapeData { kind: ShapeKind::Image { x, y, w, h, .. }, .. }) = st.doc.shapes.get(idx) {
                sel_img = Some((*x, *y, *w, *h));
            }
        }
    }
    ui.set_has_sel_img(sel_img.is_some());
    if let Some((x, y, w, h)) = sel_img {
        ui.set_sel_img_x(x);
        ui.set_sel_img_y(y);
        ui.set_sel_img_w(w);
        ui.set_sel_img_h(h);
    }
}

fn sync_blurs(ui: &AppWindow, st: &AppState) {
    let list: Vec<BlurView> = st
        .doc
        .blurs
        .iter()
        .filter_map(|b| {
            let r = b.render.as_ref()?;
            let img = b.slint_image.clone()?;
            Some(BlurView { x: r.x, y: r.y, w: r.w as f32, h: r.h as f32, image: img })
        })
        .collect();
    ui.set_blurs(ModelRc::new(VecModel::from(list)));
}

fn sync_live_blur(ui: &AppWindow, st: &AppState) {
    if let Some(idx) = st.blur_drawing {
        if let Some(spec) = st.doc.blurs.get(idx) {
            match &spec.kind {
                BlurKind::Rect { x, y, w, h } => {
                    ui.set_live_blur_kind(1);
                    ui.set_live_blur_x(*x);
                    ui.set_live_blur_y(*y);
                    ui.set_live_blur_w(*w);
                    ui.set_live_blur_h(*h);
                    return;
                }
                BlurKind::Brush { points, .. } => {
                    let mut s = String::new();
                    if let Some(p0) = points.first() {
                        s.push_str(&format!("M {:.2} {:.2}", p0.x, p0.y));
                        if points.len() == 1 {
                            s.push_str(&format!(" L {:.2} {:.2}", p0.x + 0.1, p0.y));
                        } else {
                            for p in &points[1..] {
                                s.push_str(&format!(" L {:.2} {:.2}", p.x, p.y));
                            }
                        }
                    }
                    ui.set_live_blur_kind(2);
                    ui.set_live_blur_path(s.into());
                    return;
                }
            }
        }
    }
    ui.set_live_blur_kind(0);
}

fn sync_visibility(ui: &AppWindow, st: &AppState) {
    let c = &st.cfg;
    ui.set_show_brush(!c.is_hidden("brush"));
    ui.set_show_text(!c.is_hidden("text"));
    ui.set_show_eraser(!c.is_hidden("eraser"));
    ui.set_show_shapes(!c.is_hidden("shapes"));
    ui.set_show_blur(!c.is_hidden("blur"));
    ui.set_show_image(!c.is_hidden("image"));
    ui.set_show_trash(!c.is_hidden("trash"));
    ui.set_show_color(!c.is_hidden("color"));
    ui.set_show_undo(!c.is_hidden("undo"));
    ui.set_show_redo(!c.is_hidden("redo"));
    ui.set_show_copy(!c.is_hidden("copy"));
    ui.set_show_save(!c.is_hidden("save"));
    ui.set_show_settings(!c.is_hidden("settings"));
}

fn sync_style_props(ui: &AppWindow, st: &AppState) {
    let cfg = &st.cfg;
    ui.set_tool(st.tool);
    ui.set_current_color(to_slint_color(st.color));
    ui.set_brush_size(st.brush_size);
    ui.set_color_opacity((st.color[3] as f32 / 255.0 * 100.0).round());
    ui.set_shape_tool(cfg.shape_tool);
    ui.set_shape_dash(cfg.shape_dash);
    ui.set_arrow_double(cfg.arrow_double);
    ui.set_shape_preview_path(
        shapes::preview_path_commands(cfg.shape_tool, cfg.shape_dash, cfg.arrow_double, 280.0, 66.0).into(),
    );
    ui.set_blur_mode(cfg.blur_mode);
    ui.set_blur_radius(cfg.blur_radius);
    ui.set_blur_radius_label(format!("{} px", cfg.blur_radius.round() as i32).into());
    ui.set_text_font(cfg.text_font.clone().into());
    ui.set_text_bold(cfg.text_bold);
    ui.set_text_italic(cfg.text_italic);
    ui.set_text_underline(cfg.text_underline);
    ui.set_text_strike(cfg.text_strike);
    ui.set_text_size(cfg.text_size);
    ui.set_text_size_label(format!("{} px", cfg.text_size.round() as i32).into());
    let style = TextStyle {
        family: cfg.text_font.clone(),
        bold: cfg.text_bold,
        italic: cfg.text_italic,
        underline: cfg.text_underline,
        strike: cfg.text_strike,
    };
    let preview_size = cfg.text_size.min(64.0);
    ui.set_text_preview_w(shapes::text_width("Snipping.T", preview_size, &style));
    let recent: Vec<Color> = cfg.recent_colors.iter().map(|c| to_slint_color(*c)).collect();
    ui.set_recent_colors(ModelRc::new(VecModel::from(recent)));
    if !st.blur_preview_levels.is_empty() {
        let idx = (((cfg.blur_radius - 5.0) / 5.0).round() as i32).clamp(0, 19) as usize;
        ui.set_blur_preview(st.blur_preview_levels[idx].clone());
    }
    ui.set_always_visible(cfg.always_visible);
    ui.set_fixed_top_center(cfg.fixed_top_center);
    ui.set_capture_hotkey_label(hotkey_label(&cfg.hotkey).into());
    ui.set_quick_hotkey_label(hotkey_label(&cfg.quick_hotkey).into());
    ui.set_settings_hotkey_label(hotkey_label(&cfg.settings_hotkey).into());
    ui.set_recording(st.recording);
    ui.set_settings_open(st.settings_open);
    ui.set_ui_scale_percent((cfg.ui_scale * 100.0).round());
    ui.set_ui_scale_label(format!("{}%", (cfg.ui_scale * 100.0).round() as i32).into());
    sync_visibility(ui, st);
}

fn sync_settings(ui: &AppWindow, st: &AppState) {
    ui.set_capture_hotkey_label(hotkey_label(&st.cfg.hotkey).into());
    ui.set_quick_hotkey_label(hotkey_label(&st.cfg.quick_hotkey).into());
    ui.set_settings_hotkey_label(hotkey_label(&st.cfg.settings_hotkey).into());
    ui.set_recording(st.recording);
    ui.set_always_visible(st.cfg.always_visible);
    ui.set_fixed_top_center(st.cfg.fixed_top_center);
    ui.set_ui_scale_percent((st.cfg.ui_scale * 100.0).round());
    ui.set_ui_scale_label(format!("{}%", (st.cfg.ui_scale * 100.0).round() as i32).into());
    sync_visibility(ui, st);
}

fn load_blur_preview(ui: &AppWindow, st: &mut AppState) {
    let scale = panel_scale(&st.cfg);
    let tw = (blur::PREVIEW_W as f32 * scale).round().clamp(1.0, 2048.0) as u32;
    let th = (blur::PREVIEW_H as f32 * scale).round().clamp(1.0, 2048.0) as u32;
    let Some((w, h, rgba)) = blur::load_crab_preview_sized(tw, th) else {
        return;
    };
    let levels = blur::make_preview_levels(&rgba, w, h);
    let mut out = Vec::new();
    for lv in levels {
        out.push(Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&lv, w, h)));
    }
    if !out.is_empty() {
        ui.set_blur_preview(out[0].clone());
    }
    st.blur_preview_levels = out;
    st.blur_preview_scale = scale;
}

fn compute_settings_placement(work: (f32, f32, f32, f32), scale: f32, content_h: f32) -> (f32, f32, f32) {
    let sw = 640.0 * scale;
    let (wx, wy, ww, wh) = work;
    let sh_px = (content_h * scale).min((wh - 24.0).max(240.0));
    let logical_h = sh_px / scale;
    let sx = (wx + (ww - sw) / 2.0).clamp(wx + 8.0, (wx + ww - sw - 8.0).max(wx + 8.0));
    let sy = (wy + (wh - sh_px) / 2.0).max(wy + 8.0);
    (sx, sy, logical_h)
}

fn place_settings(ui: &AppWindow, st: &mut AppState) {
    let scale = base_scale(&st.cfg);
    let (sx, sy, logical_h) = compute_settings_placement(st.settings_monitor, scale, SETTINGS_CONTENT_H);
    st.settings_h = logical_h;
    ui.set_settings_x(sx);
    ui.set_settings_y(sy);
    ui.set_settings_h(logical_h);
}

fn place_hint(ui: &AppWindow, st: &AppState) {
    let cp = cursor_local_point(st);
    let (wx, wy, ww, _) = local_work_area(st, cp.x, cp.y);
    let scale = panel_scale(&st.cfg);
    let hw = 660.0 * scale;
    let hx = (wx + (ww - hw) / 2.0).clamp(wx + 8.0, (wx + ww - hw - 8.0).max(wx + 8.0));
    ui.set_hint_x(hx);
    ui.set_hint_y(wy + 24.0);
}

fn apply_ui_scale(ui: &AppWindow, st: &mut AppState) {
    let scale = base_scale(&st.cfg);
    let panel = panel_scale(&st.cfg);
    st.applied_scale = scale;
    ui.global::<UiScale>().set_panel(panel);
    ui.global::<UiScale>().set_settings(scale);
    load_icon_images(ui, panel);
    if st.popup == 3 || st.blur_preview_levels.is_empty() {
        refresh_crab_if_needed(ui, st);
    }
    clamp_toolbar(ui, st);
    if st.settings_open {
        place_settings(ui, st);
    }
    sync_selection(ui, st);
    sync_popup(ui, st);
    sync_style_props(ui, st);
}

fn refresh_crab_if_needed(ui: &AppWindow, st: &mut AppState) {
    if st.blur_preview_levels.is_empty() || (st.blur_preview_scale - panel_scale(&st.cfg)).abs() > 0.001 {
        load_blur_preview(ui, st);
    }
}

fn apply_config_to_state(st: &mut AppState) {
    st.color = st.cfg.color;
    st.brush_size = st.cfg.brush_size;
    st.tool = 0;
}

// ---------------------------------------------------------------------------
// Text editing
// ---------------------------------------------------------------------------

fn start_text_edit(ui: &AppWindow, st: &mut AppState, p: Point) {
    let font_size = st.cfg.text_size;
    let edit_w = (st.sel.x + st.sel.w - p.x).clamp(190.0, 420.0);
    let edit_x = if p.x + edit_w > st.sel.x + st.sel.w {
        (st.sel.x + st.sel.w - edit_w).max(st.sel.x)
    } else {
        p.x
    };
    let edit_h = font_size * 1.35 + 14.0;
    st.editing_text = Some(TextEdit { x: edit_x, y: p.y, text: String::new() });
    ui.set_editing_text(true);
    ui.set_text_edit("".into());
    ui.set_edit_x(edit_x);
    ui.set_edit_y(p.y);
    ui.set_edit_w(edit_w);
    ui.set_edit_h(edit_h);
    ui.set_edit_font_size(font_size);
    ui.set_edit_font_family(st.cfg.text_font.clone().into());
    ui.set_edit_bold(st.cfg.text_bold);
    ui.set_edit_italic(st.cfg.text_italic);
    ui.invoke_focus_text_input();
}

fn cancel_text(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    {
        let mut st = state.borrow_mut();
        st.editing_text = None;
        ui.set_editing_text(false);
        ui.set_text_edit("".into());
    }
    ui.invoke_focus_overlay();
}

fn commit_text(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let mut st = state.borrow_mut();
    let Some(edit) = st.editing_text.take() else {
        ui.invoke_focus_overlay();
        return;
    };
    ui.set_editing_text(false);
    ui.set_text_edit("".into());
    let text = edit.text.trim_end().to_string();
    if !text.is_empty() {
        let prev = st.doc.clone();
        st.undo.push(prev);
        st.redo.clear();
        let color = st.color;
        let style = TextStyle {
            family: st.cfg.text_font.clone(),
            bold: st.cfg.text_bold,
            italic: st.cfg.text_italic,
            underline: st.cfg.text_underline,
            strike: st.cfg.text_strike,
        };
        let font_size = st.cfg.text_size;
        st.doc.shapes.push(ShapeData {
            kind: ShapeKind::Text { x: edit.x, y: edit.y, text, font_size, style },
            color,
            stroke_width: 0.0,
            dash: 0.0,
            image_handle: None,
        });
        sync_shapes(ui, &st);
    }
    drop(st);
    ui.invoke_focus_overlay();
}

// ---------------------------------------------------------------------------
// Blur finalize / erase
// ---------------------------------------------------------------------------

fn finalize_blur(st: &mut AppState, idx: usize) {
    let Some(shot) = &st.screenshot else { return };
    let Some(spec) = st.doc.blurs.get(idx) else { return };
    if let Some(render) = blur::render_blur_object(&shot.rgba, shot.width, shot.height, spec) {
        let img = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &render.rgba,
            render.w,
            render.h,
        ));
        if let Some(spec) = st.doc.blurs.get_mut(idx) {
            spec.render = Some(Arc::new(render));
            spec.slint_image = Some(img);
        }
    }
}

fn blur_hit_test(spec: &BlurSpec, p: Point) -> bool {
    match &spec.kind {
        BlurKind::Rect { x, y, w, h } => RectF { x: *x, y: *y, w: *w, h: *h }.contains(p),
        BlurKind::Brush { points, width } => {
            let tol = *width * 0.5 + 4.0;
            if points.len() == 1 {
                return dist(p, points[0]) <= tol;
            }
            points.windows(2).any(|w| shapes::dist_point_segment(p, w[0], w[1]) <= tol)
        }
    }
}

fn erase_at(ui: &AppWindow, st: &mut AppState, p: Point) {
    let mut hit = None;
    for (i, s) in st.doc.shapes.iter().enumerate().rev() {
        if s.hit_test(p) {
            hit = Some(i);
            break;
        }
    }
    if let Some(i) = hit {
        if !st.erase_undo_pushed {
            push_undo(st);
            st.erase_undo_pushed = true;
        }
        st.doc.shapes.remove(i);
        st.selected_image = None;
        sync_shapes(ui, st);
        return;
    }
    let mut bhit = None;
    for (i, b) in st.doc.blurs.iter().enumerate().rev() {
        if blur_hit_test(b, p) {
            bhit = Some(i);
            break;
        }
    }
    if let Some(i) = bhit {
        if !st.erase_undo_pushed {
            push_undo(st);
            st.erase_undo_pushed = true;
        }
        st.doc.blurs.remove(i);
        sync_blurs(ui, st);
    }
}

// ---------------------------------------------------------------------------
// Undo / redo / clear
// ---------------------------------------------------------------------------

fn undo(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let mut st = state.borrow_mut();
    if st.editing_text.is_some() {
        return;
    }
    if let Some(prev) = st.undo.pop() {
        let cur = st.doc.clone();
        st.redo.push(cur);
        st.doc = prev;
        st.selected_image = None;
        sync_shapes(ui, &st);
        sync_blurs(ui, &st);
    }
}

fn redo(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let mut st = state.borrow_mut();
    if st.editing_text.is_some() {
        return;
    }
    if let Some(next) = st.redo.pop() {
        let cur = st.doc.clone();
        st.undo.push(cur);
        st.doc = next;
        st.selected_image = None;
        sync_shapes(ui, &st);
        sync_blurs(ui, &st);
    }
}

fn clear_all(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let mut st = state.borrow_mut();
    if st.editing_text.is_some() || (st.doc.shapes.is_empty() && st.doc.blurs.is_empty()) {
        return;
    }
    push_undo(&mut st);
    st.doc.shapes.clear();
    st.doc.blurs.clear();
    st.selected_image = None;
    sync_shapes(ui, &st);
    sync_blurs(ui, &st);
}

// ---------------------------------------------------------------------------
// Selection resize
// ---------------------------------------------------------------------------

fn handle_at(sel: RectF, p: Point, scale: f32) -> Option<usize> {
    let cx = sel.x + sel.w * 0.5;
    let cy = sel.y + sel.h * 0.5;
    let right = sel.x + sel.w;
    let bottom = sel.y + sel.h;
    let corner = 26.0 * scale;
    let edge_half = 36.0 * scale;
    let edge_thick = 18.0 * scale;
    let corners = [
        (sel.x, sel.y, 0usize),
        (right, sel.y, 2),
        (right, bottom, 4),
        (sel.x, bottom, 6),
    ];
    for (x, y, i) in corners {
        if (p.x - x).abs() <= corner && (p.y - y).abs() <= corner {
            return Some(i);
        }
    }
    if (p.x - cx).abs() <= edge_half && (p.y - sel.y).abs() <= edge_thick {
        return Some(1);
    }
    if (p.x - cx).abs() <= edge_half && (p.y - bottom).abs() <= edge_thick {
        return Some(5);
    }
    if (p.y - cy).abs() <= edge_half && (p.x - right).abs() <= edge_thick {
        return Some(3);
    }
    if (p.y - cy).abs() <= edge_half && (p.x - sel.x).abs() <= edge_thick {
        return Some(7);
    }
    None
}

fn resize_sel(sel: RectF, handle: usize, p: Point, screen_w: f32, screen_h: f32) -> RectF {
    let min = 20.0;
    let left = sel.x;
    let top = sel.y;
    let right = sel.x + sel.w;
    let bottom = sel.y + sel.h;
    let mut nl = left;
    let mut nt = top;
    let mut nr = right;
    let mut nb = bottom;
    match handle {
        0 => {
            nl = p.x.clamp(0.0, right - min);
            nt = p.y.clamp(0.0, bottom - min);
        }
        1 => {
            nt = p.y.clamp(0.0, bottom - min);
        }
        2 => {
            nr = p.x.clamp(left + min, screen_w);
            nt = p.y.clamp(0.0, bottom - min);
        }
        3 => {
            nr = p.x.clamp(left + min, screen_w);
        }
        4 => {
            nr = p.x.clamp(left + min, screen_w);
            nb = p.y.clamp(top + min, screen_h);
        }
        5 => {
            nb = p.y.clamp(top + min, screen_h);
        }
        6 => {
            nl = p.x.clamp(0.0, right - min);
            nb = p.y.clamp(top + min, screen_h);
        }
        7 => {
            nl = p.x.clamp(0.0, right - min);
        }
        _ => {}
    }
    RectF {
        x: nl,
        y: nt,
        w: (nr - nl).max(min),
        h: (nb - nt).max(min),
    }
}

// ---------------------------------------------------------------------------
// Pointer handling
// ---------------------------------------------------------------------------

fn handle_pointer(ui: &AppWindow, state: &Rc<RefCell<AppState>>, kind: i32, x: f32, y: f32, button: i32) {
    let mut st = state.borrow_mut();
    if st.state == 0 {
        return;
    }
    let p = Point::new(x, y);

    if button == 1 && kind == 0 {
        if st.quick_mode {
            drop(st);
            cancel(ui, state);
            return;
        }
        if st.popup != 0 {
            st.popup = 0;
            sync_popup(ui, &st);
            return;
        }
        if st.settings_open {
            drop(st);
            close_settings(ui, state);
            return;
        }
        drop(st);
        cancel(ui, state);
        return;
    }
    if button != 0 && kind != 1 {
        return;
    }

    if st.state == 1 {
        match kind {
            0 => {
                st.drag_start = Some(p);
                st.sel = RectF { x: p.x, y: p.y, w: 0.0, h: 0.0 };
                sync_selection(ui, &st);
            }
            1 => {
                if let Some(start) = st.drag_start {
                    st.sel = norm_rect(start, p);
                    sync_selection(ui, &st);
                }
            }
            2 => {
                if let Some(start) = st.drag_start.take() {
                    let r = norm_rect(start, p);
                    if st.quick_mode {
                        if r.w >= 4.0 && r.h >= 4.0 {
                            let sel = clamp_rect(r, st.screen_w, st.screen_h);
                            let rendered = st
                                .screenshot
                                .as_ref()
                                .and_then(|shot| shapes::render_selection(shot, sel, &[], &[]).ok())
                                .map(|img| {
                                    let (w, h) = (img.width(), img.height());
                                    (img.into_raw(), w, h)
                                });
                            drop(st);
                            hide_overlay(ui, state);
                            if let Some((rgba, w, h)) = rendered {
                                std::thread::spawn(move || {
                                    if let Err(e) = clipboard::copy_image(&rgba, w, h) {
                                        log(&format!("quick copy clipboard failed: {e}"));
                                    }
                                });
                            }
                        } else {
                            st.sel = RectF::default();
                            sync_selection(ui, &st);
                        }
                        return;
                    }
                    st.sel = if r.w >= 4.0 && r.h >= 4.0 {
                        clamp_rect(r, st.screen_w, st.screen_h)
                    } else {
                        RectF { x: 0.0, y: 0.0, w: st.screen_w, h: st.screen_h }
                    };
                    st.state = 2;
                    ui.set_state(2);
                    sync_selection(ui, &st);
                    place_toolbar_for_selection(ui, &mut st);
                    sync_shapes(ui, &st);
                    sync_blurs(ui, &st);
                }
            }
            _ => {}
        }
        return;
    }

    // state == 2
    if kind == 0 {
        if st.popup != 0 {
            st.popup = 0;
            sync_popup(ui, &st);
            return;
        }
        if st.editing_text.is_some() {
            drop(st);
            commit_text(ui, state);
            st = state.borrow_mut();
        }
        if let Some(h) = handle_at(st.sel, p, panel_scale(&st.cfg)) {
            st.resizing = Some(h);
            return;
        }
        match st.tool {
            4 => {
                if st.sel.contains(p) {
                    start_text_edit(ui, &mut st, p);
                }
                return;
            }
            5 => {
                st.erasing = true;
                st.erase_undo_pushed = false;
                erase_at(ui, &mut st, p);
                return;
            }
            6 => {
                push_undo(&mut st);
                let radius = st.cfg.blur_radius.clamp(5.0, 100.0);
                let spec = if st.cfg.blur_mode == 1 {
                    BlurSpec::new(BlurKind::Brush { points: vec![p], width: 40.0 }, radius)
                } else {
                    BlurSpec::new(BlurKind::Rect { x: p.x, y: p.y, w: 0.0, h: 0.0 }, radius)
                };
                st.doc.blurs.push(spec);
                st.blur_drawing = Some(st.doc.blurs.len() - 1);
                st.draw_anchor = Some(p);
                sync_live_blur(ui, &st);
                return;
            }
            7 => {
                if let Some(idx) = st.selected_image {
                    let rect = match st.doc.shapes.get(idx) {
                        Some(ShapeData { kind: ShapeKind::Image { x, y, w, h, .. }, .. }) => Some((*x, *y, *w, *h)),
                        _ => None,
                    };
                    if let Some((ix, iy, iw, ih)) = rect {
                        let hs = 18.0 * panel_scale(&st.cfg);
                        let hx = ix + iw - hs;
                        let hy = iy + ih - hs;
                        if p.x >= hx && p.x <= hx + hs * 2.0 && p.y >= hy && p.y <= hy + hs * 2.0 {
                            push_undo(&mut st);
                            st.image_resize = Some((idx, p, ix, iy, iw, ih));
                            return;
                        }
                    }
                }
                let mut hit = None;
                for (i, s) in st.doc.shapes.iter().enumerate().rev() {
                    if matches!(s.kind, ShapeKind::Image { .. }) && s.hit_test(p) {
                        hit = Some(i);
                        break;
                    }
                }
                if let Some(idx) = hit {
                    st.selected_image = Some(idx);
                    if let ShapeKind::Image { x: ix, y: iy, .. } = st.doc.shapes[idx].kind {
                        st.image_drag = Some((idx, Point::new(p.x - ix, p.y - iy)));
                        st.image_undo_pushed = false;
                    }
                    sync_shapes(ui, &st);
                } else if st.selected_image.is_some() {
                    st.selected_image = None;
                    sync_shapes(ui, &st);
                }
                return;
            }
            _ => {}
        }
        if st.tool == 0 || (1..=3).contains(&st.tool) {
            push_undo(&mut st);
            let shape = match st.tool {
                0 => ShapeData {
                    kind: ShapeKind::Brush { points: vec![p] },
                    color: st.color,
                    stroke_width: st.brush_size,
                    dash: 0.0,
                    image_handle: None,
                },
                1 => ShapeData {
                    kind: ShapeKind::Rect { x: p.x, y: p.y, w: 0.0, h: 0.0 },
                    color: st.color,
                    stroke_width: st.brush_size,
                    dash: st.cfg.shape_dash,
                    image_handle: None,
                },
                2 => ShapeData {
                    kind: ShapeKind::Ellipse { x: p.x, y: p.y, w: 0.0, h: 0.0 },
                    color: st.color,
                    stroke_width: st.brush_size,
                    dash: st.cfg.shape_dash,
                    image_handle: None,
                },
                3 => ShapeData {
                    kind: ShapeKind::Arrow { x1: p.x, y1: p.y, x2: p.x, y2: p.y, double: st.cfg.arrow_double },
                    color: st.color,
                    stroke_width: st.brush_size,
                    dash: st.cfg.shape_dash,
                    image_handle: None,
                },
                _ => return,
            };
            st.doc.shapes.push(shape);
            st.drawing = Some(st.doc.shapes.len() - 1);
            st.draw_anchor = Some(p);
            sync_shapes(ui, &st);
        }
        return;
    }

    // kind == 1 (move) or 2 (up)
    if let Some(h) = st.resizing {
        if kind == 1 {
            st.sel = resize_sel(st.sel, h, p, st.screen_w, st.screen_h);
            sync_selection(ui, &st);
            sync_shapes(ui, &st);
        } else {
            st.resizing = None;
            sync_selection(ui, &st);
            sync_shapes(ui, &st);
            clamp_toolbar(ui, &mut st);
        }
        return;
    }
    if let Some((idx, off)) = st.image_drag {
        if kind == 1 {
            if !st.image_undo_pushed {
                push_undo(&mut st);
                st.image_undo_pushed = true;
            }
            if let Some(ShapeData { kind: ShapeKind::Image { x, y, .. }, .. }) = st.doc.shapes.get_mut(idx) {
                *x = p.x - off.x;
                *y = p.y - off.y;
            }
            sync_shapes(ui, &st);
        } else {
            st.image_drag = None;
            sync_shapes(ui, &st);
        }
        return;
    }
    if let Some((idx, start_p, sx, sy, sw, sh)) = st.image_resize {
        if kind == 1 {
            let dx = p.x - start_p.x;
            let dy = p.y - start_p.y;
            let aspect = sw / sh.max(1.0);
            let mut nw = (sw + dx).max(20.0);
            let mut nh = (sh + dy).max(20.0);
            if (nw / aspect) > nh {
                nh = nw / aspect;
            } else {
                nw = nh * aspect;
            }
            let nw = nw.round().max(20.0);
            let nh = nh.round().max(20.0);
            let mut display: Option<(Arc<image::RgbaImage>, u32, u32)> = None;
            if let Some(ShapeData { kind: ShapeKind::Image { x, y, w, h, img }, .. }) = st.doc.shapes.get_mut(idx) {
                *x = sx;
                *y = sy;
                *w = nw;
                *h = nh;
                display = Some((img.clone(), nw.max(1.0) as u32, nh.max(1.0) as u32));
            }
            if let Some((src, dw, dh)) = display {
                let resized = image::imageops::resize(src.as_ref(), dw, dh, image::imageops::FilterType::Triangle);
                let handle = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(resized.as_raw(), dw, dh));
                if let Some(s) = st.doc.shapes.get_mut(idx) {
                    s.image_handle = Some(handle);
                }
            }
            sync_shapes(ui, &st);
        } else {
            st.image_resize = None;
            sync_shapes(ui, &st);
        }
        return;
    }
    if st.erasing {
        if kind == 1 {
            erase_at(ui, &mut st, p);
        } else {
            st.erasing = false;
            st.erase_undo_pushed = false;
        }
        return;
    }
    if let Some(idx) = st.blur_drawing {
        let anchor = st.draw_anchor.unwrap_or(p);
        if kind == 1 {
            if let Some(spec) = st.doc.blurs.get_mut(idx) {
                match &mut spec.kind {
                    BlurKind::Rect { x, y, w, h } => {
                        let r = norm_rect(anchor, p);
                        *x = r.x;
                        *y = r.y;
                        *w = r.w;
                        *h = r.h;
                    }
                    BlurKind::Brush { points, .. } => {
                        if points.last().map(|q| dist(*q, p) > 2.0).unwrap_or(true) {
                            points.push(p);
                        }
                    }
                }
            }
            sync_live_blur(ui, &st);
        } else {
            st.blur_drawing = None;
            st.draw_anchor = None;
            let mut remove = false;
            if let Some(spec) = st.doc.blurs.get(idx) {
                match &spec.kind {
                    BlurKind::Rect { w, h, .. } => {
                        if *w < 3.0 || *h < 3.0 {
                            remove = true;
                        }
                    }
                    BlurKind::Brush { points, .. } => {
                        if points.is_empty() {
                            remove = true;
                        }
                    }
                }
            }
            if remove {
                st.doc.blurs.remove(idx);
                st.undo.pop();
            } else {
                finalize_blur(&mut st, idx);
            }
            ui.set_live_blur_kind(0);
            sync_blurs(ui, &st);
        }
        return;
    }
    if let Some(idx) = st.drawing {
        let anchor = st.draw_anchor.unwrap_or(p);
        if kind == 1 {
            if let Some(shape) = st.doc.shapes.get_mut(idx) {
                match &mut shape.kind {
                    ShapeKind::Brush { points } => {
                        if points.last().map(|q| dist(*q, p) > 1.5).unwrap_or(true) {
                            points.push(p);
                        }
                    }
                    ShapeKind::Rect { x, y, w, h } | ShapeKind::Ellipse { x, y, w, h } => {
                        let r = norm_rect(anchor, p);
                        *x = r.x;
                        *y = r.y;
                        *w = r.w;
                        *h = r.h;
                    }
                    ShapeKind::Arrow { x2, y2, .. } => {
                        *x2 = p.x;
                        *y2 = p.y;
                    }
                    _ => {}
                }
            }
            sync_shapes(ui, &st);
        } else {
            st.drawing = None;
            st.draw_anchor = None;
            let mut remove = false;
            if let Some(shape) = st.doc.shapes.get(idx) {
                match &shape.kind {
                    ShapeKind::Rect { w, h, .. } | ShapeKind::Ellipse { w, h, .. } => {
                        if *w < 2.0 && *h < 2.0 {
                            remove = true;
                        }
                    }
                    ShapeKind::Arrow { x1, y1, x2, y2, .. } => {
                        if dist(Point::new(*x1, *y1), Point::new(*x2, *y2)) < 2.0 {
                            remove = true;
                        }
                    }
                    _ => {}
                }
            }
            if remove {
                st.doc.shapes.remove(idx);
                st.undo.pop();
            }
            sync_shapes(ui, &st);
        }
    }
}

// ---------------------------------------------------------------------------
// Capture / overlay lifecycle
// ---------------------------------------------------------------------------

fn make_blurred(width: u32, height: u32, rgba: Vec<u8>) -> Vec<u8> {
    let Some(img) = image::RgbaImage::from_raw(width, height, rgba) else {
        return Vec::new();
    };
    let sw = (width / 4).max(1);
    let sh = (height / 4).max(1);
    let small = image::imageops::resize(&img, sw, sh, image::imageops::FilterType::Triangle);
    let blurred = image::imageops::blur(&small, 5.0);
    let mut full = image::imageops::resize(&blurred, width, height, image::imageops::FilterType::Triangle);
    for px in full.pixels_mut() {
        px[0] = (px[0] as u16 * 102 / 255) as u8;
        px[1] = (px[1] as u16 * 102 / 255) as u8;
        px[2] = (px[2] as u16 * 102 / 255) as u8;
        px[3] = 255;
    }
    full.into_raw()
}

fn apply_overlay_geometry(ui: &AppWindow, origin_x: i32, origin_y: i32, width: u32, height: u32) {
    let window = ui.window();
    window.set_position(PhysicalPosition::new(origin_x, origin_y));
    window.set_size(PhysicalSize::new(width, height));
    let _ = window.show();
    window.set_position(PhysicalPosition::new(origin_x, origin_y));
    window.set_size(PhysicalSize::new(width, height));

    let hwnd = refresh_own_hwnd(ui);
    if hwnd.0 as isize != 0 {
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            let new_ex = (ex | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
            if new_ex != ex {
                SetWindowLongPtrW(hwnd, GWL_EXSTYLE, new_ex);
            }
            let _ = SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                origin_x,
                origin_y,
                width as i32,
                height as i32,
                SWP_SHOWWINDOW | SWP_FRAMECHANGED,
            );
            force_foreground(hwnd);
        }
    }
}

fn start_capture(ui: &AppWindow, state: &Rc<RefCell<AppState>>, mode: CaptureMode) {
    hotkey::CAPTURE_STARTING.store(true, Ordering::SeqCst);
    let gen = CAPTURE_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let shot = match capture::capture_virtual_screen() {
        Ok(s) => s,
        Err(e) => {
            log(&format!("capture failed: {e}"));
            hotkey::CAPTURE_STARTING.store(false, Ordering::SeqCst);
            return;
        }
    };
    let buffer = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&shot.rgba, shot.width, shot.height);
    ui.set_screenshot(Image::from_rgba8(buffer));
    ui.set_screen_w(shot.width as f32);
    ui.set_screen_h(shot.height as f32);

    let blur_rgba = shot.rgba.clone();
    let (bw, bh) = (shot.width, shot.height);
    let ui_weak = ui.as_weak();
    std::thread::spawn(move || {
        let blurred = make_blurred(bw, bh, blur_rgba);
        if blurred.is_empty() {
            return;
        }
        let _ = ui_weak.upgrade_in_event_loop(move |ui| {
            // Ignore late results from an older capture session.
            if CAPTURE_GEN.load(Ordering::SeqCst) == gen && ui.get_state() != 0 {
                let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&blurred, bw, bh);
                ui.set_blurred_screenshot(Image::from_rgba8(buf));
            }
        });
    });

    let (origin_x, origin_y, width, height) = (shot.origin_x, shot.origin_y, shot.width, shot.height);
    let quick = mode == CaptureMode::Quick;
    {
        let mut st = state.borrow_mut();
        st.screenshot = Some(shot);
        st.origin_x = origin_x;
        st.origin_y = origin_y;
        st.screen_w = width as f32;
        st.screen_h = height as f32;
        st.doc = Doc::default();
        st.undo.clear();
        st.redo.clear();
        st.state = 1;
        st.sel = RectF::default();
        st.drag_start = None;
        st.drawing = None;
        st.erasing = false;
        st.erase_undo_pushed = false;
        st.editing_text = None;
        st.toolbar_drag_offset = None;
        st.resizing = None;
        st.popup = 0;
        st.settings_open = false;
        st.settings_from_idle = false;
        st.recording = 0;
        st.quick_mode = quick;
        st.selected_image = None;
        st.image_drag = None;
        st.image_resize = None;
        st.blur_drawing = None;
        st.draw_anchor = None;
        st.shown_at = Instant::now();
        st.color = st.cfg.color;
        st.brush_size = st.cfg.brush_size;
        st.tool = 0;
        if (st.cfg.ui_scale - st.applied_scale).abs() > 0.001 {
            apply_ui_scale(ui, &mut st);
        }
        place_hint(ui, &st);
    }
    ui.set_tool(0);
    ui.set_quick_mode(quick);
    ui.set_hotkey_error("".into());
    ui.set_toolbar_hovered(false);
    ui.set_sel_x(0.0);
    ui.set_sel_y(0.0);
    ui.set_sel_w(0.0);
    ui.set_sel_h(0.0);
    ui.set_sel_border_commands("".into());
    ui.set_sel_corner_commands("".into());
    ui.set_sel_size_label("".into());
    ui.set_shapes(ModelRc::new(VecModel::from(Vec::<Shape>::new())));
    ui.set_blurs(ModelRc::new(VecModel::from(Vec::<BlurView>::new())));
    ui.set_live_blur_kind(0);
    ui.set_can_undo(false);
    ui.set_can_redo(false);
    ui.set_editing_text(false);
    ui.set_text_edit("".into());
    ui.set_popup(0);
    ui.set_settings_open(false);
    ui.set_recording(0);
    hotkey::RECORDING.store(false, Ordering::SeqCst);
    ui.set_state(1);

    apply_overlay_geometry(ui, origin_x, origin_y, width, height);
    ui.window().request_redraw();
    ui.invoke_focus_overlay();

    {
        // winit applies deferred resize requests on a later event-loop turn; re-assert exact
        // physical geometry and tool-window style once that settles.
        let ui_weak = ui.as_weak();
        slint::Timer::single_shot(std::time::Duration::from_millis(40), move || {
            if let Some(ui) = ui_weak.upgrade() {
                if ui.get_state() != 0 && CAPTURE_GEN.load(Ordering::SeqCst) == gen {
                    apply_overlay_geometry(&ui, origin_x, origin_y, width, height);
                    ui.invoke_focus_overlay();
                }
            }
        });
    }

    if mode == CaptureMode::Settings {
        open_settings(ui, state, true);
    }
    request_update_check(state, false);
    hotkey::CAPTURE_STARTING.store(false, Ordering::SeqCst);
}

fn hide_overlay(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    CAPTURE_GEN.fetch_add(1, Ordering::SeqCst);
    hotkey::CAPTURE_STARTING.store(false, Ordering::SeqCst);
    hotkey::RECORDING.store(false, Ordering::SeqCst);
    hotkey::RECORDED_VK.store(u32::MAX, Ordering::SeqCst);

    let _ = ui.window().hide();
    {
        let mut st = state.borrow_mut();
        st.state = 0;
        st.editing_text = None;
        st.drawing = None;
        st.erasing = false;
        st.erase_undo_pushed = false;
        st.screenshot = None;
        st.toolbar_drag_offset = None;
        st.resizing = None;
        st.popup = 0;
        st.settings_open = false;
        st.settings_from_idle = false;
        st.recording = 0;
        st.quick_mode = false;
        st.selected_image = None;
        st.image_drag = None;
        st.image_resize = None;
        st.blur_drawing = None;
        st.draw_anchor = None;
        st.doc = Doc::default();
        st.undo.clear();
        st.redo.clear();
    }
    ui.set_state(0);
    ui.set_quick_mode(false);
    ui.set_hotkey_error("".into());
    ui.set_editing_text(false);
    ui.set_text_edit("".into());
    ui.set_popup(0);
    ui.set_settings_open(false);
    ui.set_recording(0);
    ui.set_toolbar_hovered(false);
    ui.set_screenshot(Image::default());
    ui.set_blurred_screenshot(Image::default());
    ui.set_shapes(ModelRc::new(VecModel::from(Vec::<Shape>::new())));
    ui.set_blurs(ModelRc::new(VecModel::from(Vec::<BlurView>::new())));
    ui.set_live_blur_kind(0);
    ui.set_sel_w(0.0);
    ui.set_sel_h(0.0);
    ui.set_sel_border_commands("".into());
    ui.set_sel_corner_commands("".into());
    ui.set_sel_size_label("".into());
    ui.set_can_undo(false);
    ui.set_can_redo(false);
}

fn cancel(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    hide_overlay(ui, state);
}

fn focus_existing_overlay(ui: &AppWindow) {
    let hwnd = current_hwnd();
    if hwnd.0 as isize != 0 {
        unsafe { force_foreground(hwnd) };
    }
    ui.window().request_redraw();
    ui.invoke_focus_overlay();
}

// ---------------------------------------------------------------------------
// Settings
// ---------------------------------------------------------------------------

fn cancel_recording(ui: &AppWindow, st: &mut AppState) {
    if st.recording != 0 || hotkey::RECORDING.load(Ordering::SeqCst) {
        st.recording = 0;
        hotkey::RECORDING.store(false, Ordering::SeqCst);
        ui.set_recording(0);
    }
    ui.set_hotkey_error("".into());
}

fn open_settings(ui: &AppWindow, state: &Rc<RefCell<AppState>>, from_idle: bool) {
    if state.borrow().state == 0 {
        start_capture(ui, state, CaptureMode::Settings);
        return;
    }
    if state.borrow().editing_text.is_some() {
        commit_text(ui, state);
    }
    let mut st = state.borrow_mut();
    st.settings_open = true;
    st.settings_from_idle = from_idle;
    st.popup = 0;
    st.recording = 0;
    hotkey::RECORDING.store(false, Ordering::SeqCst);
    ui.set_recording(0);
    ui.set_hotkey_error("".into());
    let cp = cursor_local_point(&st);
    st.settings_monitor = local_work_area(&st, cp.x, cp.y);
    place_settings(ui, &mut st);
    ui.set_settings_open(true);
    sync_popup(ui, &st);
    sync_settings(ui, &st);
    drop(st);
    ui.invoke_focus_overlay();
    request_update_check(state, false);
}

fn close_settings(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let from_idle = {
        let mut st = state.borrow_mut();
        let from_idle = st.settings_from_idle;
        st.settings_open = false;
        st.settings_from_idle = false;
        st.recording = 0;
        hotkey::RECORDING.store(false, Ordering::SeqCst);
        ui.set_settings_open(false);
        ui.set_recording(0);
        ui.set_hotkey_error("".into());
        st.cfg.save();
        from_idle
    };
    if from_idle {
        // Settings opened from the desktop (not from an ongoing capture): closing them
        // must return straight to the desktop, not leave a fullscreen capture overlay behind.
        hide_overlay(ui, state);
    } else {
        ui.invoke_focus_overlay();
    }
}

// ---------------------------------------------------------------------------
// In-app updates (GitHub Releases)
// ---------------------------------------------------------------------------

const UPDATE_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);

fn current_version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Background check for a newer release. Triggered when the capture overlay or settings
/// open; throttled so repeated opens don't hammer GitHub. Errors are silent (logged only).
fn request_update_check(state: &Rc<RefCell<AppState>>, force: bool) {
    {
        let mut st = state.borrow_mut();
        if st.update_checking || st.update_busy {
            return;
        }
        if !force {
            if let Some(t) = st.update_last_check {
                if t.elapsed() < UPDATE_CHECK_INTERVAL {
                    return;
                }
            }
        }
        st.update_checking = true;
        st.update_last_check = Some(Instant::now());
    }
    std::thread::spawn(move || {
        let res = update::check_for_update(current_version());
        let _ = slint::invoke_from_event_loop(move || {
            MAIN_CTX.with(|ctx| {
                let borrowed = ctx.borrow();
                let Some((ui_weak, state)) = borrowed.as_ref() else { return };
                let Some(ui) = ui_weak.upgrade() else { return };
                let mut st = state.borrow_mut();
                st.update_checking = false;
                match res {
                    Ok(info) => {
                        if info.update_available {
                            let version = info.latest_version.clone();
                            st.update_info = Some(info);
                            drop(st);
                            ui.set_update_available(true);
                            ui.set_update_version(format!("v{version}").into());
                        } else {
                            st.update_info = None;
                            drop(st);
                            ui.set_update_available(false);
                            ui.set_update_error("".into());
                            ui.set_update_progress("".into());
                            ui.set_update_progress_percent(-1.0);
                        }
                    }
                    Err(e) => log(&format!("update check failed: {e}")),
                }
            });
        });
    });
}

/// Whether the scheduled-task autostart created by the installer exists.
fn has_scheduled_task() -> bool {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    std::process::Command::new("schtasks.exe")
        .args(["/Query", "/TN", "SnippingT"])
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .creation_flags(CREATE_NO_WINDOW)
        .status()
        .map(|s| s.success())
        .unwrap_or(true)
}

/// Launch the downloaded setup silently; it kills this process, replaces the files and
/// starts the new version. Returns only if the installer could not be started.
fn launch_update_installer(setup_path: &std::path::Path) -> Result<(), String> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    // Keep the user's autostart choice: updating a manual install must not silently add a task.
    let args = if has_scheduled_task() { "/S" } else { "/S --no-autostart" };

    // Already elevated (normal for the scheduled-task autostart): spawn directly, no extra UAC.
    match std::process::Command::new(setup_path)
        .args(args.split(' '))
        .spawn()
    {
        Ok(_) => return Ok(()),
        Err(e) if e.raw_os_error() == Some(740) => {} // needs elevation -> ShellExecute "runas"
        Err(e) => return Err(format!("не удалось запустить установщик: {e}")),
    }

    let wide = |s: &OsStr| -> Vec<u16> { s.encode_wide().chain(std::iter::once(0)).collect() };
    let verb = wide(OsStr::new("runas"));
    let file = wide(setup_path.as_os_str());
    let params = wide(OsStr::new(args));
    let rc = unsafe {
        ShellExecuteW(
            None,
            PCWSTR(verb.as_ptr()),
            PCWSTR(file.as_ptr()),
            PCWSTR(params.as_ptr()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    let code = rc.0 as isize;
    if code > 32 {
        Ok(())
    } else if code == 1223 || code == 5 {
        Err("запрос прав администратора отменён".into())
    } else {
        Err(format!("установщик не запустился (код {code})"))
    }
}

/// Download + verify the update, then run the installer and exit. Runs on the UI thread;
/// the download itself happens on a worker thread with progress reported to the UI.
fn start_update_install(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let info = {
        let mut st = state.borrow_mut();
        if st.update_busy {
            return;
        }
        match st.update_info.clone() {
            Some(info) if info.update_available => {
                st.update_busy = true;
                info
            }
            _ => {
                drop(st);
                request_update_check(state, true);
                return;
            }
        }
    };
    ui.set_update_busy(true);
    ui.set_update_error("".into());
    ui.set_update_progress("Подключение…".into());
    ui.set_update_progress_percent(-1.0);

    let ui_weak = ui.as_weak();
    std::thread::spawn(move || {
        let ui_progress = ui_weak.clone();
        let mut last_key = u64::MAX;
        let mut progress = move |done: u64, total: Option<u64>| {
            let (text, pct_f): (String, f32) = match total {
                Some(t) if t > 0 => {
                    let pct = (done.saturating_mul(100) / t).min(100);
                    if pct == last_key {
                        return;
                    }
                    last_key = pct;
                    (format!("Загрузка… {pct}%"), pct as f32)
                }
                _ => {
                    let step = done / (512 * 1024);
                    if step == last_key {
                        return;
                    }
                    last_key = step;
                    (
                        format!("Загрузка… {:.1} МБ", done as f64 / (1024.0 * 1024.0)),
                        -1.0,
                    )
                }
            };
            let w = ui_progress.clone();
            let _ = w.upgrade_in_event_loop(move |ui| {
                ui.set_update_progress(text.into());
                ui.set_update_progress_percent(pct_f);
            });
        };
        let outcome = match update::download_and_verify_update(&info, &mut progress) {
            Ok(downloaded) => {
                let _ = ui_weak.upgrade_in_event_loop(|ui| {
                    ui.set_update_progress_percent(100.0);
                    ui.set_update_progress("Установка…".into());
                });
                launch_update_installer(&downloaded.path)
            }
            Err(e) => Err(e),
        };
        let _ = slint::invoke_from_event_loop(move || {
            MAIN_CTX.with(|ctx| {
                let borrowed = ctx.borrow();
                let Some((ui_weak, state)) = borrowed.as_ref() else { return };
                match outcome {
                    Ok(()) => {
                        log("update installer started, exiting app");
                        std::process::exit(0);
                    }
                    Err(e) => {
                        log(&format!("update install failed: {e}"));
                        state.borrow_mut().update_busy = false;
                        if let Some(ui) = ui_weak.upgrade() {
                            ui.set_update_busy(false);
                            ui.set_update_progress("".into());
                            ui.set_update_progress_percent(-1.0);
                            ui.set_update_error(format!("Не удалось обновиться: {e}").into());
                        }
                    }
                }
            });
        });
    });
}

#[derive(Debug, PartialEq)]
enum HotkeyDecision {
    Cancel,
    Invalid(String),
    Conflict(String),
    Accept(HotkeyCfg),
}

fn evaluate_hotkey_recording(kind: i32, vk: u32, mods: u32, cfg: &Config) -> HotkeyDecision {
    if vk == u32::MAX || vk == 0 || kind == 0 {
        return HotkeyDecision::Cancel;
    }
    if !config::is_valid_hotkey(vk, mods) {
        return HotkeyDecision::Invalid(
            "Без модификаторов можно только PrintScreen, F1–F12 и т.п. Для букв и цифр добавьте Ctrl, Alt, Shift или Win.".into(),
        );
    }
    let hk = HotkeyCfg::from_vk_mods(vk, mods);
    let conflict = match kind {
        1 => {
            if hk == cfg.quick_hotkey {
                Some(format!("быстрой копии ({})", hotkey_label(&cfg.quick_hotkey)))
            } else if hk == cfg.settings_hotkey {
                Some(format!("настроек ({})", hotkey_label(&cfg.settings_hotkey)))
            } else {
                None
            }
        }
        3 => {
            if hk == cfg.hotkey {
                Some(format!("редактора скриншотов ({})", hotkey_label(&cfg.hotkey)))
            } else if hk == cfg.settings_hotkey {
                Some(format!("настроек ({})", hotkey_label(&cfg.settings_hotkey)))
            } else {
                None
            }
        }
        2 => {
            if hk == cfg.hotkey {
                Some(format!("скриншота с редактором ({})", hotkey_label(&cfg.hotkey)))
            } else if hk == cfg.quick_hotkey {
                Some(format!("быстрой копии ({})", hotkey_label(&cfg.quick_hotkey)))
            } else {
                None
            }
        }
        _ => Some("неизвестное действие".into()),
    };
    match conflict {
        Some(who) => HotkeyDecision::Conflict(format!("Эта комбинация уже занята: {who}. Выберите другую или нажмите Esc.")),
        None => HotkeyDecision::Accept(hk),
    }
}

fn handle_recorded(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let vk = hotkey::RECORDED_VK.swap(u32::MAX, Ordering::SeqCst);
    let mods = hotkey::RECORDED_MODS.load(Ordering::SeqCst);
    let mut st = state.borrow_mut();
    let kind = st.recording;
    let decision = evaluate_hotkey_recording(kind, vk, mods, &st.cfg);

    match decision {
        HotkeyDecision::Cancel => {
            st.recording = 0;
            hotkey::RECORDING.store(false, Ordering::SeqCst);
            ui.set_recording(0);
            ui.set_hotkey_error("".into());
        }
        HotkeyDecision::Invalid(msg) => {
            // Keep recording active so the user can immediately try another key; show why.
            st.recording = kind;
            hotkey::RECORDING.store(true, Ordering::SeqCst);
            ui.set_recording(kind);
            ui.set_hotkey_error(msg.into());
        }
        HotkeyDecision::Conflict(msg) => {
            // Keep recording active and never silently keep old combo without explanation.
            st.recording = kind;
            hotkey::RECORDING.store(true, Ordering::SeqCst);
            ui.set_recording(kind);
            ui.set_hotkey_error(msg.into());
        }
        HotkeyDecision::Accept(hk) => {
            match kind {
                1 => st.cfg.hotkey = hk,
                3 => st.cfg.quick_hotkey = hk,
                2 => st.cfg.settings_hotkey = hk,
                _ => {}
            }
            st.recording = 0;
            hotkey::RECORDING.store(false, Ordering::SeqCst);
            st.cfg.save();
            hotkey::set_hotkeys(&st.cfg.hotkey, &st.cfg.quick_hotkey, &st.cfg.settings_hotkey);
            ui.set_recording(0);
            ui.set_hotkey_error("".into());
        }
    }
    sync_settings(ui, &st);
}

fn settings_toggle_button(ui: &AppWindow, state: &Rc<RefCell<AppState>>, id: &str, visible: bool) {
    let mut st = state.borrow_mut();
    cancel_recording(ui, &mut st);
    st.cfg.set_hidden(id, !visible);
    st.cfg.save();
    if st.popup != 0 && popup_anchor_id(st.popup) == id {
        st.popup = 0;
    }
    sync_visibility(ui, &st);
    clamp_toolbar(ui, &mut st);
    sync_popup(ui, &st);
}

fn ui_hotkey_record(st: &mut AppState, kind: i32, ui_weak: &slint::Weak<AppWindow>) {
    if !(kind == 1 || kind == 2 || kind == 3) {
        return;
    }
    if st.recording == kind {
        st.recording = 0;
        hotkey::RECORDING.store(false, Ordering::SeqCst);
    } else {
        st.recording = kind;
        hotkey::RECORDED_VK.store(u32::MAX, Ordering::SeqCst);
        hotkey::RECORDING.store(true, Ordering::SeqCst);
    }
    if let Some(ui) = ui_weak.upgrade() {
        ui.set_recording(st.recording);
        ui.set_hotkey_error("".into());
        ui.invoke_focus_overlay();
    }
}

fn settings_reset(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let mut st = state.borrow_mut();
    st.cfg = Config::default();
    st.cfg.save();
    apply_config_to_state(&mut st);
    cancel_recording(ui, &mut st);
    hotkey::set_hotkeys(&st.cfg.hotkey, &st.cfg.quick_hotkey, &st.cfg.settings_hotkey);
    st.popup = 0;
    apply_ui_scale(ui, &mut st);
    if st.settings_open {
        st.settings_monitor = {
            let cp = cursor_local_point(&st);
            local_work_area(&st, cp.x, cp.y)
        };
        place_settings(ui, &mut st);
    }
    sync_settings(ui, &st);
    place_toolbar_for_selection(ui, &mut st);
    sync_popup(ui, &st);
    sync_shapes(ui, &st);
    sync_blurs(ui, &st);
}

// ---------------------------------------------------------------------------
// Copy / save / paste / dialogs
// ---------------------------------------------------------------------------

fn copy_and_close(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    if state.borrow().editing_text.is_some() {
        commit_text(ui, state);
    }
    let data = {
        let st = state.borrow();
        if st.state != 2 || st.sel.w <= 0.0 || st.sel.h <= 0.0 {
            None
        } else {
            st.screenshot.as_ref().and_then(|shot| {
                match shapes::render_selection(shot, st.sel, &st.doc.shapes, &st.doc.blurs) {
                    Ok(img) => {
                        let (w, h) = (img.width(), img.height());
                        Some((img.into_raw(), w, h))
                    }
                    Err(e) => {
                        log(&format!("render failed: {e}"));
                        None
                    }
                }
            })
        }
    };
    if let Some((rgba, w, h)) = data {
        // Close immediately; PNG encoding and clipboard hand-off run off the UI thread so
        // a busy clipboard never freezes the overlay.
        hide_overlay(ui, state);
        std::thread::spawn(move || {
            if let Err(e) = clipboard::copy_image(&rgba, w, h) {
                log(&format!("clipboard failed: {e}"));
            }
        });
    }
}

fn save_file_dialog(dir: &std::path::Path, default_name: &str) -> Option<PathBuf> {
    let _guard = ModalDialogGuard::new();
    let mut file_buf: Vec<u16> = vec![0u16; 1024];
    for (i, ch) in default_name.encode_utf16().enumerate() {
        if i + 1 < file_buf.len() {
            file_buf[i] = ch;
        }
    }
    let filter: Vec<u16> = "PNG (*.png)\0*.png\0All files (*.*)\0*.*\0\0".encode_utf16().collect();
    let title: Vec<u16> = "Сохранить как".encode_utf16().chain(std::iter::once(0)).collect();
    let init_dir: Vec<u16> = dir.to_string_lossy().encode_utf16().chain(std::iter::once(0)).collect();
    let def_ext: Vec<u16> = "png".encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = current_hwnd();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrInitialDir: PCWSTR(init_dir.as_ptr()),
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_OVERWRITEPROMPT | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        lpstrDefExt: PCWSTR(def_ext.as_ptr()),
        ..Default::default()
    };
    let ok = unsafe { GetSaveFileNameW(&mut ofn) }.as_bool();
    if !ok {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    let mut path = PathBuf::from(String::from_utf16_lossy(&file_buf[..len]));
    if path.extension().is_none() {
        path.set_extension("png");
    }
    Some(path)
}

fn open_file_dialog() -> Option<PathBuf> {
    let _guard = ModalDialogGuard::new();
    let mut file_buf: Vec<u16> = vec![0u16; 1024];
    let filter: Vec<u16> = "Изображения (*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.webp)\0*.png;*.jpg;*.jpeg;*.bmp;*.gif;*.webp\0Все файлы (*.*)\0*.*\0\0"
        .encode_utf16()
        .collect();
    let title: Vec<u16> = "Выбрать изображение".encode_utf16().chain(std::iter::once(0)).collect();
    let hwnd = current_hwnd();
    let mut ofn = OPENFILENAMEW {
        lStructSize: std::mem::size_of::<OPENFILENAMEW>() as u32,
        hwndOwner: hwnd,
        lpstrFilter: PCWSTR(filter.as_ptr()),
        nFilterIndex: 1,
        lpstrFile: PWSTR(file_buf.as_mut_ptr()),
        nMaxFile: file_buf.len() as u32,
        lpstrTitle: PCWSTR(title.as_ptr()),
        Flags: OFN_EXPLORER | OFN_FILEMUSTEXIST | OFN_PATHMUSTEXIST | OFN_NOCHANGEDIR,
        ..Default::default()
    };
    let ok = unsafe { GetOpenFileNameW(&mut ofn) }.as_bool();
    if !ok {
        return None;
    }
    let len = file_buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(PathBuf::from(String::from_utf16_lossy(&file_buf[..len])))
}

fn choose_color(current: [u8; 4]) -> Option<[u8; 4]> {
    let _guard = ModalDialogGuard::new();
    let hwnd = current_hwnd();
    let mut custom: [COLORREF; 16] = [COLORREF(0); 16];
    let mut cc = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: hwnd,
        rgbResult: COLORREF(((current[2] as u32) << 16) | ((current[1] as u32) << 8) | current[0] as u32),
        lpCustColors: custom.as_mut_ptr(),
        Flags: CC_FULLOPEN | CC_RGBINIT,
        ..Default::default()
    };
    let ok = unsafe { ChooseColorW(&mut cc) }.as_bool();
    if !ok {
        return None;
    }
    let v = cc.rgbResult.0;
    Some([(v & 0xFF) as u8, ((v >> 8) & 0xFF) as u8, ((v >> 16) & 0xFF) as u8, 255])
}

fn save_image(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    if state.borrow().editing_text.is_some() {
        commit_text(ui, state);
    }
    let img = {
        let st = state.borrow();
        if st.state != 2 || st.sel.w <= 0.0 || st.sel.h <= 0.0 {
            return;
        }
        let Some(shot) = &st.screenshot else { return };
        match shapes::render_selection(shot, st.sel, &st.doc.shapes, &st.doc.blurs) {
            Ok(i) => i,
            Err(e) => {
                log(&format!("render failed: {e}"));
                return;
            }
        }
    };
    let dir = std::env::var("USERPROFILE")
        .map(|p| PathBuf::from(p).join("Pictures").join("Screenshots"))
        .unwrap_or_else(|_| PathBuf::from("Screenshots"));
    let _ = std::fs::create_dir_all(&dir);
    let name = format!("Screenshot_{}.png", chrono::Local::now().format("%Y%m%d_%H%M%S"));
    let Some(path) = save_file_dialog(&dir, &name) else {
        focus_existing_overlay(ui);
        return;
    };
    match img.save(&path) {
        Ok(()) => hide_overlay(ui, state),
        Err(e) => {
            log(&format!("save failed: {e}"));
            focus_existing_overlay(ui);
        }
    }
}

fn insert_image(ui: &AppWindow, state: &Rc<RefCell<AppState>>, img: image::RgbaImage) {
    let mut st = state.borrow_mut();
    if st.state != 2 {
        return;
    }
    if st.editing_text.is_some() {
        drop(st);
        commit_text(ui, state);
        st = state.borrow_mut();
    }
    let (iw, ih) = img.dimensions();
    if iw == 0 || ih == 0 {
        return;
    }
    let max_w = (st.sel.w * 0.9).max(20.0);
    let max_h = (st.sel.h * 0.9).max(20.0);
    let scale = (max_w / iw as f32).min(max_h / ih as f32).min(1.0);
    let dw = (iw as f32 * scale).max(16.0).round();
    let dh = (ih as f32 * scale).max(16.0).round();
    let x = st.sel.x + (st.sel.w - dw) / 2.0;
    let y = st.sel.y + (st.sel.h - dh) / 2.0;
    let arc = Arc::new(img);
    let dw_u = dw.max(1.0) as u32;
    let dh_u = dh.max(1.0) as u32;
    let display = image::imageops::resize(arc.as_ref(), dw_u, dh_u, image::imageops::FilterType::Triangle);
    let slint_img = Image::from_rgba8(SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(display.as_raw(), dw_u, dh_u));
    push_undo(&mut st);
    st.doc.shapes.push(ShapeData {
        kind: ShapeKind::Image { x, y, w: dw, h: dh, img: arc },
        color: [255, 255, 255, 255],
        stroke_width: 0.0,
        dash: 0.0,
        image_handle: Some(slint_img),
    });
    st.selected_image = Some(st.doc.shapes.len() - 1);
    st.tool = 7;
    st.cfg.last_tool = 7;
    st.cfg.save();
    st.popup = 0;
    ui.set_tool(7);
    sync_popup(ui, &st);
    sync_shapes(ui, &st);
}

fn paste_image(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let Some((w, h, rgba)) = clipboard::read_image() else {
        log("paste: no image in clipboard");
        return;
    };
    let Some(img) = image::RgbaImage::from_raw(w, h, rgba) else { return };
    insert_image(ui, state, img);
}

fn pick_image_file(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let path = open_file_dialog();
    focus_existing_overlay(ui);
    let Some(path) = path else { return };
    match image::open(&path) {
        Ok(img) => insert_image(ui, state, img.to_rgba8()),
        Err(e) => log(&format!("open image failed: {e}")),
    }
}

fn delete_selected_image(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    let mut st = state.borrow_mut();
    let Some(idx) = st.selected_image.take() else { return };
    if idx < st.doc.shapes.len() && matches!(st.doc.shapes[idx].kind, ShapeKind::Image { .. }) {
        push_undo(&mut st);
        st.doc.shapes.remove(idx);
        sync_shapes(ui, &st);
    }
}

// ---------------------------------------------------------------------------
// Hook events
// ---------------------------------------------------------------------------

fn handle_hook_event(ui: &AppWindow, state: &Rc<RefCell<AppState>>, kind: u8) {
    match kind {
        hotkey::EV_CAPTURE => {
            hotkey::CAPTURE_STARTING.store(false, Ordering::SeqCst);
            if state.borrow().state == 0 {
                start_capture(ui, state, CaptureMode::Editor);
            } else {
                // Pressing the capture hotkey while already capturing brings the overlay
                // back to the foreground (never wipes existing annotations).
                focus_existing_overlay(ui);
            }
        }
        hotkey::EV_SETTINGS => {
            hotkey::CAPTURE_STARTING.store(false, Ordering::SeqCst);
            let (state_val, settings_open) = {
                let st = state.borrow();
                (st.state, st.settings_open)
            };
            if state_val == 0 {
                start_capture(ui, state, CaptureMode::Settings);
            } else if settings_open {
                close_settings(ui, state);
            } else {
                open_settings(ui, state, false);
            }
        }
        hotkey::EV_RECORDED => handle_recorded(ui, state),
        hotkey::EV_QUICK => {
            hotkey::CAPTURE_STARTING.store(false, Ordering::SeqCst);
            if state.borrow().state == 0 {
                start_capture(ui, state, CaptureMode::Quick);
            } else {
                focus_existing_overlay(ui);
            }
        }
        _ => {}
    }
}

fn set_tool(ui: &AppWindow, state: &Rc<RefCell<AppState>>, tool: i32) {
    let mut st = state.borrow_mut();
    if st.state != 2 || st.quick_mode {
        return;
    }
    if st.editing_text.is_some() {
        drop(st);
        commit_text(ui, state);
        st = state.borrow_mut();
    }
    if (1..=3).contains(&tool) {
        st.cfg.shape_tool = tool;
    }
    st.tool = tool;
    st.cfg.last_tool = tool;
    st.cfg.save();
    st.popup = 0;
    ui.set_tool(tool);
    sync_popup(ui, &st);
    sync_style_props(ui, &st);
}

/// Map Cyrillic JCUKEN letters (and ASCII control codes sent for Ctrl+letter) to Latin
/// shortcut equivalents so keyboard shortcuts work identically on Russian and English layouts.
fn normalize_shortcut_char(c: char) -> char {
    let lc = c.to_lowercase().next().unwrap_or(c);
    match lc {
        'с' => 'c',
        'м' => 'v',
        'я' => 'z',
        'и' => 'b',
        'е' => 't',
        'у' => 'e',
        'ы' => 's',
        'д' => 'l',
        'ш' => 'i',
        '\u{3}' => 'c',   // Ctrl+C
        '\u{16}' => 'v',  // Ctrl+V
        '\u{13}' => 's',  // Ctrl+S
        '\u{1a}' => 'z',  // Ctrl+Z
        '\u{19}' => 'y',  // Ctrl+Y
        other => other,
    }
}

fn handle_escape(ui: &AppWindow, state: &Rc<RefCell<AppState>>) {
    enum Act { Rec, Settings, Popup, Text, Cancel }
    let act = {
        let st = state.borrow();
        if st.state == 0 {
            return;
        }
        if st.recording != 0 || hotkey::RECORDING.load(Ordering::SeqCst) {
            Act::Rec
        } else if st.settings_open {
            Act::Settings
        } else if st.popup != 0 {
            Act::Popup
        } else if st.editing_text.is_some() {
            Act::Text
        } else {
            Act::Cancel
        }
    };
    match act {
        Act::Rec => {
            let mut st = state.borrow_mut();
            cancel_recording(ui, &mut st);
            sync_settings(ui, &st);
        }
        Act::Settings => close_settings(ui, state),
        Act::Popup => {
            let mut st = state.borrow_mut();
            st.popup = 0;
            sync_popup(ui, &st);
        }
        Act::Text => cancel_text(ui, state),
        Act::Cancel => cancel(ui, state),
    }
}

fn handle_key(ui: &AppWindow, state: &Rc<RefCell<AppState>>, text: &str, ctrl: bool, alt: bool, shift: bool, meta: bool) -> bool {
    let state_val = state.borrow().state;
    if state_val == 0 {
        return false;
    }
    if text == "\u{1b}" || text.eq_ignore_ascii_case("escape") {
        handle_escape(ui, state);
        return true;
    }

    if state.borrow().settings_open || state.borrow().recording != 0 {
        return false;
    }

    if text == "\n" || text == "\r" || text.eq_ignore_ascii_case("return") {
        if state.borrow().state == 2 {
            copy_and_close(ui, state);
            return true;
        }
        return false;
    }

    // While typing text or in quick-copy mode only Esc/Enter above apply.
    if state.borrow().editing_text.is_some() || state.borrow().quick_mode {
        return false;
    }

    let Some(ch) = text.chars().next() else { return false };
    if text.chars().count() > 1 {
        return false;
    }
    if ch == '\u{7f}' {
        if state.borrow().state == 2 && state.borrow().tool == 7 {
            delete_selected_image(ui, state);
            return true;
        }
        return false;
    }

    let k = normalize_shortcut_char(ch);
    let ctrl = ctrl && !alt && !meta; // ignore AltGr (Ctrl+Alt)
    let plain = !ctrl && !alt && !meta;

    if state.borrow().state != 2 {
        return false;
    }

    if ctrl {
        match (k, shift) {
            ('z', false) => undo(ui, state),
            ('z', true) | ('y', _) => redo(ui, state),
            ('c', _) => copy_and_close(ui, state),
            ('s', _) => save_image(ui, state),
            ('v', _) => paste_image(ui, state),
            _ => return false,
        }
        return true;
    }
    if plain {
        match k {
            'b' => set_tool(ui, state, 0),
            't' => set_tool(ui, state, 4),
            'e' => set_tool(ui, state, 5),
            's' => {
                let t = state.borrow().cfg.shape_tool;
                set_tool(ui, state, t);
            }
            'l' => set_tool(ui, state, 6),
            'i' => set_tool(ui, state, 7),
            _ => return false,
        }
        return true;
    }
    false
}

// ---------------------------------------------------------------------------
// Main
// ---------------------------------------------------------------------------

fn main() -> Result<(), slint::PlatformError> {
    std::panic::set_hook(Box::new(|info| {
        log(&format!("PANIC: {info}"));
    }));
    std::env::set_var("SLINT_SCALE_FACTOR", "1");

    // Keep the single-instance mutex handle alive for the entire process lifetime:
    // `HANDLE` in the `windows` crate closes itself on Drop, so a temporary handle here
    // used to release the mutex immediately and let multiple instances run together.
    let mutex_wide: Vec<u16> = {
        let name = if cfg!(debug_assertions) {
            std::env::var("SNIPPINGT_TEST_MUTEX").unwrap_or_else(|_| "Local\\SnippingT".to_string())
        } else {
            "Local\\SnippingT".to_string()
        };
        name.encode_utf16().chain(std::iter::once(0)).collect()
    };
    let event_wide: Vec<u16> = {
        let name = if cfg!(debug_assertions) {
            std::env::var("SNIPPINGT_TEST_EVENT").unwrap_or_else(|_| "Local\\SnippingT_OpenSettings".to_string())
        } else {
            "Local\\SnippingT_OpenSettings".to_string()
        };
        name.encode_utf16().chain(std::iter::once(0)).collect()
    };

    let m_res = unsafe { CreateMutexW(None, true, PCWSTR(mutex_wide.as_ptr())) };
    let m_err = unsafe { GetLastError() };
    let _mutex_handle: Option<windows::Win32::Foundation::HANDLE> = match m_res {
        Ok(h) if m_err == ERROR_ALREADY_EXISTS => {
            // A previous instance already runs: ask it to open settings and exit.
            unsafe {
                if let Ok(ev) = OpenEventW(EVENT_MODIFY_STATE, false, PCWSTR(event_wide.as_ptr())) {
                    let _ = SetEvent(ev);
                    let _ = windows::Win32::Foundation::CloseHandle(ev);
                }
                let _ = windows::Win32::Foundation::CloseHandle(h);
            }
            return Ok(());
        }
        // Kept in `_mutex_handle` until main exits (HANDLE is Copy without Drop, so the OS
        // mutex stays owned for the whole lifetime of this process).
        Ok(h) => Some(h),
        Err(e) => {
            log(&format!("CreateMutexW failed: {e:?}"));
            None
        }
    };

    if let Err(e) = slint::BackendSelector::new().renderer_name("software".into()).select() {
        log(&format!("software renderer unavailable: {e}"));
    }

    // Remove setup files downloaded by a previous update (the running installer, if any,
    // keeps its own file locked and is skipped).
    update::cleanup_update_temp();

    let cfg = Config::load();
    let ui = AppWindow::new()?;
    let state = Rc::new(RefCell::new(AppState::new(cfg)));
    MAIN_CTX.with(|ctx| *ctx.borrow_mut() = Some((ui.as_weak(), state.clone())));

    // Named event lets a second instance (or Start Menu shortcut) open settings in the
    // already running background instance.
    unsafe {
        if let Ok(ev) = CreateEventW(None, false, false, PCWSTR(event_wide.as_ptr())) {
            // Handle value is an OS handle valid in this process for its lifetime; pass as usize
            // because `HANDLE(*mut c_void)` is not Send across threads.
            let ev_raw = ev.0 as usize;
            std::thread::spawn(move || {
                let ev = windows::Win32::Foundation::HANDLE(ev_raw as *mut core::ffi::c_void);
                loop {
                    if WaitForSingleObject(ev, INFINITE).0 != 0 {
                        break;
                    }
                    trigger_from_hook(hotkey::EV_SETTINGS);
                }
            });
        }
    }

    hotkey::set_hotkeys(&state.borrow().cfg.hotkey, &state.borrow().cfg.quick_hotkey, &state.borrow().cfg.settings_hotkey);
    {
        let mut st = state.borrow_mut();
        apply_ui_scale(&ui, &mut st);
        sync_settings(&ui, &st);
        sync_shapes(&ui, &st);
        sync_blurs(&ui, &st);
    }
    ui.set_app_version(format!("v{}", env!("CARGO_PKG_VERSION")).into());
    ui.set_state(0);
    let _ = ui.window().hide();

    // Pointer events
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_pointer_event(move |kind, x, y, button| {
            if let Some(ui) = ui_weak.upgrade() {
                handle_pointer(&ui, &state, kind, x, y, button);
            }
        });
    }
    // Toolbar drag
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_toolbar_drag(move |kind, x, y| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.cfg.fixed_top_center {
                return;
            }
            match kind {
                0 => {
                    st.toolbar_drag_offset = Some(Point::new(x - st.toolbar_x, y - st.toolbar_y));
                }
                1 => {
                    if let Some(off) = st.toolbar_drag_offset {
                        if st.quick_mode {
                            return;
                        }
                        let scale = panel_scale(&st.cfg);
                        let (lw, _) = layout(&st.cfg);
                        let tw = lw * scale;
                        let th = TOOLBAR_H * scale;
                        st.toolbar_w = tw;
                        let (wx, wy, ww, wh) = local_work_area(&st, x, y);
                        st.toolbar_x = (x - off.x).clamp(wx + 8.0, (wx + ww - tw - 8.0).max(wx + 8.0));
                        st.toolbar_y = (y - off.y).clamp(wy + 8.0, (wy + wh - th - 8.0).max(wy + 8.0));
                        sync_toolbar_props(&ui, &st);
                        sync_popup(&ui, &st);
                    }
                }
                2 => {
                    st.toolbar_drag_offset = None;
                }
                _ => {}
            }
        });
    }
    // Tool buttons
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_tool_changed(move |tool| {
            if let Some(ui) = ui_weak.upgrade() {
                let mut st = state.borrow_mut();
                if st.state != 2 {
                    return;
                }
                if st.editing_text.is_some() {
                    drop(st);
                    commit_text(&ui, &state);
                    st = state.borrow_mut();
                }
                st.tool = tool;
                st.cfg.last_tool = tool;
                st.cfg.save();
                st.popup = 0;
                ui.set_tool(tool);
                sync_popup(&ui, &st);
                sync_style_props(&ui, &st);
            }
        });
    }
    // Popup toggles
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_popup_toggle(move |id| {
            let Some(ui) = ui_weak.upgrade() else { return };
            let mut st = state.borrow_mut();
            if st.state != 2 {
                return;
            }
            if st.editing_text.is_some() {
                drop(st);
                commit_text(&ui, &state);
                st = state.borrow_mut();
            }
            if st.popup == id {
                st.popup = 0;
            } else {
                st.popup = id;
                match id {
                    2 => {
                        if !(1..=3).contains(&st.tool) {
                            st.tool = st.cfg.shape_tool;
                            st.cfg.last_tool = st.tool;
                            st.cfg.save();
                            ui.set_tool(st.tool);
                        }
                    }
                    3 => {
                        st.tool = 6;
                        st.cfg.last_tool = 6;
                        st.cfg.save();
                        ui.set_tool(6);
                        refresh_crab_if_needed(&ui, &mut st);
                    }
                    4 => {
                        st.tool = 7;
                        st.cfg.last_tool = 7;
                        st.cfg.save();
                        ui.set_tool(7);
                    }
                    5 => {
                        st.tool = 4;
                        st.cfg.last_tool = 4;
                        st.cfg.save();
                        ui.set_tool(4);
                    }
                    _ => {}
                }
            }
            sync_popup(&ui, &st);
            sync_style_props(&ui, &st);
        });
    }
    // Color / size
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_color_changed(move |c| {
            let mut st = state.borrow_mut();
            let rgba = [c.red(), c.green(), c.blue(), c.alpha()];
            st.color = rgba;
            st.cfg.color = rgba;
            st.cfg.add_recent_color(rgba);
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_current_color(c);
                if rgba[3] == 255 {
                    ui.set_color_opacity(100.0);
                }
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_recent_color_changed(move |c| {
            let mut st = state.borrow_mut();
            let rgba = [c.red(), c.green(), c.blue(), c.alpha()];
            st.color = rgba;
            st.cfg.color = rgba;
            st.cfg.add_recent_color(rgba);
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_current_color(c);
                ui.set_color_opacity(100.0);
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_custom_color(move || {
            let cur = state.borrow().color;
            let chosen = choose_color(cur);
            if let Some(ui) = ui_weak.upgrade() {
                focus_existing_overlay(&ui);
                if let Some(c) = chosen {
                    let mut st = state.borrow_mut();
                    st.color = c;
                    st.cfg.color = c;
                    st.cfg.add_recent_color(c);
                    st.cfg.save();
                    ui.set_current_color(to_slint_color(c));
                    ui.set_color_opacity(100.0);
                    sync_style_props(&ui, &st);
                }
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_opacity_changed(move |v| {
            let mut st = state.borrow_mut();
            let a = (v.clamp(0.0, 100.0) / 100.0 * 255.0).round() as u8;
            st.color[3] = a;
            st.cfg.color = st.color;
            st.cfg.save();
            let c = st.color;
            drop(st);
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_current_color(to_slint_color(c));
            }
        });
    }
    {
        let state = state.clone();
        ui.on_size_changed(move |s| {
            let mut st = state.borrow_mut();
            st.brush_size = s;
            st.cfg.brush_size = s;
            st.cfg.save();
        });
    }
    // Undo / redo / clear / copy / save / cancel
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_undo(move || {
            if let Some(ui) = ui_weak.upgrade() {
                undo(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_redo(move || {
            if let Some(ui) = ui_weak.upgrade() {
                redo(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_clear_all(move || {
            if let Some(ui) = ui_weak.upgrade() {
                clear_all(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_copy(move || {
            if let Some(ui) = ui_weak.upgrade() {
                copy_and_close(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_save(move || {
            if let Some(ui) = ui_weak.upgrade() {
                save_image(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_cancel(move || {
            if let Some(ui) = ui_weak.upgrade() {
                cancel(&ui, &state);
            }
        });
    }
    // Text editing
    {
        let state = state.clone();
        ui.on_text_edited(move |t| {
            if let Some(edit) = &mut state.borrow_mut().editing_text {
                edit.text = t.to_string();
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_committed(move || {
            if let Some(ui) = ui_weak.upgrade() {
                commit_text(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_cancelled(move || {
            if let Some(ui) = ui_weak.upgrade() {
                cancel_text(&ui, &state);
            }
        });
    }
    // Shapes popup
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_shape_tool_changed(move |t| {
            let mut st = state.borrow_mut();
            if !(1..=3).contains(&t) {
                return;
            }
            st.cfg.shape_tool = t;
            st.tool = t;
            st.cfg.last_tool = t;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_tool(t);
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_shape_dash_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.shape_dash = v.clamp(0.0, 100.0);
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_arrow_double_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.arrow_double = v;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    // Blur popup
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_blur_mode_changed(move |m| {
            let mut st = state.borrow_mut();
            st.cfg.blur_mode = if m == 1 { 1 } else { 0 };
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_blur_radius_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.blur_radius = v.clamp(5.0, 100.0);
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    // Image popup
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_image_pick_file(move || {
            if let Some(ui) = ui_weak.upgrade() {
                pick_image_file(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_image_paste(move || {
            if let Some(ui) = ui_weak.upgrade() {
                paste_image(&ui, &state);
            }
        });
    }
    // Text popup
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_font_changed(move |f| {
            let mut st = state.borrow_mut();
            st.cfg.text_font = f.to_string();
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_bold_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.text_bold = v;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_italic_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.text_italic = v;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_underline_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.text_underline = v;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_strike_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.text_strike = v;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_text_size_changed(move |v| {
            let mut st = state.borrow_mut();
            st.cfg.text_size = v.clamp(12.0, 96.0);
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                sync_style_props(&ui, &st);
            }
        });
    }
    // Settings
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_open_settings(move || {
            if let Some(ui) = ui_weak.upgrade() {
                open_settings(&ui, &state, false);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_settings_close(move || {
            if let Some(ui) = ui_weak.upgrade() {
                close_settings(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_settings_record(move |kind| {
            let mut st = state.borrow_mut();
            ui_hotkey_record(&mut st, kind, &ui_weak);
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_settings_toggle_button(move |id, visible| {
            if let Some(ui) = ui_weak.upgrade() {
                settings_toggle_button(&ui, &state, id.as_str(), visible);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_settings_toggle_always(move |v| {
            let mut st = state.borrow_mut();
            if let Some(ui) = ui_weak.upgrade() {
                cancel_recording(&ui, &mut st);
            }
            st.cfg.always_visible = v;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_always_visible(v);
                sync_visibility(&ui, &st);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_settings_toggle_fixed(move |v| {
            let mut st = state.borrow_mut();
            if let Some(ui) = ui_weak.upgrade() {
                cancel_recording(&ui, &mut st);
                ui.set_fixed_top_center(v);
                if v {
                    place_toolbar_for_selection(&ui, &mut st);
                } else {
                    clamp_toolbar(&ui, &mut st);
                }
                sync_popup(&ui, &st);
            }
            st.cfg.fixed_top_center = v;
            st.cfg.save();
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_settings_reset(move || {
            if let Some(ui) = ui_weak.upgrade() {
                settings_reset(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_update_install(move || {
            if let Some(ui) = ui_weak.upgrade() {
                start_update_install(&ui, &state);
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_ui_scale_changed(move |v| {
            let scale = (v.clamp(75.0, 200.0) / 100.0).clamp(0.75, 2.0);
            let mut st = state.borrow_mut();
            if let Some(ui) = ui_weak.upgrade() {
                cancel_recording(&ui, &mut st);
            }
            if (st.cfg.ui_scale - scale).abs() < 0.001 {
                return;
            }
            st.cfg.ui_scale = scale;
            st.cfg.save();
            if let Some(ui) = ui_weak.upgrade() {
                ui.set_ui_scale_label(format!("{}%", (scale * 100.0).round() as i32).into());
            }
        });
    }
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.on_ui_scale_committed(move || {
            let mut st = state.borrow_mut();
            if (st.cfg.ui_scale - st.applied_scale).abs() > 0.001 {
                if let Some(ui) = ui_weak.upgrade() {
                    apply_ui_scale(&ui, &mut st);
                }
            }
        });
    }

    ui.on_hotkey_key({
        let state = state.clone();
        let ui_weak = ui.as_weak();
        move |text, ctrl, alt, shift, meta| {
            let Some(ui) = ui_weak.upgrade() else { return false };
            handle_key(&ui, &state, text.as_str(), ctrl, alt, shift, meta)
        }
    });

    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        ui.window().on_close_requested(move || {
            if let Some(ui) = ui_weak.upgrade() {
                hide_overlay(&ui, &state);
            }
            CloseRequestResponse::KeepWindowShown
        });
    }

    hotkey::install_hook();

    let timer = slint::Timer::default();
    {
        let state = state.clone();
        let ui_weak = ui.as_weak();
        timer.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_millis(25),
            move || {
                let Some(ui) = ui_weak.upgrade() else { return };
                let active_state = {
                    let st = state.borrow();
                    st.state
                };
                if active_state == 0 {
                    if ui.get_toolbar_hovered() {
                        ui.set_toolbar_hovered(false);
                    }
                    return;
                }

                // Watchdog: if the user switches to another application (Alt+Tab, taskbar),
                // close the fullscreen overlay instead of leaving it on top of their windows
                // or intercepting their input. Modal dialogs of ours are exempt.
                let mut should_close_for_focus = false;
                if !MODAL_DIALOG_OPEN.load(Ordering::SeqCst) {
                    let hwnd = current_hwnd();
                    if hwnd.0 as isize != 0 {
                        let fg = unsafe { GetForegroundWindow() };
                        if fg.0 as isize != 0 && fg != hwnd {
                            let mut pid = 0u32;
                            unsafe { GetWindowThreadProcessId(fg, Some(&mut pid)) };
                            let same_process = pid == std::process::id();
                            if !same_process && state.borrow().shown_at.elapsed().as_millis() > 450 {
                                should_close_for_focus = true;
                            }
                        }
                    }
                }

                {
                    let st = state.borrow();
                    if st.state == 2 && !st.quick_mode {
                        let mut pt = POINT { x: 0, y: 0 };
                        let ok = unsafe { GetCursorPos(&mut pt).is_ok() };
                        let lx = pt.x as f32 - st.origin_x as f32;
                        let ly = pt.y as f32 - st.origin_y as f32;
                        let th = TOOLBAR_H * panel_scale(&st.cfg);
                        let mut hovered = ok
                            && lx >= st.toolbar_x
                            && lx <= st.toolbar_x + st.toolbar_w
                            && ly >= st.toolbar_y
                            && ly <= st.toolbar_y + th;
                        if st.popup != 0 || st.settings_open || st.toolbar_drag_offset.is_some() {
                            hovered = true;
                        }
                        if hovered != ui.get_toolbar_hovered() {
                            ui.set_toolbar_hovered(hovered);
                        }
                    } else if ui.get_toolbar_hovered() {
                        ui.set_toolbar_hovered(false);
                    }
                }

                if should_close_for_focus && state.borrow().state != 0 {
                    hide_overlay(&ui, &state);
                }
            },
        );
    }

    let result = slint::run_event_loop_until_quit();
    drop(timer);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_center_on_one_monitor_not_between_monitors() {
        let scale = 1.5;
        let sw = 640.0 * scale;

        // Right monitor work area (1920..3840 x 0..1040) on a dual-monitor desktop.
        let (sx, sy, _) = compute_settings_placement((1920.0, 0.0, 1920.0, 1040.0), scale, SETTINGS_CONTENT_H);
        assert!(sx >= 1920.0, "settings must not start left of the target monitor: sx={sx}");
        assert!(sx + sw <= 3840.0, "settings must not spill onto another monitor");
        // Centered on the second monitor (center ~ 2880), never at virtual desktop center (1920).
        assert!((sx + sw / 2.0 - 2880.0).abs() < 1.0);
        assert!(sy >= 0.0 && sy < 1040.0);

        // Left monitor to the LEFT of primary (negative screen coordinates, local work area negative).
        let (lx, ly, _) = compute_settings_placement((-1920.0, 0.0, 1920.0, 1040.0), scale, SETTINGS_CONTENT_H);
        assert!(lx >= -1920.0 && lx + sw <= 0.0, "must fit inside negative-coord monitor: {lx}");
        assert!((lx + sw / 2.0 - (-960.0)).abs() < 1.0);
        assert!(ly >= 0.0);

        // Small 1366x768 laptop work area: panel height shrinks so it stays inside work area.
        let (_, sy_small, lh_small) = compute_settings_placement((0.0, 0.0, 1366.0, 728.0), scale, SETTINGS_CONTENT_H);
        assert!(sy_small + lh_small * scale <= 728.0);
        assert!(lh_small > 0.0);
    }

    #[test]
    fn hotkey_recording_accepts_printscreen_and_reports_conflicts() {
        let cfg = Config::default(); // capture = Win+Shift+S, quick = PrintScreen, settings = Win+Shift+O

        // Bare PrintScreen can be bound to editor when not conflicting with quick.
        let mut c1 = cfg.clone();
        c1.quick_hotkey = HotkeyCfg { win: false, ctrl: true, alt: false, shift: true, vk: 0x53 };
        let d = evaluate_hotkey_recording(1, 0x2C, 0, &c1);
        match d {
            HotkeyDecision::Accept(hk) => {
                assert_eq!(hk.vk, 0x2C);
                assert!(!hk.win && !hk.ctrl && !hk.alt && !hk.shift);
            }
            other => panic!("expected Accept for bare PrintScreen, got {other:?}"),
        }

        // F-key without modifiers is also allowed for quick mode.
        assert!(matches!(evaluate_hotkey_recording(3, 0x74, 0, &cfg), HotkeyDecision::Accept(_)));

        // Bare letter rejected -> invalid (recording continues in caller).
        assert!(matches!(evaluate_hotkey_recording(1, 0x53, 0, &cfg), HotkeyDecision::Invalid(_)));

        // Conflict with quick (PrintScreen already bound to quick by default) -> Conflict, not silent keep.
        assert!(matches!(evaluate_hotkey_recording(1, 0x2C, 0, &cfg), HotkeyDecision::Conflict(_)));
        // Conflict with settings (Win+Shift+O).
        assert!(matches!(evaluate_hotkey_recording(1, 0x4F, 1 | 8, &cfg), HotkeyDecision::Conflict(_)));
        // Same combo on its OWN slot is fine (re-saving current binding).
        assert!(matches!(evaluate_hotkey_recording(1, 0x53, 1 | 8, &cfg), HotkeyDecision::Accept(_)));

        // Esc (vk=0) cancels cleanly.
        assert_eq!(evaluate_hotkey_recording(1, 0, 0, &cfg), HotkeyDecision::Cancel);
    }

    #[test]
    fn shortcut_char_normalizes_russian_layout() {
        assert_eq!(normalize_shortcut_char('с'), 'c');
        assert_eq!(normalize_shortcut_char('м'), 'v');
        assert_eq!(normalize_shortcut_char('я'), 'z');
        assert_eq!(normalize_shortcut_char('и'), 'b');
        assert_eq!(normalize_shortcut_char('е'), 't');
        assert_eq!(normalize_shortcut_char('у'), 'e');
        assert_eq!(normalize_shortcut_char('ы'), 's');
        assert_eq!(normalize_shortcut_char('д'), 'l');
        assert_eq!(normalize_shortcut_char('ш'), 'i');
        assert_eq!(normalize_shortcut_char('C'), 'c');
    }
}
