//! Native Windows overlay and per-user named-pipe IPC backend.
//!
//! The overlay uses a small per-monitor layered popup window rather than a
//! full-desktop surface. Its per-pixel alpha buffer is supplied by the shared
//! Rust rasterizer; WS_EX_TRANSPARENT and WM_NCHITTEST keep input flowing to
//! the game underneath without activating Crosshair.

use crate::render::{Raster, render_crosshair_dpi};
use crate::{APP_ID, APP_VERSION, AppPaths, Config, MonitorDescriptor};
use serde_json::{Value, json};
use std::collections::hash_map::DefaultHasher;
use std::ffi::c_void;
use std::fs::{File, OpenOptions};
use std::hash::{Hash, Hasher};
use std::io::{BufReader, Write};
use std::mem::size_of;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;
use std::process::{Command, Stdio};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_FILE_NOT_FOUND, ERROR_IO_PENDING, ERROR_PIPE_CONNECTED, ERROR_SEM_TIMEOUT,
    GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, HWND, LPARAM, POINT, SIZE, WAIT_FAILED,
    WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM,
};
use windows_sys::Win32::Graphics::Gdi::{
    AC_SRC_ALPHA, AC_SRC_OVER, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BLENDFUNCTION,
    CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DISPLAY_DEVICEW, DeleteDC, DeleteObject,
    EnumDisplayDevicesW, EnumDisplayMonitors, GetMonitorInfoW, HDC, HGDIOBJ, HMONITOR,
    MONITOR_DEFAULTTONEAREST, MONITORINFOEXW, MonitorFromPoint, SelectObject,
};
use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_ATTRIBUTE_NORMAL, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows_sys::Win32::System::Console::FreeConsole;
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, DisconnectNamedPipe, PIPE_READMODE_BYTE,
    PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_WAIT, PeekNamedPipe, WaitNamedPipeW,
};
use windows_sys::Win32::System::Registry::{
    HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RegCloseKey,
    RegCreateKeyExW, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW,
};
use windows_sys::Win32::System::Threading::{
    CreateEventW, GetCurrentThreadId, ResetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
    SetProcessDpiAwarenessContext,
};
use windows_sys::Win32::UI::Shell::{
    NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NOTIFYICONDATAW, Shell_NotifyIconW,
};
#[rustfmt::skip]
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CS_HREDRAW, CS_VREDRAW, CreatePopupMenu, CreateWindowExW, DefWindowProcW,
    DestroyMenu, DestroyWindow, DispatchMessageW, FindWindowW, GetCursorPos, GetMessageW,
    HTTRANSPARENT, HWND_TOPMOST, IDI_APPLICATION, IMAGE_ICON, KillTimer, LR_DEFAULTSIZE,
    LR_LOADFROMFILE, LoadIconW, LoadImageW, MA_NOACTIVATE, MF_STRING, MONITORINFOF_PRIMARY, MSG,
    PeekMessageW, PM_NOREMOVE, PostMessageW, PostQuitMessage, PostThreadMessageW, RegisterClassW,
    SetForegroundWindow, SetTimer, SetWindowPos, ShowWindow, SW_SHOWNOACTIVATE, SWP_NOACTIVATE,
    SWP_NOMOVE, SWP_NOSIZE, SWP_SHOWWINDOW, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu,
    TranslateMessage, ULW_ALPHA, UnregisterClassW, UpdateLayeredWindow, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_DISPLAYCHANGE, WM_DPICHANGED, WM_LBUTTONUP, WM_MOUSEACTIVATE, WM_NCHITTEST, WM_NULL, WM_QUIT,
    WM_RBUTTONUP, WM_TIMER, WNDCLASSW, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW,
    WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDpiForWindow(hwnd: HWND) -> u32;
}

const WM_APP_REFRESH: u32 = WM_APP + 17;
const PIPE_BUFFER_BYTES: u32 = 64 * 1024;
const PIPE_CONNECT_TIMEOUT_MS: u32 = 1000;
// Match X11's opt-in active-monitor sampling interval. Fixed-monitor mode
// installs no timer and continues to block in GetMessageW while idle.
const ACTIVE_MONITOR_POLL_INTERVAL_MS: u32 = 400;
const CLASS_NAME: &str = "CrosshairRustOverlayWindow";
const OVERLAY_EX_STYLE: u32 =
    WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;

static MAIN_THREAD_ID: AtomicU32 = AtomicU32::new(0);

fn trace(paths: &AppPaths, message: &str) {
    let Some(parent) = paths.log_file.parent() else {
        return;
    };
    let _ = std::fs::create_dir_all(parent);
    let Ok(mut log) = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&paths.log_file)
    else {
        return;
    };
    let timestamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis())
        .unwrap_or_default();
    let _ = writeln!(log, "[{timestamp}] windows: {message}");
}

#[derive(Clone)]
struct Monitor {
    handle: HMONITOR,
    rect: windows_sys::Win32::Foundation::RECT,
    primary: bool,
    name: String,
    ordinal: u8,
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(std::iter::once(0)).collect()
}

fn from_wide(value: &[u16]) -> String {
    let end = value
        .iter()
        .position(|unit| *unit == 0)
        .unwrap_or(value.len());
    String::from_utf16_lossy(&value[..end])
}

fn last_error(context: &str) -> String {
    format!("{context} (Windows error {})", unsafe { GetLastError() })
}

unsafe extern "system" fn monitor_enum(
    handle: HMONITOR,
    _dc: HDC,
    _rect: *mut windows_sys::Win32::Foundation::RECT,
    data: LPARAM,
) -> windows_sys::core::BOOL {
    let monitors = unsafe { &mut *(data as *mut Vec<Monitor>) };
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    if unsafe { GetMonitorInfoW(handle, &mut info.monitorInfo as *mut _) } == 0 {
        return 1;
    }

    let device_name = from_wide(&info.szDevice);
    let mut display = DISPLAY_DEVICEW::default();
    display.cb = size_of::<DISPLAY_DEVICEW>() as u32;
    let friendly_name =
        if unsafe { EnumDisplayDevicesW(info.szDevice.as_ptr(), 0, &mut display, 0) } != 0 {
            let name = from_wide(&display.DeviceString);
            if name.is_empty() { device_name } else { name }
        } else {
            device_name
        };

    let ordinal = monitors
        .iter()
        .filter(|monitor| monitor.name == friendly_name)
        .count()
        .min(u8::MAX as usize) as u8;
    monitors.push(Monitor {
        handle,
        rect: info.monitorInfo.rcMonitor,
        primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
        name: friendly_name,
        ordinal,
    });
    1
}

fn enumerate_monitors() -> Result<Vec<Monitor>, String> {
    let mut monitors: Vec<Monitor> = Vec::new();
    let ok = unsafe {
        EnumDisplayMonitors(
            null_mut(),
            null(),
            Some(monitor_enum),
            &mut monitors as *mut Vec<Monitor> as LPARAM,
        )
    };
    if ok == 0 {
        return Err(last_error("Could not enumerate Windows displays"));
    }
    if monitors.is_empty() {
        return Err("Windows did not report any active displays".into());
    }
    monitors.sort_by(|left, right| {
        (left.rect.top, left.rect.left, &left.name).cmp(&(
            right.rect.top,
            right.rect.left,
            &right.name,
        ))
    });
    for index in 0..monitors.len() {
        let duplicate_ordinal = monitors[..index]
            .iter()
            .filter(|previous| previous.name == monitors[index].name)
            .count();
        monitors[index].ordinal = duplicate_ordinal.min(u8::MAX as usize) as u8;
    }
    Ok(monitors)
}

fn descriptors(monitors: &[Monitor]) -> Vec<MonitorDescriptor> {
    monitors
        .iter()
        .map(|monitor| MonitorDescriptor {
            name: monitor.name.clone(),
            ordinal: monitor.ordinal,
        })
        .collect()
}

fn enable_per_monitor_dpi_awareness() {
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) == 0 {
            // Windows 10 1607 supports PMv1 but predates per-monitor v2.
            SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE);
        }
    }
}

pub fn list_monitors() -> Result<Vec<MonitorDescriptor>, String> {
    enable_per_monitor_dpi_awareness();
    enumerate_monitors().map(|monitors| descriptors(&monitors))
}

pub fn install_autostart(executable: &Path) -> Result<(), String> {
    if !executable.is_file() {
        return Err(format!(
            "Installed Crosshair executable was not found: {}",
            executable.display()
        ));
    }
    // The Run key is launched by Explorer. Start the console-subsystem CLI
    // through hidden PowerShell so login autostart never flashes a terminal.
    let executable = executable.to_string_lossy().replace('\'', "''");
    let command = format!(
        "powershell.exe -NoProfile -WindowStyle Hidden -Command \"Start-Process -FilePath '{executable}' -ArgumentList @('--daemon','--no-ui') -WindowStyle Hidden\""
    );
    let command = wide(&command);
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = wide("Crosshair");
    let mut key = null_mut();
    let mut disposition = 0u32;
    let created = unsafe {
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            null(),
            &mut key,
            &mut disposition,
        )
    };
    if created != 0 {
        return Err(format!(
            "Could not open the current-user startup registry key (Windows error {created})"
        ));
    }
    let written = unsafe {
        RegSetValueExW(
            key,
            value_name.as_ptr(),
            0,
            REG_SZ,
            command.as_ptr().cast(),
            (command.len() * size_of::<u16>()) as u32,
        )
    };
    unsafe { RegCloseKey(key) };
    if written != 0 {
        return Err(format!(
            "Could not enable Crosshair login startup (Windows error {written})"
        ));
    }
    Ok(())
}

