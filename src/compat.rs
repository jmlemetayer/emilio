//! The Win32 calls that the rest of the app does not want to make directly.
//!
//! Every function here is safe to call. Each one does the unsafe work itself, and does it right:
//! it frees a pointer exactly once, sends a message only to the queue it came from, and reads a
//! buffer only up to its end. Each function returns a normal Rust value, so no other file needs
//! to touch a raw pointer or a Windows handle.
//!
//! That is why the functions are gathered here: the rest of the crate forbids unsafe code, so
//! this file holds all of it. If Windows ever behaves in an unexpected way, this is the only
//! file to check.

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::PathBuf;
use std::ptr;

use windows_sys::Win32::System::Com::CoTaskMemFree;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Shell::SHGetKnownFolderPath;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, WM_QUIT,
};
use windows_sys::core::GUID;

/// The id of the calling thread.
///
/// This is only useful for [`post_quit`], which needs to name a thread from outside that thread.
pub fn current_thread() -> u32 {
    // SAFETY: this call takes no input. It only reads a value Windows keeps for every thread.
    unsafe { GetCurrentThreadId() }
}

/// Asks a thread's message loop to stop. Wakes the thread if it is waiting for a message.
///
/// Does nothing if the thread is already gone, or never had a message loop.
pub fn post_quit(thread: u32) {
    // SAFETY: Windows checks the thread id first. If the id no longer names a real thread, the
    // call fails and reaches no one -- it cannot land on the wrong thread instead.
    unsafe { PostThreadMessageW(thread, WM_QUIT, 0, 0) };
}

/// Waits for the next message on this thread, and passes it to whatever is listening for it.
///
/// Returns `false` when the loop should stop: either a quit message arrived, or reading the next
/// message failed. Always call this from the thread whose messages you want. Each thread has its
/// own message queue, and one thread cannot read another thread's queue.
pub fn dispatch_next_message() -> bool {
    // SAFETY: MSG is plain data, so a zeroed MSG is already valid. GetMessageW fills it in
    // before it is read, and the same message it just filled is what gets dispatched. Both
    // calls run on the calling thread, so they both use the same queue.
    unsafe {
        let mut message: MSG = std::mem::zeroed();

        if GetMessageW(&mut message, ptr::null_mut(), 0, 0) <= 0 {
            return false;
        }

        DispatchMessageW(&message);
    }

    true
}

/// Asks Windows where one of its named folders currently is.
///
/// Windows is asked instead of guessing a path from the home directory. These folders can
/// move -- the player can put Saved Games on a different drive, and only Windows knows where it
/// went.
pub fn known_folder(folder: GUID) -> Option<PathBuf> {
    let mut wide = ptr::null_mut();

    // SAFETY: this call only writes one pointer, nothing else. That pointer is freed below no
    // matter what happens here. If the call fails, it leaves the pointer null, and
    // CoTaskMemFree accepts a null pointer.
    let outcome = unsafe { SHGetKnownFolderPath(&raw const folder, 0, ptr::null_mut(), &mut wide) };

    let path = (outcome >= 0 && !wide.is_null()).then(|| {
        // SAFETY: on success, the pointer leads to a valid, null-terminated wide string. It
        // stays valid until it is freed below.
        PathBuf::from(unsafe { owned(wide) })
    });

    // SAFETY: this frees the memory Windows allocated, exactly once. It also accepts a null
    // pointer, which is what comes back if the call above failed.
    unsafe { CoTaskMemFree(wide.cast()) };

    path
}

/// Copies a null-terminated wide string out of memory not owned here.
///
/// # Safety
///
/// `wide` must point at a null-terminated sequence of `u16` values, and that sequence must stay
/// valid for the whole call.
unsafe fn owned(wide: *const u16) -> OsString {
    let mut length = 0;

    // SAFETY: the caller promises there is a terminator, so this loop stays inside the
    // allocation.
    while unsafe { *wide.add(length) } != 0 {
        length += 1;
    }

    // SAFETY: length is the distance to the terminator, so this slice stays inside the string.
    OsString::from_wide(unsafe { std::slice::from_raw_parts(wide, length) })
}
