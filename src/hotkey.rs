use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use windows::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYBD_EVENT_FLAGS,
    KEYEVENTF_EXTENDEDKEY, KEYEVENTF_KEYUP, VK_ESCAPE,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, SetWindowsHookExW, UnhookWindowsHookEx,
    KBDLLHOOKSTRUCT, LLKHF_EXTENDED, LLKHF_INJECTED, MSG, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP,
    WM_QUIT, WM_SYSKEYDOWN, WM_SYSKEYUP,
};

use crate::config::{is_modifier_vk, HotkeyCfg};

pub const EV_CAPTURE: u8 = 1;
pub const EV_SETTINGS: u8 = 2;
pub const EV_RECORDED: u8 = 3;
pub const EV_QUICK: u8 = 4;

pub static CAPTURE_STARTING: AtomicBool = AtomicBool::new(false);
pub static RECORDING: AtomicBool = AtomicBool::new(false);
pub static RECORDED_VK: AtomicU32 = AtomicU32::new(u32::MAX);
pub static RECORDED_MODS: AtomicU32 = AtomicU32::new(0);

struct HotkeySlots {
    win: AtomicBool,
    ctrl: AtomicBool,
    alt: AtomicBool,
    shift: AtomicBool,
    vk: AtomicU32,
}

impl HotkeySlots {
    const fn new(win: bool, shift: bool, vk: u32) -> Self {
        Self {
            win: AtomicBool::new(win),
            ctrl: AtomicBool::new(false),
            alt: AtomicBool::new(false),
            shift: AtomicBool::new(shift),
            vk: AtomicU32::new(vk),
        }
    }

    fn set(&self, hk: &HotkeyCfg) {
        self.win.store(hk.win, Ordering::SeqCst);
        self.ctrl.store(hk.ctrl, Ordering::SeqCst);
        self.alt.store(hk.alt, Ordering::SeqCst);
        self.shift.store(hk.shift, Ordering::SeqCst);
        self.vk.store(hk.vk, Ordering::SeqCst);
    }

    fn matches(&self, vk: u32, mods: u32) -> bool {
        matches_cfg(vk, mods, self.win.load(Ordering::SeqCst), self.ctrl.load(Ordering::SeqCst),
            self.alt.load(Ordering::SeqCst), self.shift.load(Ordering::SeqCst), self.vk.load(Ordering::SeqCst))
    }
}

static CAPTURE_HK: HotkeySlots = HotkeySlots::new(true, true, 0x53);
static QUICK_HK: HotkeySlots = HotkeySlots::new(false, false, 0x2C);
static SETTINGS_HK: HotkeySlots = HotkeySlots::new(true, true, 0x4F);

/// Non-modifier key whose key-down we swallowed for a hotkey or recording: swallow its repeats
/// and its matching key-up so the shell/app never sees a partial chord.
static SWALLOW_KEY_VK: AtomicU32 = AtomicU32::new(0);

/// Physical Win key-down was swallowed and has NOT been delivered to the shell yet.
/// Invariant: physical Win key-up is NEVER swallowed while WIN_HELD == false. Because of this,
/// Windows can never receive a Win-down without a matching Win-up -> Win key can never stick.
static WIN_HELD: AtomicBool = AtomicBool::new(false);
/// One of our Win-modifier hotkeys consumed the chord currently held in WIN_HELD.
static WIN_CONSUMED: AtomicBool = AtomicBool::new(false);
static WIN_HELD_VK: AtomicU32 = AtomicU32::new(0x5B);
static WIN_HELD_EXT: AtomicBool = AtomicBool::new(false);

pub fn set_hotkeys(capture: &HotkeyCfg, quick: &HotkeyCfg, settings: &HotkeyCfg) {
    CAPTURE_HK.set(capture);
    QUICK_HK.set(quick);
    SETTINGS_HK.set(settings);
}

fn matches_cfg(
    vk: u32,
    mods: u32,
    want_win: bool,
    want_ctrl: bool,
    want_alt: bool,
    want_shift: bool,
    want_vk: u32,
) -> bool {
    let want = (if want_win { 1 } else { 0 })
        | (if want_ctrl { 2 } else { 0 })
        | (if want_alt { 4 } else { 0 })
        | (if want_shift { 8 } else { 0 });
    vk == want_vk && mods == want
}

fn async_down(vk: u32) -> bool {
    unsafe { (GetAsyncKeyState(vk as i32) & 0x8000u16 as i16) != 0 }
}

