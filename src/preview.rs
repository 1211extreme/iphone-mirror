use std::cell::Cell;

use windows::core::{w, Result};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
use windows::Win32::Graphics::Gdi::{GetMonitorInfoW, MonitorFromPoint, MonitorFromWindow, MONITORINFO, MONITOR_DEFAULTTONEAREST};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::media::view::{fit, View};

pub const MIN_SCALE: f32 = 0.45;
pub const DEFAULT_SCALE: f32 = 0.8;

#[derive(Clone, Copy)]
struct ResizeLimits {
    area: RECT,
    largest: (i32, i32),
}

impl ResizeLimits {
    fn new(area: RECT, source: (i32, i32)) -> Self {
        let available = rect_size(area);
        Self { area, largest: fit(source, (available.0.max(1), available.1.max(1)), false) }
    }

    fn at_scale(self, scale: f32) -> (i32, i32) {
        let scale = scale.clamp(MIN_SCALE, 1.0);
        (
            ((self.largest.0 as f32 * scale).round() as i32).max(1),
            ((self.largest.1 as f32 * scale).round() as i32).max(1),
        )
    }

    fn place(self, x: i32, y: i32, size: (i32, i32)) -> RECT {
        let left = x.clamp(self.area.left, (self.area.right - size.0).max(self.area.left));
        let top = y.clamp(self.area.top, (self.area.bottom - size.1).max(self.area.top));
        RECT { left, top, right: left + size.0, bottom: top + size.1 }
    }

    fn constrain(self, proposed: RECT, current: RECT, side: u32) -> RECT {
        let (w, h) = rect_size(proposed);
        let (old_w, old_h) = rect_size(current);
        let width_scale = w as f32 / self.largest.0 as f32;
        let height_scale = h as f32 / self.largest.1 as f32;
        let scale = match side {
            WMSZ_LEFT | WMSZ_RIGHT => width_scale,
            WMSZ_TOP | WMSZ_BOTTOM => height_scale,
            _ => {
                let dx = (w - old_w).abs() as f32 / self.largest.0 as f32;
                let dy = (h - old_h).abs() as f32 / self.largest.1 as f32;
                if dx >= dy { width_scale } else { height_scale }
            }
        };
        let size = self.at_scale(scale);
        let x = match side {
            WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT => proposed.right - size.0,
            WMSZ_TOP | WMSZ_BOTTOM => (current.left + current.right - size.0) / 2,
            _ => proposed.left,
        };
        let y = match side {
            WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT => proposed.bottom - size.1,
            WMSZ_LEFT | WMSZ_RIGHT => (current.top + current.bottom - size.1) / 2,
            _ => proposed.top,
        };
        self.place(x, y, size)
    }
}

struct ResizeState {
    scale: Cell<f32>,
    limits: Cell<Option<ResizeLimits>>,
    drag_start: Cell<Option<RECT>>,
}

pub struct Preview {
    hwnd: HWND,
    view: Option<View>,
    state: Box<ResizeState>,
    anchor: Option<(i32, i32)>,
    shown: bool,
}

impl Preview {
    pub fn new(parent: HWND, position: Option<(i32, i32)>, scale: f32) -> Result<Self> {
        let hwnd = create_window()?;
        let state = Box::new(ResizeState {
            scale: Cell::new(scale),
            limits: Cell::new(None),
            drag_start: Cell::new(None),
        });
        unsafe { SetWindowLongPtrW(hwnd, GWLP_USERDATA, (&*state as *const ResizeState) as isize); }
        let mut preview = Self { hwnd, view: None, state, anchor: position, shown: false };
        if preview.anchor.is_none() {
            let mut bounds = RECT::default();
            if unsafe { GetWindowRect(parent, &mut bounds) }.is_ok() {
                let center = POINT { x: (bounds.left + bounds.right) / 2, y: (bounds.top + bounds.bottom) / 2 };
                if let Some(area) = work_area(hwnd, Some((center.x, center.y))) {
                    unsafe { let _ = SetWindowPos(hwnd, None, area.left, area.top, 16, 16, SWP_NOZORDER | SWP_NOACTIVATE); }
                }
            }
        }
        let mut view = View::new(hwnd)?;
        view.start();
        preview.view = Some(view);
        Ok(preview)
    }

