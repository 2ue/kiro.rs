//! P2-2 进程总线协议（HTTP/1.1 over UDS + chunked NDJSON 流）与网关侧客户端。
//!
//! 网关 → 槽位容器内 slot-daemon：`/internal/v1/hello`、`/health`、`/chat`。
//! 每个请求带 `Authorization: Bearer <slot token>`；响应体是 chunked 承载的 NDJSON
//! 事件帧（`SlotStreamFrame`），daemon 对 kiro-cli 输出只做行中继与轻量标注，
//! Anthropic 协议转译在网关侧 `bridge` 完成。

use std::path::PathBuf;

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::BufReader;

use super::http1::{ChunkedLineReader, read_response_body, read_response_head, write_http_request};

pub const SLOT_PROTOCOL_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotHello {
    pub slot_id: u64,
    pub daemon_boot_id: String,
    pub protocol_version: u32,
    pub capabilities: Vec<String>,
    pub cli_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotHealth {
    pub slot_id: u64,
    pub daemon_boot_id: String,
    pub in_flight: u32,
    pub active_sessions: u32,
    pub child_procs: u32,
    pub uptime_secs: u64,
    pub last_cli_exit: Option<i32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SlotChatRequest {
    pub prompt: String,
    #[serde(default)]
    pub cli_session: Option<String>,
    pub model: String,
    #[serde(default)]
    pub effort: Option<String>,
    #[serde(default = "default_trust_all_tools")]
    pub trust_all_tools: bool,
    #[serde(default = "default_cwd_policy")]
    pub cwd_policy: String,
    #[serde(default = "default_max_turns")]
    pub max_turns: u32,
}

fn default_trust_all_tools() -> bool {
    true
}
fn default_cwd_policy() -> String {
    "neutral".to_string()
}
fn default_max_turns() -> u32 {
    1
}

/// 总线流式事件帧（每行一个 JSON）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "slot_event", rename_all = "snake_case")]
pub enum SlotStreamFrame {
    /// 原样中继的 kiro-cli stream-json 事件（one-shot chat 引擎）。
    Cli { raw: Value },
    /// 归一化文本增量（ACP 引擎或网关侧已解析的增量）。
    Text { text: String },
    /// 归一化思考增量。
    Thought { text: String },
    /// 归一化用量（CLI 不提供时省略，网关不伪造）。
    Usage {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_tokens: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        credits: Option<f64>,
    },
    /// CLI 会话 id（kiro-cli 原生 `sess_...`）。
    Session { cli_session: String },
    /// 正常结束帧。
    End {
        cli_exit_code: i32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cli_session: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stop_reason: Option<String>,
    },
    /// 流中断/失败帧（`kind`: cli_died | timeout | spawn_failed | busy | protocol_error）。
    Error {
        kind: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

impl SlotStreamFrame {
    pub fn parse_line(line: &str) -> Result<Self> {
        serde_json::from_str(line).with_context(|| format!("解析总线事件帧失败: {line}"))
    }
}

#[derive(Debug)]
pub(crate) struct SlotBusy;
impl std::fmt::Display for SlotBusy {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("slot daemon is busy")
    }
}
impl std::error::Error for SlotBusy {}

pub struct SlotChatStream {
    lines: ChunkedLineReader<BufReader<Box<dyn tokio::io::AsyncRead + Unpin + Send>>>,
    finished: bool,
}

impl SlotChatStream {
    pub async fn next_frame(&mut self) -> Result<Option<SlotStreamFrame>> {
        if self.finished {
            return Ok(None);
        }
        loop {
            match self.lines.next_line().await? {
                None => {
                    self.finished = true;
                    return Ok(None);
                }
                Some(line) => {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    return SlotStreamFrame::parse_line(line).map(Some);
                }
            }
        }
    }
}

#[derive(Debug, Clone)]
pub struct SlotBusClient {
    socket_path: PathBuf,
    token: String,
}

impl SlotBusClient {
    pub fn new(socket_path: impl Into<PathBuf>, token: impl Into<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
            token: token.into(),
        }
    }

    async fn connect(
        &self,
    ) -> Result<(
        Box<dyn tokio::io::AsyncRead + Unpin + Send>,
        Box<dyn tokio::io::AsyncWrite + Unpin + Send>,
    )> {
        #[cfg(unix)]
        {
            let stream = tokio::net::UnixStream::connect(&self.socket_path)
                .await
                .with_context(|| {
                    format!("连接槽位总线 socket 失败: {}", self.socket_path.display())
                })?;
            let (read_half, write_half) = stream.into_split();
            Ok((Box::new(read_half), Box::new(write_half)))
        }
        #[cfg(not(unix))]
        {
            bail!(
                "当前平台不支持 Unix Domain Socket 槽位总线: {}",
                self.socket_path.display()
            )
        }
    }

    async fn get_json<T: serde::de::DeserializeOwned>(&self, path: &str) -> Result<T> {
        let (read_half, mut write_half) = self.connect().await?;
        let headers = vec![
            ("Authorization", format!("Bearer {}", self.token)),
            ("Connection", "close".to_string()),
        ];
        write_http_request(&mut write_half, "GET", path, &headers, &[]).await?;
        let mut reader = BufReader::new(read_half);
        let head = read_response_head(&mut reader).await?;
        let body = read_response_body(&mut reader, &head).await?;
        if head.status != 200 {
            bail!(
                "槽位总线 {path} 返回 HTTP {}: {}",
                head.status,
                String::from_utf8_lossy(&body).trim()
            );
        }
        serde_json::from_slice(&body).with_context(|| format!("解析槽位总线 {path} 响应失败"))
    }

    pub async fn health(&self) -> Result<SlotHealth> {
        self.get_json("/internal/v1/health").await
    }

    pub async fn chat(
        &self,
        request_id: &str,
        session_id: Option<&str>,
        request: &SlotChatRequest,
        deadline_ms: u64,
        before_send: impl FnOnce() -> Result<()>,
    ) -> Result<SlotChatStream> {
        let (read_half, mut write_half) = self.connect().await?;
        let body = serde_json::to_vec(request)?;
        let mut headers = vec![
            ("Authorization", format!("Bearer {}", self.token)),
            ("Content-Type", "application/json".to_string()),
            ("x-slot-request-id", request_id.to_string()),
            ("x-slot-deadline-ms", deadline_ms.to_string()),
            ("Connection", "close".to_string()),
        ];
        if let Some(session_id) = session_id {
            headers.push(("x-slot-session-id", session_id.to_string()));
        }
        if let Some(cli_session) = request.cli_session.as_deref() {
            headers.push(("x-slot-cli-session", cli_session.to_string()));
        }
        before_send()?;
        write_http_request(
            &mut write_half,
            "POST",
            "/internal/v1/chat",
            &headers,
            &body,
        )
        .await?;
        let mut reader = BufReader::new(read_half);
        let head = read_response_head(&mut reader).await?;
        if head.status == 503 {
            return Err(SlotBusy.into());
        }
        if head.status != 200 {
            let body = read_response_body(&mut reader, &head)
                .await
                .unwrap_or_default();
            bail!(
                "槽位总线 /internal/v1/chat 返回 HTTP {}: {}",
                head.status,
                String::from_utf8_lossy(&body).trim()
            );
        }
        if !head.is_chunked() {
            bail!("槽位总线 /internal/v1/chat 响应必须是 chunked 流");
        }
        Ok(SlotChatStream {
            lines: ChunkedLineReader::new(reader),
            finished: false,
        })
    }
}

/// 把若干 `SlotStreamFrame` 编码为 chunked body 的测试辅助。
#[cfg(test)]
pub fn encode_chunked_frames(frames: &[SlotStreamFrame]) -> Vec<u8> {
    let mut out = Vec::new();
    for frame in frames {
        let mut line = serde_json::to_vec(frame).unwrap();
        line.push(b'\n');
        out.extend_from_slice(format!("{:x}\r\n", line.len()).as_bytes());
        out.extend_from_slice(&line);
        out.extend_from_slice(b"\r\n");
    }
    out.extend_from_slice(b"0\r\n\r\n");
    out
}

/// 测试辅助：从完整 HTTP 响应字节构造 `SlotChatStream`。
#[cfg(test)]
pub fn test_stream_from_chunked(response: Vec<u8>) -> SlotChatStream {
    let head_end = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .map(|position| position + 4)
        .unwrap_or(0);
    let payload = response[head_end..].to_vec();
    let reader: Box<dyn tokio::io::AsyncRead + Unpin + Send> =
        Box::new(std::io::Cursor::new(payload));
    SlotChatStream {
        lines: ChunkedLineReader::new(BufReader::new(reader)),
        finished: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_request_defaults_are_stable() {
        let request: SlotChatRequest =
            serde_json::from_str(r#"{"prompt":"hi","model":"claude-sonnet"}"#).unwrap();
        assert!(request.trust_all_tools);
        assert_eq!(request.cwd_policy, "neutral");
        assert_eq!(request.max_turns, 1);
        assert!(request.cli_session.is_none());
    }

    #[test]
    fn frame_serde_roundtrip() {
        let frames = vec![
            SlotStreamFrame::Text {
                text: "hello".to_string(),
            },
            SlotStreamFrame::Thought {
                text: "hmm".to_string(),
            },
            SlotStreamFrame::Session {
                cli_session: "sess_1".to_string(),
            },
            SlotStreamFrame::Usage {
                input_tokens: Some(10),
                output_tokens: Some(5),
                credits: None,
            },
            SlotStreamFrame::End {
                cli_exit_code: 0,
                cli_session: Some("sess_1".to_string()),
                stop_reason: Some("end_turn".to_string()),
            },
            SlotStreamFrame::Error {
                kind: "timeout".to_string(),
                message: None,
            },
            SlotStreamFrame::Cli {
                raw: serde_json::json!({"type":"runStarted"}),
            },
        ];
        for frame in frames {
            let line = serde_json::to_string(&frame).unwrap();
            let parsed = SlotStreamFrame::parse_line(&line).unwrap();
            assert_eq!(
                serde_json::to_value(&parsed).unwrap(),
                serde_json::to_value(&frame).unwrap()
            );
        }
    }

    #[tokio::test]
    async fn chat_stream_decodes_chunked_frames_until_end() {
        let frames = vec![
            SlotStreamFrame::Session {
                cli_session: "sess_abc".to_string(),
            },
            SlotStreamFrame::Text {
                text: "OK-1".to_string(),
            },
            SlotStreamFrame::End {
                cli_exit_code: 0,
                cli_session: Some("sess_abc".to_string()),
                stop_reason: None,
            },
        ];
        let raw = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{}",
            String::from_utf8(encode_chunked_frames(&frames)).unwrap()
        );
        let mut stream = test_stream_from_chunked(raw.into_bytes());
        let first = stream.next_frame().await.unwrap().unwrap();
        assert!(matches!(first, SlotStreamFrame::Session { .. }));
        let second = stream.next_frame().await.unwrap().unwrap();
        assert!(matches!(second, SlotStreamFrame::Text { text } if text == "OK-1"));
        let third = stream.next_frame().await.unwrap().unwrap();
        assert!(matches!(
            third,
            SlotStreamFrame::End {
                cli_exit_code: 0,
                ..
            }
        ));
        assert!(stream.next_frame().await.unwrap().is_none());
    }

    #[test]
    fn hello_and_health_parse_camel_case_json() {
        let hello: SlotHello = serde_json::from_str(
            r#"{"slotId":7,"daemonBootId":"boot-1","protocolVersion":1,"capabilities":["chat"],"cliVersion":"3.14.0"}"#,
        )
        .unwrap();
        assert_eq!(hello.slot_id, 7);
        assert_eq!(hello.protocol_version, SLOT_PROTOCOL_VERSION);
        let health: SlotHealth = serde_json::from_str(
            r#"{"slotId":7,"daemonBootId":"boot-1","inFlight":1,"activeSessions":2,"childProcs":1,"uptimeSecs":42,"lastCliExit":0}"#,
        )
        .unwrap();
        assert_eq!(health.in_flight, 1);
        assert_eq!(health.last_cli_exit, Some(0));
    }
}