pub fn remove_autostart() -> Result<bool, String> {
    let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
    let value_name = wide("Crosshair");
    let mut key = null_mut();
    let opened = unsafe {
        RegOpenKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            KEY_SET_VALUE,
            &mut key,
        )
    };
    if opened == windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        return Ok(false);
    }
    if opened != 0 {
        return Err(format!(
            "Could not open the current-user startup registry key (Windows error {opened})"
        ));
    }
    let removed = unsafe { RegDeleteValueW(key, value_name.as_ptr()) };
    unsafe { RegCloseKey(key) };
    if removed == windows_sys::Win32::Foundation::ERROR_FILE_NOT_FOUND {
        Ok(false)
    } else if removed != 0 {
        Err(format!(
            "Could not remove Crosshair login startup (Windows error {removed})"
        ))
    } else {
        Ok(true)
    }
}

fn cursor_monitor_handle() -> Option<HMONITOR> {
    let mut point = POINT::default();
    if unsafe { GetCursorPos(&mut point) } == 0 {
        return None;
    }
    let monitor = unsafe { MonitorFromPoint(point, MONITOR_DEFAULTTONEAREST) };
    (!monitor.is_null()).then_some(monitor)
}

fn selected_monitors(config: &Config, monitors: &[Monitor]) -> Vec<Monitor> {
    match config.monitor_mode.as_str() {
        "all" => monitors.to_vec(),
        "primary" => monitors
            .iter()
            .find(|monitor| monitor.primary)
            .or_else(|| monitors.first())
            .cloned()
            .into_iter()
            .collect(),
        "active" => cursor_monitor_handle()
            .and_then(|active| {
                monitors
                    .iter()
                    .find(|monitor| monitor.handle == active)
                    .cloned()
            })
            .into_iter()
            .collect(),
        // A saved target that is not currently present must not silently move
        // the overlay to a different screen. An empty selection deliberately
        // clears old windows; WM_DISPLAYCHANGE or a later active-mode sample
        // will retry when the target becomes available.
        "index" => monitors
            .get(config.monitor_index as usize)
            .cloned()
            .into_iter()
            .collect(),
        "name" => monitors
            .iter()
            .find(|monitor| {
                monitor.name == config.monitor_name
                    && monitor.ordinal == config.monitor_name_ordinal
            })
            .cloned()
            .into_iter()
            .collect(),
        _ => monitors
            .iter()
            .find(|monitor| monitor.primary)
            .or_else(|| monitors.first())
            .cloned()
            .into_iter()
            .collect(),
    }
}

fn window_dpi(hwnd: HWND) -> u32 {
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    if dpi > 0 { dpi.clamp(48, 384) } else { 96 }
}

struct OverlayWindow {
    monitor: HMONITOR,
    hwnd: HWND,
}

fn active_monitor_needs_refresh(
    windows: &[OverlayWindow],
    active_monitor: Option<HMONITOR>,
) -> bool {
    match (windows.first(), active_monitor) {
        (Some(window), Some(active)) => window.monitor != active,
        (Some(_), None) => true,
        // If the query is temporarily unavailable and no window remains,
        // keep sampling without rebuilding empty windows every timer tick.
        // The first successful query returns Some(active) and triggers a
        // rebuild, so recovery does not depend on an unrelated display event.
        (None, Some(_)) => true,
        (None, None) => false,
    }
}

fn sync_active_monitor_timer(
    paths: &AppPaths,
    config: &Config,
    timer_id: &mut usize,
) -> Result<(), String> {
    if config.enabled && config.monitor_mode == "active" {
        if *timer_id == 0 {
            // With a NULL HWND and ID 0, Windows allocates an ID and posts
            // WM_TIMER to this thread's queue. The daemon already owns the
            // queue through GetMessageW; no helper process or polling thread
            // is needed.
            let created = unsafe { SetTimer(null_mut(), 0, ACTIVE_MONITOR_POLL_INTERVAL_MS, None) };
            if created == 0 {
                return Err(last_error("Could not start active-monitor tracking"));
            }
            *timer_id = created;
            trace(
                paths,
                &format!("active-monitor tracking enabled ({ACTIVE_MONITOR_POLL_INTERVAL_MS} ms)"),
            );
        }
    } else if *timer_id != 0 {
        if unsafe { KillTimer(null_mut(), *timer_id) } == 0 {
            return Err(last_error("Could not stop active-monitor tracking"));
        }
        trace(paths, "active-monitor tracking disabled");
        *timer_id = 0;
    }
    Ok(())
}

fn centered_window_origin(
    monitor: &windows_sys::Win32::Foundation::RECT,
    raster: &Raster,
) -> POINT {
    let width = monitor.right - monitor.left;
    let height = monitor.bottom - monitor.top;
    POINT {
        x: monitor.left + width / 2 + raster.origin_x,
        y: monitor.top + height / 2 + raster.origin_y,
    }
}

fn update_layered_window(hwnd: HWND, monitor: &Monitor, config: &Config) -> Result<(), String> {
    // Move the HWND onto its target monitor before querying its DPI. This is
    // important when hotplug/reordering reuses a window from another output.
    if unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            monitor.rect.left,
            monitor.rect.top,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOSIZE,
        )
    } == 0
    {
        return Err(last_error("Could not place overlay on its target monitor"));
    }
    let dpi = window_dpi(hwnd);
    let raster = render_crosshair_dpi(config, dpi).map_err(|error| error.to_string())?;
    let width = raster.width.max(1);
    let height = raster.height.max(1);
    let width_i32 = i32::try_from(width).map_err(|_| "Crosshair raster is too wide")?;
    let height_i32 = i32::try_from(height).map_err(|_| "Crosshair raster is too tall")?;
    let destination = centered_window_origin(&monitor.rect, &raster);

    let memory_dc = unsafe { CreateCompatibleDC(null_mut()) };
    if memory_dc.is_null() {
        return Err(last_error("Could not create a memory device context"));
    }

    let mut bitmap_info = BITMAPINFO::default();
    bitmap_info.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width_i32,
        biHeight: -height_i32,
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        ..Default::default()
    };
    let mut bits: *mut c_void = null_mut();
    let bitmap = unsafe {
        CreateDIBSection(
            memory_dc,
            &bitmap_info,
            DIB_RGB_COLORS,
            &mut bits,
            null_mut(),
            0,
        )
    };
    if bitmap.is_null() || bits.is_null() {
        unsafe { DeleteDC(memory_dc) };
        return Err(last_error("Could not allocate the layered-window bitmap"));
    }

    let byte_count = raster.bgra_premultiplied.len();
    unsafe {
        std::ptr::copy_nonoverlapping(
            raster.bgra_premultiplied.as_ptr(),
            bits.cast::<u8>(),
            byte_count,
        );
    }
    let previous = unsafe { SelectObject(memory_dc, bitmap as HGDIOBJ) };
    let source = POINT { x: 0, y: 0 };
    let size = SIZE {
        cx: width_i32,
        cy: height_i32,
    };
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    let updated = unsafe {
        UpdateLayeredWindow(
            hwnd,
            null_mut(),
            &destination,
            &size,
            memory_dc,
            &source,
            0,
            &blend,
            ULW_ALPHA,
        )
    };
    if !previous.is_null() {
        unsafe { SelectObject(memory_dc, previous) };
    }
    unsafe {
        DeleteObject(bitmap as HGDIOBJ);
        DeleteDC(memory_dc);
    }
    if updated == 0 {
        return Err(last_error(
            "Could not update the transparent overlay surface",
        ));
    }
    unsafe {
        SetWindowPos(
            hwnd,
            HWND_TOPMOST,
            0,
            0,
            0,
            0,
            SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE | SWP_SHOWWINDOW,
        );
        ShowWindow(hwnd, SW_SHOWNOACTIVATE);
    }
    Ok(())
}

unsafe extern "system" fn overlay_window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_MOUSEACTIVATE => MA_NOACTIVATE as isize,
        WM_NCHITTEST => HTTRANSPARENT as isize,
        WM_DISPLAYCHANGE | WM_DPICHANGED => {
            let thread_id = MAIN_THREAD_ID.load(Ordering::Acquire);
            if thread_id != 0 {
                unsafe { PostThreadMessageW(thread_id, WM_APP_REFRESH, 0, 0) };
            }
            0
        }
        WM_CLOSE => 0,
        _ => unsafe { DefWindowProcW(hwnd, message, wparam, lparam) },
    }
}

fn register_overlay_class() -> Result<(Vec<u16>, windows_sys::Win32::Foundation::HINSTANCE), String>
{
    let class_name = wide(CLASS_NAME);
    let instance = unsafe { GetModuleHandleW(null()) };
    if instance.is_null() {
        return Err(last_error("Could not get the Crosshair module handle"));
    }
    let class = WNDCLASSW {
        style: CS_HREDRAW | CS_VREDRAW,
        lpfnWndProc: Some(overlay_window_proc),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(last_error("Could not register the overlay window class"));
    }
    Ok((class_name, instance))
}

