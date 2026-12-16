//! Windows runtime. The hook only samples atomics and enqueues fixed-size records.
//! All smoothing, process inspection, persistence and synthetic input run elsewhere.
use crate::config::{self, Config};
use crate::engine::Axis;
use crossbeam_queue::ArrayQueue;
use serde::{Deserialize, Serialize};
use std::ffi::c_void;
use std::mem::{size_of, zeroed};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicIsize, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
};
use windows_sys::Win32::Security::*;
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, ReadFile, WriteFile, FILE_FLAG_FIRST_PIPE_INSTANCE, OPEN_EXISTING,
    PIPE_ACCESS_DUPLEX,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Registry::*;
use windows_sys::Win32::System::RemoteDesktop::{
    WTSRegisterSessionNotification, WTSUnRegisterSessionNotification,
};
use windows_sys::Win32::System::SystemInformation::GetTickCount64;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

const MAGIC: usize = 0x574d_4f4f_5357_484c;
const WM_TRAY: u32 = WM_APP + 17;
const WM_SETTINGS: u32 = WM_APP + 18;
const WM_REFRESH: u32 = WM_APP + 19;
const MENU_ENABLE: usize = 1001;
const MENU_SETTINGS: usize = 1002;
const MENU_AUTOSTART: usize = 1003;
const MENU_EXIT: usize = 1004;
const HOTKEY_ID: i32 = 0x574d;
const MAX_MESSAGE: usize = 64 * 1024;
const CLASS_NAME: &str = "winMoos.Runtime.Window.v1";
static STATE: OnceLock<Arc<State>> = OnceLock::new();

