use super::*;

#[test]
fn reconnect_inside_a_wide_character_or_color_sequence() {
    for (prefix, suffix) in [
        (&b"text \xe4"[..], &b"\xb8\xad\x1b[0m"[..]),
        (&b"\x1b[3"[..], &b"1mred\x1b[0m"[..]),
    ] {
        let mut worker = vt100::Parser::default();
        let mut viewer = vt100::Parser::default();
        assert!(project(&mut worker, None, prefix).is_none());
        viewer.process(worker.screen().state_formatted().as_bytes());
        let mut syncing = true;
        let output = project(&mut worker, Some(&mut syncing), suffix).unwrap();
        viewer.process(&output);
        assert_eq!(worker.screen().contents(), viewer.screen().contents());
        assert!(!syncing);
    }
}

#[test]
fn only_one_worker_can_publish_and_only_the_owner_can_clean_up() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::at(tmp.path().join("state")).unwrap();
    let lease = Lease::acquire(&daemon).unwrap().unwrap();
    endpoint::publish(&daemon.record(), 42, [1; 16]).unwrap();
    assert!(Lease::acquire(&daemon).unwrap().is_none());
    assert!(daemon.record().exists());
    drop(lease);
    assert!(!daemon.record().exists());
    assert!(Lease::acquire(&daemon).unwrap().is_some());
}

#[tokio::test]
async fn a_different_key_is_rejected_before_any_commands_or_screen_data() {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let worker = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        handshake(stream, [7; 16], 1).await.is_err()
    });
    let mut client = TcpStream::connect(addr).await.unwrap();
    assert!(endpoint::authenticate(&mut client, [8; 16], false)
        .await
        .is_err());
    assert!(worker.await.unwrap());
    assert_eq!(client.read(&mut [0]).await.unwrap(), 0);
}

#[tokio::test]
async fn delayed_attach_cannot_evict_a_newer_connection() {
    use std::os::unix::fs::PermissionsExt;
    use tokio::time::sleep;
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::at(tmp.path().join("state")).unwrap();
    let fixture = tmp.path().join("terminal");
    fs::write(
        &fixture,
        "#!/bin/sh\ntrap 'exit 0' TERM\nprintf '\\033[?1049hready'\nwhile read -r line; do echo \"$line\"; done\n",
    ).unwrap();
    fs::set_permissions(&fixture, fs::Permissions::from_mode(0o700)).unwrap();
    let owner = daemon.clone();
    let task = tokio::spawn(async move { owner.serve(&fixture).await });
    timeout(Duration::from_secs(5), async {
        while !daemon.record().exists() {
            assert!(!task.is_finished(), "worker exited before first frame");
            sleep(Duration::from_millis(10)).await;
        }
        let mut old = daemon.connect().await.unwrap();
        old.write_u8(ATTACH).await.unwrap();
        let mut new = daemon.connect().await.unwrap();
        new.write_u8(ATTACH).await.unwrap();
        let size = Size::new(120, 36).unwrap();
        size.write(&mut new).await.unwrap();
        assert_eq!(new.read_u8().await.unwrap(), ATTACH);
        size.write(&mut old).await.unwrap();
        assert_eq!(old.read(&mut [0; 1]).await.unwrap(), 0);
        assert!(daemon.status().await.unwrap().unwrap().attached);
        let mut buf = [0; 1024];
        let n = new.read(&mut buf).await.unwrap();
        assert!(String::from_utf8_lossy(&buf[..n]).contains("ready"));
        daemon.stop().await.unwrap();
        task.await.unwrap().unwrap();
        assert!(daemon.status().await.unwrap().is_none());
    })
    .await
    .unwrap();
}
