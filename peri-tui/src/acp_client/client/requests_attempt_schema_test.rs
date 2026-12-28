use super::AcpTuiClient;
use peri_acp::transport::AcpTransport;
use peri_acp::transport::mpsc::mpsc_transport_pair;
use peri_acp::transport::types::IncomingMessage;
use serde_json::{Value, json};

#[tokio::test]
#[serial_test::serial]
async fn tui_refuses_missing_or_non_integer_event_schema_echo() {
    for schema in [None, Some(json!(1)), Some(json!("2")), Some(json!(2.0))] {
        let (transport, server) = mpsc_transport_pair();
        let (client, tx, _) = AcpTuiClient::new(transport);
        client.spawn_pump(tx);
        let host = tokio::spawn(async move {
            let Some(IncomingMessage::Request { id, method, params }) = server.recv().await else {
                panic!("预期 initialize");
            };
            assert_eq!(method, "initialize");
            assert_eq!(params["capabilities"]["_meta"]["peri.eventSchema"], 2);
            let mut meta = json!({"peri.extensions":true});
            if let Some(value) = schema {
                meta["peri.eventSchema"] = value;
            }
            let reply: Value = json!({"protocolVersion":2,"capabilities":{"_meta":meta}});
            server.send_response(id, Ok(reply)).await.unwrap();
        });
        let error = client.register_ui_commands(&[]).await.unwrap_err();
        assert_eq!(error.code, -32602);
        assert!(error.message.contains("unsupported_peri_event_schema"));
        assert!(error.message.contains("supported: [2]"));
        client.close();
        host.await.unwrap();
    }
}