#[derive(Debug, Serialize, Deserialize)]
pub enum Request {
    GetStatus,
    Apply(Config),
    SetEnabled(bool),
    Shutdown,
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Response {
    pub ok: bool,
    pub message: String,
    pub config: Option<Config>,
    pub stats: Option<Stats>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct Stats {
    pub running: bool,
    pub intercepted: u64,
    pub emitted: u64,
    pub bypassed: u64,
    pub failures: u64,
    pub hotkey_registered: bool,
}

struct Handle(HANDLE);
// SAFETY: These are owned kernel event/process/token/pipe handles, not HWNDs.
// Windows permits using these handles from multiple threads. CloseHandle runs
// only after the owner (or final owning Arc<State>) is dropped; waits and I/O
// therefore never race with closing an otherwise borrowed handle.
unsafe impl Send for Handle {}
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
            unsafe {
                CloseHandle(self.0);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Input {
    delta: i32,
    horizontal: bool,
    point: POINT,
    foreground: isize,
    target: isize,
    epoch: u64,
    at: Instant,
}

struct State {
    config: RwLock<Config>,
    effective: RwLock<Config>,
    // Serializes updates without ever entering the hook's path.
    update: Mutex<()>,
    error: Mutex<Option<String>>,
    load_failed: AtomicBool,
    queue: ArrayQueue<Input>,
    wake: Handle,
    hwnd: AtomicIsize,
    foreground: AtomicIsize,
    allowed: AtomicBool,
    enabled: AtomicBool,
    fine_bypass: AtomicBool,
    horizontal: AtomicBool,
    session_paused: AtomicBool,
    power_paused: AtomicBool,
    healthy: AtomicBool,
    busy: AtomicBool,
    heartbeat: AtomicU64,
    shutdown: AtomicBool,
    epoch: AtomicU64,
    intercepted: AtomicU64,
    emitted: AtomicU64,
    bypassed: AtomicU64,
    failures: AtomicU64,
    hotkey: AtomicBool,
    record: bool,
    self_integrity: u32,
}
impl State {
    fn cancel(&self) {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        unsafe {
            SetEvent(self.wake.0);
        }
    }
    fn stats(&self) -> Stats {
        Stats {
            running: !self.shutdown.load(Ordering::Acquire) && self.healthy.load(Ordering::Acquire),
            intercepted: self.intercepted.load(Ordering::Relaxed),
            emitted: self.emitted.load(Ordering::Relaxed),
            bypassed: self.bypassed.load(Ordering::Relaxed),
            failures: self.failures.load(Ordering::Relaxed),
            hotkey_registered: self.hotkey.load(Ordering::Relaxed),
        }
    }
    fn fault(&self, message: String) {
        self.healthy.store(false, Ordering::Release);
        self.allowed.store(false, Ordering::Release);
        self.failures.fetch_add(1, Ordering::Relaxed);
        if let Ok(mut error) = self.error.lock() {
            *error = Some(message);
        }
        self.cancel();
    }
}
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}
fn win_error(context: &str) -> String {
    format!("{context}: Windows error {}", unsafe { GetLastError() })
}
fn hwnd(state: &State) -> HWND {
    state.hwnd.load(Ordering::Acquire) as HWND
}
fn ticks() -> u64 {
    unsafe { GetTickCount64() }
}

unsafe extern "system" fn mouse_hook(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code < 0 {
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    let message = wp as u32;
    if (message != WM_MOUSEWHEEL && message != WM_MOUSEHWHEEL) || lp == 0 {
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    let event = &*(lp as *const MSLLHOOKSTRUCT);
    // This includes other software's injected input, not just our own marker.
    if event.dwExtraInfo == MAGIC || event.flags & LLMHF_INJECTED != 0 {
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    let Some(state) = STATE.get() else {
        return CallNextHookEx(null_mut(), code, wp, lp);
    };
    let horizontal = message == WM_MOUSEHWHEEL;
    let delta = ((event.mouseData >> 16) as u16 as i16) as i32;
    let foreground = state.foreground.load(Ordering::Acquire);
    let allowed = !state.shutdown.load(Ordering::Relaxed)
        && !state.session_paused.load(Ordering::Relaxed)
        && !state.power_paused.load(Ordering::Relaxed)
        && state.healthy.load(Ordering::Acquire)
        && (!state.busy.load(Ordering::Acquire)
            || ticks().saturating_sub(state.heartbeat.load(Ordering::Acquire)) < 2000)
        && state.enabled.load(Ordering::Relaxed)
        && state.allowed.load(Ordering::Acquire)
        && (!horizontal || state.horizontal.load(Ordering::Relaxed))
        && (GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000 == 0)
        && (!state.fine_bypass.load(Ordering::Relaxed) || delta % 120 == 0)
        && foreground != 0
        && GetForegroundWindow() as isize == foreground;
    // Record mode is deliberately observational, including when smoothing is off.
    if !allowed && !state.record {
        state.bypassed.fetch_add(1, Ordering::Relaxed);
        // Cancel an existing tail before forwarding control/fine-input/gate changes.
        state.cancel();
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    // WindowFromPoint is a bounded USER32 lookup, not process inspection. Capture
    // now, rather than resolving an old coordinate into a potentially new window.
    let target = WindowFromPoint(event.pt) as isize;
    if target == 0 && !state.record {
        state.bypassed.fetch_add(1, Ordering::Relaxed);
        state.cancel();
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    let input = Input {
        delta,
        horizontal,
        point: event.pt,
        foreground,
        target,
        epoch: state.epoch.load(Ordering::Acquire),
        at: Instant::now(),
    };
    if state.queue.push(input).is_err() {
        state.failures.fetch_add(1, Ordering::Relaxed);
        state.bypassed.fetch_add(1, Ordering::Relaxed);
        state.cancel();
        return CallNextHookEx(null_mut(), code, wp, lp);
    }
    SetEvent(state.wake.0);
    if state.record {
        state.bypassed.fetch_add(1, Ordering::Relaxed);
        CallNextHookEx(null_mut(), code, wp, lp)
    } else {
        state.intercepted.fetch_add(1, Ordering::Relaxed);
        1
    }
}

struct Scheduler {
    timer: Option<Handle>,
    period_active: bool,
}
impl Scheduler {
    fn new() -> Self {
        let timer = unsafe {
            CreateWaitableTimerExW(
                null(),
                null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS,
            )
        };
        Self {
            timer: if timer.is_null() {
                None
            } else {
                Some(Handle(timer))
            },
            period_active: false,
        }
    }
    fn wait(&mut self, wake: HANDLE, active: bool) -> bool {
        if !active {
            if self.period_active {
                unsafe {
                    windows_sys::Win32::Media::timeEndPeriod(1);
                }
                self.period_active = false;
            }
            return unsafe { WaitForSingleObject(wake, INFINITE) } != WAIT_FAILED;
        }
        if let Some(timer) = &self.timer {
            let due = -40_000i64; // Relative 4 ms, in 100 ns units.
            if unsafe { SetWaitableTimer(timer.0, &due, 0, None, null(), 0) } != 0 {
                let handles = [wake, timer.0];
                return unsafe { WaitForMultipleObjects(2, handles.as_ptr(), 0, INFINITE) }
                    != WAIT_FAILED;
            }
            self.timer = None;
        }
        // Old Windows builds may not support high-resolution waitable timers.
        // Acquire the multimedia timer period only while smoothing is active.
        if !self.period_active {
            self.period_active = unsafe { windows_sys::Win32::Media::timeBeginPeriod(1) } == 0;
        }
        (unsafe { WaitForSingleObject(wake, 4) }) != WAIT_FAILED
    }
}
impl Drop for Scheduler {
    fn drop(&mut self) {
        if self.period_active {
            unsafe {
                windows_sys::Win32::Media::timeEndPeriod(1);
            }
        }
    }
}

struct WorkerGuard(Arc<State>);
impl Drop for WorkerGuard {
    fn drop(&mut self) {
        self.0.busy.store(false, Ordering::Release);
        let was_healthy = self.0.healthy.swap(false, Ordering::AcqRel);
        if was_healthy && !self.0.shutdown.load(Ordering::Acquire) {
            self.0
                .fault("Input worker stopped unexpectedly; input is passing through.".into());
        }
    }
}
fn worker(state: Arc<State>) {
    let _guard = WorkerGuard(state.clone());
    let mut y = Axis::default();
    let mut x = Axis::default();
    let mut epoch = state.epoch.load(Ordering::Acquire);
    let mut target: isize = 0;
    let mut foreground: isize = 0;
    let mut lines = 0u32;
    let mut scheduler = Scheduler::new();
    state.heartbeat.store(ticks(), Ordering::Release);
    state.healthy.store(true, Ordering::Release);
    while !state.shutdown.load(Ordering::Acquire) {
        state.heartbeat.store(ticks(), Ordering::Release);
        let current_epoch = state.epoch.load(Ordering::Acquire);
        if current_epoch != epoch {
            x.reset();
            y.reset();
            target = 0;
            epoch = current_epoch;
        }
        let cfg = match state.effective.read() {
            Ok(c) => c.clone(),
            Err(_) => break,
        };
        while let Some(input) = state.queue.pop() {
            if state.record {
                if lines < 10_000 {
                    println!(
                        "wheel time_ms={} axis={} delta={} x={} y={}",
                        ticks(),
                        if input.horizontal { "x" } else { "y" },
                        input.delta,
                        input.point.x,
                        input.point.y
                    );
                    lines += 1;
                }
                continue;
            }
            if input.epoch != epoch || !worker_gate(&state, input.foreground) {
                continue;
            }
            let event_target = input.target;
            if event_target == 0 || unsafe { WindowFromPoint(input.point) } as isize != event_target
            {
                continue;
            }
            if target != event_target || foreground != input.foreground {
                x.reset();
                y.reset();
            }
            target = event_target;
            foreground = input.foreground;
            // Reject a changed pointer target even before accumulating the event.
            if !same_target(target) {
                x.reset();
                y.reset();
                continue;
            }
            let sign = if (input.horizontal && cfg.invert_x) || (!input.horizontal && cfg.invert_y)
            {
                -1.0
            } else {
                1.0
            };
            if input.horizontal {
                x.push(input.delta as f64 * sign, input.at, &cfg);
            } else {
                y.push(input.delta as f64 * sign, input.at, &cfg);
            }
        }
        let active = x.active() || y.active();
        state
            .busy
            .store(active || !state.queue.is_empty(), Ordering::Release);
        if !state.record && active {
            if epoch != state.epoch.load(Ordering::Acquire)
                || !worker_gate(&state, foreground)
                || !same_target(target)
            {
                x.reset();
                y.reset();
                target = 0;
            } else {
                let now = Instant::now();
                let dy = y.tick(now, &cfg);
                let dx = x.tick(now, &cfg);
                // Re-check immediately before injection; there is no delayed send queue.
                if epoch != state.epoch.load(Ordering::Acquire)
                    || !worker_gate(&state, foreground)
                    || !same_target(target)
                {
                    x.reset();
                    y.reset();
                    target = 0;
                } else if !send_wheels(dx, dy, &state) {
                    break;
                }
            }
        }
        let active = x.active() || y.active() || !state.queue.is_empty();
        state.busy.store(active, Ordering::Release);
        if !scheduler.wait(state.wake.0, active) {
            state.fault(win_error("Input worker wait"));
            break;
        }
    }
}
fn worker_gate(state: &State, foreground: isize) -> bool {
    state.healthy.load(Ordering::Acquire)
        && state.enabled.load(Ordering::Acquire)
        && state.allowed.load(Ordering::Acquire)
        && !state.session_paused.load(Ordering::Acquire)
        && !state.power_paused.load(Ordering::Acquire)
        && !state.shutdown.load(Ordering::Acquire)
        && foreground != 0
        && state.foreground.load(Ordering::Acquire) == foreground
        && unsafe { GetForegroundWindow() as isize == foreground }
        && unsafe { GetAsyncKeyState(VK_CONTROL as i32) as u16 & 0x8000 == 0 }
}
fn same_target(target: isize) -> bool {
    let mut point = POINT { x: 0, y: 0 };
    target != 0
        && unsafe { GetCursorPos(&mut point) != 0 && WindowFromPoint(point) as isize == target }
}
fn send_wheels(dx: i32, dy: i32, state: &State) -> bool {
    if dx == 0 && dy == 0 {
        return true;
    }
    let mut inputs: [INPUT; 2] = unsafe { zeroed() };
    let mut count = 0usize;
    for (delta, flags) in [(dy, MOUSEEVENTF_WHEEL), (dx, MOUSEEVENTF_HWHEEL)] {
        if delta != 0 {
            inputs[count].r#type = INPUT_MOUSE;
            inputs[count].Anonymous.mi = MOUSEINPUT {
                dx: 0,
                dy: 0,
                mouseData: delta as u32,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: MAGIC,
            };
            count += 1;
        }
    }
    let sent = unsafe { SendInput(count as u32, inputs.as_ptr(), size_of::<INPUT>() as i32) };
    state.emitted.fetch_add(sent as u64, Ordering::Relaxed);
    if sent != count as u32 {
        state.fault(format!(
            "SendInput delivered {sent}/{count} events; smoothing disabled (Windows error {}).",
            unsafe { GetLastError() }
        ));
        false
    } else {
        true
    }
}

fn integrity(process: HANDLE) -> Result<u32, String> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(process, TOKEN_QUERY, &mut token) == 0 {
            return Err(win_error("OpenProcessToken"));
        }
        let token = Handle(token);
        let mut needed = 0u32;
        GetTokenInformation(token.0, TokenIntegrityLevel, null_mut(), 0, &mut needed);
        if needed == 0 || needed > 65536 {
            return Err("Invalid token integrity size".into());
        }
        // usize storage guarantees the TOKEN_MANDATORY_LABEL alignment.
        let mut buffer =
            vec![0usize; (needed as usize + size_of::<usize>() - 1) / size_of::<usize>()];
        if GetTokenInformation(
            token.0,
            TokenIntegrityLevel,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return Err(win_error("GetTokenInformation"));
        }
        let label = &*(buffer.as_ptr() as *const TOKEN_MANDATORY_LABEL);
        if IsValidSid(label.Label.Sid) == 0 {
            return Err("Invalid integrity SID".into());
        }
        let count = *GetSidSubAuthorityCount(label.Label.Sid);
        if count == 0 {
            return Err("Empty integrity SID".into());
        }
        Ok(*GetSidSubAuthority(label.Label.Sid, count as u32 - 1))
    }
}
fn foreground_config(
    state: &State,
    window: HWND,
    config: &Config,
) -> Result<(Config, bool), String> {
    if window.is_null() {
        return Ok((config.clone(), false));
    }
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        let process = Handle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid));
        if process.0.is_null() {
            return Err(win_error("Inspect foreground process"));
        }
        if integrity(process.0)? > state.self_integrity {
            return Ok((config.clone(), false));
        }
        let mut buffer = vec![0u16; 32768];
        let mut len = buffer.len() as u32;
        if QueryFullProcessImageNameW(process.0, 0, buffer.as_mut_ptr(), &mut len) == 0 {
            return Err(win_error("Read foreground executable"));
        }
        let path = String::from_utf16_lossy(&buffer[..len as usize]).to_lowercase();
        let name = path.rsplit(['\\', '/']).next().unwrap_or(&path);
        if config
            .excluded_apps
            .iter()
            .any(|item| app_matches(item, &path, name))
        {
            return Ok((config.clone(), false));
        }
        let mut effective = config.clone();
        if let Some((_, app)) = config
            .per_app
            .iter()
            .find(|(key, _)| app_matches(key, &path, name))
        {
            if !app.enabled {
                return Ok((effective, false));
            }
            effective.min_interval_ms = app.min_interval_ms;
            effective.min_delta = app.min_delta;
        }
        Ok((effective, true))
    }
}
fn app_matches(pattern: &str, path: &str, name: &str) -> bool {
    let normalized = pattern.trim().replace('/', "\\").to_lowercase();
    normalized == path || normalized == name
}
fn refresh_foreground(state: &State, force: bool) {
    let window = unsafe { GetForegroundWindow() };
    if !force && window as isize == state.foreground.load(Ordering::Acquire) {
        return;
    }
    state.allowed.store(false, Ordering::Release);
    state.cancel();
    let config = match state.config.read() {
        Ok(c) => c.clone(),
        Err(_) => return,
    };
    let (effective, allowed) = foreground_config(state, window, &config).unwrap_or((config, false));
    if let Ok(mut current) = state.effective.write() {
        *current = effective;
    }
    state.foreground.store(window as isize, Ordering::Release);
    state.allowed.store(
        allowed
            && !state.session_paused.load(Ordering::Acquire)
            && !state.power_paused.load(Ordering::Acquire),
        Ordering::Release,
    );
}

fn current_sid() -> Result<String, String> {
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(win_error("Open current token"));
        }
        let token = Handle(token);
        let mut needed = 0;
        GetTokenInformation(token.0, TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 || needed > 65536 {
            return Err("Invalid user token size".into());
        }
        let mut buffer =
            vec![0usize; (needed as usize + size_of::<usize>() - 1) / size_of::<usize>()];
        if GetTokenInformation(
            token.0,
            TokenUser,
            buffer.as_mut_ptr().cast(),
            needed,
            &mut needed,
        ) == 0
        {
            return Err(win_error("Read current token"));
        }
        let user = &*(buffer.as_ptr() as *const TOKEN_USER);
        let mut string = null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut string) == 0 {
            return Err(win_error("Format current SID"));
        }
        let mut len = 0;
        while *string.add(len) != 0 {
            len += 1;
        }
        let result = String::from_utf16_lossy(std::slice::from_raw_parts(string, len));
        LocalFree(string as HLOCAL);
        Ok(result)
    }
}
fn pipe_name(sid: &str) -> Vec<u16> {
    wide(&format!(r"\\.\pipe\winMoos-{sid}-v1"))
}

