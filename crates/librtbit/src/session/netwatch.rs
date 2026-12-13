//! Link and address change events for the kill switch.
//!
//! On Linux this subscribes to the rtnetlink link and address multicast
//! groups. Messages are only used as a wake-up: the watcher re-reads the
//! interface table itself, so nothing here parses netlink. Other platforms
//! have no event source and rely on the watcher's periodic check.

#[cfg(target_os = "linux")]
mod imp {
    use std::os::fd::{AsRawFd, OwnedFd};

    use anyhow::Context;
    use nix::sys::socket::{
        AddressFamily, NetlinkAddr, SockFlag, SockProtocol, SockType, bind, socket,
    };
    use tokio::io::{Interest, unix::AsyncFd};

    const RTMGRP_LINK: u32 = 0x1;
    const RTMGRP_IPV4_IFADDR: u32 = 0x10;
    const RTMGRP_IPV6_IFADDR: u32 = 0x100;

    pub(crate) struct LinkEvents {
        fd: AsyncFd<OwnedFd>,
    }

    impl LinkEvents {
        pub(crate) fn open() -> anyhow::Result<Self> {
            let fd = socket(
                AddressFamily::Netlink,
                SockType::Raw,
                SockFlag::SOCK_NONBLOCK | SockFlag::SOCK_CLOEXEC,
                SockProtocol::NetlinkRoute,
            )
            .context("netlink socket")?;
            let addr = NetlinkAddr::new(0, RTMGRP_LINK | RTMGRP_IPV4_IFADDR | RTMGRP_IPV6_IFADDR);
            bind(fd.as_raw_fd(), &addr).context("netlink bind")?;
            // SAFETY: the fd is an OwnedFd this AsyncFd takes ownership of;
            // nothing else holds or closes it while it is registered.
            let fd = unsafe { AsyncFd::register_with_interest(fd, Interest::READABLE) }
                .context("netlink AsyncFd")?;
            Ok(Self { fd })
        }

        /// Wait for at least one link or address message and drain the queue.
        pub(crate) async fn next(&mut self) {
            let mut buf = [0u8; 8192];
            loop {
                let Ok(mut guard) = self.fd.readable().await else {
                    return std::future::pending().await;
                };
                let mut got = false;
                loop {
                    // SAFETY: buf is valid for writes of buf.len() bytes and
                    // the fd is a live, non-blocking netlink socket.
                    let n = unsafe {
                        nix::libc::recv(
                            self.fd.get_ref().as_raw_fd(),
                            buf.as_mut_ptr().cast(),
                            buf.len(),
                            0,
                        )
                    };
                    if n > 0 {
                        got = true;
                        continue;
                    }
                    // EAGAIN (drained), ENOBUFS (overrun: we re-read the
                    // table anyway) or EOF.
                    guard.clear_ready();
                    break;
                }
                if got {
                    return;
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
mod imp {
    pub(crate) struct LinkEvents;

    impl LinkEvents {
        pub(crate) fn open() -> anyhow::Result<Self> {
            anyhow::bail!("link events are only implemented on Linux")
        }

        pub(crate) async fn next(&mut self) {
            std::future::pending().await
        }
    }
}

pub(crate) use imp::LinkEvents;