    pub fn shown(&self) -> bool { self.shown }
    pub fn closed(&self) -> bool { self.shown && !unsafe { IsWindowVisible(self.hwnd).as_bool() } }
    pub fn scale(&self) -> f32 { self.state.scale.get() }

    pub fn position(&self) -> Option<(i32, i32)> {
        if !self.shown() { return None; }
        let bounds = window_rect(self.hwnd)?;
        Some((bounds.left, bounds.top))
    }

    pub fn update(&mut self) {
        if self.state.drag_start.get().is_some() { return; }
        let (width, height) = self.view.as_ref().unwrap().size();
        if width == 0 || height == 0 { return; }
        let first = !self.shown;
        let Some(area) = work_area(self.hwnd, if first { self.anchor } else { None }) else { return };
        let limits = ResizeLimits::new(area, (width as i32, height as i32));
        self.state.limits.set(Some(limits));
        let size = limits.at_scale(self.scale());
        if !first && window_rect(self.hwnd).is_some_and(|rect| rect_size(rect) == size) { return; }
        let anchor = if first { self.anchor } else { self.position() };
        let (x, y) = anchor.unwrap_or(((area.left + area.right - size.0) / 2, (area.top + area.bottom - size.1) / 2));
        let bounds = limits.place(x, y, size);
        if unsafe { SetWindowPos(self.hwnd, None, bounds.left, bounds.top, size.0, size.1, SWP_NOZORDER | SWP_NOACTIVATE) }.is_ok() {
            self.shown = true;
            if first { unsafe { let _ = ShowWindow(self.hwnd, SW_SHOW); } }
        }
    }
}

impl Drop for Preview {
    fn drop(&mut self) {
        drop(self.view.take());
        unsafe { let _ = DestroyWindow(self.hwnd); }
    }
}

fn work_area(hwnd: HWND, anchor: Option<(i32, i32)>) -> Option<RECT> {
    unsafe {
        let monitor = match anchor {
            Some((x, y)) => MonitorFromPoint(POINT { x, y }, MONITOR_DEFAULTTONEAREST),
            None => MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST),
        };
        let mut info = MONITORINFO { cbSize: std::mem::size_of::<MONITORINFO>() as u32, ..Default::default() };
        GetMonitorInfoW(monitor, &mut info).as_bool().then_some(info.rcWork)
    }
}

fn window_rect(hwnd: HWND) -> Option<RECT> {
    let mut bounds = RECT::default();
    unsafe { GetWindowRect(hwnd, &mut bounds) }.ok()?;
    Some(bounds)
}

fn rect_size(rect: RECT) -> (i32, i32) {
    (rect.right - rect.left, rect.bottom - rect.top)
}

fn create_window() -> Result<HWND> {
    const CLASS: windows::core::PCWSTR = w!("iPhoneMirrorPreview");
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    unsafe {
        let instance = GetModuleHandleW(None)?.into();
        if !REGISTERED.get_or_init(|| {
            let icon = LoadIconW(Some(instance), windows::core::PCWSTR(1 as _)).unwrap_or_default();
            RegisterClassExW(&WNDCLASSEXW {
                cbSize: std::mem::size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(preview_proc),
                hInstance: instance,
                hIcon: icon,
                hIconSm: icon,
                hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
                lpszClassName: CLASS,
                ..Default::default()
            }) != 0
        }) { return Err(windows::core::Error::from_thread()); }
        CreateWindowExW(
            WS_EX_APPWINDOW, CLASS, w!("iPhone Mirror Preview"), WS_POPUP | WS_SYSMENU | WS_THICKFRAME,
            0, 0, 16, 16, None, None, Some(instance), None,
        )
    }
}

