//! The Win32 calls that the rest of the app does not want to make directly.
//!
//! Every function here is safe to call. Each one does the unsafe work itself, and does it
//! right, such as sending a message only to the queue it just came from. Each function returns
//! a normal Rust value, so no other file needs to touch a raw pointer, a handle, or a message.
//!
//! That is why the functions are gathered here: the rest of the crate forbids unsafe code, so
//! this file holds all of it. If Windows ever behaves in an unexpected way, this is the only
//! file to check.

use std::ptr;

use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, GetMessageW, MSG, PostThreadMessageW, WM_QUIT,
};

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
