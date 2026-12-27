//! Thin Win32 layer for the overlay: global hotkeys, finding Valorant's window and staying above
//! it, focus-free clicks, and hit-region clipping. Everything here is an ordinary desktop query;
//! the game's process is never opened, read, or injected into.
//! Other platforms get no-op fallbacks so the crate still builds for development.
#![cfg_attr(not(windows), allow(dead_code))]

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hotkey {
    Toggle,
    Calibrate,
}

/// Valorant's window as the desktop sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct GameWindow {
    /// Client area in physical pixels on the virtual desktop: x, y, width, height.
    pub rect: [i32; 4],
    /// Not minimized, and the focused window (if another app's) doesn't cover it.
    pub in_front: bool,
}

/// Maximized windows and drop shadows spill a few pixels onto neighbouring monitors.
const OVERLAP_SLACK: i32 = 32;

/// Whether two rects (x, y, width, height) overlap by more than window-border spill.
fn overlaps(a: [i32; 4], b: [i32; 4]) -> bool {
    let shared = |i: usize| (a[i] + a[i + 2]).min(b[i] + b[i + 2]) - a[i].max(b[i]);
    shared(0) > OVERLAP_SLACK && shared(1) > OVERLAP_SLACK
}

/// Whether an `AppCompatFlags\Layers` entry (exe path → flags) has "Disable fullscreen
/// optimizations" ticked for Valorant.
fn disables_fullscreen_optimizations(exe: &str, flags: &str) -> bool {
    let file = exe.rsplit(['\\', '/']).next().unwrap_or(exe).to_ascii_lowercase();
    file.starts_with("valorant")
        && flags.split_whitespace().any(|f| f.eq_ignore_ascii_case("DISABLEDXMAXIMIZEDWINDOWEDMODE"))
}

/// `RegisterHotKey` modifier and virtual-key codes.
const MOD_ALT: u32 = 0x1;
const MOD_CONTROL: u32 = 0x2;
const MOD_SHIFT: u32 = 0x4;
const MOD_WIN: u32 = 0x8;

/// Parses "F8", "Shift+F8", "Ctrl+Alt+K", "Insert" into `(modifiers, virtual key)`.
pub fn parse_hotkey(spec: &str) -> Option<(u32, u32)> {
    let mut mods = 0;
    let mut key = None;
    for part in spec.split('+').map(str::trim) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "shift" => mods |= MOD_SHIFT,
            "alt" => mods |= MOD_ALT,
            "win" => mods |= MOD_WIN,
            k if key.is_none() => key = Some(virtual_key(k)?),
            _ => return None, // two non-modifier keys
        }
    }
    Some((mods, key?))
}

fn virtual_key(name: &str) -> Option<u32> {
    let named = match name {
        "insert" | "ins" => 0x2D,
        "delete" | "del" => 0x2E,
        "home" => 0x24,
        "end" => 0x23,
        "pageup" | "pgup" => 0x21,
        "pagedown" | "pgdn" => 0x22,
        "pause" => 0x13,
        "scrolllock" => 0x91,
        "tab" => 0x09,
        "`" | "backquote" => 0xC0,
        _ => 0,
    };
    if named != 0 {
        return Some(named);
    }
    if let Some(n) = name.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x70 + n - 1);
    }
    if let Some(n) = name.strip_prefix("numpad").and_then(|n| n.parse::<u32>().ok()) {
        return (n <= 9).then_some(0x60 + n);
    }
    match name.as_bytes() {
        [c @ (b'a'..=b'z' | b'0'..=b'9')] => Some(c.to_ascii_uppercase() as u32),
        _ => None,
    }
}

#[cfg(windows)]
mod imp {
    use std::sync::mpsc;