fn refresh_windows(
    paths: &AppPaths,
    config: &Config,
    windows: &mut Vec<OverlayWindow>,
    class_name: &[u16],
    instance: windows_sys::Win32::Foundation::HINSTANCE,
) -> Result<(), String> {
    if !config.enabled {
        for window in windows.drain(..) {
            unsafe { DestroyWindow(window.hwnd) };
        }
        return Ok(());
    }

    trace(paths, "overlay refresh: enumerating displays");
    let monitors = enumerate_monitors()?;
    trace(
        paths,
        &format!("overlay refresh: {} displays discovered", monitors.len()),
    );
    let selected = selected_monitors(config, &monitors);
    trace(
        paths,
        &format!("overlay refresh: {} displays selected", selected.len()),
    );
    if selected.is_empty() {
        trace(
            paths,
            "overlay refresh: saved monitor target is unavailable; clearing existing overlay windows",
        );
    }
    let previous = std::mem::take(windows);
    let mut next: Vec<OverlayWindow> = Vec::with_capacity(selected.len());

    for monitor in selected {
        trace(
            paths,
            &format!("overlay refresh: preparing display {}", monitor.name),
        );
        let hwnd = if let Some(index) = previous
            .iter()
            .position(|window| window.monitor == monitor.handle)
        {
            previous[index].hwnd
        } else {
            trace(
                paths,
                &format!("overlay refresh: creating window for {}", monitor.name),
            );
            let hwnd = unsafe {
                CreateWindowExW(
                    OVERLAY_EX_STYLE,
                    class_name.as_ptr(),
                    wide("").as_ptr(),
                    WS_POPUP,
                    monitor.rect.left,
                    monitor.rect.top,
                    1,
                    1,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                )
            };
            if hwnd.is_null() {
                for window in next.drain(..) {
                    unsafe { DestroyWindow(window.hwnd) };
                }
                for window in previous.iter() {
                    unsafe { DestroyWindow(window.hwnd) };
                }
                return Err(last_error("Could not create a transparent overlay window"));
            }
            hwnd
        };

        trace(
            paths,
            &format!(
                "overlay refresh: updating layered surface for {}",
                monitor.name
            ),
        );
        if let Err(error) = update_layered_window(hwnd, &monitor, config) {
            trace(
                paths,
                &format!(
                    "overlay refresh: layered surface failed for {}: {error}",
                    monitor.name
                ),
            );
            unsafe { DestroyWindow(hwnd) };
            for window in next.drain(..) {
                unsafe { DestroyWindow(window.hwnd) };
            }
            for window in previous.iter() {
                unsafe { DestroyWindow(window.hwnd) };
            }
            return Err(error);
        }
        trace(
            paths,
            &format!("overlay refresh: display {} ready", monitor.name),
        );
        next.push(OverlayWindow {
            monitor: monitor.handle,
            hwnd,
        });
    }

    for window in previous {
        if !next.iter().any(|active| active.hwnd == window.hwnd) {
            unsafe { DestroyWindow(window.hwnd) };
        }
    }
    *windows = next;
    Ok(())
}

const REFRESH_RETRY_MAX_DELAY_MS: u32 = 30_000;

fn next_refresh_retry_delay_ms(previous_delay_ms: u32) -> u32 {
    if previous_delay_ms == 0 {
        250
    } else {
        previous_delay_ms
            .saturating_mul(2)
            .min(REFRESH_RETRY_MAX_DELAY_MS)
    }
}

fn schedule_refresh_retry(
    paths: &AppPaths,
    running: &Arc<AtomicBool>,
    main_thread: u32,
    retry_delay_ms: &Arc<AtomicU32>,
    retry_pending: &Arc<AtomicBool>,
) {
    if retry_pending.swap(true, Ordering::AcqRel) {
        return;
    }

    let delay_ms = next_refresh_retry_delay_ms(retry_delay_ms.load(Ordering::Acquire));
    retry_delay_ms.store(delay_ms, Ordering::Release);

    let worker_paths = paths.clone();
    let worker_running = running.clone();
    let worker_pending = retry_pending.clone();
    let spawned = thread::Builder::new()
        .name("crosshair-windows-refresh-retry".into())
        .spawn(move || {
            thread::sleep(Duration::from_millis(u64::from(delay_ms)));
            worker_pending.store(false, Ordering::Release);
            if !worker_running.load(Ordering::Acquire) {
                return;
            }

            trace(
                &worker_paths,
                &format!("overlay refresh: retrying after {delay_ms} ms"),
            );
            if unsafe { PostThreadMessageW(main_thread, WM_APP_REFRESH, 0, 0) } == 0 {
                trace(
                    &worker_paths,
                    &last_error("Could not queue the overlay refresh retry"),
                );
            }
        });

    if let Err(error) = spawned {
        retry_pending.store(false, Ordering::Release);
        trace(
            paths,
            &format!("overlay refresh: could not start retry worker: {error}"),
        );
    }
}

fn pipe_name() -> Vec<u16> {
    let identity = [
        std::env::var("USERDOMAIN").unwrap_or_default(),
        std::env::var("USERNAME").unwrap_or_default(),
        std::env::var("USERPROFILE").unwrap_or_default(),
    ]
    .join("|");
    let mut hasher = DefaultHasher::new();
    identity.hash(&mut hasher);
    let name = format!(r"\\.\pipe\{APP_ID}-{:016x}", hasher.finish());
    wide(&name)
}

fn create_pipe_server(name: &[u16], first: bool) -> Result<File, String> {
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        // NULL uses the current process token's default DACL. This keeps the
        // pipe private to the current Windows logon rather than granting the
        // Everyone/anonymous read ACE used by a NULL SECURITY_ATTRIBUTES ptr.
        lpSecurityDescriptor: null_mut(),
        bInheritHandle: 0,
    };
    let open_mode = PIPE_ACCESS_DUPLEX
        | if first {
            FILE_FLAG_FIRST_PIPE_INSTANCE
        } else {
            0
        };
    let handle = unsafe {
        CreateNamedPipeW(
            name.as_ptr(),
            open_mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            PIPE_BUFFER_BYTES,
            PIPE_BUFFER_BYTES,
            PIPE_CONNECT_TIMEOUT_MS,
            &mut attributes,
        )
    };
    if handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        return Err(last_error(
            "Could not create the per-user Crosshair named pipe",
        ));
    }
    Ok(unsafe { File::from_raw_handle(handle as _) })
}

fn merge_config(current: &Config, payload: Value) -> Result<Config, String> {
    let patch = payload
        .as_object()
        .ok_or_else(|| "Settings IPC payload must be a JSON object".to_string())?;
    let mut value = serde_json::to_value(current).map_err(|error| error.to_string())?;
    let base = value
        .as_object_mut()
        .ok_or_else(|| "Could not serialize the current Crosshair configuration".to_string())?;
    for (key, item) in patch {
        base.insert(key.clone(), item.clone());
    }
    Config::from_json(&value.to_string()).map_err(|error| error.to_string())
}

fn request_daemon_stop(paths: &AppPaths, running: &AtomicBool, main_thread: u32, command: &str) {
    running.store(false, Ordering::Release);
    if unsafe { PostThreadMessageW(main_thread, WM_QUIT, 0, 0) } == 0 {
        trace(
            paths,
            &format!(
                "IPC {command}: stopped flag set, but WM_QUIT post to thread {main_thread} failed (Windows error {})",
                unsafe { GetLastError() }
            ),
        );
    } else {
        trace(
            paths,
            &format!("IPC {command}: stopped flag set; WM_QUIT posted to thread {main_thread}"),
        );
    }
}

fn process_request(
    request: &[u8],
    config: &Arc<Mutex<Config>>,
    paths: &AppPaths,
    running: &Arc<AtomicBool>,
    main_thread: u32,
) -> (Value, bool) {
    let parsed = match serde_json::from_slice::<Value>(request) {
        Ok(value) => value,
        Err(error) => {
            return (
                json!({"ok": false, "message": format!("Invalid IPC JSON: {error}")}),
                false,
            );
        }
    };
    let command = parsed.get("cmd").and_then(Value::as_str).unwrap_or("");
    let result: Result<Value, String> = (|| match command {
        "status" => {
            let current = config.lock().map_err(|_| "Configuration lock poisoned")?;
            trace(paths, "IPC status request: enumerating displays");
            let monitors = enumerate_monitors()?;
            trace(
                paths,
                &format!("IPC status request: {} displays enumerated", monitors.len()),
            );
            Ok(json!({
                "ok": true,
                "version": APP_VERSION,
                "enabled": current.enabled,
                "monitors": selected_monitors(&current, &monitors)
                    .iter()
                    .map(|monitor| monitor.name.clone())
                    .collect::<Vec<_>>()
            }))
        }
        "set" | "preview" => {
            let payload = parsed
                .get("payload")
                .cloned()
                .ok_or_else(|| "Settings IPC request is missing its payload".to_string())?;
            let current = config
                .lock()
                .map_err(|_| "Configuration lock poisoned")?
                .clone();
            let next = merge_config(&current, payload)?;
            if command == "set" {
                next.save_atomic(&paths.config_file)
                    .map_err(|error| error.to_string())?;
            }
            let enabled = next.enabled;
            *config.lock().map_err(|_| "Configuration lock poisoned")? = next;
            if enabled {
                unsafe { PostThreadMessageW(main_thread, WM_APP_REFRESH, 0, 0) };
            }
            Ok(json!({"ok": true}))
        }
        "reload" => {
            let next = Config::load(&paths.config_file).map_err(|error| error.to_string())?;
            let enabled = next.enabled;
            *config.lock().map_err(|_| "Configuration lock poisoned")? = next;
            if enabled {
                unsafe { PostThreadMessageW(main_thread, WM_APP_REFRESH, 0, 0) };
            }
            Ok(json!({"ok": true}))
        }
        "show" | "hide" | "toggle" => {
            let current = config
                .lock()
                .map_err(|_| "Configuration lock poisoned")?
                .clone();
            let mut next = current;
            next.enabled = match command {
                "show" => true,
                "hide" => false,
                _ => !next.enabled,
            };
            next.save_atomic(&paths.config_file)
                .map_err(|error| error.to_string())?;
            let should_stop = command == "hide" || (command == "toggle" && !next.enabled);
            *config.lock().map_err(|_| "Configuration lock poisoned")? = next;
            if !should_stop {
                unsafe { PostThreadMessageW(main_thread, WM_APP_REFRESH, 0, 0) };
            }
            Ok(json!({"ok": true}))
        }
        "quit" => Ok(json!({"ok": true})),
        other => Err(format!("Unknown Crosshair IPC command: {other}")),
    })();
    match result {
        Ok(value) => {
            // An empty overlay must not leave an IPC-only daemon behind.
            // This covers Settings preview requests, persisted updates,
            // reloads, and explicit hide/toggle-off commands.
            let should_stop = command == "quit"
                || config
                    .lock()
                    .map(|current| !current.enabled)
                    .unwrap_or(true);
            if should_stop {
                request_daemon_stop(paths, running, main_thread, command);
            }
            (value, should_stop)
        }
        Err(error) => (json!({"ok": false, "message": error}), false),
    }
}

