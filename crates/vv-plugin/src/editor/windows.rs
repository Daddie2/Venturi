//! The editor's top-level Win32 window, hosting the plugin's child HWND. Its
//! messages arrive through the app's own message loop on the same thread.
use std::cell::Cell;
use std::ffi::c_void;
use std::rc::Rc;
use std::sync::Once;

use vst3::Steinberg::{FIDString, kPlatformTypeHWND};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AdjustWindowRectEx, CREATESTRUCTW, CW_USEDEFAULT, CreateWindowExW, DefWindowProcW,
    DestroyWindow, GWLP_USERDATA, GetClientRect, GetWindowLongPtrW, IDC_ARROW, IsIconic,
    LoadCursorW, RegisterClassW, SIZE_MINIMIZED, SW_HIDE, SW_RESTORE, SW_SHOW, SWP_NOMOVE,
    SWP_NOZORDER, SetForegroundWindow, SetWindowLongPtrW, SetWindowPos, ShowWindow, WINDOW_STYLE,
    WM_CLOSE, WM_NCCREATE, WM_SIZE, WNDCLASSW, WS_CAPTION, WS_CLIPCHILDREN, WS_MAXIMIZEBOX,
    WS_MINIMIZEBOX, WS_OVERLAPPED, WS_SYSMENU, WS_THICKFRAME,
};

use super::Resizer;
use crate::Waker;

pub(super) const VIEW_TYPE: FIDString = kPlatformTypeHWND;

pub(super) fn check_thread() -> Result<(), String> {
    Ok(())
}

struct State {
    closed: Cell<bool>,
    resized: Cell<bool>,
    waker: Waker,
}

pub(super) struct Window {
    hwnd: HWND,
    style: WINDOW_STYLE,
    size: Rc<Cell<(i32, i32)>>,
    // Boxed: the window procedure holds its address until the window is destroyed.
    state: Box<State>,
}

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

const CLASS: &str = "VenturiPluginEditor";

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    // SAFETY: GWLP_USERDATA is null or the `State` that outlives the window (see Drop).
    unsafe {
        if msg == WM_NCCREATE {
            let create = &*(lparam as *const CREATESTRUCTW);
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
        }
        let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State).as_ref();
        match (msg, state) {
            // Hidden, not destroyed: the plugin's view must be removed before its parent goes.
            (WM_CLOSE, Some(state)) => {
                ShowWindow(hwnd, SW_HIDE);
                state.closed.set(true);
                (state.waker)();
                0
            }
            (WM_SIZE, Some(state)) if wparam as u32 != SIZE_MINIMIZED => {
                state.resized.set(true);
                (state.waker)();
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }
}

/// The outer size of a window of `style` whose client area is `width` x `height`.
fn outer_size(style: WINDOW_STYLE, (width, height): (i32, i32)) -> (i32, i32) {
    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width,
        bottom: height,
    };
    // SAFETY: a plain computation on a local rect.
    unsafe { AdjustWindowRectEx(&mut rect, style, 0, 0) };
    (rect.right - rect.left, rect.bottom - rect.top)
}

impl Window {
    pub fn new(
        title: &str,
        size: (i32, i32),
        resizable: bool,
        waker: Waker,
    ) -> Result<Self, String> {
        let class = wide(CLASS);
        // SAFETY: this module's own instance handle and a class registered once.
        let instance = unsafe { GetModuleHandleW(std::ptr::null()) };
        static REGISTER: Once = Once::new();
        REGISTER.call_once(|| {
            let wc = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                // SAFETY: a stock system cursor.
                hCursor: unsafe { LoadCursorW(std::ptr::null_mut(), IDC_ARROW) },
                lpszClassName: class.as_ptr(),
                // SAFETY: every other field may be zero.
                ..unsafe { std::mem::zeroed() }
            };
            // SAFETY: a filled class whose name outlives the call.
            unsafe { RegisterClassW(&wc) };
        });

        let mut style = WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        if resizable {
            style |= WS_THICKFRAME | WS_MAXIMIZEBOX;
        }
        let state = Box::new(State {
            closed: Cell::new(false),
            resized: Cell::new(false),
            waker,
        });
        let (width, height) = outer_size(style, size);
        // SAFETY: a registered class, NUL-terminated strings, and the state as create param.
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                class.as_ptr(),
                wide(title).as_ptr(),
                style,
                CW_USEDEFAULT,
                CW_USEDEFAULT,
                width,
                height,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                instance,
                (&*state as *const State).cast(),
            )
        };
        if hwnd.is_null() {
            return Err(format!(
                "CreateWindowExW failed: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: the window was just created.
        unsafe { ShowWindow(hwnd, SW_SHOW) };
        // Showing sends WM_SIZE: not a resize by the user.
        state.resized.set(false);
        Ok(Self {
            hwnd,
            style,
            size: Rc::new(Cell::new(size)),
            state,
        })
    }

    pub fn parent(&self) -> *mut c_void {
        self.hwnd
    }

    pub fn resizer(&self) -> Resizer {
        let (hwnd, style, size) = (self.hwnd, self.style, self.size.clone());
        Rc::new(move |width, height| {
            size.set((width, height));
            let (outer_w, outer_h) = outer_size(style, (width, height));
            // SAFETY: the window lives as long as the editor holding this resizer.
            unsafe {
                SetWindowPos(
                    hwnd,
                    std::ptr::null_mut(),
                    0,
                    0,
                    outer_w,
                    outer_h,
                    SWP_NOMOVE | SWP_NOZORDER,
                )
            };
        })
    }

    /// The new size when the user resized the window.
    pub fn idle(&mut self) -> Option<(i32, i32)> {
        if !self.state.resized.take() {
            return None;
        }
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: a live window and a local rect.
        unsafe { GetClientRect(self.hwnd, &mut rect) };
        let now = (rect.right - rect.left, rect.bottom - rect.top);
        (now != self.size.replace(now)).then_some(now)
    }

    pub fn raise(&self) {
        // SAFETY: plain calls on a live window.
        unsafe {
            if IsIconic(self.hwnd) != 0 {
                ShowWindow(self.hwnd, SW_RESTORE);
            }
            SetForegroundWindow(self.hwnd);
        }
    }

    // Minimizing is not closing.
    pub fn is_open(&self) -> bool {
        !self.state.closed.get()
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        // SAFETY: the procedure stops seeing the state before the window and the state go.
        unsafe {
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            DestroyWindow(self.hwnd);
        }
    }
}