    use windows_sys::Win32::Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS, HWND, POINT, RECT};
    use windows_sys::Win32::Graphics::Gdi::{
        ClientToScreen, CombineRgn, CreateRectRgn, DeleteObject, RGN_OR, SetWindowRgn,
    };
    use windows_sys::Win32::System::Registry::{
        HKEY, HKEY_CURRENT_USER, HKEY_LOCAL_MACHINE, KEY_READ, REG_SZ, RRF_RT_REG_DWORD, RegCloseKey, RegEnumValueW,
        RegGetValueW, RegOpenKeyExW,
    };
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{HOT_KEY_MODIFIERS, MOD_NOREPEAT, RegisterHotKey};
    use windows_sys::Win32::UI::Shell::{QUNS_RUNNING_D3D_FULL_SCREEN, SHQueryUserNotificationState};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        FindWindowExW, FindWindowW, GWL_EXSTYLE, GetClassNameW, GetClientRect, GetForegroundWindow, GetMessageW,
        GetSystemMetrics, GetWindowLongPtrW, GetWindowRect, GetWindowTextW, HWND_TOPMOST, IsIconic, MB_ICONERROR, MSG,
        MessageBoxW, SM_CXSCREEN, SM_CYSCREEN, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SetWindowLongPtrW, SetWindowPos,
        WM_HOTKEY, WS_EX_NOACTIVATE,
    };
    use windows_sys::core::{PCWSTR, w};

    use super::{GameWindow, Hotkey, disables_fullscreen_optimizations, overlaps, parse_hotkey};

    /// Registers both hotkeys on a dedicated thread that sleeps in `GetMessageW` until one fires.
    /// Returns an error naming any key that could not be registered (bad spec or already taken).
    pub fn spawn_hotkeys(
        toggle: &str,
        calibrate: &str,
        on_press: impl Fn(Hotkey) + Send + 'static,
    ) -> Result<(), String> {
        let keys = [(Hotkey::Toggle, toggle.to_owned()), (Hotkey::Calibrate, calibrate.to_owned())];
        let (ready_tx, ready_rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("vltracker-hotkeys".into())
            .spawn(move || {
                let mut failed = Vec::new();
                for (id, (_, spec)) in keys.iter().enumerate() {
                    let ok = parse_hotkey(spec).is_some_and(|(mods, vk)| unsafe {
                        // Hotkeys bound to a null HWND post WM_HOTKEY to this thread's queue.
                        RegisterHotKey(std::ptr::null_mut(), id as i32, mods as HOT_KEY_MODIFIERS | MOD_NOREPEAT, vk)
                            != 0
                    });
                    if !ok {
                        failed.push(spec.clone());
                    }
                }
                let _ = ready_tx.send(failed);
                let mut msg: MSG = unsafe { std::mem::zeroed() };
                while unsafe { GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) } > 0 {
                    if msg.message == WM_HOTKEY
                        && let Some((hotkey, _)) = keys.get(msg.wParam)
                    {
                        on_press(*hotkey);
                    }
                }
            })
            .map_err(|e| format!("hotkey thread: {e}"))?;
        match ready_rx.recv() {
            Ok(failed) if failed.is_empty() => Ok(()),
            Ok(failed) => Err(format!("could not register hotkey {} (invalid or used by another app)", failed.join(", "))),
            Err(_) => Err("hotkey thread exited".into()),
        }
    }

    /// Shows an error in a message box; release builds have no console to print to.
    pub fn show_error(message: &str) {
        let wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        unsafe { MessageBoxW(std::ptr::null_mut(), wide.as_ptr(), w!("vltracker"), MB_ICONERROR) };
    }

    /// Primary monitor in physical pixels: x, y, width, height.
    pub fn primary_monitor() -> Option<[i32; 4]> {
        let (w, h) = unsafe { (GetSystemMetrics(SM_CXSCREEN), GetSystemMetrics(SM_CYSCREEN)) };
        (w > 0 && h > 0).then_some([0, 0, w, h])
    }

    /// Reads a short UTF-16 string through a Win32 "buffer, capacity → length" call.
    fn short_text(read: impl FnOnce(*mut u16, i32) -> i32) -> String {
        let mut buf = [0u16; 64];
        let len = read(buf.as_mut_ptr(), buf.len() as i32).max(0) as usize;
        String::from_utf16_lossy(&buf[..len])
    }

    fn window_rect(hwnd: HWND) -> Option<[i32; 4]> {
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let ok = unsafe { GetWindowRect(hwnd, &mut r) } != 0;
        ok.then_some([r.left, r.top, r.right - r.left, r.bottom - r.top])
    }

    /// Finds Valorant's window wherever it is: any monitor, windowed or fullscreen, any resolution.
    /// `overlay` is our own window, which never counts as covering the game.
    pub fn game_window(overlay: Option<isize>) -> Option<GameWindow> {
        let mut hwnd: HWND = std::ptr::null_mut();
        loop {
            // Unreal's window class; the title carries trailing spaces.
            hwnd = unsafe { FindWindowExW(std::ptr::null_mut(), hwnd, w!("UnrealWindow"), std::ptr::null()) };
            if hwnd.is_null() {
                return None;
            }
            if short_text(|buf, cap| unsafe { GetWindowTextW(hwnd, buf, cap) }).trim() == "VALORANT" {
                break;
            }
        }
        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        let mut origin = POINT { x: 0, y: 0 };
        if unsafe { GetClientRect(hwnd, &mut client) == 0 || ClientToScreen(hwnd, &mut origin) == 0 } {
            return None;
        }
        let rect = [origin.x, origin.y, client.right, client.bottom];
        let minimized = client.right == 0 || client.bottom == 0 || unsafe { IsIconic(hwnd) } != 0;

        let front = unsafe { GetForegroundWindow() };
        let ours = front == hwnd || overlay == Some(front as isize);
        // The desktop spans every monitor but sits below everything.
        let desktop =
            || matches!(short_text(|b, cap| unsafe { GetClassNameW(front, b, cap) }).as_str(), "Progman" | "WorkerW");
        let covered =
            !front.is_null() && !ours && window_rect(front).is_some_and(|r| overlaps(r, rect)) && !desktop();
        Some(GameWindow { rect, in_front: !minimized && !covered })
    }

    /// Moves the overlay to `rect` and to the top of the topmost windows, without focusing it. A
    /// fullscreen game raises itself above the overlay each time it regains focus.
    pub fn place_on_top(hwnd: isize, rect: [i32; 4]) {
        let hwnd = hwnd as HWND;
        let [x, y, w, h] = rect;
        let in_place = if window_rect(hwnd) == Some(rect) { SWP_NOMOVE | SWP_NOSIZE } else { 0 };
        unsafe { SetWindowPos(hwnd, HWND_TOPMOST, x, y, w, h, SWP_NOACTIVATE | in_place) };
    }

    /// Whether a game owns the display so that no other window can be drawn over it.
    ///
    /// Windows normally runs "Fullscreen" games as composited borderless windows (fullscreen
    /// optimizations) while still reporting them as exclusive, so the report only counts when
    /// those optimizations are turned off.
    pub fn exclusive_fullscreen() -> bool {
        let mut state = 0;
        let ok = unsafe { SHQueryUserNotificationState(&mut state) } == 0;
        ok && state == QUNS_RUNNING_D3D_FULL_SCREEN
            && (optimizations_off_globally()
                || optimizations_off_for_game(HKEY_CURRENT_USER)
                || optimizations_off_for_game(HKEY_LOCAL_MACHINE))
    }

    fn optimizations_off_globally() -> bool {
        let dword = |name: PCWSTR| {
            let (mut value, mut size) = (0u32, 4u32);
            let status = unsafe {
                RegGetValueW(
                    HKEY_CURRENT_USER,
                    w!("System\\GameConfigStore"),
                    name,
                    RRF_RT_REG_DWORD,
                    std::ptr::null_mut(),
                    (&raw mut value).cast(),
                    &mut size,
                )
            };
            (status == ERROR_SUCCESS).then_some(value)
        };
        dword(w!("GameDVR_HonorUserFSEBehaviorMode")) == Some(1) && dword(w!("GameDVR_FSEBehaviorMode")) == Some(2)
    }

    fn optimizations_off_for_game(root: HKEY) -> bool {
        let path = w!("Software\\Microsoft\\Windows NT\\CurrentVersion\\AppCompatFlags\\Layers");
        let mut key: HKEY = std::ptr::null_mut();
        if unsafe { RegOpenKeyExW(root, path, 0, KEY_READ, &mut key) } != ERROR_SUCCESS {
            return false;
        }
        let mut found = false;
        let (mut name, mut data) = ([0u16; 512], [0u16; 512]);
        for index in 0.. {
            let (mut name_len, mut data_len) = (name.len() as u32, size_of_val(&data) as u32);
            let mut kind = 0;
            let status = unsafe {
                RegEnumValueW(
                    key,
                    index,
                    name.as_mut_ptr(),
                    &mut name_len,
                    std::ptr::null(),
                    &mut kind,
                    data.as_mut_ptr().cast(),
                    &mut data_len,
                )
            };
            match status {
                ERROR_SUCCESS if kind == REG_SZ => {
                    let exe = String::from_utf16_lossy(&name[..name_len as usize]);
                    let flags = String::from_utf16_lossy(&data[..data_len as usize / 2]);
                    if disables_fullscreen_optimizations(&exe, flags.trim_end_matches('\0')) {
                        found = true;
                        break;
                    }
                }
                ERROR_SUCCESS | ERROR_MORE_DATA => {}
                _ => break,
            }
        }
        unsafe { RegCloseKey(key) };
        found
    }

    /// Top-level window of this process with the given title, as a plain integer handle.
    pub fn find_window(title: &str) -> Option<isize> {
        let wide: Vec<u16> = title.encode_utf16().chain(Some(0)).collect();
        let hwnd = unsafe { FindWindowW(std::ptr::null(), wide.as_ptr()) };
        (!hwnd.is_null()).then_some(hwnd as isize)
    }

    /// Clicks reach the window without activating it, so the game keeps keyboard and mouse focus.
    pub fn set_no_activate(hwnd: isize) {
        let hwnd = hwnd as HWND;
        unsafe {
            let ex = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, ex | WS_EX_NOACTIVATE as isize);
        }
    }

    /// Restricts painting and hit-testing to `rects` (client pixels: x0, y0, x1, y1). Clicks outside
    /// fall through to the game. `None` restores the full window.
    pub fn set_region(hwnd: isize, rects: Option<&[[i32; 4]]>) {
        let hwnd = hwnd as HWND;
        unsafe {
            let Some(rects) = rects else {
                SetWindowRgn(hwnd, std::ptr::null_mut(), 1);
                return;
            };
            let region = CreateRectRgn(0, 0, 0, 0);
            for [x0, y0, x1, y1] in rects {
                let part = CreateRectRgn(*x0, *y0, *x1, *y1);
                CombineRgn(region, region, part, RGN_OR);
                DeleteObject(part);
            }
            // On success the system owns `region`; only free it on failure.
            if SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region);
            }
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{GameWindow, Hotkey};

    pub fn spawn_hotkeys(_: &str, _: &str, _: impl Fn(Hotkey) + Send + 'static) -> Result<(), String> {
        Err("global hotkeys are only supported on Windows".into())
    }
    pub fn show_error(message: &str) {
        eprintln!("{message}");
    }
    pub fn primary_monitor() -> Option<[i32; 4]> {
        None
    }
    pub fn game_window(_: Option<isize>) -> Option<GameWindow> {
        None
    }
    pub fn place_on_top(_: isize, _: [i32; 4]) {}
    pub fn exclusive_fullscreen() -> bool {
        false
    }
    pub fn find_window(_: &str) -> Option<isize> {
        None
    }
    pub fn set_no_activate(_: isize) {}
    pub fn set_region(_: isize, _: Option<&[[i32; 4]]>) {}
}