fn set_autostart(enabled: bool) -> Result<(), String> {
    unsafe {
        let mut key = null_mut();
        let subkey = wide(r"Software\Microsoft\Windows\CurrentVersion\Run");
        let code = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            0,
            null(),
            0,
            KEY_SET_VALUE,
            null(),
            &mut key,
            null_mut(),
        );
        if code != 0 {
            return Err(format!("Open autostart registry key: Windows error {code}"));
        }
        let name = wide("winMoos");
        let code = if enabled {
            match std::env::current_exe() {
                Ok(exe) => {
                    let value = wide(&format!("\"{}\" --background", exe.display()));
                    RegSetValueExW(
                        key,
                        name.as_ptr(),
                        0,
                        REG_SZ,
                        value.as_ptr().cast(),
                        (value.len() * 2) as u32,
                    )
                }
                Err(error) => {
                    RegCloseKey(key);
                    return Err(format!("Locate executable: {error}"));
                }
            }
        } else {
            RegDeleteValueW(key, name.as_ptr())
        };
        RegCloseKey(key);
        if code == 0 || (!enabled && code == ERROR_FILE_NOT_FOUND) {
            Ok(())
        } else {
            Err(format!(
                "Update autostart registry value: Windows error {code}"
            ))
        }
    }
}
fn apply_config(state: &State, config: Config, explicit: bool) -> Result<(), String> {
    config.validate()?;
    let encoded_size = serde_json::to_vec(&config)
        .map_err(|e| format!("Encode configuration: {e}"))?
        .len();
    if encoded_size > MAX_MESSAGE - 2048 {
        return Err("Configuration is too large for the 64 KiB IPC protocol.".into());
    }
    let _serial = state
        .update
        .lock()
        .map_err(|_| "Configuration lock poisoned".to_string())?;
    if !explicit && state.load_failed.load(Ordering::Acquire) {
        return Err("Configuration is corrupt. Review it in Settings and explicitly Apply before using quick toggles.".into());
    }
    let previous = state
        .config
        .read()
        .map_err(|_| "Configuration lock poisoned".to_string())?
        .clone();
    let autostart_changed = config.autostart != previous.autostart;
    if autostart_changed {
        set_autostart(config.autostart)?;
    }
    if let Err(error) = config::save(&config) {
        if autostart_changed {
            if let Err(rollback) = set_autostart(previous.autostart) {
                return Err(format!("{error}; autostart rollback failed: {rollback}"));
            }
        }
        return Err(error);
    }
    state.allowed.store(false, Ordering::Release);
    state.enabled.store(false, Ordering::Release);
    state.cancel();
    *state
        .config
        .write()
        .map_err(|_| "Configuration lock poisoned".to_string())? = config.clone();
    *state
        .effective
        .write()
        .map_err(|_| "Configuration lock poisoned".to_string())? = config.clone();
    state
        .fine_bypass
        .store(config.bypass_fine_input, Ordering::Release);
    state.horizontal.store(config.horizontal, Ordering::Release);
    state.enabled.store(config.enabled, Ordering::Release);
    if explicit {
        state.load_failed.store(false, Ordering::Release);
        if let Ok(mut error) = state.error.lock() {
            if error
                .as_ref()
                .is_some_and(|e| e.starts_with("Configuration could not be loaded:"))
            {
                *error = None;
            }
        }
    }
    unsafe {
        PostMessageW(hwnd(state), WM_REFRESH, 0, 0);
    }
    Ok(())
}
fn handle_request(state: &State, request: Request) -> Response {
    let result = match request {
        Request::GetStatus => Ok(()),
        Request::Apply(config) => apply_config(state, config, true),
        Request::SetEnabled(enabled) => {
            let config = state
                .config
                .read()
                .map(|c| {
                    let mut c = c.clone();
                    c.enabled = enabled;
                    c
                })
                .map_err(|_| "Configuration lock poisoned".to_string());
            config.and_then(|c| apply_config(state, c, false))
        }
        Request::Shutdown => {
            if unsafe { PostMessageW(hwnd(state), WM_CLOSE, 0, 0) } == 0 {
                Err(win_error("Request shutdown"))
            } else {
                Ok(())
            }
        }
    };
    let error = state.error.lock().ok().and_then(|e| e.clone());
    let message = match &result {
        Err(e) => e.clone(),
        Ok(_) => error.unwrap_or_else(|| "OK".into()),
    };
    Response {
        ok: result.is_ok(),
        message,
        config: state.config.read().ok().map(|c| c.clone()),
        stats: Some(state.stats()),
    }
}

