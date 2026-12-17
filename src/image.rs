//! Finding the game in the process. Layers map the Xbox executable as a module of their own (VODKA and larp:
//! `larp-image-*.dll`, VIctory: `victory-image-*`, darner: `darner-image-*`); any module that large whose audio
//! settings hold the Xbox build's haptic gain name is taken too, so a layer with another name works.

use windows_sys::Win32::Foundation::HMODULE;
use windows_sys::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows_sys::Win32::System::ProcessStatus::{EnumProcessModules, GetModuleBaseNameW, GetModuleInformation, MODULEINFO};
use windows_sys::Win32::System::Threading::GetCurrentProcess;

/// Every site this mod touches lies below this.
pub const MIN_SIZE: usize = 0x5f0_0000;
const PREFIXES: [&str; 3] = ["larp-image-", "victory-image-", "darner-image-"];

/// The game's base, once mapped.
pub fn find() -> Option<usize> {
    // SAFETY: plain queries about our own process into buffers we own.
    unsafe {
        let process = GetCurrentProcess();
        let mut modules = vec![std::ptr::null_mut(); 1024];
        let mut needed = 0u32;
        if EnumProcessModules(process, modules.as_mut_ptr(), (modules.len() * 8) as u32, &mut needed) == 0 {
            return None;
        }
        modules.truncate((needed as usize / 8).min(modules.len()));
        modules.into_iter().find_map(|module: HMODULE| {
            let mut info: MODULEINFO = std::mem::zeroed();
            if GetModuleInformation(process, module, &mut info, size_of::<MODULEINFO>() as u32) == 0
                || (info.SizeOfImage as usize) < MIN_SIZE
            {
                return None;
            }
            let base = module as usize;
            let mut name = [0u16; 260];
            let n = GetModuleBaseNameW(process, module, name.as_mut_ptr(), name.len() as u32) as usize;
            let name = String::from_utf16_lossy(&name[..n]).to_ascii_lowercase();
            let mut gain = [0u8; 5];
            let read = ReadProcessMemory(
                process,
                (base + crate::GAIN_NAME) as *const _,
                gain.as_mut_ptr().cast(),
                gain.len(),
                std::ptr::null_mut(),
            ) != 0;
            let game = read && (gain == crate::XBOX_GAIN || gain == crate::PS5_GAIN);
            (game || PREFIXES.iter().any(|p| name.starts_with(p))).then_some(base)
        })
    }
}
