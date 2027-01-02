use std::os::unix::fs::{symlink, PermissionsExt};

use super::*;
use crate::protocol::Size;

#[test]
fn private_state_rejects_symlinks_and_shared_directories() {
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("owner");
    let daemon = Daemon::at(path.clone()).unwrap();
    assert!(daemon.record().starts_with(&path));
    let link = tmp.path().join("alias");
    symlink(&path, &link).unwrap();
    assert!(Daemon::at(link).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(Daemon::at(path).is_err());
}

#[tokio::test]
async fn no_listener_is_not_a_session_and_resume_never_launches_one() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::at(tmp.path().join("owner")).unwrap();
    assert_eq!(daemon.status().await.unwrap(), None);
    assert!(daemon.attach().await.is_err());
    assert!(daemon.stop().await.is_err());
    assert!(!daemon.record().exists());
}

#[tokio::test]
async fn malformed_sizes_are_not_allocated() {
    for (cols, rows) in [(0, 30), (80, 0), (80, 513), (1025, 1), (65535, 65535)] {
        assert!(Size::new(cols, rows).is_err());
    }
    let size = Size::new(160, 50).unwrap();
    let mut bytes = Vec::new();
    size.write(&mut bytes).await.unwrap();
    assert_eq!(Size::read(&mut &bytes[..]).await.unwrap(), size);
}

#[tokio::test]
async fn invalid_status_reply_does_not_trigger_a_new_worker() {
    let tmp = tempfile::tempdir().unwrap();
    let daemon = Daemon::at(tmp.path().join("state")).unwrap();
    let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
        .await
        .unwrap();
    let key = uuid::Uuid::new_v4().into_bytes();
    endpoint::publish(&daemon.record(), listener.local_addr().unwrap().port(), key).unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        endpoint::authenticate(&mut stream, key, true)
            .await
            .unwrap();
        assert_eq!(stream.read_u8().await.unwrap(), STATUS);
        stream.write_all(b"broken").await.unwrap();
    });
    let error = daemon.start(Path::new("not-a-binary")).await.unwrap_err();
    assert!(error.downcast_ref::<serde_json::Error>().is_some());
    server.await.unwrap();
}