/// Physical modifier bits (1 Win, 2 Ctrl, 4 Alt, 8 Shift) read directly from async key state.
/// Unlike a software counter updated only by hook callbacks, this cannot get stuck after UAC,
/// secure desktop, lock screen or a restarted hook thread.
fn current_mods() -> u32 {
    let win = WIN_HELD.load(Ordering::SeqCst) || async_down(0x5B) || async_down(0x5C);
    let ctrl = async_down(0x11) || async_down(0xA2) || async_down(0xA3);
    let alt = async_down(0x12) || async_down(0xA4) || async_down(0xA5);
    let shift = async_down(0x10) || async_down(0xA0) || async_down(0xA1);
    (if win { 1 } else { 0 })
        | (if ctrl { 2 } else { 0 })
        | (if alt { 4 } else { 0 })
        | (if shift { 8 } else { 0 })
}

const OWN_INJECT_MAGIC: usize = 0x534E_4950;

fn make_key_input(vk: u32, extended: bool, up: bool) -> INPUT {
    let mut flags = KEYBD_EVENT_FLAGS(0);
    if extended {
        flags |= KEYEVENTF_EXTENDEDKEY;
    }
    if up {
        flags |= KEYEVENTF_KEYUP;
    }
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: windows::Win32::UI::Input::KeyboardAndMouse::VIRTUAL_KEY(vk as u16),
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OWN_INJECT_MAGIC,
            },
        },
    }
}

fn send_keys(inputs: &[INPUT]) {
    if inputs.is_empty() {
        return;
    }
    unsafe {
        let _ = SendInput(
            inputs,
            std::mem::size_of::<INPUT>() as i32,
        );
    }
}

fn inject_win_tap(vk: u32, ext: bool) {
    send_keys(&[make_key_input(vk, ext, false), make_key_input(vk, ext, true)]);
}

