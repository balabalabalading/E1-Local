//! Classic Bluetooth stream sockets. This never powers on, advertises, pairs
//! or changes the recorder's Bluetooth adapter. Only TLS peers can issue commands.
#[cfg(target_os = "linux")]
mod linux {
    use super::super::*;
    use socket2::{Domain, Protocol, Socket, Type};
    use std::os::fd::AsRawFd;
    use std::sync::atomic::AtomicUsize;

    // Linux uapi bluetooth/rfcomm.h. One DLC per channel per remote device.
    // Separate channels let KEYS, MIC and control requests coexist.
    #[repr(C)]
    struct Address {
        family: u16,
        device: [u8; 6],
        channel: u8,
        padding: u8,
    }

    fn listen(channel: u8) -> io::Result<Socket> {
        let listener = Socket::new(
            Domain::from(libc::AF_BLUETOOTH),
            Type::STREAM,
            Some(Protocol::from(3)),
        )?;
        listener.set_nonblocking(true)?;
        let addr = Address {
            family: libc::AF_BLUETOOTH as u16,
            device: [0; 6],
            channel,
            padding: 0,
        };
        // SAFETY: addr is the initialized sockaddr_rc ABI, and outlives bind.
        if unsafe {
            libc::bind(
                listener.as_raw_fd(),
                std::ptr::addr_of!(addr).cast(),
                size_of::<Address>() as _,
            )
        } != 0
        {
            return Err(io::Error::last_os_error());
        }
        listener.listen(2)?;
        Ok(listener)
    }

    pub(crate) fn launch(
        config: &Config,
        token: &str,
        state: &Arc<State>,
        identity: Arc<ServerIdentity>,
    ) -> io::Result<thread::JoinHandle<()>> {
        let sockets: Vec<_> = (21..=26).filter_map(|n| listen(n).ok()).collect();
        if sockets.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::AddrInUse,
                "no Bluetooth channels available",
            ));
        }
        let state = state.clone();
        let config = config.clone();
        let key = token.to_owned();
        thread::Builder::new()
            .name("e1-rfcomm".into())
            .spawn(move || {
                let mut fds: Vec<_> = sockets
                    .iter()
                    .map(|s| libc::pollfd {
                        fd: s.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                let active = Arc::new(AtomicUsize::new(0));
                while state.running.load(Ordering::Acquire)
                    && !SHUTDOWN_REQUESTED.load(Ordering::Acquire)
                {
                    // SAFETY: poll borrows the entire buffer exclusively for this call.
                    let ready = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as _, 500) };
                    if ready < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted
                    {
                        break;
                    }
                    if ready <= 0 {
                        continue;
                    }
                    for (p, l) in fds.iter().zip(&sockets) {
                        if p.revents & libc::POLLIN == 0 {
                            continue;
                        }
                        let Ok((client, _)) = l.accept() else {
                            continue;
                        };
                        if active.load(Ordering::Acquire) >= 8 {
                            continue;
                        }
                        let (server, config, token, state, count) = (
                            identity.clone(),
                            config.clone(),
                            key.clone(),
                            state.clone(),
                            active.clone(),
                        );
                        count.fetch_add(1, Ordering::AcqRel);
                        if thread::Builder::new()
                            .name("e1-bt-peer".into())
                            .spawn(move || {
                                handle_secure_link(client, &config, &token, &state, &server, true);
                                count.fetch_sub(1, Ordering::AcqRel);
                            })
                            .is_err()
                        {
                            active.fetch_sub(1, Ordering::AcqRel);
                        }
                    }
                }
            })
    }
}
#[cfg(target_os = "linux")]
pub(crate) use linux::launch;
#[cfg(not(target_os = "linux"))]
pub(crate) fn launch(
    _: &super::Config,
    _: &str,
    _: &std::sync::Arc<super::State>,
    _: std::sync::Arc<super::ServerIdentity>,
) -> std::io::Result<std::thread::JoinHandle<()>> {
    Err(std::io::ErrorKind::Unsupported.into())
}