const PIPE_RESPONSE_ACK: u8 = 0x06;

/// Do not disconnect a named-pipe instance until the client has consumed the
/// complete response. In particular, shutdown requests post WM_QUIT while the
/// main thread is still running; without this acknowledgement, the daemon can
/// close its pipe as soon as it writes the response, discarding bytes that the
/// CLI has not read yet (ERROR_PIPE_NOT_CONNECTED / 233).
fn wait_for_client_ack(handle: HANDLE, deadline: Instant) -> Result<(), String> {
    loop {
        let mut available = 0u32;
        if unsafe {
            PeekNamedPipe(
                handle,
                null_mut(),
                0,
                null_mut(),
                &mut available,
                null_mut(),
            )
        } == 0
        {
            return Err(last_error(
                "Could not inspect the Crosshair named-pipe acknowledgement",
            ));
        }

        if available > 0 {
            let mut acknowledgement = 0u8;
            let mut read = 0u32;
            if unsafe { ReadFile(handle, &mut acknowledgement, 1, &mut read, null_mut()) } == 0 {
                return Err(last_error(
                    "Could not read the Crosshair named-pipe acknowledgement",
                ));
            }
            if read != 1 || acknowledgement != PIPE_RESPONSE_ACK {
                return Err("Crosshair client sent an invalid named-pipe acknowledgement".into());
            }
            return Ok(());
        }

        if Instant::now() >= deadline {
            return Err(
                "Timed out waiting for the Crosshair client to acknowledge its response".into(),
            );
        }
        thread::sleep(Duration::from_millis(1));
    }
}

fn named_pipe_server(
    first_pipe: File,
    config: Arc<Mutex<Config>>,
    paths: AppPaths,
    running: Arc<AtomicBool>,
    main_thread: u32,
) -> Result<(), String> {
    // Reuse the listening instance after each client. Closing/recreating the
    // pipe between requests creates a window where a second CLI command can
    // incorrectly observe "not running".
    let mut file = first_pipe;
    let handle = file.as_raw_handle() as HANDLE;
    while running.load(Ordering::Acquire) {
        let connected = unsafe { ConnectNamedPipe(handle, null_mut()) };
        if connected == 0 {
            let error = unsafe { GetLastError() };
            if error != ERROR_PIPE_CONNECTED {
                if !running.load(Ordering::Acquire) {
                    break;
                }
                let _ = unsafe { DisconnectNamedPipe(handle) };
                if error == windows_sys::Win32::Foundation::ERROR_NO_DATA {
                    continue;
                }
                trace(
                    &paths,
                    &format!("IPC listener failed (Windows error {error})"),
                );
                return Err(format!(
                    "Could not accept a Crosshair named-pipe client (Windows error {error})"
                ));
            }
        }

        trace(&paths, "IPC client connected");
        let response = match crate::read_bounded_line(BufReader::new(&mut file)) {
            Ok(request) => {
                let command = serde_json::from_slice::<Value>(&request)
                    .ok()
                    .and_then(|value| value.get("cmd").and_then(Value::as_str).map(str::to_owned))
                    .unwrap_or_else(|| "invalid".into());
                trace(&paths, &format!("IPC request received: {command}"));
                let response = process_request(&request, &config, &paths, &running, main_thread).0;
                trace(&paths, &format!("IPC request completed: {command}"));
                response
            }
            Err(error) => {
                trace(&paths, &format!("IPC frame read failed: {error}"));
                json!({"ok": false, "message": format!("Invalid IPC frame: {error}")})
            }
        };
        let response_written = match serde_json::to_vec(&response) {
            Ok(mut bytes) => {
                bytes.push(b'\n');
                match file.write_all(&bytes).and_then(|()| file.flush()) {
                    Ok(()) => {
                        trace(
                            &paths,
                            "IPC response written; waiting for client acknowledgement",
                        );
                        true
                    }
                    Err(error) => {
                        trace(&paths, &format!("IPC response write failed: {error}"));
                        false
                    }
                }
            }
            Err(error) => {
                trace(
                    &paths,
                    &format!("IPC response serialization failed: {error}"),
                );
                false
            }
        };
        if response_written {
            match wait_for_client_ack(handle, Instant::now() + PIPE_IO_TIMEOUT) {
                Ok(()) => trace(&paths, "IPC client acknowledged response"),
                Err(error) => trace(
                    &paths,
                    &format!("IPC response acknowledgement failed: {error}"),
                ),
            }
        }
        unsafe { DisconnectNamedPipe(handle) };
    }
    Ok(())
}

const PIPE_IO_TIMEOUT: Duration = Duration::from_secs(3);

struct PipeEvent(HANDLE);

impl PipeEvent {
    fn new() -> Result<Self, String> {
        let event = unsafe { CreateEventW(null(), 1, 0, null()) };
        if event.is_null() {
            return Err(last_error("Could not create a named-pipe I/O event"));
        }
        Ok(Self(event))
    }
}

impl Drop for PipeEvent {
    fn drop(&mut self) {
        unsafe { CloseHandle(self.0) };
    }
}

fn finish_overlapped_io(
    handle: HANDLE,
    overlapped: &mut OVERLAPPED,
    started: i32,
    deadline: Instant,
    context: &str,
) -> Result<u32, String> {
    if started == 0 {
        let error = unsafe { GetLastError() };
        if error != ERROR_IO_PENDING {
            return Err(format!("{context} failed (Windows error {error})"));
        }
        let remaining = deadline
            .saturating_duration_since(Instant::now())
            .as_millis()
            .min(u32::MAX as u128) as u32;
        let wait = unsafe { WaitForSingleObject(overlapped.hEvent, remaining) };
        if wait == WAIT_TIMEOUT {
            unsafe {
                CancelIoEx(handle, overlapped);
                // The OVERLAPPED structure and event must remain alive until
                // cancellation has completed.
                WaitForSingleObject(overlapped.hEvent, u32::MAX);
            }
            return Err(format!("{context} timed out"));
        }
        if wait == WAIT_FAILED {
            let error = unsafe { GetLastError() };
            unsafe {
                CancelIoEx(handle, overlapped);
                WaitForSingleObject(overlapped.hEvent, u32::MAX);
            }
            return Err(format!("{context} wait failed (Windows error {error})"));
        }
        if wait != WAIT_OBJECT_0 {
            unsafe {
                CancelIoEx(handle, overlapped);
                WaitForSingleObject(overlapped.hEvent, u32::MAX);
            }
            return Err(format!("{context} returned unexpected wait result {wait}"));
        }
    }

    let mut transferred = 0u32;
    if unsafe { GetOverlappedResult(handle, overlapped, &mut transferred, 0) } == 0 {
        return Err(last_error(context));
    }
    Ok(transferred)
}

fn write_pipe_bytes(handle: HANDLE, bytes: &[u8], deadline: Instant) -> Result<(), String> {
    let event = PipeEvent::new()?;
    let mut offset = 0usize;
    while offset < bytes.len() {
        if unsafe { ResetEvent(event.0) } == 0 {
            return Err(last_error("Could not reset the named-pipe write event"));
        }
        let mut overlapped = OVERLAPPED::default();
        overlapped.hEvent = event.0;
        let remaining = &bytes[offset..];
        let started = unsafe {
            WriteFile(
                handle,
                remaining.as_ptr(),
                remaining.len() as u32,
                null_mut(),
                &mut overlapped,
            )
        };
        let written = finish_overlapped_io(
            handle,
            &mut overlapped,
            started,
            deadline,
            "Could not write to the Crosshair named pipe",
        )?;
        if written == 0 {
            return Err("Crosshair named pipe accepted a zero-byte write".into());
        }
        offset += written as usize;
    }
    Ok(())
}

fn read_pipe_line(handle: HANDLE, deadline: Instant) -> Result<Vec<u8>, String> {
    let event = PipeEvent::new()?;
    let mut response = Vec::with_capacity(128);
    loop {
        if unsafe { ResetEvent(event.0) } == 0 {
            return Err(last_error("Could not reset the named-pipe read event"));
        }
        let mut overlapped = OVERLAPPED::default();
        overlapped.hEvent = event.0;
        let mut byte = 0u8;
        let started = unsafe { ReadFile(handle, &mut byte, 1, null_mut(), &mut overlapped) };
        let read = finish_overlapped_io(
            handle,
            &mut overlapped,
            started,
            deadline,
            "Could not read from the Crosshair named pipe",
        )?;
        if read == 0 {
            return Err("Crosshair named pipe closed before replying".into());
        }
        response.push(byte);
        if response.len() > crosshair_ipc_limit() {
            return Err("Crosshair named-pipe response exceeds 64 KiB".into());
        }
        if byte == b'\n' {
            return Ok(response);
        }
    }
}