fn is_win_key(vk: u32) -> bool {
    vk == 0x5B || vk == 0x5C
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    let wp = wparam.0 as u32;
    let down = wp == WM_KEYDOWN || wp == WM_SYSKEYDOWN;
    let up = wp == WM_KEYUP || wp == WM_SYSKEYUP;
    if !down && !up {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    let kb = &*(lparam.0 as *const KBDLLHOOKSTRUCT);
    let vk = kb.vkCode;
    // Never touch keys injected by our own SendInput replay (marked via dwExtraInfo).
    if kb.dwExtraInfo == OWN_INJECT_MAGIC {
        return CallNextHookEx(None, code, wparam, lparam);
    }
    // Release builds also ignore all other synthetic input; debug builds accept it for testing.
    if !cfg!(debug_assertions) && (kb.flags.0 & LLKHF_INJECTED.0) != 0 {
        return CallNextHookEx(None, code, wparam, lparam);
    }

    // Swallowed non-modifier hotkey key: its key-down never reached Windows, so swallowing
    // its repeats and key-up is balanced and prevents Start-menu/SnippingTool side effects.
    let swallowed = SWALLOW_KEY_VK.load(Ordering::SeqCst);
    if swallowed != 0 && vk == swallowed {
        if up {
            SWALLOW_KEY_VK.store(0, Ordering::SeqCst);
        }
        return LRESULT(1);
    }

    // Hotkey recording in settings: swallow key-downs only, pass key-ups through so no
    // modifier can ever remain pressed in the OS.
    if RECORDING.load(Ordering::SeqCst) {
        if up {
            return CallNextHookEx(None, code, wparam, lparam);
        }
        if is_modifier_vk(vk) {
            return LRESULT(1);
        }
        if vk == VK_ESCAPE.0 as u32 {
            RECORDED_VK.store(0, Ordering::SeqCst);
            RECORDING.store(false, Ordering::SeqCst);
            crate::trigger_from_hook(EV_RECORDED);
            return LRESULT(1);
        }
        RECORDED_MODS.store(current_mods(), Ordering::SeqCst);
        RECORDED_VK.store(vk, Ordering::SeqCst);
        SWALLOW_KEY_VK.store(vk, Ordering::SeqCst);
        RECORDING.store(false, Ordering::SeqCst);
        crate::trigger_from_hook(EV_RECORDED);
        return LRESULT(1);
    }

    // Win chord interception.
    if is_win_key(vk) {
        if down {
            WIN_HELD_VK.store(vk, Ordering::SeqCst);
            WIN_HELD_EXT.store((kb.flags.0 & LLKHF_EXTENDED.0) != 0 || vk == 0x5C, Ordering::SeqCst);
            WIN_CONSUMED.store(false, Ordering::SeqCst);
            WIN_HELD.store(true, Ordering::SeqCst);
            return LRESULT(1);
        }
        // Key-up: swallow ONLY if we are still holding the matching key-down back from the OS.
        if WIN_HELD.swap(false, Ordering::SeqCst) {
            let consumed = WIN_CONSUMED.swap(false, Ordering::SeqCst);
            if !consumed {
                let ext = WIN_HELD_EXT.load(Ordering::SeqCst);
                inject_win_tap(vk, ext);
            }
            return LRESULT(1);
        }
        // Win-down was already delivered to the OS -> Win-up MUST pass through to release it.
        WIN_CONSUMED.store(false, Ordering::SeqCst);
        return CallNextHookEx(None, code, wparam, lparam);
    }

    if down && !is_modifier_vk(vk) {
        let mods = current_mods();

        let matched_kind = if CAPTURE_HK.matches(vk, mods) {
            Some(EV_CAPTURE)
        } else if QUICK_HK.matches(vk, mods) {
            Some(EV_QUICK)
        } else if SETTINGS_HK.matches(vk, mods) {
            Some(EV_SETTINGS)
        } else {
            None
        };

        if let Some(kind) = matched_kind {
            SWALLOW_KEY_VK.store(vk, Ordering::SeqCst);
            if WIN_HELD.load(Ordering::SeqCst) {
                WIN_CONSUMED.store(true, Ordering::SeqCst);
            }
            if kind == EV_CAPTURE || kind == EV_QUICK {
                CAPTURE_STARTING.store(true, Ordering::SeqCst);
            }
            crate::trigger_from_hook(kind);
            return LRESULT(1);
        }

        // A non-hotkey key pressed while Win-down is held back is a normal Win shortcut (Win+E etc.).
        // Send Win-down and this key-down atomically in a single SendInput call so ordering is exact,
        // swallow the physical key-down, and let the physical key-up + Win-up pass through later.
        if WIN_HELD.load(Ordering::SeqCst) {
            let wvk = WIN_HELD_VK.load(Ordering::SeqCst);
            let wext = WIN_HELD_EXT.load(Ordering::SeqCst);
            let ext = (kb.flags.0 & LLKHF_EXTENDED.0) != 0;
            let batch = [
                make_key_input(wvk, wext, false),
                make_key_input(vk, ext, false),
            ];
            send_keys(&batch);
            WIN_HELD.store(false, Ordering::SeqCst);
            WIN_CONSUMED.store(false, Ordering::SeqCst);
            return LRESULT(1);
        }
    }

    CallNextHookEx(None, code, wparam, lparam)
}

pub fn install_hook() {
    std::thread::spawn(|| unsafe {
        loop {
            WIN_HELD.store(false, Ordering::SeqCst);
            WIN_CONSUMED.store(false, Ordering::SeqCst);
            SWALLOW_KEY_VK.store(0, Ordering::SeqCst);
            let hmod = GetModuleHandleW(None).ok();
            match SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), hmod.map(Into::into), 0) {
                Ok(hook) => {
                    crate::log("keyboard hook installed");
                    let mut msg: MSG = std::mem::zeroed();
                    loop {
                        let r = GetMessageW(&mut msg, None, 0, 0);
                        if r.0 <= 0 {
                            break;
                        }
                        let _ = DispatchMessageW(&msg);
                    }
                    let is_quit = msg.message == WM_QUIT;
                    let _ = UnhookWindowsHookEx(hook);
                    if is_quit {
                        break;
                    }
                    crate::log("keyboard hook loop ended; reinstalling");
                }
                Err(e) => {
                    crate::log(&format!("keyboard hook install failed: {e:?}"));
                }
            }
            std::thread::sleep(std::time::Duration::from_millis(300));
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_modifier_match() {
        assert!(matches_cfg(0x2C, 0, false, false, false, false, 0x2C));
        assert!(!matches_cfg(0x2C, 2, false, false, false, false, 0x2C));
        assert!(matches_cfg(0x53, 1 | 8, true, false, false, true, 0x53));
        assert!(!matches_cfg(0x53, 8, true, false, false, true, 0x53));
    }
}
