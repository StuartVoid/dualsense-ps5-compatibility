//! The DualSense pads plugged in or paired, looked for every two seconds. The mod opens each a second time (the
//! layer keeps reading it through its own handle) to send its own reports.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use windows_sys::Win32::Devices::DeviceAndDriverInstallation::{
    DIGCF_DEVICEINTERFACE, DIGCF_PRESENT, SP_DEVICE_INTERFACE_DATA, SP_DEVICE_INTERFACE_DETAIL_DATA_W,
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
        let player_one = PLAYER_ONE.load(Ordering::Relaxed);
        if audio != Audio::Untouched || player_one {
            self.send(&state_report(self.bluetooth, self.length, audio, player_one));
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
static PLAYER_ONE: AtomicBool = AtomicBool::new(false);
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

/// On the way out: the pads' own sound path back, if the speaker ever played.
pub fn release() {
    if EVER.load(Ordering::Relaxed)
        && let Ok(pads) = PADS.try_lock()
    {
        for pad in pads.iter() {
            if pad.writing.try_lock().is_ok() {
                pad.send(&state_report(pad.bluetooth, pad.length, Audio::Restored, false));
            }
        }
    }
}

/// Looks for pads every two seconds, for good.
pub fn watch(player_one: bool) {
    PLAYER_ONE.store(player_one, Ordering::Relaxed);
    std::thread::spawn(|| {
        loop {
            scan();
            std::thread::sleep(Duration::from_secs(2));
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
    PRESENT.store(!lock().is_empty(), Ordering::Relaxed);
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
