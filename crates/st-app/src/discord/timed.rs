//! A pipe used against a deadline: the presence channel on Windows. The system calls sit behind `Pipe`, none of which
//! waits, so the waiting rules are checked on any system.

use std::io::{Error, ErrorKind, Read, Result, Write};
use std::time::{Duration, Instant};

const PAUSE: Duration = Duration::from_millis(20);

pub(crate) trait Pipe: Send {
    /// How many bytes can be read now; an error once the other end is gone and nothing is left.
    fn waiting(&mut self) -> Result<usize>;
    /// Read bytes that `waiting` reported.
    fn take(&mut self, buf: &mut [u8]) -> Result<usize>;
    /// Write as much as there is room for, which may be nothing.
    fn give(&mut self, buf: &[u8]) -> Result<usize>;
}

/// `Read` and `Write` over a `Pipe`; each whole read or write gets `limit`.
pub(crate) struct Timed<P> {
    pipe: P,
    limit: Duration,
}

impl<P: Pipe> Timed<P> {
    pub fn new(pipe: P, limit: Duration) -> Self {
        Timed { pipe, limit }
    }

    /// Try `io` until it moves bytes or fails. Nothing moved means not yet.
    fn until(&mut self, deadline: Instant, mut io: impl FnMut(&mut P) -> Result<usize>) -> Result<usize> {
        loop {
            match io(&mut self.pipe) {
                Ok(0) => {}
                Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                other => return other,
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(Error::new(ErrorKind::TimedOut, "presence pipe timed out"));
            }
            std::thread::sleep(PAUSE.min(deadline - now));
        }
    }

    /// One read, only of bytes that are already there: reading an empty pipe would look like its end.
    fn read_by(&mut self, deadline: Instant, buf: &mut [u8]) -> Result<usize> {
        self.until(deadline, |pipe| match pipe.waiting()? {
            0 => Ok(0),
            there => {
                let n = there.min(buf.len());
                pipe.take(&mut buf[..n])
            }
        })
    }
}

impl<P: Pipe> Read for Timed<P> {
    fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.read_by(Instant::now() + self.limit, buf)
    }

    fn read_exact(&mut self, mut buf: &mut [u8]) -> Result<()> {
        let deadline = Instant::now() + self.limit;
        while !buf.is_empty() {
            let n = self.read_by(deadline, buf)?;
            buf = &mut buf[n..];
        }
        Ok(())
    }
}

impl<P: Pipe> Write for Timed<P> {
    fn write(&mut self, buf: &[u8]) -> Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        self.until(Instant::now() + self.limit, |pipe| pipe.give(buf))
    }

    fn write_all(&mut self, mut buf: &[u8]) -> Result<()> {
        let deadline = Instant::now() + self.limit;
        while !buf.is_empty() {
            let n = self.until(deadline, |pipe| pipe.give(buf))?;
            buf = &buf[n..];
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        Ok(())
    }
}

#[cfg(test)]
include!("timed.tests.rs");
