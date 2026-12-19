//! The DualSense pads plugged in or paired. They are looked for once at the start, then only when Windows says a
//! HID device came or went (no polling). The mod opens each a second time (the layer keeps reading it through its
//! own handle) to send its own reports.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    CM_NOTIFY_ACTION, CM_NOTIFY_EVENT_DATA, CM_NOTIFY_FILTER, CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE, CR_SUCCESS,
    CM_Register_Notification, HCMNOTIFICATION, DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
    SetupDiDestroyDeviceInfoList, SetupDiEnumDeviceInterfaces, SetupDiGetClassDevsW, SetupDiGetDeviceInterfaceDetailW,
};
use windows_sys::Win32::Devices::HumanInterfaceDevice::{
    HIDD_ATTRIBUTES, HIDP_CAPS, HIDP_STATUS_SUCCESS, HidD_FreePreparsedData, HidD_GetAttributes, HidD_GetHidGuid,
    HidD_GetPreparsedData, HidP_GetCaps,
};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_IO_PENDING, GENERIC_READ, GENERIC_WRITE, GetLastError, HANDLE, INVALID_HANDLE_VALUE,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_OVERLAPPED, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, WriteFile,
};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::Threading::CreateEventW;

use crate::reports::{Audio, state_report};

/// One open DualSense.
pub struct Pad {
    path: Vec<u16>,
    handle: HANDLE,
    event: HANDLE,
    pub bluetooth: bool,
    /// How long a write to it is.
    pub length: usize,
    writing: Mutex<()>,
}

// SAFETY: the handles are used under `writing`.
unsafe impl Send for Pad {}
unsafe impl Sync for Pad {}

impl Pad {
    /// Writes one report, waiting at most 100 ms for it.
    pub fn send(&self, report: &[u8]) -> bool {
        let _one = self.writing.lock().unwrap_or_else(|e| e.into_inner());
        // SAFETY: plain data; only the event is set.
        let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
        overlapped.hEvent = self.event;
        let mut put = 0;
        // SAFETY: the report and `overlapped` outlive the write: every way out waits for it to end.
        unsafe {
            let started = WriteFile(self.handle, report.as_ptr(), report.len() as u32, std::ptr::null_mut(), &mut overlapped);
            if started == 0 && GetLastError() != ERROR_IO_PENDING {
                return false;
            }
            if GetOverlappedResultEx(self.handle, &overlapped, &mut put, 100, 0) != 0 {
                return true;
            }
            CancelIoEx(self.handle, &overlapped);
            GetOverlappedResult(self.handle, &overlapped, &mut put, 1);
        }
        false
    }

    /// Whether it is still there.
    pub fn connected(&self) -> bool {
        lock().iter().any(|pad| pad.path == self.path)
    }

    fn send_state(&self, audio: Audio) {
        let lights = crate::lights::current();
        if audio != Audio::Untouched || lights != crate::lights::Shown::default() {
            self.send(&state_report(self.bluetooth, self.length, audio, lights));
        }
    }
}

impl Drop for Pad {
    fn drop(&mut self) {
        // SAFETY: ours; no write is pending once `send` returned.
        unsafe {
            CloseHandle(self.event);
            CloseHandle(self.handle);
        }
    }
}

static PADS: Mutex<Vec<Arc<Pad>>> = Mutex::new(Vec::new());
static PRESENT: AtomicBool = AtomicBool::new(false);
/// The audio the pads were last told ([`Audio`] as u8), and whether the speaker ever played.
static AUDIO: AtomicU8 = AtomicU8::new(0);
static EVER: AtomicBool = AtomicBool::new(false);

fn lock() -> std::sync::MutexGuard<'static, Vec<Arc<Pad>>> {
    PADS.lock().unwrap_or_else(|e| e.into_inner())
}

/// Whether a DualSense is connected.
pub fn present() -> bool {
    PRESENT.load(Ordering::Relaxed)
}

/// The first DualSense on Bluetooth.
pub fn bluetooth() -> Option<Arc<Pad>> {
    lock().iter().find(|p| p.bluetooth).cloned()
}

/// Puts every pad's sound on its speaker, or gives it its own path back.
pub fn speaker(on: bool) {
    let audio = if on { Audio::Speaker } else { Audio::Restored };
    if on {
        EVER.store(true, Ordering::Relaxed);
    } else if !EVER.load(Ordering::Relaxed) {
        return;
    }
    if AUDIO.swap(audio as u8, Ordering::AcqRel) != audio as u8 {
        let pads: Vec<_> = lock().clone();
        for pad in pads {
            pad.send_state(audio);
        }
    }
}

