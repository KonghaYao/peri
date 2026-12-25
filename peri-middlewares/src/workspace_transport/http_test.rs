use super::*;
use tokio::sync::mpsc;

#[tokio::test]
async fn split_sse_and_legacy_json_have_identical_terminal_semantics() {
    let cases = [
        r#"{"type":"init","text":"cmd-1"}"#,
        r#"{"type":"stdout","text":"中文\n"}"#,
        r#"{"type":"stderr","text":"warn"}"#,
        r#"{"type":"error","error":{"ename":"CommandExecError","exit_code":7}}"#,
    ];
    for prefix in ["", "data: "] {
        for delimiter in ["\n\n", "\r\n\r\n"] {
            let wire = cases
                .iter()
                .map(|event| format!("{prefix}{event}{delimiter}"))
                .collect::<String>();
            for size in [1, 3, 1024] {
                let (tx, mut rx) = mpsc::channel(4);
                let mut decoder = Decoder::default();
                for chunk in wire.as_bytes().chunks(size) {
                    decoder.feed(chunk, &tx).await.unwrap();
                }
                assert_eq!(decoder.finish().unwrap(), 7);
                assert!(
                    matches!(rx.try_recv(), Ok(Ok(ExecEvent::Stdout(bytes))) if bytes == "中文\n".as_bytes())
                );
                assert!(
                    matches!(rx.try_recv(), Ok(Ok(ExecEvent::Stderr(bytes))) if bytes == b"warn")
                );
            }
        }
    }
}

#[tokio::test]
async fn invalid_or_ambiguous_terminal_is_never_success() {
    let (tx, _rx) = mpsc::channel(8);
    for wire in [
        "{\"type\":\"execution_complete\"}\n\n",
        "{\"type\":\"execution_complete\",\"exit_code\":0}\n\n{\"type\":\"error\"}\n\n",
        "{\"type\":\"error\",\"error\":{\"ename\":\"CommandTimeout\",\"exit_code\":-1}}\n\n",
        "{\"type\":\"execution_complete\",\"exit_code\":0}\n\ntruncated",
        "{\"type\":\"stdout\",\"text\":\"out\"}\n\n",
        "{\"type\":\"error\",\"error\":{\"ename\":\"CommandExecError\"}}\n\n",
        "{\"type\":\"execution_complete\",\"exit_code\":0}",
    ] {
        let mut decoder = Decoder::default();
        assert!(
            decoder
                .feed(wire.as_bytes(), &tx)
                .await
                .and_then(|_| decoder.finish())
                .is_err(),
            "{wire:?}"
        );
    }
}

#[test]
fn restrict_http_destinations_and_preserve_service_prefix() {
    let target = |url: &str| ExecutionTarget {
        kind: "http".into(),
        protocol: Some("opensandbox-execd".into()),
        base_url: Some(url.into()),
        ..Default::default()
    };
    for raw in [
        "http://remote.invalid",
        "https://user@fixture.invalid",
        "https://fixture.invalid?token=x",
        "file:///tmp",
    ] {
        assert!(Execd::new(&target(raw)).is_err());
    }
    let endpoint = Execd::new(&target("https://fixture.invalid/sandbox/1/")).unwrap();
    assert_eq!(
        endpoint.endpoint.as_str(),
        "https://fixture.invalid/sandbox/1/command"
    );
}

#[tokio::test]
async fn foreground_http_round_trip() -> Result<()> {
    use crate::workspace_transport::prepare;
    use futures::StreamExt;
    use peri_acp_types::workspace_execution::BashRequest;
    use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
    use tokio_util::sync::CancellationToken;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let target = ExecutionTarget {
        kind: "http".into(),
        protocol: Some("opensandbox-execd".into()),
        base_url: Some(format!("http://{}/env/", listener.local_addr()?)),
        root: "/srv".into(),
        start_dir: "project".into(),
        ..Default::default()
    };
    let server = tokio::spawn(async move {
        for out in ["/srv\n/srv/project\n", "result"] {
            let (socket, _) = listener.accept().await.unwrap();
            let mut reader = BufReader::new(socket);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line, "POST /env/command HTTP/1.1\r\n");
            let mut length = None;
            loop {
                line.clear();
                assert!(reader.read_line(&mut line).await.unwrap() > 0);
                if line == "\r\n" {
                    break;
                }
                if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = Some(value.trim().parse::<usize>().unwrap());
                }
            }
            let mut raw = vec![0; length.unwrap()];
            reader.read_exact(&mut raw).await.unwrap();
            let body = serde_json::from_slice::<serde_json::Value>(&raw).unwrap();
            assert_eq!(body["background"], false);
            assert!(body["command"]
                .as_str()
                .unwrap()
                .contains("bash --noprofile"));
            assert!(body["command"].as_str().unwrap().contains("project"));
            assert!(body["timeout"].is_number());
            let frame = json!({"type":"stdout","text":out});
            let response = format!("HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Type: text/event-stream\r\n\r\ndata: {frame}\n\ndata: {{\"type\":\"execution_complete\",\"exit_code\":0}}\n\n");
            reader
                .get_mut()
                .write_all(response.as_bytes())
                .await
                .unwrap();
        }
    });
    let prepared = prepare(&target, CancellationToken::new()).await?;
    assert_eq!(prepared.cwd, "/srv/project");
    let mut output = prepared
        .transport
        .exec(
            BashRequest {
                script: "printf result".into(),
                cwd: None,
                timeout: Some(Duration::from_secs(5)),
            },
            CancellationToken::new(),
        )
        .await?;
    assert!(
        matches!(output.next().await, Some(Ok(ExecEvent::Stdout(bytes))) if bytes == b"result")
    );
    assert!(matches!(output.next().await, Some(Ok(ExecEvent::Exit(0)))));
    assert!(output.next().await.is_none());
    server.await?;
    Ok(())
}
