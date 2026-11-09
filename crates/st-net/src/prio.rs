//! Lowering the priority of the calling thread, for work that must never compete with the music that is playing: the
//! background refresh of saved lists and the lookup of what the favorites are playing. The thread asks for it itself
//! when it starts and keeps it until it ends, so these are threads made for one job, never shared ones.
//!
//! Windows: background mode (lower CPU, disk and memory priority). Linux: nice 10 for this thread only. Elsewhere
//! nothing is changed (a process-wide nice would slow the whole app).

/// Lower the priority of the thread that calls this.
pub fn lower_current_thread() {
    imp::lower();
}

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCurrentThread() -> *mut c_void;
        fn SetThreadPriority(thread: *mut c_void, priority: i32) -> i32;
    }

    /// `THREAD_MODE_BACKGROUND_BEGIN`
    const BACKGROUND_BEGIN: i32 = 0x0001_0000;

    pub fn lower() {
        // SAFETY: both calls only read the pseudo-handle of the calling thread and change its own scheduling.
        unsafe {
            SetThreadPriority(GetCurrentThread(), BACKGROUND_BEGIN);
        }
    }
}

#[cfg(target_os = "linux")]
mod imp {
    unsafe extern "C" {
        fn setpriority(which: i32, who: u32, prio: i32) -> i32;
    }

    const PRIO_PROCESS: i32 = 0;
    const NICE: i32 = 10;

    pub fn lower() {
        // SAFETY: with `who` 0 on Linux this changes the nice value of the calling thread alone.
        unsafe {
            setpriority(PRIO_PROCESS, 0, NICE);
        }
    }

    #[cfg(test)]
    pub fn current() -> i32 {
        unsafe extern "C" {
            fn getpriority(which: i32, who: u32) -> i32;
        }
        // SAFETY: reads the nice value of the calling thread.
        unsafe { getpriority(PRIO_PROCESS, 0) }
    }
}

#[cfg(not(any(windows, target_os = "linux")))]
mod imp {
    pub fn lower() {}
}

#[cfg(all(test, target_os = "linux"))]
include!("prio.tests.rs");