/// Puts the pads on one link in haptics mode: an all-zero report (but the player light), which leaves rumble mode.
/// Sent once as a haptics stream starts.
pub fn to_haptics(bluetooth: bool) {
    let pads: Vec<_> = lock().iter().filter(|p| p.bluetooth == bluetooth).cloned().collect();
    for pad in pads {
        pad.send(&state_report(pad.bluetooth, pad.length, Audio::Untouched, crate::lights::current()));
    }
}

/// Sends a report of the layer's to the pads on one link, sized as each takes them.
/// The light bar and player lights to every pad, on their own.
pub fn send_lights(lights: crate::lights::Shown) {
    let pads: Vec<_> = lock().clone();
    for pad in pads {
        pad.send(&state_report(pad.bluetooth, pad.length, Audio::Untouched, lights));
    }
}

pub fn send_raw(bluetooth: bool, report: &[u8]) {
    let pads: Vec<_> = lock().iter().filter(|p| p.bluetooth == bluetooth).cloned().collect();
    for pad in pads {
        let mut r = report.to_vec();
        r.resize(pad.length.max(r.len()), 0);
        pad.send(&r);
    }
}

/// On the way out: the pads' own sound path back, if the speaker ever played.
pub fn release() {
    if EVER.load(Ordering::Relaxed)
        && let Ok(pads) = PADS.try_lock()
    {
        for pad in pads.iter() {
            if pad.writing.try_lock().is_ok() {
                pad.send(&state_report(pad.bluetooth, pad.length, Audio::Restored, crate::lights::Shown::default()));
            }
        }
    }
}

/// Bumped each time the pads may have changed (a HID device came or went), with its waiters.
static CHANGED: (Mutex<u64>, Condvar) = (Mutex::new(0), Condvar::new());
/// Whether Windows tells us of devices coming and going; without it, a look every few seconds.
static NOTIFIED: AtomicBool = AtomicBool::new(false);

fn changed() {
    *CHANGED.0.lock().unwrap_or_else(|e| e.into_inner()) += 1;
    CHANGED.1.notify_all();
}

/// Waits until the pads may have changed since `seen` (a value this returned before; 0 at first), and returns the
/// new value. With `timeout`, or without Windows' notifications, returns after a few seconds anyway.
pub fn wait_change(seen: u64, timeout: bool) -> u64 {
    let guard = CHANGED.0.lock().unwrap_or_else(|e| e.into_inner());
    let still = |now: &mut u64| *now == seen;
    let guard = if NOTIFIED.load(Ordering::Relaxed) && !timeout {
        CHANGED.1.wait_while(guard, still).unwrap_or_else(|e| e.into_inner())
    } else {
        CHANGED.1.wait_timeout_while(guard, Duration::from_secs(3), still).unwrap_or_else(|e| e.into_inner()).0
    };
    *guard
}

/// Windows' word that a HID device came or went.
unsafe extern "system" fn device_event(
    _: HCMNOTIFICATION,
    _: *const core::ffi::c_void,
    _: CM_NOTIFY_ACTION,
    _: *const CM_NOTIFY_EVENT_DATA,
    _: u32,
) -> u32 {
    changed();
    0
}

/// Looks for pads now, then each time a HID device comes or goes, for good.
pub fn watch(player_one: bool) {
    crate::lights::set_feel(player_one);
    // SAFETY: a filter of ours for the HID interface class; the callback lives as long as the process, and so does
    // the registration (never undone).
    unsafe {
        let mut filter: CM_NOTIFY_FILTER = std::mem::zeroed();
        filter.cbSize = size_of::<CM_NOTIFY_FILTER>() as u32;
        filter.FilterType = CM_NOTIFY_FILTER_TYPE_DEVICEINTERFACE;
        HidD_GetHidGuid(&mut filter.u.DeviceInterface.ClassGuid);
        let mut handle: HCMNOTIFICATION = std::ptr::null_mut();
        let ok = CM_Register_Notification(&filter, std::ptr::null(), Some(device_event), &mut handle) == CR_SUCCESS;
        NOTIFIED.store(ok, Ordering::Relaxed);
        if !ok {
            crate::log!("pad: Windows gives no device notifications; looking for pads every 3 s instead");
        }
    }
    std::thread::spawn(|| {
        let mut seen = 0;
        loop {
            // A device that just arrived may need a moment before it opens.
            scan();
            if seen != 0 {
                std::thread::sleep(Duration::from_millis(500));
                scan();
            }
            seen = wait_change(seen, false);
        }
    });
}

