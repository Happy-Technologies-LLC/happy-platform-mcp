//! Single-user stdio transport. The root must be `TrustedRoot::single_user_stdio()`.
//! C10: stdout carries only JSON-RPC; the service ends cleanly on stdin EOF.

use std::sync::Arc;

use rmcp::ServiceExt;
use rmcp::transport::async_rw::DEFAULT_MAX_LINE_LENGTH;
use serde_json::error::Category;
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::Mutex;

use crate::handler::McpHandler;

#[derive(Debug, thiserror::Error)]
pub enum StdioError {
    #[error("stdio initialization failed: {0}")]
    Init(String),
    #[error("stdio service failed: {0}")]
    Service(String),
}

/// Serves MCP over stdin/stdout until the client disconnects. Build the handler
/// with its registry (`McpHandler::builder(..).registry(..)`), or every
/// instance-bound tool fails with no instance.
pub async fn serve_handler(handler: McpHandler) -> Result<(), StdioError> {
    serve_io(handler, tokio::io::stdin(), tokio::io::stdout()).await
}

/// Same as [`serve_handler`] over any byte stream pair (tests, embedding).
pub async fn serve_io<R, W>(handler: McpHandler, read: R, write: W) -> Result<(), StdioError>
where
    R: AsyncRead + Send + Unpin + 'static,
    W: AsyncWrite + Send + Unpin + 'static,
{
    // #102: rmcp drops a line that is not JSON without replying (its
    // `AsyncRwTransport::receive` ignores `serde_json` syntax errors, rmcp
    // issue #938). JSON-RPC 2.0 wants `-32700` with a null id, so the service
    // talks to an in-memory pipe and `pump_in` / `pump_out` sit between that
    // pipe and the real streams, answering the bad lines themselves.
    let (service_end, pipe_end) = tokio::io::duplex(PIPE_BUFFER);
    let (pipe_read, pipe_write) = tokio::io::split(pipe_end);
    let out = Arc::new(Mutex::new(write));
    let pump_in = tokio::spawn(pump_in(read, pipe_write, out.clone()));
    let pump_out = tokio::spawn(pump_out(pipe_read, out));
    let running = match handler.serve(service_end).await {
        Ok(running) => running,
        Err(e) => {
            // No service to talk to: the input pump must not outlive this call
            // (it holds the client's output stream open). The reply pump ends by
            // itself once the dropped service end reads as EOF, after it has
            // written every reply the service already produced (a pre-init ping).
            pump_in.abort();
            let _ = pump_out.await;
            return Err(StdioError::Init(e.to_string()));
        }
    };
    let result = running
        .waiting()
        .await
        .map(|_| ())
        .map_err(|e| StdioError::Service(e.to_string()));
    // The service closed its end: the reply pump drains what is left and ends.
    // The input pump may still be parked on a read that never completes.
    pump_in.abort();
    let _ = pump_out.await;
    result
}

/// What the client gets for a line that is not JSON (JSON-RPC 2.0 section 5.1).
const PARSE_ERROR_LINE: &[u8] =
    b"{\"jsonrpc\":\"2.0\",\"id\":null,\"error\":{\"code\":-32700,\"message\":\"Parse error\"}}\n";
/// Same cap as rmcp's own line reader (`DEFAULT_MAX_LINE_LENGTH`).
const MAX_LINE: usize = DEFAULT_MAX_LINE_LENGTH;
const PIPE_BUFFER: usize = 64 * 1024;
/// UTF-8 byte order mark; rmcp skips it, so it is not a syntax error here either.
const UTF8_BOM: &[u8] = b"\xEF\xBB\xBF";

/// Client lines to the service. A complete line that is not valid JSON gets
/// the `-32700` reply and is not forwarded; everything else (blank lines,
/// valid JSON of any shape, an oversized line, a final unterminated fragment)
/// goes through untouched for rmcp to handle as before.
async fn pump_in<R, W, O>(read: R, mut to_service: W, out: Arc<Mutex<O>>)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
    O: AsyncWrite + Unpin,
{
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    loop {
        line.clear();
        let Ok(n) = (&mut read)
            .take(MAX_LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .await
        else {
            break;
        };
        if n == 0 {
            break;
        }
        let terminated = line.last() == Some(&b'\n');
        if !terminated && line.len() > MAX_LINE {
            // rmcp discards an oversized line; skip the rest of it here too.
            eprintln!("Incoming line longer than {MAX_LINE} bytes, discarding it");
            let mut sink = Vec::new();
            loop {
                sink.clear();
                match (&mut read)
                    .take(PIPE_BUFFER as u64)
                    .read_until(b'\n', &mut sink)
                    .await
                {
                    Ok(n) if n > 0 && sink.last() != Some(&b'\n') => {}
                    _ => break,
                }
            }
            continue;
        }
        if terminated && is_syntax_error(&line) {
            let mut w = out.lock().await;
            if w.write_all(PARSE_ERROR_LINE).await.is_err() || w.flush().await.is_err() {
                break;
            }
            continue;
        }
        if to_service.write_all(&line).await.is_err() {
            return;
        }
    }
    // EOF on the client side: let the service see it.
    let _ = to_service.shutdown().await;
}

fn is_syntax_error(line: &[u8]) -> bool {
    let body = line.strip_prefix(UTF8_BOM).unwrap_or(line);
    if body.iter().all(u8::is_ascii_whitespace) {
        return false; // blank line, skipped by rmcp
    }
    matches!(
        serde_json::from_slice::<serde_json::Value>(body),
        Err(e) if matches!(e.classify(), Category::Syntax | Category::Eof)
    )
}

/// Service output to the client, one whole line at a time so a `-32700` reply
/// from `pump_in` can never land inside a response.
async fn pump_out<R, W>(read: R, out: Arc<Mutex<W>>)
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut read = BufReader::new(read);
    let mut line = Vec::new();
    loop {
        line.clear();
        match read.read_until(b'\n', &mut line).await {
            Ok(n) if n > 0 => {}
            _ => break,
        }
        let mut w = out.lock().await;
        if w.write_all(&line).await.is_err() || w.flush().await.is_err() {
            break;
        }
    }
}
