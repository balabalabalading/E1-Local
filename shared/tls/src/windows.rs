//! A Winsock shutdown on a control handle need not wake an outstanding
//! blocking recv. Wait for readability in bounded slices, sharing the stop
//! flag with every control handle. There is exactly one transport reader.
use socket2::Socket;
use std::io::{self, Read, Write};
use std::net::Shutdown;
use std::os::windows::io::AsRawSocket;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};
use windows_sys::Win32::Networking::WinSock::{FD_SET, TIMEVAL, WSAGetLastError, select};

#[derive(Debug)]
pub struct TransportSocket {
    socket: Arc<Socket>,
    read_closed: Arc<AtomicBool>,
}

impl From<Socket> for TransportSocket {
    fn from(socket: Socket) -> Self {
        Self {
            socket: Arc::new(socket),
            read_closed: Arc::new(AtomicBool::new(false)),
        }
    }
}

impl std::ops::Deref for TransportSocket {
    type Target = Socket;
    fn deref(&self) -> &Socket {
        &self.socket
    }
}

impl TransportSocket {
    pub fn try_clone(&self) -> io::Result<Self> {
        Ok(Self {
            socket: self.socket.clone(),
            read_closed: self.read_closed.clone(),
        })
    }

    pub fn shutdown(&self, how: Shutdown) -> io::Result<()> {
        if how != Shutdown::Write {
            self.read_closed.store(true, Ordering::Release);
        }
        self.socket.shutdown(how)
    }

    fn wait_for_data(&self) -> io::Result<()> {
        let start = Instant::now();
        let timeout = self.socket.read_timeout()?;
        let slice = Duration::from_millis(40);
        loop {
            if self.read_closed.load(Ordering::Acquire) {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            let left = timeout.map_or(slice, |limit| limit.saturating_sub(start.elapsed()));
            if left.is_zero() {
                return Err(io::ErrorKind::TimedOut.into());
            }
            let wait = TIMEVAL {
                tv_sec: 0,
                tv_usec: left.min(slice).as_micros().max(1) as i32,
            };
            let mut readers = FD_SET {
                fd_count: 1,
                ..Default::default()
            };
            readers.fd_array[0] = self.socket.as_raw_socket() as _;
            // SAFETY: the only socket stays alive through this call. Both
            // structures are stack-owned and WinSock does not retain them.
            let ready = unsafe {
                select(
                    0,
                    &mut readers,
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    &wait,
                )
            };
            if ready < 0 {
                // SAFETY: read this thread's WinSock error immediately.
                return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
            }
            if ready > 0 && !self.read_closed.load(Ordering::Acquire) {
                return Ok(());
            }
        }
    }
}

impl Read for TransportSocket {
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        self.wait_for_data()?;
        self.socket.as_ref().read(output)
    }
}

impl Write for TransportSocket {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        self.socket.as_ref().write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.socket.as_ref().flush()
    }
}