fn scan() {
    let paths: Vec<Vec<u16>> = hid_paths()
        .into_iter()
        .filter(|path| {
            let lower = String::from_utf16_lossy(path).to_ascii_lowercase();
            lower.contains("054c") && (lower.contains("0ce6") || lower.contains("0df2"))
        })
        .collect();
    let gone: Vec<Arc<Pad>> = {
        let mut pads = lock();
        let (kept, gone) = pads.drain(..).partition(|pad| paths.contains(&pad.path));
        *pads = kept;
        gone
    };
    for pad in gone {
        crate::log!("pad: a DualSense went away ({})", if pad.bluetooth { "Bluetooth" } else { "USB" });
    }
    for path in paths {
        if lock().iter().any(|pad| pad.path == path) {
            continue;
        }
        if let Some(pad) = open(path) {
            crate::log!("pad: a DualSense is here ({}, reports of {} bytes)", if pad.bluetooth { "Bluetooth" } else { "USB" }, pad.length);
            let pad = Arc::new(pad);
            lock().push(pad.clone());
            let audio = match AUDIO.load(Ordering::Acquire) {
                1 => Audio::Speaker,
                _ => Audio::Untouched,
            };
            pad.send_state(audio);
        }
    }
    let present = !lock().is_empty();
    if PRESENT.swap(present, Ordering::Relaxed) != present {
        changed();
    }
}

fn open(path: Vec<u16>) -> Option<Pad> {
    let mut name = path.clone();
    name.push(0);
    // SAFETY: a terminated path; plain queries into buffers we own; what is opened is closed unless kept.
    unsafe {
        let handle = CreateFileW(
            name.as_ptr(),
            GENERIC_READ | GENERIC_WRITE,
            FILE_SHARE_READ | FILE_SHARE_WRITE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OVERLAPPED,
            std::ptr::null_mut(),
        );
        if handle == INVALID_HANDLE_VALUE {
            return None;
        }
        let mut attributes = HIDD_ATTRIBUTES { Size: size_of::<HIDD_ATTRIBUTES>() as u32, ..Default::default() };
        let mut length = 0;
        let mut data = 0;
        if HidD_GetAttributes(handle, &mut attributes)
            && attributes.VendorID == 0x054C
            && matches!(attributes.ProductID, 0x0CE6 | 0x0DF2)
            && HidD_GetPreparsedData(handle, &mut data)
        {
            let mut caps = HIDP_CAPS::default();
            if HidP_GetCaps(data, &mut caps) == HIDP_STATUS_SUCCESS {
                length = usize::from(caps.OutputReportByteLength);
            }
            HidD_FreePreparsedData(data);
        }
        let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
        if length == 0 || event.is_null() {
            CloseHandle(handle);
            if !event.is_null() {
                CloseHandle(event);
            }
            return None;
        }
        let bluetooth = String::from_utf16_lossy(&path).to_ascii_lowercase().contains("{00001124-");
        Some(Pad { path, handle, event, bluetooth, length, writing: Mutex::new(()) })
    }
}

/// The device paths of the HID devices present, without terminators.
fn hid_paths() -> Vec<Vec<u16>> {
    let mut paths = Vec::new();
    // SAFETY: plain queries into buffers we own; the list is destroyed before returning.
    unsafe {
        let mut guid = std::mem::zeroed();
        HidD_GetHidGuid(&mut guid);
        let set = SetupDiGetClassDevsW(&guid, std::ptr::null(), std::ptr::null_mut(), DIGCF_PRESENT | DIGCF_DEVICEINTERFACE);
        if set == INVALID_HANDLE_VALUE as isize {
            return paths;
        }
        for index in 0.. {
            let mut interface =
                SP_DEVICE_INTERFACE_DATA { cbSize: size_of::<SP_DEVICE_INTERFACE_DATA>() as u32, ..std::mem::zeroed() };
            if SetupDiEnumDeviceInterfaces(set, std::ptr::null(), &guid, index, &mut interface) == 0 {
                break;
            }
            let mut size = 0;
            SetupDiGetDeviceInterfaceDetailW(set, &interface, std::ptr::null_mut(), 0, &mut size, std::ptr::null_mut());
            if size == 0 {
                continue;
            }
            // u64s keep the detail's alignment.
            let mut buffer = vec![0u64; (size as usize).div_ceil(8)];
            let detail = buffer.as_mut_ptr().cast::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>();
            (*detail).cbSize = size_of::<SP_DEVICE_INTERFACE_DETAIL_DATA_W>() as u32;
            if SetupDiGetDeviceInterfaceDetailW(set, &interface, detail, size, std::ptr::null_mut(), std::ptr::null_mut())
                == 0
            {
                continue;
            }
            let start = std::ptr::addr_of!((*detail).DevicePath).cast::<u16>();
            let room = (size as usize - std::mem::offset_of!(SP_DEVICE_INTERFACE_DETAIL_DATA_W, DevicePath)) / 2;
            let wide = std::slice::from_raw_parts(start, room);
            let end = wide.iter().position(|&c| c == 0).unwrap_or(room);
            paths.push(wide[..end].to_vec());
        }
        SetupDiDestroyDeviceInfoList(set);
    }
    paths
}