struct LocalAllocation(*mut c_void);
impl Drop for LocalAllocation {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn create_pipe(sid: &str) -> Result<Handle, String> {
    unsafe {
        let dacl = wide(&format!("D:P(A;;GA;;;SY)(A;;GA;;;{sid})"));
        let mut descriptor = null_mut();
        if ConvertStringSecurityDescriptorToSecurityDescriptorW(
            dacl.as_ptr(),
            1,
            &mut descriptor,
            null_mut(),
        ) == 0
        {
            return Err(win_error("Create IPC security descriptor"));
        }
        let _descriptor = LocalAllocation(descriptor);
        let security = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: descriptor,
            bInheritHandle: 0,
        };
        let pipe = CreateNamedPipeW(
            pipe_name(sid).as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
            PIPE_TYPE_MESSAGE | PIPE_READMODE_MESSAGE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
            1,
            MAX_MESSAGE as u32,
            MAX_MESSAGE as u32,
            1000,
            &security,
        );
        if pipe == INVALID_HANDLE_VALUE {
            Err(win_error("Create current-user IPC pipe"))
        } else {
            Ok(Handle(pipe))
        }
    }
}
fn pipe_server(state: Arc<State>, pipe: Handle) {
    let mut buffer = vec![0u8; MAX_MESSAGE + 1];
    while !state.shutdown.load(Ordering::Acquire) {
        let connected = unsafe { ConnectNamedPipe(pipe.0, null_mut()) } != 0;
        let error = if connected {
            0
        } else {
            unsafe { GetLastError() }
        };
        if !connected && error != ERROR_PIPE_CONNECTED {
            if error == ERROR_NO_DATA {
                unsafe {
                    DisconnectNamedPipe(pipe.0);
                }
            }
            thread::sleep(Duration::from_millis(100));
            continue;
        }
        let deadline = Instant::now() + Duration::from_millis(1500);
        loop {
            if state.shutdown.load(Ordering::Acquire) || Instant::now() >= deadline {
                break;
            }
            let mut read = 0;
            let success = unsafe {
                ReadFile(
                    pipe.0,
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            } != 0;
            if success && read > 0 {
                let mut shutdown_after_reply = false;
                let response = if read as usize > MAX_MESSAGE {
                    Response {
                        ok: false,
                        message: "IPC message exceeds 64 KiB".into(),
                        config: None,
                        stats: None,
                    }
                } else {
                    match serde_json::from_slice::<Request>(&buffer[..read as usize]) {
                        Ok(Request::Shutdown) => {
                            // Do not close the window/server until the client has
                            // received its reply and closed, or the grace expires.
                            shutdown_after_reply = true;
                            handle_request(&state, Request::GetStatus)
                        }
                        Ok(request) => handle_request(&state, request),
                        Err(error) => Response {
                            ok: false,
                            message: format!("Invalid request: {error}"),
                            config: None,
                            stats: None,
                        },
                    }
                };
                if let Ok(mut data) = serde_json::to_vec(&response) {
                    if data.len() > MAX_MESSAGE {
                        data = br#"{"ok":false,"message":"IPC response exceeds 64 KiB","config":null,"stats":null}"#.to_vec();
                    }
                    let mut written = 0;
                    // Message-mode NOWAIT plus a full-message-sized output buffer: never flush/block.
                    unsafe {
                        WriteFile(
                            pipe.0,
                            data.as_ptr(),
                            data.len() as u32,
                            &mut written,
                            null_mut(),
                        );
                    }
                    // Disconnecting immediately can discard unread data. Wait, bounded, for client close.
                    while !state.shutdown.load(Ordering::Acquire) && Instant::now() < deadline {
                        let mut available = 0;
                        if unsafe {
                            PeekNamedPipe(
                                pipe.0,
                                null_mut(),
                                0,
                                null_mut(),
                                &mut available,
                                null_mut(),
                            )
                        } == 0
                        {
                            break;
                        }
                        thread::sleep(Duration::from_millis(10));
                    }
                }
                if shutdown_after_reply {
                    unsafe {
                        PostMessageW(hwnd(&state), WM_CLOSE, 0, 0);
                    }
                }
                break;
            }
            if !success {
                let error = unsafe { GetLastError() };
                if error != ERROR_NO_DATA && error != ERROR_PIPE_LISTENING {
                    break;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        unsafe {
            DisconnectNamedPipe(pipe.0);
        }
    }
}

/// Send a single bounded JSON message to the current user's runtime.
pub fn request(req: &Request) -> Result<Response, String> {
    let data = serde_json::to_vec(req).map_err(|e| format!("Encode IPC request: {e}"))?;
    if data.len() > MAX_MESSAGE {
        return Err("IPC request exceeds 64 KiB".into());
    }
    let name = pipe_name(&current_sid()?);
    let deadline = Instant::now() + Duration::from_millis(1800);
    let pipe = loop {
        let pipe = unsafe {
            CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                0,
                null_mut(),
            )
        };
        if pipe != INVALID_HANDLE_VALUE {
            break Handle(pipe);
        }
        let error = unsafe { GetLastError() };
        if error != ERROR_PIPE_BUSY && error != ERROR_FILE_NOT_FOUND {
            return Err(format!("Connect IPC: Windows error {error}"));
        }
        if Instant::now() >= deadline {
            return Err("Runtime is not responding (IPC connect timeout)".into());
        }
        unsafe {
            WaitNamedPipeW(name.as_ptr(), 50);
        }
        thread::sleep(Duration::from_millis(10));
    };
    let mode = PIPE_READMODE_MESSAGE | PIPE_NOWAIT;
    if unsafe { SetNamedPipeHandleState(pipe.0, &mode, null(), null()) } == 0 {
        return Err(win_error("Set IPC client mode"));
    }
    let mut written = 0;
    if unsafe {
        WriteFile(
            pipe.0,
            data.as_ptr(),
            data.len() as u32,
            &mut written,
            null_mut(),
        )
    } == 0
        || written as usize != data.len()
    {
        return Err(win_error("Send IPC request"));
    }
    let mut buffer = vec![0u8; MAX_MESSAGE + 1];
    loop {
        let mut read = 0;
        if unsafe {
            ReadFile(
                pipe.0,
                buffer.as_mut_ptr(),
                buffer.len() as u32,
                &mut read,
                null_mut(),
            )
        } != 0
            && read > 0
        {
            if read as usize > MAX_MESSAGE {
                return Err("IPC response exceeds 64 KiB".into());
            }
            return serde_json::from_slice(&buffer[..read as usize])
                .map_err(|e| format!("Decode IPC response: {e}"));
        }
        let error = unsafe { GetLastError() };
        if error != ERROR_NO_DATA && error != ERROR_PIPE_LISTENING && error != 0 {
            return Err(format!("Read IPC response: Windows error {error}"));
        }
        if Instant::now() >= deadline {
            return Err("Runtime is not responding (IPC response timeout)".into());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn open_settings() {
    let result = std::env::current_exe()
        .and_then(|exe| std::process::Command::new(exe).arg("--settings").spawn());
    if let Err(error) = result {
        let message = format!("无法打开设置 / Could not open Settings: {error}");
        if let Some(state) = STATE.get() {
            if let Ok(mut error) = state.error.lock() {
                *error = Some(message.clone());
            }
            show_error(hwnd(state), &message);
        }
    }
}
fn tray_data(window: HWND) -> NOTIFYICONDATAW {
    let mut data: NOTIFYICONDATAW = unsafe { zeroed() };
    data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
    data.hWnd = window;
    data.uID = 1;
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
    data.uCallbackMessage = WM_TRAY;
    // Win32 integer resource ID (MAKEINTRESOURCE), never dereferenced by Rust.
    data.hIcon = unsafe { LoadIconW(GetModuleHandleW(null()), std::ptr::without_provenance(1)) };
    if data.hIcon.is_null() {
        data.hIcon = unsafe { LoadIconW(null_mut(), IDI_APPLICATION) };
    }
    let tooltip = wide("winMoos — 鼠标滚轮平滑滚动");
    data.szTip[..tooltip.len()].copy_from_slice(&tooltip);
    data
}
fn add_tray(window: HWND) {
    unsafe {
        Shell_NotifyIconW(NIM_ADD, &tray_data(window));
    }
}
fn show_error(window: HWND, error: &str) {
    unsafe {
        MessageBoxW(
            window,
            wide(error).as_ptr(),
            wide("winMoos").as_ptr(),
            MB_OK | MB_ICONWARNING,
        );
    }
}
fn popup(state: &State) {
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let config = match state.config.read() {
            Ok(c) => c.clone(),
            Err(_) => {
                DestroyMenu(menu);
                return;
            }
        };
        AppendMenuW(
            menu,
            MF_STRING | if config.enabled { MF_CHECKED } else { 0 },
            MENU_ENABLE,
            wide("启用平滑滚动\tCtrl+Alt+S").as_ptr(),
        );
        AppendMenuW(menu, MF_STRING, MENU_SETTINGS, wide("设置…").as_ptr());
        AppendMenuW(
            menu,
            MF_STRING | if config.autostart { MF_CHECKED } else { 0 },
            MENU_AUTOSTART,
            wide("开机启动").as_ptr(),
        );
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, MENU_EXIT, wide("退出").as_ptr());
        let mut point = POINT { x: 0, y: 0 };
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd(state));
        let command = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd(state),
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd(state), WM_NULL, 0, 0);
        match command as usize {
            MENU_ENABLE => {
                let response = handle_request(state, Request::SetEnabled(!config.enabled));
                if !response.ok {
                    show_error(hwnd(state), &response.message);
                }
            }
            MENU_SETTINGS => open_settings(),
            MENU_AUTOSTART => {
                let mut config = config;
                config.autostart = !config.autostart;
                if let Err(error) = apply_config(state, config, false) {
                    show_error(hwnd(state), &error);
                }
            }
            MENU_EXIT => {
                PostMessageW(hwnd(state), WM_CLOSE, 0, 0);
            }
            _ => {}
        }
    }
}
static TASKBAR_CREATED: OnceLock<u32> = OnceLock::new();
unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wp: WPARAM,
    lp: LPARAM,
) -> LRESULT {
    let Some(state) = STATE.get() else {
        return DefWindowProcW(window, message, wp, lp);
    };
    if TASKBAR_CREATED.get().copied() == Some(message) {
        add_tray(window);
        return 0;
    }
    match message {
        WM_TRAY => {
            if lp as u32 == WM_RBUTTONUP || lp as u32 == WM_CONTEXTMENU {
                popup(state);
            } else if lp as u32 == WM_LBUTTONDBLCLK {
                open_settings();
            }
            0
        }
        WM_SETTINGS => {
            open_settings();
            0
        }
        WM_REFRESH => {
            refresh_foreground(state, true);
            0
        }
        WM_HOTKEY if wp == HOTKEY_ID as usize => {
            if let Ok(config) = state.config.read().map(|c| c.clone()) {
                let response = handle_request(state, Request::SetEnabled(!config.enabled));
                if !response.ok {
                    show_error(window, &response.message);
                }
            }
            0
        }
        WM_TIMER => {
            refresh_foreground(state, false);
            if state.busy.load(Ordering::Acquire)
                && ticks().saturating_sub(state.heartbeat.load(Ordering::Acquire)) > 2000
                && state.healthy.load(Ordering::Acquire)
            {
                state.fault("Input worker heartbeat timed out; smoothing disabled.".into());
            }
            0
        }
        0x02b1 => {
            // WM_WTSSESSION_CHANGE: WTS_SESSION_LOCK / UNLOCK.
            if wp == 7 {
                state.session_paused.store(true, Ordering::Release);
                state.allowed.store(false, Ordering::Release);
                state.cancel();
            } else if wp == 8 {
                state.session_paused.store(false, Ordering::Release);
                refresh_foreground(state, true);
            }
            0
        }
        WM_POWERBROADCAST => {
            if wp == 4 {
                state.power_paused.store(true, Ordering::Release);
                state.allowed.store(false, Ordering::Release);
                state.cancel();
            } else if wp == 7 || wp == 18 {
                state.power_paused.store(false, Ordering::Release);
                refresh_foreground(state, true);
            }
            1
        }
        WM_CLOSE => {
            state.shutdown.store(true, Ordering::Release);
            state.allowed.store(false, Ordering::Release);
            state.cancel();
            DestroyWindow(window);
            0
        }
        WM_DESTROY => {
            PostQuitMessage(0);
            0
        }
        _ => DefWindowProcW(window, message, wp, lp),
    }
}
fn bounded_join(thread: JoinHandle<()>, deadline: Instant) {
    while !thread.is_finished() && Instant::now() < deadline {
        thread::sleep(Duration::from_millis(10));
    }
    if thread.is_finished() {
        let _ = thread.join();
    }
    // A stuck system call must not keep the main message thread alive indefinitely.
    // Dropping JoinHandle detaches; its Arc retains all worker resources safely.
}

/// Run the per-user resident backend and message loop. `record` never intercepts input.
pub fn run(record: bool) -> Result<(), String> {
    let sid = current_sid()?;
    let mutex_name = wide(&format!("Local\\winMoos-{sid}-v1"));
    let singleton = unsafe { CreateMutexW(null(), 0, mutex_name.as_ptr()) };
    if singleton.is_null() {
        return Err(win_error("Create singleton mutex"));
    }
    let already_running = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
    let _singleton = Handle(singleton);
    if already_running {
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let existing = unsafe { FindWindowW(wide(CLASS_NAME).as_ptr(), null()) };
            if !existing.is_null() {
                unsafe {
                    PostMessageW(existing, WM_SETTINGS, 0, 0);
                }
                break;
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }
        return Ok(());
    }
    let (config, config_error) = match config::load() {
        Ok(config) => match config.validate() {
            Ok(()) => (config, None),
            Err(error) => (
                Config::default(),
                Some(format!("Configuration could not be loaded: {error}")),
            ),
        },
        Err(error) => (
            Config::default(),
            Some(format!("Configuration could not be loaded: {error}")),
        ),
    };
    let first_start = !config::config_path().exists();
    let event = unsafe { CreateEventW(null(), 0, 0, null()) };
    if event.is_null() {
        return Err(win_error("Create worker wake event"));
    }
    let event = Handle(event);
    let self_integrity = integrity(unsafe { GetCurrentProcess() })?;
    let state = Arc::new(State {
        enabled: AtomicBool::new(config.enabled && config_error.is_none()),
        fine_bypass: AtomicBool::new(config.bypass_fine_input),
        horizontal: AtomicBool::new(config.horizontal),
        load_failed: AtomicBool::new(config_error.is_some()),
        config: RwLock::new(config.clone()),
        effective: RwLock::new(config),
        update: Mutex::new(()),
        error: Mutex::new(config_error),
        queue: ArrayQueue::new(256),
        wake: event,
        hwnd: AtomicIsize::new(0),
        foreground: AtomicIsize::new(0),
        allowed: AtomicBool::new(false),
        session_paused: AtomicBool::new(false),
        power_paused: AtomicBool::new(false),
        healthy: AtomicBool::new(false),
        busy: AtomicBool::new(false),
        heartbeat: AtomicU64::new(ticks()),
        shutdown: AtomicBool::new(false),
        epoch: AtomicU64::new(1),
        intercepted: AtomicU64::new(0),
        emitted: AtomicU64::new(0),
        bypassed: AtomicU64::new(0),
        failures: AtomicU64::new(0),
        hotkey: AtomicBool::new(false),
        record,
        self_integrity,
    });
    STATE
        .set(state.clone())
        .map_err(|_| "Runtime cannot be restarted inside the same process".to_string())?;
    // Create the secured pipe before installing any input hook.
    let pipe = create_pipe(&sid)?;
    unsafe {
        let instance = GetModuleHandleW(null());
        let name = wide(CLASS_NAME);
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            lpszClassName: name.as_ptr(),
            ..zeroed()
        };
        if RegisterClassW(&class) == 0 {
            return Err(win_error("Register runtime window"));
        }
        // A hidden top-level window (not HWND_MESSAGE) receives Explorer broadcasts.
        let window = CreateWindowExW(
            0,
            name.as_ptr(),
            wide("winMoos runtime").as_ptr(),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        if window.is_null() {
            return Err(win_error("Create runtime window"));
        }
        state.hwnd.store(window as isize, Ordering::Release);
        let _ = TASKBAR_CREATED.set(RegisterWindowMessageW(wide("TaskbarCreated").as_ptr()));
        let worker_state = state.clone();
        let worker = match thread::Builder::new()
            .name("winMoos-input".into())
            .spawn(move || worker(worker_state))
        {
            Ok(worker) => worker,
            Err(error) => {
                DestroyWindow(window);
                return Err(format!("Start input worker: {error}"));
            }
        };
        let server_state = state.clone();
        let server = match thread::Builder::new()
            .name("winMoos-ipc".into())
            .spawn(move || pipe_server(server_state, pipe))
        {
            Ok(server) => server,
            Err(error) => {
                state.shutdown.store(true, Ordering::Release);
                state.cancel();
                DestroyWindow(window);
                bounded_join(worker, Instant::now() + Duration::from_secs(1));
                return Err(format!("Start IPC server: {error}"));
            }
        };
        let hook = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_hook), instance, 0);
        if hook.is_null() {
            let error = win_error("Install low-level wheel hook");
            state.shutdown.store(true, Ordering::Release);
            state.cancel();
            DestroyWindow(window);
            let deadline = Instant::now() + Duration::from_secs(2);
            bounded_join(worker, deadline);
            bounded_join(server, deadline);
            return Err(error);
        }
        refresh_foreground(&state, true);
        let hotkey = RegisterHotKey(
            window,
            HOTKEY_ID,
            MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
            b'S' as u32,
        ) != 0;
        state.hotkey.store(hotkey, Ordering::Release);
        if !hotkey {
            if let Ok(mut error) = state.error.lock() {
                let message =
                    "Ctrl+Alt+S could not be registered (it may be in use). Use the tray menu.";
                *error = Some(match error.take() {
                    Some(previous) => format!("{previous}; {message}"),
                    None => message.into(),
                });
            }
        }
        add_tray(window);
        let session_registered = WTSRegisterSessionNotification(window, 0) != 0;
        SetTimer(window, 1, 50, None);
        if first_start && !std::env::args().any(|arg| arg == "--background") {
            open_settings();
        }
        let mut message: MSG = zeroed();
        let mut message_error = None;
        loop {
            let result = GetMessageW(&mut message, null_mut(), 0, 0);
            if result == -1 {
                message_error = Some(win_error("Runtime message loop"));
                break;
            }
            if result == 0 {
                break;
            }
            TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        state.shutdown.store(true, Ordering::Release);
        state.allowed.store(false, Ordering::Release);
        state.cancel();
        UnhookWindowsHookEx(hook);
        if hotkey {
            UnregisterHotKey(window, HOTKEY_ID);
        }
        if session_registered {
            WTSUnRegisterSessionNotification(window);
        }
        KillTimer(window, 1);
        Shell_NotifyIconW(NIM_DELETE, &tray_data(window));
        if IsWindow(window) != 0 {
            DestroyWindow(window);
        }
        state.hwnd.store(0, Ordering::Release);
        let deadline = Instant::now() + Duration::from_secs(2);
        bounded_join(worker, deadline);
        bounded_join(server, deadline);
        if let Some(error) = message_error {
            return Err(error);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn app_names_and_full_paths_match_without_case_sensitivity() {
        assert!(app_matches(
            "FIREFOX.EXE",
            r"c:\apps\firefox.exe",
            "firefox.exe"
        ));
        assert!(app_matches(
            "C:/Apps/Firefox.exe",
            r"c:\apps\firefox.exe",
            "firefox.exe"
        ));
        assert!(!app_matches("fire", r"c:\apps\firefox.exe", "firefox.exe"));
    }
    #[test]
    fn wire_protocol_roundtrips() {
        let json = serde_json::to_vec(&Request::SetEnabled(false)).unwrap();
        assert!(matches!(
            serde_json::from_slice::<Request>(&json).unwrap(),
            Request::SetEnabled(false)
        ));
        let response = Response {
            ok: true,
            message: "OK".into(),
            config: None,
            stats: Some(Stats::default()),
        };
        let decoded: Response =
            serde_json::from_slice(&serde_json::to_vec(&response).unwrap()).unwrap();
        assert!(decoded.ok);
        assert!(!decoded.stats.unwrap().running);
    }
}
