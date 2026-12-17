//! The layer's own DualSense reports (motors, adaptive triggers, light bar), seen on their way to the pad through
//! the layer's `WriteFile`. While haptics sound, the motors and the two vibration-emulation bits are cleared from
//! them: those bits put the pad in rumble mode, which mutes the haptics and the speaker. Everything else goes out as
//! the layer sent it, so its trigger effects and light bar are never touched.

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

use windows_sys::Win32::Devices::HumanInterfaceDevice::{HIDD_ATTRIBUTES, HidD_GetAttributes};
use windows_sys::core::BOOL;
use windows_sys::Win32::Foundation::{ERROR_IO_PENDING, GetLastError, HANDLE};
use windows_sys::Win32::System::IO::{CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;

use crate::reports::crc32;
use crate::{haptics, hook, pad};

type WriteFileFn = unsafe extern "system" fn(HANDLE, *const u8, u32, *mut u32, *mut OVERLAPPED) -> BOOL;

static REAL: AtomicUsize = AtomicUsize::new(0);
/// The last DualSense report the layer wrote, as it wrote it, and whether it was for Bluetooth.
static LAST: Mutex<Option<(Vec<u8>, bool)>> = Mutex::new(None);

/// Where a DualSense state report's flags start, and whether it is the Bluetooth one (USB 0x02, Bluetooth 0x31).
fn flags_at(report: &[u8]) -> Option<(usize, bool)> {
    match report {
        [0x02, ..] if report.len() >= 48 => Some((1, false)),
        [0x31, _, 0x10, ..] if report.len() >= 78 => Some((3, true)),
        _ => None,
    }
}

/// `report` without motors or vibration-emulation bits (on Bluetooth with its CRC made again); `None` when it has
/// neither bit.
pub fn quiet(report: &[u8]) -> Option<Vec<u8>> {
    let (at, bluetooth) = flags_at(report)?;
    if report[at] & 0x03 == 0 {
        return None;
    }
    let mut r = report.to_vec();
    r[at] &= !0x03;
    r[at + 2] = 0;
    r[at + 3] = 0;
    if bluetooth {
        let crc = crc32(&[&[0xA2], &r[..74]]);
        r[74..78].copy_from_slice(&crc.to_le_bytes());
    }
    Some(r)
}

fn is_dualsense(handle: HANDLE) -> bool {
    // SAFETY: plain data.
    let mut a: HIDD_ATTRIBUTES = unsafe { std::mem::zeroed() };
    a.Size = size_of::<HIDD_ATTRIBUTES>() as u32;
    // SAFETY: a handle the layer is writing to; a handle that is no HID device fails.
    unsafe { HidD_GetAttributes(handle, &mut a) && a.VendorID == 0x054C && matches!(a.ProductID, 0x0CE6 | 0x0DF2) }
}

unsafe extern "system" fn write_file(h: HANDLE, buf: *const u8, len: u32, written: *mut u32, ov: *mut OVERLAPPED) -> BOOL {
    // SAFETY: set before this was placed.
    let real: WriteFileFn = unsafe { std::mem::transmute(REAL.load(Ordering::Acquire)) };
    if !buf.is_null() && len >= 48 {
        // SAFETY: the caller's buffer of `len` bytes.
        let report = unsafe { std::slice::from_raw_parts(buf, len as usize) };
        if let Some((_, bluetooth)) = flags_at(report)
            && is_dualsense(h)
        {
            *LAST.lock().unwrap_or_else(|e| e.into_inner()) = Some((report.to_vec(), bluetooth));
            if haptics::playing()
                && let Some(q) = quiet(report)
            {
                // SAFETY: the caller's arguments, with our buffer.
                return unsafe { write_now(real, h, &q, written, ov) };
            }
        }
    }
    // SAFETY: the caller's arguments as they came.
    unsafe { real(h, buf, len, written, ov) }
}

/// Writes `r`, which is gone when this returns, so an overlapped write is waited for (at most 1 s) first.
unsafe fn write_now(real: WriteFileFn, h: HANDLE, r: &[u8], written: *mut u32, ov: *mut OVERLAPPED) -> BOOL {
    // SAFETY: the caller's handle and overlapped, our buffer.
    unsafe {
        let ok = real(h, r.as_ptr(), r.len() as u32, written, ov);
        if ok != 0 || ov.is_null() || GetLastError() != ERROR_IO_PENDING {
            return ok;
        }
        let mut n = 0;
        if GetOverlappedResultEx(h, ov, &mut n, 1000, 0) != 0 {
            if !written.is_null() {
                *written = n;
            }
            return 1;
        }
        CancelIoEx(h, ov);
        GetOverlappedResult(h, ov, &mut n, 1);
        0
    }
}

/// When haptics start sounding, the layer's last report again without its vibration bits (the pad leaves rumble
/// mode); when they stop, as the layer sent it (its motors run again). Nothing before the layer wrote one.
pub fn sounding_changed(now: bool) {
    let Some((report, bluetooth)) = LAST.lock().unwrap_or_else(|e| e.into_inner()).clone() else {
        return;
    };
    let report = if now { quiet(&report) } else { Some(report) };
    if let Some(report) = report {
        pad::send_raw(bluetooth, &report);
    }
}

/// Puts [`write_file`] in the game process's main module's import of `WriteFile` (the layer's executable).
pub fn install() -> hook::Result {
    // SAFETY: the main module is mapped; the PE headers and import table are read as Windows laid them out.
    unsafe {
        let exe = GetModuleHandleW(std::ptr::null()) as usize;
        let nt = exe + *((exe + 0x3C) as *const u32) as usize;
        // PE32+: the data directories start 112 bytes into the optional header; imports are the second.
        let imports = *((nt + 24 + 112 + 8) as *const u32) as usize;
        if imports == 0 {
            return Err("the layer imports nothing".into());
        }
        let mut desc = exe + imports;
        loop {
            let (names, slots) = (*(desc as *const u32) as usize, *((desc + 16) as *const u32) as usize);
            if names == 0 && slots == 0 {
                return Err("the layer does not import WriteFile".into());
            }
            let names = exe + if names != 0 { names } else { slots };
            for i in 0.. {
                let thunk = *((names + i * 8) as *const u64);
                if thunk == 0 {
                    break;
                }
                if thunk >> 63 != 0 {
                    continue;
                }
                let name = std::ffi::CStr::from_ptr((exe + thunk as u32 as usize + 2) as *const _);
                if name.to_bytes() == b"WriteFile" {
                    let slot = exe + slots + i * 8;
                    let old = *(slot as *const usize);
                    REAL.store(old, Ordering::Release);
                    return hook::patch(slot, &old.to_le_bytes(), &(write_file as WriteFileFn as usize).to_le_bytes());
                }
            }
            desc += 20;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quiet_clears_only_the_vibration_bits_and_motors() {
        let mut usb = vec![0u8; 48];
        usb[..5].copy_from_slice(&[0x02, 0x03 | 0x04 | 0x08, 0x15, 0x80, 0xFF]);
        usb[11] = 0x21; // a right-trigger effect
        let q = quiet(&usb).unwrap();
        assert_eq!(&q[..5], &[0x02, 0x0C, 0x15, 0, 0]);
        assert_eq!(q[11], 0x21);
        usb[1] = 0x0C;
        assert!(quiet(&usb).is_none());

        let mut bt = vec![0u8; 78];
        bt[..7].copy_from_slice(&[0x31, 0, 0x10, 0x07, 0x04, 0x40, 0x40]);
        let q = quiet(&bt).unwrap();
        assert_eq!(&q[3..7], &[0x04, 0x04, 0, 0]);
        assert_eq!(q[74..78], crc32(&[&[0xA2], &q[..74]]).to_le_bytes());
        assert!(quiet(&[0x05; 48]).is_none());
    }
}
