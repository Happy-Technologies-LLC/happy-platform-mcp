//! HAP-3509 (GitHub #102): a line on stdin that is not JSON gets a JSON-RPC
//! `-32700` reply with a null id, and the server keeps serving later lines.
//! (6.2.0 and rmcp's own stdio transport drop such a line without a reply.)

use std::sync::{Arc, LazyLock};
use std::time::Duration;

use hpm_protocol::McpHandler;
use hpm_tools::dispatcher::{Dispatcher, RequiredPropertiesValidator, Services};
use hpm_tools::registration::ToolRegistry;
use hpm_tools::single_user::{
    AllowAll, LocalOnlyCredentials, PassThrough, StderrAudit, UnloadedClassification,
};
use hpm_types::context::{AdmissionKey, TrustedRoot};
use hpm_types::operation::ScriptOperandGuard;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const WITHIN: Duration = Duration::from_secs(5);
const PARSE_ERROR: &str =
    r#"{"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}"#;

static KEY: LazyLock<AdmissionKey> =
    LazyLock::new(|| AdmissionKey::mint().expect("first mint in this process"));

fn handler() -> McpHandler {
    let services = Services {
        validator: Arc::new(RequiredPropertiesValidator),
        classification: Arc::new(UnloadedClassification),
        policy: Arc::new(AllowAll),
        protector: Arc::new(PassThrough),
        credentials: Arc::new(LocalOnlyCredentials),
        audit: Arc::new(StderrAudit),
        script_guard: ScriptOperandGuard {
            shared_account: false,
        },
        usage: None,
    };
    let dispatcher = Arc::new(Dispatcher::new(
        ToolRegistry::new().expect("registry"),
        services,
        *KEY,
    ));
    McpHandler::builder(TrustedRoot::single_user_stdio(), dispatcher).build()
}

/// Feeds `input` to a served handler, closes stdin, and returns every stdout line.
async fn run(input: &str) -> Vec<String> {
    let (client, server) = tokio::io::duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server);
    let serve = tokio::spawn(hpm_protocol::stdio::serve_io(
        handler(),
        server_read,
        server_write,
    ));
    let (mut read, mut write) = tokio::io::split(client);
    write.write_all(input.as_bytes()).await.expect("write");
    write.shutdown().await.expect("eof");
    let mut out = String::new();
    tokio::time::timeout(WITHIN, read.read_to_string(&mut out))
        .await
        .expect("server ends at EOF")
        .expect("read");
    serve.await.expect("join").expect("serve");
    out.lines().map(str::to_owned).collect()
}

fn init() -> String {
    json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{
        "protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}})
    .to_string()
}

#[tokio::test]
async fn malformed_line_gets_parse_error_and_server_keeps_serving() {
    let ping = r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#;
    let lines = run(&format!("this is not json\n{}\n{ping}\n", init())).await;
    assert_eq!(lines.len(), 3, "{lines:?}");
    assert_eq!(lines[0], PARSE_ERROR);
    let init_reply: Value = serde_json::from_str(&lines[1]).expect("json");
    assert_eq!(init_reply["id"], 1);
    assert!(
        init_reply["result"]["serverInfo"].is_object(),
        "{init_reply}"
    );
    let ping_reply: Value = serde_json::from_str(&lines[2]).expect("json");
    assert_eq!(
        (&ping_reply["id"], &ping_reply["result"]),
        (&json!(2), &json!({}))
    );
}

#[tokio::test]
async fn each_bad_line_is_answered_and_blank_or_valid_lines_are_not() {
    // A truncated request, a bare word, a blank line (ignored by rmcp), a valid
    // request: exactly two parse errors, then the ping answer.
    let lines = run(&format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":9\n\n{}\nbad\n{{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"ping\"}}\n",
        init()
    ))
    .await;
    let parse_errors = lines.iter().filter(|l| *l == PARSE_ERROR).count();
    assert_eq!(parse_errors, 2, "{lines:?}");
    assert_eq!(lines.len(), 4, "{lines:?}");
}

#[tokio::test]
async fn bom_prefixed_json_is_not_a_parse_error() {
    // rmcp skips a UTF-8 BOM, so such a line is valid input, not a parse error.
    let lines = run(&format!("\u{feff}{}\n", init())).await;
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(!lines.contains(&PARSE_ERROR.to_owned()), "{lines:?}");
}

#[tokio::test]
async fn failed_initialize_ends_both_pumps_and_releases_the_client_stream() {
    // A notification before `initialize` makes the service fail to start while
    // the client's input stays open. serve_io must not leave its pumps holding the
    // client's output stream: the client sees EOF.
    let (client, server) = tokio::io::duplex(1 << 16);
    let (server_read, server_write) = tokio::io::split(server);
    let serve = tokio::spawn(hpm_protocol::stdio::serve_io(
        handler(),
        server_read,
        server_write,
    ));
    let (mut read, mut write) = tokio::io::split(client);
    write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .expect("write");
    let result = tokio::time::timeout(WITHIN, serve)
        .await
        .expect("serve_io returns")
        .expect("join");
    assert!(result.is_err(), "initialize must fail");
    let mut out = String::new();
    tokio::time::timeout(WITHIN, read.read_to_string(&mut out))
        .await
        .expect("client output stream is closed after the failure")
        .expect("read");
    drop(write);
}