pub fn send_command(
    _paths: &AppPaths,
    command: &str,
    payload: Option<Value>,
) -> Result<Value, String> {
    let name = pipe_name();
    if unsafe { WaitNamedPipeW(name.as_ptr(), PIPE_CONNECT_TIMEOUT_MS) } == 0 {
        let error = unsafe { GetLastError() };
        return if error == ERROR_FILE_NOT_FOUND {
            Err("Crosshair overlay is not running".into())
        } else {
            Err(format!(
                "Could not reach the Crosshair named-pipe listener (Windows error {error})"
            ))
        };
    }
    let raw_handle = unsafe {
        CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            0,
            null(),
            OPEN_EXISTING,
            FILE_ATTRIBUTE_NORMAL | FILE_FLAG_OVERLAPPED,
            null_mut(),
        )
    };
    if raw_handle == windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE {
        let error = unsafe { GetLastError() };
        return if error == ERROR_FILE_NOT_FOUND {
            Err("Crosshair overlay is not running".into())
        } else {
            Err(format!(
                "Could not connect to the Crosshair named pipe (Windows error {error})"
            ))
        };
    }
    // Keep the handle owned by a File while the Win32 overlapped APIs operate
    // on its raw HANDLE. Every request/response shares one monotonic deadline.
    let file = unsafe { File::from_raw_handle(raw_handle as _) };
    let handle = file.as_raw_handle() as HANDLE;
    let mut request = json!({"cmd": command});
    if let Some(payload) = payload {
        request["payload"] = payload;
    }
    let mut bytes = serde_json::to_vec(&request).map_err(|error| error.to_string())?;
    if bytes.len() >= crosshair_ipc_limit() {
        return Err("Control request exceeds 64 KiB".into());
    }
    bytes.push(b'\n');
    let deadline = Instant::now() + PIPE_IO_TIMEOUT;
    write_pipe_bytes(handle, &bytes, deadline)?;
    let response = read_pipe_line(handle, deadline)
        .map_err(|error| format!("Invalid response from Crosshair: {error}"))?;
    // The server keeps this pipe instance connected until the complete response
    // has been consumed. This is essential for shutdown commands, which may
    // terminate the daemon's message loop immediately after the response write.
    // Receiving the complete response resolves this command. A failed ACK
    // only affects server-side disconnect timing, so it must not turn a
    // delivered success into a false CLI failure. This also remains compatible
    // with an older daemon that disconnects immediately after writing.
    let _ = write_pipe_bytes(handle, &[PIPE_RESPONSE_ACK], deadline);
    let response: Value = serde_json::from_slice(&response).map_err(|error| error.to_string())?;
    if response.get("ok").and_then(Value::as_bool) != Some(true) {
        return Err(response
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("Overlay rejected the command")
            .to_string());
    }
    Ok(response)
}

fn crosshair_ipc_limit() -> usize {
    crate::MAX_IPC_MESSAGE_BYTES
}

const TRAY_WINDOW_CLASS: &str = "CrosshairRustTrayWindow";
const WM_APP_TRAY_CALLBACK: u32 = WM_APP + 41;
const TRAY_OPEN_SETTINGS: usize = 1;
const TRAY_TOGGLE_CROSSHAIR: usize = 2;
const TRAY_EXIT: usize = 3;

fn tray_trace(message: &str) {
    if let Ok(paths) = AppPaths::discover() {
        trace(&paths, &format!("tray: {message}"));
    }
}

fn toggle_crosshair_from_tray(hwnd: HWND) {
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            tray_trace(&format!(
                "tray toggle could not resolve the CLI path: {error}"
            ));
            return;
        }
    };
    use std::os::windows::process::CommandExt;
    let result = Command::new(&executable)
        .arg("--toggle")
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match result {
        Ok(status) if status.success() => {
            let paths = match AppPaths::discover() {
                Ok(paths) => paths,
                Err(error) => {
                    tray_trace(&format!(
                        "toggle completed but config path could not be resolved: {error}"
                    ));
                    return;
                }
            };
            match Config::load(&paths.config_file) {
                Ok(config) if !config.enabled => {
                    tray_trace("toggle turned the overlay OFF; closing tray controller");
                    unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
                }
                Ok(_) => tray_trace("toggle turned the overlay ON; tray controller remains active"),
                Err(error) => tray_trace(&format!(
                    "toggle completed but the resulting overlay state could not be read: {error}"
                )),
            }
        }
        Ok(status) => tray_trace(&format!(
            "tray toggle was not acknowledged (CLI returned {status}); tray remains available"
        )),
        Err(error) => tray_trace(&format!(
            "could not run the tray toggle command: {error}; tray remains available"
        )),
    }
}

fn open_settings_from_tray() {
    let Ok(executable) = std::env::current_exe() else {
        return;
    };
    let Some(parent) = executable.parent() else {
        return;
    };
    let settings = parent.join("crosshair-settings.exe");
    if !settings.is_file() {
        return;
    }
    let mut command = Command::new(settings);
    use std::os::windows::process::CommandExt;
    command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    let _ = command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
}

fn exit_crosshair_from_tray(hwnd: HWND) {
    let executable = match std::env::current_exe() {
        Ok(executable) => executable,
        Err(error) => {
            tray_trace(&format!(
                "Exit Crosshair could not resolve the CLI path: {error}"
            ));
            return;
        }
    };
    use std::os::windows::process::CommandExt;
    let result = Command::new(&executable)
        .arg("--hide")
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match result {
        Ok(status) if status.success() => {
            tray_trace("Exit Crosshair: overlay hide completed; closing tray controller");
            unsafe { PostMessageW(hwnd, WM_CLOSE, 0, 0) };
        }
        Ok(status) => tray_trace(&format!(
            "Exit Crosshair could not stop the overlay (CLI returned {status}); tray remains open"
        )),
        Err(error) => tray_trace(&format!(
            "Exit Crosshair could not run the overlay shutdown command: {error}; tray remains open"
        )),
    }
}

fn show_tray_menu(hwnd: HWND) {
    tray_trace("opening context menu");
    let menu = unsafe { CreatePopupMenu() };
    if menu.is_null() {
        tray_trace("CreatePopupMenu failed");
        return;
    }
    let open = wide("Show app UI");
    let toggle = wide("Toggle crosshair");
    let exit = wide("Exit Crosshair");
    unsafe {
        AppendMenuW(menu, MF_STRING, TRAY_OPEN_SETTINGS, open.as_ptr());
        AppendMenuW(menu, MF_STRING, TRAY_TOGGLE_CROSSHAIR, toggle.as_ptr());
        AppendMenuW(menu, MF_STRING, TRAY_EXIT, exit.as_ptr());
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let selected = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        ) as usize;
        let _ = PostMessageW(hwnd, WM_NULL, 0, 0);
        DestroyMenu(menu);
        tray_trace(&format!("context menu dismissed with selection {selected}"));
        match selected {
            TRAY_OPEN_SETTINGS => open_settings_from_tray(),
            TRAY_TOGGLE_CROSSHAIR => toggle_crosshair_from_tray(hwnd),
            TRAY_EXIT => exit_crosshair_from_tray(hwnd),
            _ => {}
        }
    }
}

unsafe extern "system" fn tray_window_proc(
    hwnd: HWND,
    message: u32,
    _wparam: WPARAM,
    lparam: LPARAM,
) -> isize {
    match message {
        WM_APP_TRAY_CALLBACK => {
            let event = lparam as u32;
            tray_trace(&format!(
                "notification callback received: event=0x{event:04x}"
            ));
            match event {
                WM_LBUTTONUP => toggle_crosshair_from_tray(hwnd),
                WM_RBUTTONUP => show_tray_menu(hwnd),
                _ => tray_trace(&format!(
                    "ignored notification callback event 0x{event:04x}"
                )),
            }
            0
        }
        WM_CLOSE => {
            tray_trace("received WM_CLOSE; destroying tray controller window");
            unsafe { DestroyWindow(hwnd) };
            0
        }
        WM_DESTROY => {
            tray_trace("tray controller window destroyed; removing notification icon");
            let mut data = NOTIFYICONDATAW::default();
            data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
            data.hWnd = hwnd;
            data.uID = 1;
            unsafe {
                Shell_NotifyIconW(NIM_DELETE, &data);
                PostQuitMessage(0);
            }
            0
        }
        _ => unsafe { DefWindowProcW(hwnd, message, _wparam, lparam) },
    }
}

fn watch_tray_overlay_state(
    hwnd: isize,
    paths: AppPaths,
    running: Arc<AtomicBool>,
) -> Result<thread::JoinHandle<()>, String> {
    thread::Builder::new()
        .name("crosshair-tray-state".into())
        .spawn(move || {
            let name = pipe_name();
            let mut warned_unexpected_error = false;
            while running.load(Ordering::Acquire) {
                // Waiting for a pipe instance does not connect to it, consume
                // the daemon's single listener, enumerate displays or write
                // status traffic to the application log.
                if unsafe { WaitNamedPipeW(name.as_ptr(), PIPE_CONNECT_TIMEOUT_MS) } == 0 {
                    let error = unsafe { GetLastError() };
                    if error == ERROR_FILE_NOT_FOUND {
                        trace(
                            &paths,
                            "tray watcher: overlay pipe disappeared; closing controller",
                        );
                        unsafe { PostMessageW(hwnd as HWND, WM_CLOSE, 0, 0) };
                        break;
                    }
                    // ERROR_SEM_TIMEOUT means an instance exists but is busy.
                    // That is not evidence that the overlay is OFF.
                    if error != ERROR_SEM_TIMEOUT && !warned_unexpected_error {
                        trace(
                            &paths,
                            &format!("tray watcher: pipe error {error}; keeping tray active"),
                        );
                        warned_unexpected_error = true;
                    }
                } else {
                    warned_unexpected_error = false;
                }
                for _ in 0..10 {
                    if !running.load(Ordering::Acquire) {
                        break;
                    }
                    thread::sleep(Duration::from_millis(100));
                }
            }
        })
        .map_err(|error| format!("Could not start the tray lifecycle watcher: {error}"))
}

