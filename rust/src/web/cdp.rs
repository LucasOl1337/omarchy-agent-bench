use anyhow::{Result, anyhow, bail};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use std::time::Duration;
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async_with_config, tungstenite::Message,
};

#[derive(Debug, PartialEq)]
pub(crate) enum CdpFrameOutcome {
    /// Non-matching event, malformed JSON, or response for another request id.
    Ignore,
    /// Matched response containing either the `result` payload or a protocol error.
    Matched(Result<Value, String>),
}

/// Pure CDP JSON frame decoder for a given request `expected_id`.
/// Moves `result` out of the parsed object without cloning large AX trees or PNG payloads.
pub(crate) fn parse_cdp_response(text: &str, expected_id: u64) -> CdpFrameOutcome {
    let Ok(mut val) = serde_json::from_str::<Value>(text) else {
        return CdpFrameOutcome::Ignore;
    };
    if val.get("id").and_then(|v| v.as_u64()) != Some(expected_id) {
        return CdpFrameOutcome::Ignore;
    }
    if let Some(err) = val.get("error") {
        let msg = err
            .get("message")
            .and_then(|v| v.as_str())
            .unwrap_or("unknown");
        return CdpFrameOutcome::Matched(Err(format!("cdp_error: {msg}")));
    }
    let result = val
        .as_object_mut()
        .and_then(|o| o.remove("result"))
        .unwrap_or_else(|| json!({}));
    CdpFrameOutcome::Matched(Ok(result))
}

/// Validate that a CDP WebSocket URL strictly targets `ws://127.0.0.1`.
pub(crate) fn validate_cdp_ws_url(ws_url: &str) -> Result<()> {
    let parsed = url::Url::parse(ws_url)?;
    if parsed.scheme() != "ws" || parsed.host_str() != Some("127.0.0.1") {
        bail!("endpoint_invalid: permitido apenas ws://127.0.0.1");
    }
    Ok(())
}

pub struct CdpClient {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    seq: u64,
}

impl CdpClient {
    pub async fn connect(ws_url: &str) -> Result<Self> {
        validate_cdp_ws_url(ws_url)?;
        let (ws, _) = tokio::time::timeout(
            Duration::from_secs(10),
            connect_async_with_config(ws_url, None, true),
        )
        .await
        .map_err(|_| anyhow!("cdp_connect_timeout"))??;
        Ok(Self { ws, seq: 0 })
    }

    pub async fn call(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) -> Result<Value> {
        self.call_timeout(method, params, session_id, Duration::from_secs(15))
            .await
    }

    pub async fn call_timeout(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
        timeout: Duration,
    ) -> Result<Value> {
        self.seq += 1;
        let id = self.seq;
        let mut msg = json!({
            "id": id,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            msg["sessionId"] = json!(sid);
        }
        self.ws.send(Message::Text(msg.to_string().into())).await?;

        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                bail!("cdp_timeout: {method} excedeu prazo; reconcilie a página antes de repetir");
            }
            let frame = tokio::time::timeout(remaining, self.ws.next())
                .await
                .map_err(|_| anyhow!("cdp_timeout: {method} sem resposta"))?;
            let Some(item) = frame else {
                bail!("cdp_disconnected: conexão CDP encerrada durante {method}");
            };
            let msg = item?;
            let text = match msg {
                Message::Text(t) => t,
                Message::Close(_) => bail!("cdp_closed: navegador fechou conexão CDP"),
                _ => continue,
            };
            match parse_cdp_response(&text, id) {
                CdpFrameOutcome::Ignore => continue,
                CdpFrameOutcome::Matched(Ok(result)) => return Ok(result),
                CdpFrameOutcome::Matched(Err(err_msg)) => bail!("{err_msg}"),
            }
        }
    }

    pub async fn attach(&mut self, target_id: &str) -> Result<String> {
        let res = self
            .call(
                "Target.attachToTarget",
                json!({ "targetId": target_id, "flatten": true }),
                None,
            )
            .await?;
        res.get("sessionId")
            .and_then(|v| v.as_str())
            .map(str::to_string)
            .ok_or_else(|| anyhow!("cdp_error: Target.attachToTarget sem sessionId"))
    }

    pub async fn fire_and_forget(
        &mut self,
        method: &str,
        params: Value,
        session_id: Option<&str>,
    ) {
        self.seq += 1;
        let mut msg = json!({
            "id": self.seq,
            "method": method,
            "params": params,
        });
        if let Some(sid) = session_id {
            msg["sessionId"] = json!(sid);
        }
        let _ = self.ws.send(Message::Text(msg.to_string().into())).await;
    }

    pub async fn close(mut self) {
        let _ = self.ws.close(None).await;
    }
}