pub use imp::*;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_specs() {
        assert_eq!(parse_hotkey("F8"), Some((0, 0x77)));
        assert_eq!(parse_hotkey("shift + f8"), Some((MOD_SHIFT, 0x77)));
        assert_eq!(parse_hotkey("Ctrl+Alt+K"), Some((MOD_CONTROL | MOD_ALT, b'K' as u32)));
        assert_eq!(parse_hotkey("Insert"), Some((0, 0x2D)));
        assert_eq!(parse_hotkey("Numpad5"), Some((0, 0x65)));
        assert_eq!(parse_hotkey("F25"), None);
        assert_eq!(parse_hotkey("Shift"), None);
        assert_eq!(parse_hotkey("A+B"), None);
    }

    #[test]
    fn only_real_overlap_counts_as_covering_the_game() {
        let game = [1920, 0, 1920, 1080]; // on the right-hand monitor
        assert!(!overlaps(game, [-8, -8, 1936, 1056]), "a maximized window next door only spills over the edge");
        assert!(!overlaps(game, [0, 0, 800, 600]));
        assert!(overlaps(game, [2400, 200, 800, 600]));
    }

    #[test]
    fn fullscreen_optimization_flag_is_matched_to_valorant() {
        let exe = r"C:\Riot Games\VALORANT\live\ShooterGame\Binaries\Win64\VALORANT-Win64-Shipping.exe";
        assert!(disables_fullscreen_optimizations(exe, "~ DISABLEDXMAXIMIZEDWINDOWEDMODE HIGHDPIAWARE"));
        assert!(!disables_fullscreen_optimizations(exe, "~ HIGHDPIAWARE"));
        assert!(!disables_fullscreen_optimizations(r"C:\VALORANT\other.exe", "~ DISABLEDXMAXIMIZEDWINDOWEDMODE"));
    }

    /// Runs the real Win32 calls against stand-in windows. Ignored by default because a running
    /// Valorant would be found instead; CI runs it on Windows.
    #[cfg(windows)]
    #[test]
    #[ignore = "opens windows; run with --ignored on a desktop without Valorant"]
    fn overlay_follows_a_stand_in_game_window() {
        use windows_sys::Win32::Foundation::{HWND, RECT};
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DefWindowProcW, DestroyWindow, GWL_EXSTYLE, GetWindowLongPtrW, GetWindowRect,
            RegisterClassW, SW_MINIMIZE, ShowWindow, WNDCLASSW, WS_EX_TOPMOST, WS_POPUP, WS_VISIBLE,
        };
        use windows_sys::core::w;

        assert_eq!(game_window(None), None);
        let mut class: WNDCLASSW = unsafe { std::mem::zeroed() };
        class.lpfnWndProc = Some(DefWindowProcW);
        class.lpszClassName = w!("UnrealWindow");
        assert_ne!(unsafe { RegisterClassW(&class) }, 0);
        let null = std::ptr::null_mut();
        let open = |title, x, y, width, height| unsafe {
            let style = WS_POPUP | WS_VISIBLE;
            CreateWindowExW(0, class.lpszClassName, title, style, x, y, width, height, null, null, null, null)
        };
        let game = open(w!("VALORANT  "), 120, 90, 640, 360);
        let overlay = open(w!("vltracker test overlay"), 0, 0, 50, 50);
        assert!(!game.is_null() && !overlay.is_null());

        let hwnd = find_window("vltracker test overlay").expect("own window found by title");
        assert_eq!(hwnd, overlay as isize);
        let found = game_window(Some(hwnd)).expect("game found by class and title");
        assert_eq!(found.rect, [120, 90, 640, 360]);

        place_on_top(hwnd, found.rect);
        let mut r = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        unsafe { GetWindowRect(hwnd as HWND, &mut r) };
        assert_eq!([r.left, r.top, r.right, r.bottom], [120, 90, 760, 450]);
        let topmost = unsafe { GetWindowLongPtrW(hwnd as HWND, GWL_EXSTYLE) } as u32 & WS_EX_TOPMOST;
        assert_ne!(topmost, 0, "overlay is in the topmost band");

        set_no_activate(hwnd);
        set_region(hwnd, Some(&[[0, 0, 10, 10], [20, 20, 30, 30]]));
        assert!(!exclusive_fullscreen(), "nothing is running fullscreen");

        unsafe { ShowWindow(game, SW_MINIMIZE) };
        assert!(game_window(Some(hwnd)).is_some_and(|g| !g.in_front), "a minimized game hides the overlay");
        unsafe { (DestroyWindow(game), DestroyWindow(overlay)) };
    }
}
