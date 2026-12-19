//! The game's own PS5 light bar effects. The Xbox build still builds the PS5 build's pad effect objects and hands
//! them, as a `{ objects, count }` list, to its pad apply; target 4 is the light bar: kind 1 sets a colour (its bytes
//! at +0x10), kind 2 puts the default back. Layout found by lobomfz (VIctory-xmem #273, `pad_effects.rs`). The apply
//! is entered here first; a layer that forwards the triggers from it (VODKA swaps its table slot) still gets it.

use std::sync::atomic::{AtomicUsize, Ordering};

use crate::hook;

/// The pad apply (`(pad, list) -> u8`) and its first 17 bytes: five pushes, `sub rsp, 30h`, `vmovaps [rsp+20h], xmm6`.
const APPLY: usize = 0xc1_6250;
const PROLOGUE: [u8; 17] = [0x41, 0x57, 0x41, 0x56, 0x56, 0x57, 0x53, 0x48, 0x83, 0xEC, 0x30, 0xC5, 0xF8, 0x29, 0x74, 0x24, 0x20];
/// The mapped image's size, to keep every pointer read in it.
const IMAGE_MAX: usize = 0xb06_c200;

static BASE: AtomicUsize = AtomicUsize::new(0);
static ORIGINAL: AtomicUsize = AtomicUsize::new(0);

type Apply = unsafe extern "system" fn(*mut u8, *const u8) -> u8;

unsafe extern "system" fn apply(pad: *mut u8, list: *const u8) -> u8 {
    // SAFETY: the list as the game passes it; `read` checks every pointer.
    unsafe { read(BASE.load(Ordering::Relaxed), list) };
    // SAFETY: the trampoline of the original, placed before this was.
    let original: Apply = unsafe { std::mem::transmute(ORIGINAL.load(Ordering::Acquire)) };
    unsafe { original(pad, list) }
}

unsafe fn read(base: usize, list: *const u8) {
    if list.is_null() {
        return;
    }
    // SAFETY: the game's `{ pointer, count }`.
    let (objects, count) = unsafe { (std::ptr::read_unaligned(list.cast::<*const *const u8>()), std::ptr::read_unaligned(list.add(8).cast::<u32>())) };
    if objects.is_null() || count == 0 || count > 64 {
        return;
    }
    let in_image = |a: usize, n: usize| a >= base && a.saturating_add(n) <= base + IMAGE_MAX;
    for i in 0..count as usize {
        // SAFETY: inside the array of `count` pointers.
        let object = unsafe { std::ptr::read_unaligned(objects.add(i)) };
        if object.is_null() {
            continue;
        }
        // SAFETY: the object starts with its vtable, whose second method gives its kind.
        let vtable = unsafe { std::ptr::read_unaligned(object.cast::<usize>()) };
        if !in_image(vtable, 16) {
            continue;
        }
        let getter = unsafe { std::ptr::read_unaligned((vtable as *const usize).add(1)) };
        if !in_image(getter, 1) {
            continue;
        }
        let getter: unsafe extern "system" fn(*const u8) -> i32 = unsafe { std::mem::transmute(getter) };
        // SAFETY: a method of this object, its target at +8 and its values from +0x10.
        let (kind, target) = unsafe { (getter(object), std::ptr::read_unaligned(object.add(8).cast::<u32>())) };
        if target != 4 {
            continue;
        }
        let rgb = unsafe { std::ptr::read_unaligned(object.add(0x10).cast::<[u8; 3]>()) };
        match kind {
            1 => {
                note(kind, Some(rgb));
                crate::lights::set_game(Some(rgb));
            }
            2 => {
                note(kind, None);
                crate::lights::set_game(None);
            }
            _ => {}
        }
    }
}

/// Logs each colour the first time the game sets it.
fn note(kind: i32, rgb: Option<[u8; 3]>) {
    static SEEN: std::sync::Mutex<Vec<Option<[u8; 3]>>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if seen.len() < 32 && !seen.contains(&rgb) {
        seen.push(rgb);
        match rgb {
            Some([r, g, b]) => crate::log!("light bar: the game sets #{r:02X}{g:02X}{b:02X} (kind {kind})"),
            None => crate::log!("light bar: the game puts its default back"),
        }
    }
}

/// # Safety
/// `base` is the mapped game, before its pad code runs.
pub unsafe fn install(base: usize) -> hook::Result {
    let at = base + APPLY;
    BASE.store(base, Ordering::Relaxed);
    let original = hook::trampoline(at, &PROLOGUE)?;
    ORIGINAL.store(original, Ordering::Release);
    hook::enter(at, PROLOGUE.len(), apply as *const () as usize)
}
