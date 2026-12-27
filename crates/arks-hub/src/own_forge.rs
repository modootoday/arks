//! A forge API for tests, on a port that is its own.

use crate::serve::ForgeListenRebindSlot;
use std::net::{IpAddr, SocketAddr, TcpListener};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

pub(crate) type Running = (Arc<AtomicBool>, JoinHandle<Result<(), String>>);

pub(crate) fn free_port() -> u16 {
    TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map(|a| a.port())
        .unwrap()
}

/// Starts `serve(address, slot)`, where `slot` is its `rebind_desired`; its port. Another
/// program can take a free port before the server binds it. Then, and only then, the server is
/// started again on another one.
///
/// A connect does not tell whose port it is. The slot does: only a server that has its port
/// empties it, and the address that it finds there is the one it has.
pub(crate) fn start(
    ip: IpAddr,
    serve: impl Fn(SocketAddr, ForgeListenRebindSlot) -> Running,
) -> (u16, Running) {
    for _ in 0..5 {
        let address = SocketAddr::new(ip, free_port());
        let slot: ForgeListenRebindSlot = Arc::new(Mutex::new(Some(address)));
        let (stop, handle) = serve(address, slot.clone());
        let end = Instant::now() + Duration::from_secs(20);
        while slot.lock().unwrap().is_some() && !handle.is_finished() {
            assert!(Instant::now() < end, "the forge API does not listen");
            thread::sleep(Duration::from_millis(10));
        }
        if slot.lock().unwrap().is_none() {
            return (address.port(), (stop, handle));
        }
        let why = handle.join().unwrap().unwrap_err();
        // Windows words the reason in the language of the system.
        let is_lost = why.contains("Address already in use") || why.contains("(os error 10048)");
        assert!(is_lost, "{why}");
    }
    panic!("the forge API lost its port 5 times");
}

/// Between the look at the port and the start another program takes it.
#[test]
fn a_forge_that_loses_its_port_gets_a_new_one() {
    let dir = std::env::temp_dir().join(format!("arks-hub-own-forge-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let other = Mutex::new(None);
    let (port, (stop, handle)) = start([127, 0, 0, 1].into(), |listen, slot| {
        let mut other = other.lock().unwrap();
        other.get_or_insert_with(|| TcpListener::bind(listen).unwrap());
        crate::serve::spawn_forge_api(crate::serve::ForgeServeOptions {
            listen,
            data_dir: dir.clone(),
            rebind_desired: Some(slot),
            ..Default::default()
        })
        .unwrap()
    });
    let taken = other.lock().unwrap().take().unwrap();
    assert_ne!(taken.local_addr().unwrap().port(), port);
    stop.store(true, std::sync::atomic::Ordering::SeqCst);
    handle.join().unwrap().unwrap();
    let _ = std::fs::remove_dir_all(&dir);
}