/// Keep the optional Windows notification-area controller alive only while
/// the overlay is enabled. Turning the overlay OFF from any control path closes
/// both the overlay daemon and this controller.
pub fn run_tray() -> Result<(), String> {
    use std::os::windows::process::CommandExt;

    // The packaged CLI is also used by command-line users. Detach this
    // long-running tray controller from an Explorer-created console window.
    unsafe { FreeConsole() };
    let executable = std::env::current_exe().map_err(|error| error.to_string())?;
    let paths = AppPaths::discover().map_err(|error| error.to_string())?;
    let config = Config::load(&paths.config_file).map_err(|error| error.to_string())?;
    if !config.enabled {
        trace(
            &paths,
            "tray startup skipped: overlay is disabled; no background controller will remain",
        );
        return Ok(());
    }

    // The tray is a companion to an enabled overlay, never a background
    // launcher that remains resident while Crosshair is OFF.
    let show_result = Command::new(&executable)
        .arg("--show")
        .creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    match show_result {
        Ok(status) if status.success() => {}
        Ok(status) => {
            return Err(format!(
                "Tray startup could not enable the saved overlay (CLI returned {status})."
            ));
        }
        Err(error) => {
            return Err(format!("Tray startup could not request --show: {error}"));
        }
    }
    trace(&paths, "tray controller starting");
    let class_name = wide(TRAY_WINDOW_CLASS);
    let title = wide("Crosshair Tray Controller");
    let instance = unsafe { GetModuleHandleW(null()) };
    if instance.is_null() {
        return Err(last_error(
            "Could not get the Crosshair module handle for the tray",
        ));
    }
    if !unsafe { FindWindowW(class_name.as_ptr(), null()) }.is_null() {
        return Ok(());
    }
    let class = WNDCLASSW {
        style: 0,
        lpfnWndProc: Some(tray_window_proc),
        hInstance: instance,
        lpszClassName: class_name.as_ptr(),
        ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 {
        return Err(last_error(
            "Could not register the Crosshair tray window class",
        ));
    }
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_POPUP,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        )
    };
    if hwnd.is_null() {
        unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
        return Err(last_error("Could not create the Crosshair tray controller"));
    }

    let mut data = NOTIFYICONDATAW::default();
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = hwnd;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_APP_TRAY_CALLBACK;
    let icon_path = executable
        .parent()
        .unwrap_or(Path::new("."))
        .join("crosshair.ico");
    let icon_path_wide = wide(&icon_path.to_string_lossy());
    let custom_icon = unsafe {
        LoadImageW(
            null_mut(),
            icon_path_wide.as_ptr(),
            IMAGE_ICON,
            0,
            0,
            LR_LOADFROMFILE | LR_DEFAULTSIZE,
        )
    };
    data.hIcon = if custom_icon.is_null() {
        unsafe { LoadIconW(null_mut(), IDI_APPLICATION) }
    } else {
        custom_icon
    };
    let tooltip = wide("Crosshair - click to toggle");
    let tooltip_len = tooltip.len().min(data.szTip.len() - 1);
    data.szTip[..tooltip_len].copy_from_slice(&tooltip[..tooltip_len]);
    if unsafe { Shell_NotifyIconW(NIM_ADD, &data) } == 0 {
        unsafe {
            DestroyWindow(hwnd);
            if !custom_icon.is_null() {
                windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(custom_icon);
            }
            UnregisterClassW(class_name.as_ptr(), instance);
        }
        return Err(last_error(
            "Could not add the Crosshair notification-area icon",
        ));
    }

    let watcher_running = Arc::new(AtomicBool::new(true));
    let watcher =
        match watch_tray_overlay_state(hwnd as isize, paths.clone(), watcher_running.clone()) {
            Ok(watcher) => watcher,
            Err(error) => {
                unsafe {
                    Shell_NotifyIconW(NIM_DELETE, &data);
                    DestroyWindow(hwnd);
                    if !custom_icon.is_null() {
                        windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(custom_icon);
                    }
                    UnregisterClassW(class_name.as_ptr(), instance);
                }
                return Err(error);
            }
        };

    trace(
        &paths,
        "tray notification-area icon added; entering message loop",
    );
    let mut message = MSG::default();
    let mut loop_error = None;
    loop {
        let result = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if result == 0 {
            break;
        }
        if result == -1 {
            loop_error = Some(last_error("The Crosshair tray message loop failed"));
            watcher_running.store(false, Ordering::Release);
            unsafe { DestroyWindow(hwnd) };
            break;
        }
        unsafe {
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
    watcher_running.store(false, Ordering::Release);
    watcher
        .join()
        .map_err(|_| "Crosshair tray state watcher panicked".to_string())?;
    if !custom_icon.is_null() {
        unsafe { windows_sys::Win32::UI::WindowsAndMessaging::DestroyIcon(custom_icon) };
    }
    unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
    trace(
        &paths,
        "tray message loop exited and controller unregistered",
    );
    if let Some(error) = loop_error {
        return Err(error);
    }
    Ok(())
}

pub fn run(config: Config, paths: AppPaths) -> Result<(), String> {
    trace(&paths, "daemon startup: begin");
    enable_per_monitor_dpi_awareness();
    trace(&paths, "daemon startup: DPI awareness configured");
    paths
        .ensure_runtime_dir()
        .map_err(|error| error.to_string())?;
    trace(&paths, "daemon startup: runtime directory ready");
    let (class_name, instance) = register_overlay_class()?;
    trace(&paths, "daemon startup: window class registered");
    let mut message = MSG::default();
    unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };

    let config = Arc::new(Mutex::new(config));
    let running = Arc::new(AtomicBool::new(true));
    let refresh_retry_delay_ms = Arc::new(AtomicU32::new(0));
    let refresh_retry_pending = Arc::new(AtomicBool::new(false));
    let main_thread = unsafe { GetCurrentThreadId() };
    MAIN_THREAD_ID.store(main_thread, Ordering::Release);

    let mut windows = Vec::new();
    let initial_config = config
        .lock()
        .map_err(|_| "Configuration lock poisoned")?
        .clone();
    trace(&paths, "daemon startup: creating initial overlay windows");
    if let Err(error) =
        refresh_windows(&paths, &initial_config, &mut windows, &class_name, instance)
    {
        MAIN_THREAD_ID.store(0, Ordering::Release);
        unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
        trace(
            &paths,
            &format!("daemon startup: initial overlay creation failed: {error}"),
        );
        return Err(error);
    }
    trace(
        &paths,
        &format!(
            "daemon startup: initial overlay windows ready ({})",
            windows.len()
        ),
    );

    let mut active_monitor_timer_id = 0usize;
    if let Err(error) =
        sync_active_monitor_timer(&paths, &initial_config, &mut active_monitor_timer_id)
    {
        for window in windows.drain(..) {
            unsafe { DestroyWindow(window.hwnd) };
        }
        MAIN_THREAD_ID.store(0, Ordering::Release);
        unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
        return Err(error);
    }

    trace(&paths, "daemon startup: creating named pipe");
    let pipe = match create_pipe_server(&pipe_name(), true) {
        Ok(pipe) => pipe,
        Err(error) => {
            for window in windows.drain(..) {
                unsafe { DestroyWindow(window.hwnd) };
            }
            unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
            trace(
                &paths,
                &format!("daemon startup: named pipe creation failed: {error}"),
            );
            return Err(error);
        }
    };
    trace(&paths, "daemon startup: named pipe created");
    let worker_config = config.clone();
    let worker_running = running.clone();
    let worker_paths = paths.clone();
    let worker = thread::Builder::new()
        .name("crosshair-windows-ipc".into())
        .spawn(move || {
            let result = named_pipe_server(
                pipe,
                worker_config,
                worker_paths.clone(),
                worker_running,
                main_thread,
            );
            if let Err(error) = &result {
                trace(
                    &worker_paths,
                    &format!("IPC worker stopped with error: {error}"),
                );
                unsafe { PostThreadMessageW(main_thread, WM_QUIT, 0, 0) };
            }
            result
        })
        .map_err(|error| format!("Could not start the Windows IPC worker: {error}"))?;
    trace(
        &paths,
        "daemon startup: IPC worker started; entering message loop",
    );

    loop {
        let result = unsafe { GetMessageW(&mut message, null_mut(), 0, 0) };
        if result <= 0 {
            trace(
                &paths,
                &format!(
                    "daemon message loop exiting: GetMessageW returned {result} (message 0x{:04x})",
                    message.message
                ),
            );
            break;
        }
        if message.message == WM_TIMER
            && active_monitor_timer_id != 0
            && message.wParam == active_monitor_timer_id
        {
            let current = config
                .lock()
                .map_err(|_| "Configuration lock poisoned")?
                .clone();
            if current.monitor_mode == "active" {
                if active_monitor_needs_refresh(&windows, cursor_monitor_handle())
                    && unsafe { PostThreadMessageW(main_thread, WM_APP_REFRESH, 0, 0) } == 0
                {
                    trace(
                        &paths,
                        &last_error("Could not queue active-monitor overlay refresh"),
                    );
                }
            } else if let Err(error) =
                sync_active_monitor_timer(&paths, &current, &mut active_monitor_timer_id)
            {
                trace(
                    &paths,
                    &format!("active-monitor timer cleanup failed: {error}"),
                );
            }
        } else if message.message == WM_APP_REFRESH {
            let current = config
                .lock()
                .map_err(|_| "Configuration lock poisoned")?
                .clone();
            let timer_error =
                sync_active_monitor_timer(&paths, &current, &mut active_monitor_timer_id).err();
            let refresh_error =
                refresh_windows(&paths, &current, &mut windows, &class_name, instance).err();
            if let Some(error) = timer_error.or(refresh_error) {
                eprintln!("Crosshair Windows overlay refresh failed: {error}");
                trace(
                    &paths,
                    &format!("overlay refresh failed; scheduling recovery: {error}"),
                );
                schedule_refresh_retry(
                    &paths,
                    &running,
                    main_thread,
                    &refresh_retry_delay_ms,
                    &refresh_retry_pending,
                );
            } else {
                refresh_retry_delay_ms.store(0, Ordering::Release);
            }
        } else {
            unsafe {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
    }

    running.store(false, Ordering::Release);
    if active_monitor_timer_id != 0 {
        if unsafe { KillTimer(null_mut(), active_monitor_timer_id) } == 0 {
            trace(
                &paths,
                &last_error("Could not remove active-monitor timer during shutdown"),
            );
        }
        active_monitor_timer_id = 0;
    }
    MAIN_THREAD_ID.store(0, Ordering::Release);
    for window in windows.drain(..) {
        unsafe { DestroyWindow(window.hwnd) };
    }
    unsafe { UnregisterClassW(class_name.as_ptr(), instance) };
    worker
        .join()
        .map_err(|_| "Windows IPC worker panicked".to_string())??;
    trace(
        &paths,
        "daemon shutdown complete: overlay windows destroyed, IPC worker joined",
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        PIPE_IO_TIMEOUT, centered_window_origin, create_pipe_server, pipe_name, process_request,
        run, send_command, wait_for_client_ack,
    };
    use crate::render::render_crosshair_dpi;
    use crate::{AppPaths, Config};
    use serde_json::json;
    use std::fs::{self, File};
    use std::os::windows::io::{AsRawHandle, FromRawHandle};
    use std::sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use std::thread;
    use std::time::{Duration, Instant};
    use windows_sys::Win32::Foundation::{ERROR_PIPE_CONNECTED, GetLastError, HANDLE};
    use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_NORMAL, OPEN_EXISTING};
    use windows_sys::Win32::System::Pipes::ConnectNamedPipe;
    use windows_sys::Win32::UI::WindowsAndMessaging::PM_REMOVE;

    static PIPE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn display_refresh_retry_backoff_starts_quickly_and_caps_at_thirty_seconds() {
        let mut delay = 0;
        let mut observed = Vec::new();
        for _ in 0..10 {
            delay = super::next_refresh_retry_delay_ms(delay);
            observed.push(delay);
        }
        assert_eq!(
            observed,
            vec![
                250, 500, 1_000, 2_000, 4_000, 8_000, 16_000, 30_000, 30_000, 30_000
            ]
        );
    }

    #[test]
    fn named_pipe_is_local_and_uses_a_stable_per_user_name() {
        let first = pipe_name();
        let second = pipe_name();
        assert_eq!(first, second);
        let name = String::from_utf16(&first[..first.len() - 1]).unwrap();
        assert!(name.starts_with(r"\\.\pipe\crosshair-"));
        assert!(!name[9..].contains('\\'));
    }

    fn test_monitor(handle: usize, name: &str, ordinal: u8, primary: bool) -> super::Monitor {
        super::Monitor {
            handle: handle as _,
            rect: windows_sys::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 1920,
                bottom: 1080,
            },
            primary,
            name: name.into(),
            ordinal,
        }
    }

    #[test]
    fn named_monitor_selection_fails_closed_when_saved_target_is_disconnected() {
        let monitors = [
            test_monitor(1, "DISPLAY-A", 0, true),
            test_monitor(2, "DISPLAY-B", 0, false),
        ];
        let config = Config {
            monitor_mode: "name".into(),
            monitor_name: "DISPLAY-C".into(),
            monitor_name_ordinal: 0,
            ..Config::default()
        };

        assert!(
            super::selected_monitors(&config, &monitors).is_empty(),
            "a missing saved monitor must not silently target the primary display"
        );
    }

    #[test]
    fn numeric_monitor_selection_fails_closed_when_saved_index_is_out_of_range() {
        let monitors = [
            test_monitor(1, "DISPLAY-A", 0, true),
            test_monitor(2, "DISPLAY-B", 0, false),
        ];
        let config = Config {
            monitor_mode: "index".into(),
            monitor_index: 2,
            ..Config::default()
        };

        assert!(
            super::selected_monitors(&config, &monitors).is_empty(),
            "an unavailable saved index must not silently target another display"
        );
    }

    #[test]
    fn named_monitor_selection_preserves_duplicate_name_ordinal() {
        let monitors = [
            test_monitor(1, "DISPLAY-A", 0, true),
            test_monitor(2, "DISPLAY-A", 1, false),
        ];
        let config = Config {
            monitor_mode: "name".into(),
            monitor_name: "DISPLAY-A".into(),
            monitor_name_ordinal: 1,
            ..Config::default()
        };

        let selected = super::selected_monitors(&config, &monitors);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].handle, monitors[1].handle);
    }

    #[test]
    fn active_monitor_refreshes_only_when_the_pointer_target_changes() {
        let windows = [super::OverlayWindow {
            monitor: 1usize as _,
            hwnd: std::ptr::null_mut(),
        }];
        assert!(!super::active_monitor_needs_refresh(
            &windows,
            Some(1usize as _)
        ));
        assert!(super::active_monitor_needs_refresh(
            &windows,
            Some(2usize as _)
        ));
        assert!(super::active_monitor_needs_refresh(&windows, None));
        assert!(super::active_monitor_needs_refresh(&[], Some(1usize as _)));
        assert!(
            !super::active_monitor_needs_refresh(&[], None),
            "an empty selection with no pointer target must not rebuild every timer tick"
        );
    }

    #[test]
    fn active_monitor_selection_uses_the_display_under_the_pointer() {
        let monitors = super::enumerate_monitors().expect("Windows must expose a display");
        let pointer_monitor = super::cursor_monitor_handle()
            .expect("Windows must report the current pointer monitor");
        let config = Config {
            monitor_mode: "active".into(),
            ..Config::default()
        };

        let selected = super::selected_monitors(&config, &monitors);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].handle, pointer_monitor);
    }

    #[test]
    fn active_monitor_timer_is_only_installed_for_the_active_selection_mode() {
        let mut message = super::MSG::default();
        unsafe {
            super::PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, super::PM_NOREMOVE);
        }
        let paths = AppPaths::discover().unwrap();
        let mut timer_id = 0;

        super::sync_active_monitor_timer(&paths, &Config::default(), &mut timer_id).unwrap();
        assert_eq!(timer_id, 0, "fixed-monitor mode must not install a timer");

        let active = Config {
            enabled: true,
            monitor_mode: "active".into(),
            ..Config::default()
        };
        super::sync_active_monitor_timer(&paths, &active, &mut timer_id).unwrap();
        assert_ne!(timer_id, 0, "active-monitor mode must install a timer");

        super::sync_active_monitor_timer(&paths, &active, &mut timer_id).unwrap();
        assert_ne!(
            timer_id, 0,
            "repeated refreshes must not create duplicate timers"
        );

        super::sync_active_monitor_timer(&paths, &Config::default(), &mut timer_id).unwrap();
        assert_eq!(timer_id, 0, "leaving active mode must remove its timer");
    }

    #[test]
    fn windows_overlay_origin_keeps_the_drawn_center_at_monitor_center_at_all_dpi_scales() {
        fn scaled_offset(value: i16, dpi: u32) -> i32 {
            let value = i32::from(value) * dpi as i32;
            if value >= 0 {
                (value + 48) / 96
            } else {
                (value - 48) / 96
            }
        }

        let monitors = [
            windows_sys::Win32::Foundation::RECT {
                left: 0,
                top: 0,
                right: 2560,
                bottom: 1440,
            },
            windows_sys::Win32::Foundation::RECT {
                left: -1920,
                top: -1080,
                right: 0,
                bottom: 0,
            },
            windows_sys::Win32::Foundation::RECT {
                left: 2560,
                top: -200,
                right: 5120,
                bottom: 1240,
            },
        ];

        for dpi in [96, 120, 144, 168, 192] {
            for shape in ["dot", "cross", "x", "plus", "ring", "dot_ring", "cross_dot"] {
                let config = Config {
                    shape: shape.into(),
                    offset_x: -17,
                    offset_y: 23,
                    ..Default::default()
                };
                let raster = render_crosshair_dpi(&config, dpi).unwrap();
                for monitor in &monitors {
                    let position = centered_window_origin(monitor, &raster);
                    let center_x = monitor.left + (monitor.right - monitor.left) / 2;
                    let center_y = monitor.top + (monitor.bottom - monitor.top) / 2;
                    let drawn_center_x =
                        position.x + scaled_offset(config.offset_x, dpi) - raster.origin_x;
                    let drawn_center_y =
                        position.y + scaled_offset(config.offset_y, dpi) - raster.origin_y;
                    assert_eq!(
                        drawn_center_x,
                        center_x + scaled_offset(config.offset_x, dpi),
                        "horizontal center mismatch for {shape} at {dpi} DPI"
                    );
                    assert_eq!(
                        drawn_center_y,
                        center_y + scaled_offset(config.offset_y, dpi),
                        "vertical center mismatch for {shape} at {dpi} DPI"
                    );
                }
            }
        }
    }

    #[test]
    fn disabling_with_settings_preview_or_persisted_set_stops_the_daemon() {
        for command in ["preview", "set"] {
            let directory = tempfile::tempdir().unwrap();
            let paths = AppPaths {
                config_dir: directory.path().join("config"),
                config_file: directory.path().join("config/config.json"),
                data_dir: directory.path().join("data"),
                state_dir: directory.path().join("state"),
                runtime_dir: directory.path().join("runtime"),
                socket_file: directory.path().join("runtime/unused.sock"),
                lock_file: directory.path().join("runtime/unused.lock"),
                log_file: directory.path().join("state/crosshair.log"),
            };
            fs::create_dir_all(&paths.config_dir).unwrap();
            Config {
                enabled: true,
                ..Default::default()
            }
            .save_atomic(&paths.config_file)
            .unwrap();

            let config = Arc::new(Mutex::new(Config {
                enabled: true,
                ..Default::default()
            }));
            let running = Arc::new(AtomicBool::new(true));
            let main_thread = unsafe { super::GetCurrentThreadId() };
            let mut queued_message = super::MSG::default();
            unsafe {
                super::PeekMessageW(
                    &mut queued_message,
                    std::ptr::null_mut(),
                    0,
                    0,
                    super::PM_NOREMOVE,
                );
            }

            let request = serde_json::to_vec(&json!({
                "cmd": command,
                "payload": {"enabled": false}
            }))
            .unwrap();
            let (response, stopped) =
                process_request(&request, &config, &paths, &running, main_thread);

            assert_eq!(response["ok"].as_bool(), Some(true));
            assert!(stopped, "{command} should signal daemon shutdown");
            assert!(
                !running.load(Ordering::Acquire),
                "{command} must not leave an IPC-only daemon running"
            );
            assert!(!config.lock().unwrap().enabled);
            let persisted = Config::load(&paths.config_file).unwrap();
            assert_eq!(
                persisted.enabled,
                command == "preview",
                "preview stays non-persisting; set persists the disabled state"
            );

            let mut quit_message = super::MSG::default();
            assert_ne!(
                unsafe {
                    super::PeekMessageW(
                        &mut quit_message,
                        std::ptr::null_mut(),
                        super::WM_QUIT,
                        super::WM_QUIT,
                        PM_REMOVE,
                    )
                },
                0,
                "{command} should post WM_QUIT to the daemon message loop"
            );
        }
    }

    #[test]
    fn layered_overlay_is_topmost_tool_window_and_mouse_transparent() {
        use super::{
            OVERLAY_EX_STYLE, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST,
            WS_EX_TRANSPARENT,
        };
        let required =
            WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        assert_eq!(OVERLAY_EX_STYLE & required, required);
    }

    #[test]
    fn overlay_window_messages_do_not_activate_and_pass_hit_testing_through() {
        use super::{
            HTTRANSPARENT, MA_NOACTIVATE, WM_MOUSEACTIVATE, WM_NCHITTEST, overlay_window_proc,
        };
        let mouse_activate =
            unsafe { overlay_window_proc(std::ptr::null_mut(), WM_MOUSEACTIVATE, 0, 0) };
        let hit_test = unsafe { overlay_window_proc(std::ptr::null_mut(), WM_NCHITTEST, 0, 0) };
        assert_eq!(mouse_activate, MA_NOACTIVATE as isize);
        assert_eq!(hit_test, HTTRANSPARENT as isize);
    }

    #[test]
    fn windows_named_pipe_client_times_out_when_peer_never_replies() {
        let _pipe_guard = PIPE_TEST_LOCK.lock().unwrap();
        let listener = create_pipe_server(&pipe_name(), true)
            .expect("silent named-pipe test server should be created");
        let server = thread::spawn(move || {
            let handle = listener.as_raw_handle() as HANDLE;
            let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
            if connected == 0 {
                let error = unsafe { GetLastError() };
                assert_eq!(
                    error, ERROR_PIPE_CONNECTED,
                    "named-pipe client should connect to the waiting test server"
                );
            }
            // The client can write into the pipe buffer, but this peer never
            // reads or sends a reply. Its request must be bounded by the
            // client's overlapped-I/O deadline.
            thread::sleep(PIPE_IO_TIMEOUT + Duration::from_millis(500));
            drop(listener);
        });

        let paths = AppPaths::discover().expect("Windows app paths should resolve");
        let started = Instant::now();
        let error = send_command(&paths, "status", None)
            .expect_err("a silent named-pipe peer must not produce a successful status");
        let elapsed = started.elapsed();
        assert!(
            error.contains("timed out"),
            "expected a finite pipe timeout, got: {error}"
        );
        assert!(
            elapsed < Duration::from_secs(5),
            "named-pipe timeout exceeded the expected bound: {elapsed:?}"
        );
        server
            .join()
            .expect("silent test server should exit cleanly");
    }

    #[test]
    fn windows_named_pipe_server_times_out_when_client_never_acknowledges() {
        let _pipe_guard = PIPE_TEST_LOCK.lock().unwrap();
        let name = pipe_name();
        let listener = create_pipe_server(&name, true)
            .expect("missing-ack named-pipe test server should be created");
        let server = thread::spawn(move || {
            let handle = listener.as_raw_handle() as HANDLE;
            let connected = unsafe { ConnectNamedPipe(handle, std::ptr::null_mut()) };
            if connected == 0 {
                let error = unsafe { GetLastError() };
                assert_eq!(
                    error, ERROR_PIPE_CONNECTED,
                    "named-pipe client should connect to the waiting test server"
                );
            }

            let started = Instant::now();
            let result = wait_for_client_ack(handle, started + Duration::from_millis(75));
            let elapsed = started.elapsed();
            unsafe { super::DisconnectNamedPipe(handle) };
            (result, elapsed)
        });

        let raw_handle = unsafe {
            super::CreateFileW(
                name.as_ptr(),
                super::GENERIC_READ | super::GENERIC_WRITE,
                0,
                std::ptr::null_mut(),
                OPEN_EXISTING,
                FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        assert_ne!(
            raw_handle,
            windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE,
            "named-pipe test client should connect"
        );
        let client = unsafe { File::from_raw_handle(raw_handle as _) };

        let (result, elapsed) = server
            .join()
            .expect("missing-ack server thread should exit cleanly");
        assert!(
            result
                .expect_err("a client that sends no acknowledgement must time out")
                .contains("Timed out waiting"),
            "server should report the bounded acknowledgement timeout"
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "missing acknowledgement held the server too long: {elapsed:?}"
        );
        drop(client);
    }

    #[test]
    fn windows_overlay_named_pipe_round_trip_and_shutdown() {
        let _pipe_guard = PIPE_TEST_LOCK.lock().unwrap();
        let _monitors = super::list_monitors().expect("Windows must expose at least one display");
        let directory = tempfile::tempdir().unwrap();
        let paths = AppPaths {
            config_dir: directory.path().join("config"),
            config_file: directory.path().join("config/config.json"),
            data_dir: directory.path().join("data"),
            state_dir: directory.path().join("state"),
            runtime_dir: directory.path().join("runtime"),
            socket_file: directory.path().join("runtime/unused.sock"),
            lock_file: directory.path().join("runtime/unused.lock"),
            log_file: directory.path().join("state/crosshair.log"),
        };
        fs::create_dir_all(&paths.config_dir).unwrap();
        let initial = Config {
            enabled: true,
            ..Config::default()
        };
        initial.save_atomic(&paths.config_file).unwrap();

        let worker_paths = paths.clone();
        let worker = thread::spawn(move || run(initial, worker_paths));

        let mut status = None;
        for _ in 0..100 {
            match send_command(&paths, "status", None) {
                Ok(response) => {
                    status = Some(response);
                    break;
                }
                Err(_) if !worker.is_finished() => thread::sleep(Duration::from_millis(50)),
                Err(error) => panic!("Windows overlay exited before pipe became ready: {error}"),
            }
        }
        let status = status.expect("Windows overlay named pipe did not become ready");
        assert_eq!(status["enabled"].as_bool(), Some(true));
        assert_eq!(status["version"].as_str(), Some(crate::APP_VERSION));
        assert!(
            status["monitors"]
                .as_array()
                .is_some_and(|items| !items.is_empty()),
            "status must include the selected Windows output"
        );

        send_command(
            &paths,
            "preview",
            Some(json!({"enabled": true, "shape": "cross", "size": 31})),
        )
        .expect("preview IPC should update the live layered window");
        let persisted = Config::load(&paths.config_file).unwrap();
        assert_eq!(persisted.shape, "dot", "preview must not auto-save");

        send_command(
            &paths,
            "set",
            Some(json!({"enabled": true, "shape": "x", "size": 37})),
        )
        .expect("set IPC should save and refresh the layered window");
        let persisted = Config::load(&paths.config_file).unwrap();
        assert_eq!(persisted.shape, "x");
        assert_eq!(persisted.size, 37);

        send_command(&paths, "hide", None)
            .expect("CLI hide should receive its response before the named pipe disconnects");
        let result = worker
            .join()
            .expect("Windows overlay thread should not panic");
        result.expect("Windows overlay should stop cleanly after Settings disables it");
        assert!(
            send_command(&paths, "status", None).is_err(),
            "named pipe must stop accepting requests after daemon shutdown"
        );
    }
}