unsafe extern "system" fn preview_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let state = (GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const ResizeState).as_ref();
    match msg {
        WM_NCCALCSIZE => LRESULT(0),
        WM_NCHITTEST => {
            let x = (lp.0 as u16) as i16 as i32;
            let y = ((lp.0 >> 16) as u16) as i16 as i32;
            let edge = GetSystemMetrics(SM_CXSIZEFRAME) + GetSystemMetrics(SM_CXPADDEDBORDER);
            let area = window_rect(hwnd);
            LRESULT(area.map_or(HTCAPTION, |rect| hit_test(rect, x, y, edge.max(6))) as isize)
        }
        WM_ENTERSIZEMOVE => {
            if let Some(state) = state { state.drag_start.set(window_rect(hwnd)); }
            LRESULT(0)
        }
        WM_SIZING => {
            if let (Some(limits), Some(current), Some(proposed)) = (
                state.and_then(|state| state.limits.get()),
                window_rect(hwnd),
                (lp.0 as *mut RECT).as_mut(),
            ) {
                *proposed = limits.constrain(*proposed, current, wp.0 as u32);
                return LRESULT(1);
            }
            DefWindowProcW(hwnd, msg, wp, lp)
        }
        WM_EXITSIZEMOVE => {
            if let Some(state) = state {
                if let (Some(start), Some(end), Some(limits)) = (
                    state.drag_start.take(), window_rect(hwnd), state.limits.get(),
                ) {
                    let size = rect_size(end);
                    if rect_size(start) != size {
                        let scale = size.0.max(size.1) as f32 / limits.largest.0.max(limits.largest.1) as f32;
                        state.scale.set(scale.clamp(MIN_SCALE, 1.0));
                    }
                }
            }
            LRESULT(0)
        }
        WM_GETMINMAXINFO => {
            let result = DefWindowProcW(hwnd, msg, wp, lp);
            if let (Some(limits), Some(info)) = (
                state.and_then(|state| state.limits.get()),
                (lp.0 as *mut MINMAXINFO).as_mut(),
            ) {
                let (x, y) = limits.at_scale(MIN_SCALE);
                info.ptMinTrackSize = POINT { x, y };
                let (x, y) = limits.largest;
                info.ptMaxTrackSize = POINT { x, y };
            }
            result
        }
        WM_SYSCOMMAND if (wp.0 as u32 & 0xfff0) == SC_MAXIMIZE => LRESULT(0),
        WM_CLOSE => { let _ = ShowWindow(hwnd, SW_HIDE); LRESULT(0) }
        _ => DefWindowProcW(hwnd, msg, wp, lp),
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
        RECT { left, top, right, bottom }
    }

    #[test]
    fn constrains_portrait_window_at_both_limits() {
        let limits = ResizeLimits::new(bounds(0, 0, 1920, 1000), (1200, 2400));
        let current = bounds(200, 100, 600, 900);
        let smaller = limits.constrain(bounds(200, 100, 207, 108), current, WMSZ_BOTTOMRIGHT);
        let larger = limits.constrain(bounds(200, 100, 2400, 5400), current, WMSZ_BOTTOMRIGHT);
        assert_eq!(rect_size(smaller), (225, 450));
        assert_eq!((smaller.left, smaller.top), (200, 100));
        assert_eq!(rect_size(larger), (500, 1000));
        assert_eq!(larger.bottom, 1000);
    }

    #[test]
    fn left_edge_keeps_the_right_edge_in_place_on_a_secondary_monitor() {
        let limits = ResizeLimits::new(bounds(-1920, 0, 0, 1080), (1600, 900));
        let current = bounds(-1600, 100, -800, 550);
        let result = limits.constrain(bounds(-1760, 100, -800, 550), current, WMSZ_LEFT);
        assert_eq!(rect_size(result), (960, 540));
        assert_eq!(result.right, current.right);
        assert_eq!(result.top + result.bottom, current.top + current.bottom);
        assert_eq!(hit_test(result, result.right - 1, result.bottom - 1, 8), HTBOTTOMRIGHT);
        assert_eq!(hit_test(result, -1000, 200, 8), HTCAPTION);
    }
}


fn hit_test(rect: RECT, x: i32, y: i32, edge: i32) -> u32 {
    let left = x < rect.left + edge;
    let right = x >= rect.right - edge;
    let top = y < rect.top + edge;
    let bottom = y >= rect.bottom - edge;
    match (left, right, top, bottom) {
        (true, _, true, _) => HTTOPLEFT,
        (_, true, true, _) => HTTOPRIGHT,
        (true, _, _, true) => HTBOTTOMLEFT,
        (_, true, _, true) => HTBOTTOMRIGHT,
        (true, _, _, _) => HTLEFT,
        (_, true, _, _) => HTRIGHT,
        (_, _, true, _) => HTTOP,
        (_, _, _, true) => HTBOTTOM,
        _ => HTCAPTION,
    }
}
