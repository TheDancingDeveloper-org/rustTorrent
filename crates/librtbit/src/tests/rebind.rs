//! Runtime interface rebinding and the kill switch (WI-5566).

use std::{sync::Arc, time::Duration};

use tempfile::TempDir;

use crate::{
    BindLinkState, ListenerMode, ListenerOptions, Session, SessionOptions,
    session::SessionPersistenceConfig,
};

fn opts(persist: Option<&std::path::Path>, bind_device: Option<&str>) -> SessionOptions {
    SessionOptions {
        disable_dht: true,
        disable_dht_persistence: true,
        disable_trackers: true,
        disable_local_service_discovery: true,
        bind_device_name: bind_device.map(str::to_owned),
        persistence: persist.map(|p| SessionPersistenceConfig::Json {
            folder: Some(p.to_owned()),
        }),
        listen: Some(ListenerOptions {
            mode: ListenerMode::TcpOnly,
            listen_addr: "127.0.0.1:0".parse().unwrap(),
            ..Default::default()
        }),
        ..Default::default()
    }
}

async fn wait_for(session: &Session, mut cond: impl FnMut(&Session) -> bool) -> bool {
    for _ in 0..100 {
        if cond(session) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[tokio::test]
async fn rebind_to_address_that_is_not_local_engages_kill_switch_and_unbind_releases_it() {
    let dir = TempDir::new().unwrap();
    let session = Session::new_with_opts(dir.path().to_owned(), opts(None, None))
        .await
        .unwrap();
    let port = session.listen_addr().unwrap().port();
    assert_eq!(session.bind_status().state, BindLinkState::Unbound);
    assert!(!session.bind_status().kill_switch_engaged);

    // 203.0.113.0/24 is TEST-NET-3: never an address of this host.
    let status = session
        .rebind(None, Some("203.0.113.77".parse().unwrap()))
        .await
        .unwrap();
    assert_eq!(status.state, BindLinkState::Down);
    assert!(status.kill_switch_engaged);
    assert!(
        session.listen_addr().is_none(),
        "listener closed while down"
    );
    let err = match session
        .connector
        .connect("127.0.0.1:9".parse().unwrap())
        .await
    {
        Ok(_) => panic!("connected with the kill switch engaged"),
        Err(e) => format!("{e:#}"),
    };
    assert!(err.contains("kill switch"), "{err}");

    // Back to any interface: listener back on the same port, traffic flows.
    let status = session.rebind(None, None).await.unwrap();
    assert_eq!(status.state, BindLinkState::Unbound);
    assert!(!status.kill_switch_engaged);
    assert_eq!(session.listen_addr().unwrap().port(), port);
    tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("listener accepts again");
    session.stop().await;
}

#[tokio::test]
async fn rebind_to_missing_interface_is_refused_and_changes_nothing() {
    let dir = TempDir::new().unwrap();
    let session = Session::new_with_opts(dir.path().to_owned(), opts(None, None))
        .await
        .unwrap();
    let before = session.listen_addr();
    assert!(
        session
            .rebind(Some("rtbit-no-such-if0".into()), None)
            .await
            .is_err()
    );
    assert_eq!(session.bind_device_name(), None);
    assert_eq!(session.listen_addr(), before);
    assert_eq!(session.bind_status().state, BindLinkState::Unbound);
    session.stop().await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn rebind_to_loopback_restarts_listener_and_is_saved() {
    let dir = TempDir::new().unwrap();
    let persist = dir.path().join("persist");
    let session = Session::new_with_opts(dir.path().to_owned(), opts(Some(&persist), None))
        .await
        .unwrap();
    let port = session.listen_addr().unwrap().port();
    let status = match session.rebind(Some("lo".into()), None).await {
        Ok(s) => s,
        Err(e) => {
            // SO_BINDTODEVICE needs CAP_NET_RAW on kernels before 5.7.
            eprintln!("skipping: cannot bind to lo here: {e:#}");
            return;
        }
    };
    assert_eq!(status.state, BindLinkState::Up);
    assert_eq!(session.bind_device_name().as_deref(), Some("lo"));
    assert_eq!(session.listen_addr().unwrap().port(), port);
    assert!(
        wait_for(&session, |_| std::net::TcpStream::connect((
            "127.0.0.1",
            port
        ))
        .is_ok())
        .await
    );
    session.stop().await;
    drop(session);

    // The binding survives a restart and overrides the (absent) flag.
    let session = Session::new_with_opts(dir.path().to_owned(), opts(Some(&persist), None))
        .await
        .unwrap();
    assert_eq!(session.bind_device_name().as_deref(), Some("lo"));
    // Unbinding is saved too, and then wins over a --bind-device flag.
    session.rebind(None, None).await.unwrap();
    session.stop().await;
    drop(session);
    let session = Session::new_with_opts(dir.path().to_owned(), opts(Some(&persist), Some("lo")))
        .await
        .unwrap();
    assert_eq!(session.bind_device_name(), None);
    session.stop().await;
}

/// Kill-switch test in a private network namespace: the session is bound to
/// `ks0`; `other0` is a second interface with a route to the "peer". When
/// `ks0` disappears no packet may leave through `other0`, and traffic must
/// come back once `ks0` returns.
///
/// Needs unprivileged user namespaces (`unshare -rn`). Where they are not
/// allowed (most CI containers) the test logs and passes; run it on a host
/// with `cargo test -p swarmforge kill_switch_netns`.
#[cfg(target_os = "linux")]
#[test]
fn kill_switch_netns_no_packets_on_other_interfaces() {
    const CHILD: &str = "RTBIT_KILL_SWITCH_NETNS_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let exe = std::env::current_exe().unwrap();
        let probe = std::process::Command::new("unshare")
            .args(["-rn", "true"])
            .status();
        if !probe.is_ok_and(|s| s.success()) {
            eprintln!("skipping: unprivileged network namespaces are not available here");
            return;
        }
        let out = std::process::Command::new("unshare")
            .arg("-rn")
            .arg(exe)
            .args([
                "--exact",
                "tests::rebind::kill_switch_netns_no_packets_on_other_interfaces",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(CHILD, "1")
            .output()
            .unwrap();
        let text = format!(
            "{}\n{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
        assert!(out.status.success(), "netns child failed:\n{text}");
        assert!(
            text.contains("KILL_SWITCH_NETNS_OK"),
            "child did not run:\n{text}"
        );
        return;
    }

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .unwrap();
    rt.block_on(netns_child());
    println!("KILL_SWITCH_NETNS_OK");
}

#[cfg(target_os = "linux")]
fn ip(args: &str) {
    let status = std::process::Command::new("ip")
        .args(args.split_whitespace())
        .status()
        .unwrap();
    assert!(status.success(), "ip {args}");
}

#[cfg(target_os = "linux")]
fn tx_packets(dev: &str) -> u64 {
    std::fs::read_to_string(format!("/sys/class/net/{dev}/statistics/tx_packets"))
        .unwrap()
        .trim()
        .parse()
        .unwrap()
}

#[cfg(target_os = "linux")]
fn make_ks0() {
    ip("link add ks0 type dummy");
    ip("link set ks0 addrgenmode none");
    ip("addr add 10.77.0.1/24 dev ks0");
    ip("link set ks0 up");
}

#[cfg(target_os = "linux")]
async fn netns_child() {
    ip("link set lo up");
    // No IPv6 link-local addresses, so the kernel itself sends nothing.
    ip("link add other0 type dummy");
    ip("link set other0 addrgenmode none");
    ip("addr add 10.78.0.1/24 dev other0");
    ip("link set other0 up");
    make_ks0();

    let dir = TempDir::new().unwrap();
    let mut o = opts(None, Some("ks0"));
    o.listen.as_mut().unwrap().listen_addr = "0.0.0.0:0".parse().unwrap();
    let session: Arc<Session> = Session::new_with_opts(dir.path().to_owned(), o)
        .await
        .unwrap();
    assert_eq!(session.bind_status().state, BindLinkState::Up);
    let other_before = tx_packets("other0");

    // A peer reachable only through other0. Bound to ks0, a connect must not
    // leave through other0 even while ks0 is up.
    let peer: std::net::SocketAddr = "10.78.0.2:6881".parse().unwrap();
    let _ = tokio::time::timeout(Duration::from_secs(1), session.connector.connect(peer)).await;

    // ks0 goes away: the kill switch must engage.
    ip("link del ks0");
    assert!(
        wait_for(&session, |s| s.bind_status().kill_switch_engaged).await,
        "kill switch did not engage"
    );
    assert_eq!(session.bind_status().state, BindLinkState::Down);
    for _ in 0..20 {
        match session.connector.connect(peer).await {
            Ok(_) => panic!("connected with the kill switch engaged"),
            Err(e) => assert!(format!("{e:#}").contains("kill switch"), "{e:#}"),
        }
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        tx_packets("other0"),
        other_before,
        "packets left through another interface"
    );

    // ks0 comes back (new ifindex): traffic resumes on it.
    make_ks0();
    assert!(
        wait_for(&session, |s| !s.bind_status().kill_switch_engaged).await,
        "kill switch did not release"
    );
    assert_eq!(session.bind_status().state, BindLinkState::Up);
    assert!(session.listen_addr().is_some(), "listener restarted");
    assert_eq!(tx_packets("other0"), other_before);
    session.stop().await;
}
