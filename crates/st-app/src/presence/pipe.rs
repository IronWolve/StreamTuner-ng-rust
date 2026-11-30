//! The Windows named pipe behind `timed::Pipe`. An empty pipe is never read: the number of waiting bytes is asked
//! first, because a non-blocking read of nothing is reported the same way as the end of the pipe.

use super::timed::{Pipe, Timed};
use std::fs::{File, OpenOptions};
use std::io::{Error, Read, Result, Write};
use std::os::windows::io::AsRawHandle;
use std::time::Duration;
use windows_sys::Win32::System::Pipes::{PeekNamedPipe, SetNamedPipeHandleState, PIPE_NOWAIT};

pub(crate) struct NamedPipe(File);

pub(crate) fn open(name: &str, limit: Duration) -> Result<Timed<NamedPipe>> {
    let file = OpenOptions::new().read(true).write(true).open(name)?;
    // so that a write to a full pipe returns instead of waiting; byte mode matches the framing
    // SAFETY: the handle is this client's own open pipe, and the mode outlives the call
    let ok = unsafe { SetNamedPipeHandleState(file.as_raw_handle(), &PIPE_NOWAIT, std::ptr::null(), std::ptr::null()) };
    if ok == 0 {
        return Err(Error::last_os_error());
    }
    Ok(Timed::new(NamedPipe(file), limit))
}

impl Pipe for NamedPipe {
    fn waiting(&mut self) -> Result<usize> {
        let mut available = 0u32;
        // SAFETY: nothing is copied (no buffer), and `available` is a valid place for the count
        let ok = unsafe { PeekNamedPipe(self.0.as_raw_handle(), std::ptr::null_mut(), 0, std::ptr::null_mut(), &mut available, std::ptr::null_mut()) };
        if ok == 0 {
            return Err(Error::last_os_error());
        }
        Ok(available as usize)
    }

    fn take(&mut self, buf: &mut [u8]) -> Result<usize> {
        self.0.read(buf)
    }

    fn give(&mut self, buf: &[u8]) -> Result<usize> {
        self.0.write(buf)
    }
}
