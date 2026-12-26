//! Minimal Windows tray icon: "Open InfoShop" and "Quit".
//!
//! Implemented directly against user32/shell32 so the launcher stays
//! dependency-light.

use crate::util::wide;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;

use windows_sys::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Shell::{ShellExecuteW, Shell_NotifyIconW, NOTIFYICONDATAW};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
    GetCursorPos, GetMessageW, LoadIconW, PostQuitMessage, RegisterClassExW, SetForegroundWindow,
    TrackPopupMenu, TranslateMessage, IDI_APPLICATION, MSG, WNDCLASSEXW,
};

const WM_TRAY: u32 = 0x8000 + 1;
const WM_LBUTTONDBLCLK: u32 = 0x0203;
const WM_RBUTTONUP: u32 = 0x0205;
const CMD_OPEN: usize = 1001;
const CMD_QUIT: usize = 1002;

static APP_URL: Mutex<String> = Mutex::new(String::new());
static QUIT: AtomicBool = AtomicBool::new(false);

/// Opens `url` in the default browser.
pub fn open_browser(url: &str) {
    let result = unsafe {
        ShellExecuteW(
            std::ptr::null_mut(),
            wide("open").as_ptr(),
            wide(url).as_ptr(),
            std::ptr::null(),
            std::ptr::null(),
            1, // SW_SHOWNORMAL
        )
    };
    if result as isize <= 32 {
        crate::util::log(&format!("ShellExecuteW failed for {url}"));
    }
}

/// Runs the tray message loop until the user picks "Quit".
pub fn run(url: &str) -> Result<(), String> {
    if let Ok(mut guard) = APP_URL.lock() {
        *guard = url.to_string();
    }

    unsafe {
        let hinstance = GetModuleHandleW(std::ptr::null());

        let class_name = wide("InfoShopLauncherTray");
        let mut wc: WNDCLASSEXW = std::mem::zeroed();
        wc.cbSize = std::mem::size_of::<WNDCLASSEXW>() as u32;
        wc.lpfnWndProc = Some(window_proc);
        wc.hInstance = hinstance;
        wc.lpszClassName = class_name.as_ptr();

        if RegisterClassExW(&wc) == 0 {
            return Err("could not register the tray window class".into());
        }

        let hwnd = CreateWindowExW(
            0,
            class_name.as_ptr(),
            wide("InfoShop Launcher").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            hinstance,
            std::ptr::null(),
        );

        if hwnd.is_null() {
            return Err("could not create the tray window".into());
        }

        let icon = LoadIconW(std::ptr::null_mut(), IDI_APPLICATION as *const u16);
        let mut data: NOTIFYICONDATAW = std::mem::zeroed();
        data.cbSize = std::mem::size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = 0x0000_0001 | 0x0000_0002 | 0x0000_0004; // NIF_MESSAGE | NIF_ICON | NIF_TIP
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = icon;
        let tip = wide("InfoShop POS - running");
        data.szTip[..tip.len().min(128)].copy_from_slice(&tip[..tip.len().min(128)]);

        if Shell_NotifyIconW(0, &mut data) == 0 {
            crate::util::log("Shell_NotifyIconW failed - tray icon may be missing");
        }

        let mut msg: MSG = std::mem::zeroed();
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
            if QUIT.load(Ordering::Relaxed) {
                break;
            }
        }

        let _ = Shell_NotifyIconW(2, &mut data); // NIM_DELETE
        let _ = DestroyWindow(hwnd);
    }

    Ok(())
}

unsafe extern "system" fn window_proc(hwnd: HWND, msg: u32, wparam: WPARAM, _lparam: LPARAM) -> LRESULT {
    match msg {
        WM_TRAY => {
            match wparam as u32 {
                WM_LBUTTONDBLCLK => {
                    if let Ok(url) = APP_URL.lock() {
                        open_browser(&url);
                    }
                }
                WM_RBUTTONUP => {
                    show_menu(hwnd);
                }
                _ => {}
            }
            0
        }
        0x0002 => {
            // WM_DESTROY
            PostQuitMessage(0);
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, _lparam) },
    }
}

unsafe fn show_menu(hwnd: HWND) {
    let menu = unsafe { CreatePopupMenu() };
    unsafe {
        AppendMenuW(menu, 0x0000_0000, CMD_OPEN, wide("Open InfoShop").as_ptr()); // MF_STRING
        AppendMenuW(menu, 0x0000_0800, 0, std::ptr::null()); // MF_SEPARATOR
        AppendMenuW(menu, 0x0000_0000, CMD_QUIT, wide("Quit").as_ptr());

        let mut point: POINT = std::mem::zeroed();
        unsafe { GetCursorPos(&mut point) };
        unsafe { SetForegroundWindow(hwnd) };

        let command = unsafe {
            TrackPopupMenu(
                menu,
                0x0000_0002 | 0x0000_0100, // TPM_RIGHTBUTTON | TPM_RETURNCMD
                point.x,
                point.y,
                0,
                hwnd,
                std::ptr::null(),
            )
        };

        match command {
            c if c == CMD_OPEN as i32 => {
                if let Ok(url) = APP_URL.lock() {
                    open_browser(&url);
                }
            }
            c if c == CMD_QUIT as i32 => {
                QUIT.store(true, Ordering::Relaxed);
                unsafe { PostQuitMessage(0) };
            }
            _ => {}
        }
    }
}

/// Keeps the linker happy about the HINSTANCE import on some toolchains.
#[allow(dead_code)]
fn _hinstance_type(_: HINSTANCE) {}
