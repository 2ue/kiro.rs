#![cfg_attr(not(unix), allow(dead_code, unused_imports))]

//! 槽位容器内常驻守护进程（slot-daemon）：kiro-cli 的唯一管理者 + UDS 总线服务端。
//!
//! 由槽位容器 entrypoint 以 `kiro-rs slot-daemon ...` 启动（不连接 PgSQL/Redis）。
//! 暴露 HTTP/1.1 over UDS 的内部路由：
//! - `GET  /internal/v1/hello`  握手（slot_id / daemon_boot_id / 协议版本 / CLI 版本）
//! - `GET  /internal/v1/health` 心跳与负载水位
//! - `POST /internal/v1/chat`   主通道：chunked NDJSON 事件流（`SlotStreamFrame`）
//! - `POST /internal/v1/cancel` 按 request id 中断在途子进程
//!
//! 两种引擎（`--engine`）：
//! - `acp`（默认，先决实测推荐）：常驻 `kiro-cli acp --agent-engine v3`，JSON-RPC over
//!   stdio。OAuth 凭据走 `--auth-method client`，由 daemon 应答 `_kiro/auth/getAccessToken`
//!   注入 access token（不需要生成 ksk_ key）；API Key 凭据走 `--auth-method cli` +
//!   子进程环境 `KIRO_API_KEY`（容器内无 stored login，key 生效）。
//! - `chat`（兜底/诊断）：每请求一个 `kiro-cli chat --no-interactive --output-format
//!   stream-json` 子进程，认证同样由 `auth.json` 注入；输出原样中继为 `cli` 帧。

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::time::{Duration, Instant};

use anyhow::{Context, Result, anyhow, bail};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::{Mutex, Semaphore, mpsc, oneshot};

use super::bus::{SLOT_PROTOCOL_VERSION, SlotChatRequest, SlotHealth, SlotHello, SlotStreamFrame};

#[derive(Debug, Clone)]
pub struct SlotDaemonConfig {
    pub slot_id: u64,
    pub socket_path: PathBuf,
    pub auth_file: PathBuf,
    pub state_dir: PathBuf,
    pub kiro_cli_bin: String,
    pub cli_version: String,
    /// "acp"（默认）或 "chat"。
    pub engine: String,
    pub max_concurrent: u32,
    pub request_timeout_secs: u64,
    pub trust_all_tools: bool,
}

/// 网关写入槽位状态卷的认证材料（`auth.json`，0600）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SlotAuthFile {
    /// "api_key" 或 "oauth"。
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub api_key: Option<String>,
    #[serde(default)]
    pub access_token: Option<String>,
    #[serde(default)]
    pub expires_at: Option<String>,
    #[serde(default)]
    pub profile_arn: Option<String>,
    #[serde(default)]
    pub auth_method: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub region: Option<String>,
}

impl SlotAuthFile {
    pub fn api_key(&self) -> Option<&str> {
        self.api_key
            .as_deref()
            .map(str::trim)
            .filter(|key| !key.is_empty())
    }

    pub fn oauth_access_token(&self) -> Option<&str> {
        self.access_token
            .as_deref()
            .map(str::trim)
            .filter(|token| !token.is_empty())
    }

    pub fn is_oauth(&self) -> bool {
        self.mode.eq_ignore_ascii_case("oauth")
            || (self.mode.is_empty() && self.api_key().is_none())
    }
}

pub fn read_auth_file(path: &Path) -> Result<SlotAuthFile> {
    let raw = std::fs::read_to_string(path)
        .with_context(|| format!("读取槽位认证文件失败: {}", path.display()))?;
    serde_json::from_str(&raw).with_context(|| format!("解析槽位认证文件失败: {}", path.display()))
}

fn daemon_token(state_dir: &Path) -> Result<String> {
    if let Ok(token) = std::env::var("SLOT_DAEMON_TOKEN")
        && !token.trim().is_empty()
    {
        return Ok(token.trim().to_string());
    }
    let token_path = state_dir.join("internal.token");
    let token = std::fs::read_to_string(&token_path)
        .with_context(|| format!("读取槽位总线 token 失败: {}", token_path.display()))?;
    let token = token.trim().to_string();
    if token.is_empty() {
        bail!("槽位总线 token 为空");
    }
    Ok(token)
}

fn prepare_isolated_env(config: &SlotDaemonConfig, auth: &SlotAuthFile, base: &mut Command) {
    let home = config.state_dir.join("home");
    let data_home = home.join(".local/share");
    let config_home = home.join(".config");
    let state_home = home.join(".local/state");
    let cache_home = home.join(".cache");
    let path = std::env::var_os("PATH")
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin".into());
    let timezone = std::env::var("SLOT_TZ")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "UTC".to_string());
    let locale = std::env::var("SLOT_LOCALE")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .unwrap_or_else(|| "C.UTF-8".to_string());
    let username = std::env::var("SLOT_USERNAME")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    let cli_version = std::env::var("KIRO_CLI_VERSION")
        .ok()
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());

    base.env_clear()
        .env("PATH", path)
        .env("HOME", &home)
        .env("XDG_DATA_HOME", &data_home)
        .env("XDG_CONFIG_HOME", &config_home)
        .env("XDG_STATE_HOME", &state_home)
        .env("XDG_CACHE_HOME", &cache_home)
        .env("TZ", timezone)
        .env("LANG", &locale)
        .env("LC_ALL", &locale)
        .env("KIRO_NO_AUTO_UPDATE", "1")
        .env("KIRO_CLI_IS_CHILD_PROCESS", "1");
    if let Some(username) = username {
        base.env("USER", &username).env("LOGNAME", &username);
    }
    if let Some(cli_version) = cli_version {
        base.env("KIRO_CLI_VERSION", cli_version);
    }
    if let Some(api_key) = auth.api_key() {
        base.env("KIRO_API_KEY", api_key);
    }
}

/// 构造 one-shot `kiro-cli chat` 命令（纯函数，便于测试参数形态）。
pub fn build_chat_command(
    config: &SlotDaemonConfig,
    auth: &SlotAuthFile,
    request: &SlotChatRequest,
) -> Result<Command> {
    let mut command = Command::new(&config.kiro_cli_bin);
    command
        .arg("chat")
        .arg("--no-interactive")
        .arg("--output-format")
        .arg("stream-json");
    if !request.model.trim().is_empty() {
        command.arg("--model").arg(request.model.trim());
    }
    if let Some(effort) = request
        .effort
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        command.arg("--effort").arg(effort);
    }
    if let Some(session) = request
        .cli_session
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        command.arg("--resume-id").arg(session);
    }
    if request.trust_all_tools && config.trust_all_tools {
        command.arg("--trust-all-tools");
    }
    command.arg(&request.prompt);
    let workspace = config.state_dir.join("workspace");
    std::fs::create_dir_all(&workspace).ok();
    command
        .current_dir(&workspace)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    prepare_isolated_env(config, auth, &mut command);
    Ok(command)
}

/// 构造常驻 `kiro-cli acp` 命令。
pub fn build_acp_command(config: &SlotDaemonConfig, auth: &SlotAuthFile) -> Command {
    let mut command = Command::new(&config.kiro_cli_bin);
    command.arg("acp").arg("--agent-engine").arg("v3");
    if auth.is_oauth() {
        command.arg("--auth-method").arg("client");
    } else {
        command.arg("--auth-method").arg("cli");
    }
    let workspace = config.state_dir.join("workspace");
    std::fs::create_dir_all(&workspace).ok();
    command
        .current_dir(&workspace)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    prepare_isolated_env(config, auth, &mut command);
    command
}

struct DaemonState {
    config: SlotDaemonConfig,
    boot_id: String,
    started_at: Instant,
    token: String,
    in_flight: AtomicU32,
    active_sessions: AtomicU32,
    child_procs: AtomicU32,
    last_cli_exit: AtomicI32,
    semaphore: Arc<Semaphore>,
    cancel_flags: parking_lot::Mutex<HashMap<String, Arc<AtomicBool>>>,
    acp: Mutex<Option<AcpClient>>,
    acp_sessions: parking_lot::Mutex<HashMap<String, String>>,
    seq: AtomicU64,
}

impl DaemonState {
    fn health(&self) -> SlotHealth {
        SlotHealth {
            slot_id: self.config.slot_id,
            daemon_boot_id: self.boot_id.clone(),
            in_flight: self.in_flight.load(Ordering::Relaxed),
            active_sessions: self.active_sessions.load(Ordering::Relaxed),
            child_procs: self.child_procs.load(Ordering::Relaxed),
            uptime_secs: self.started_at.elapsed().as_secs(),
            last_cli_exit: match self.last_cli_exit.load(Ordering::Relaxed) {
                i32::MIN => None,
                value => Some(value),
            },
        }
    }
}

/// 入口：启动 slot-daemon（阻塞直到进程退出）。
pub async fn run_slot_daemon(config: SlotDaemonConfig) -> Result<()> {
    let token = daemon_token(&config.state_dir)?;
    std::fs::create_dir_all(&config.state_dir)
        .with_context(|| format!("创建槽位状态目录失败: {}", config.state_dir.display()))?;
    std::fs::create_dir_all(config.state_dir.join("home"))?;
    std::fs::create_dir_all(config.state_dir.join("workspace"))?;
    let boot_id = uuid::Uuid::new_v4().to_string();
    let state = Arc::new(DaemonState {
        semaphore: Arc::new(Semaphore::new(config.max_concurrent.max(1) as usize)),
        config: config.clone(),
        boot_id,
        started_at: Instant::now(),
        token,
        in_flight: AtomicU32::new(0),
        active_sessions: AtomicU32::new(0),
        child_procs: AtomicU32::new(0),
        last_cli_exit: AtomicI32::new(i32::MIN),
        cancel_flags: parking_lot::Mutex::new(HashMap::new()),
        acp: Mutex::new(None),
        acp_sessions: parking_lot::Mutex::new(HashMap::new()),
        seq: AtomicU64::new(1),
    });
    serve_unix(state, &config.socket_path).await
}

#[cfg(unix)]
async fn serve_unix(state: Arc<DaemonState>, socket_path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;

    if let Some(parent) = socket_path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if socket_path.exists() {
        match tokio::net::UnixStream::connect(socket_path).await {
            Ok(_) => bail!(
                "槽位总线 socket {} 已被另一个存活 daemon 占用",
                socket_path.display()
            ),
            Err(_) => {
                let _ = std::fs::remove_file(socket_path);
            }
        }
    }
    let listener = tokio::net::UnixListener::bind(socket_path)
        .with_context(|| format!("绑定槽位总线 socket 失败: {}", socket_path.display()))?;
    let _ = std::fs::set_permissions(socket_path, std::fs::Permissions::from_mode(0o600));
    tracing::info!(
        slot_id = state.config.slot_id,
        socket = %socket_path.display(),
        engine = %state.config.engine,
        "slot-daemon 已启动"
    );
    loop {
        let (stream, _) = listener.accept().await?;
        let state = state.clone();
        tokio::spawn(async move {
            if let Err(error) = handle_connection(state, stream).await {
                tracing::debug!(error = %error, "slot-daemon 连接处理失败");
            }
        });
    }
}

#[cfg(not(unix))]
async fn serve_unix(_state: Arc<DaemonState>, _socket_path: &Path) -> Result<()> {
    bail!("slot-daemon 只支持 Unix Domain Socket（请在 Linux 槽位容器内运行）")
}

#[cfg(unix)]
async fn handle_connection(state: Arc<DaemonState>, stream: tokio::net::UnixStream) -> Result<()> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);
    let mut request_line = String::new();
    if reader.read_line(&mut request_line).await? == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("").to_string();
    let path = parts.next().unwrap_or("").to_string();
    let mut headers: HashMap<String, String> = HashMap::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).await? == 0 {
            break;
        }
        let line = line.trim_end_matches(['\r', '\n']);
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    let content_length: usize = headers
        .get("content-length")
        .and_then(|value| value.parse().ok())
        .unwrap_or(0);
    let mut body = vec![0u8; content_length];
    if content_length > 0 {
        use tokio::io::AsyncReadExt as _;
        reader.read_exact(&mut body).await?;
    }
    let authorized = headers
        .get("authorization")
        .and_then(|value| value.strip_prefix("Bearer "))
        .is_some_and(|token| token == state.token);
    if !authorized {
        write_json_response(&mut write_half, 401, &json!({"error": "unauthorized"})).await?;
        return Ok(());
    }
    let route = path.split('?').next().unwrap_or("");
    match (method.as_str(), route) {
        ("GET", "/internal/v1/hello") => {
            let hello = SlotHello {
                slot_id: state.config.slot_id,
                daemon_boot_id: state.boot_id.clone(),
                protocol_version: SLOT_PROTOCOL_VERSION,
                capabilities: vec!["chat".to_string(), state.config.engine.clone()],
                cli_version: state.config.cli_version.clone(),
            };
            write_json_response(&mut write_half, 200, &serde_json::to_value(hello)?).await?;
        }
        ("GET", "/internal/v1/health") => {
            write_json_response(&mut write_half, 200, &serde_json::to_value(state.health())?)
                .await?;
        }
        ("POST", "/internal/v1/cancel") => {
            let value: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
            let request_id = value
                .get("requestId")
                .or_else(|| value.get("request_id"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            let cancelled = {
                let flags = state.cancel_flags.lock();
                match flags.get(request_id) {
                    Some(flag) => {
                        flag.store(true, Ordering::SeqCst);
                        true
                    }
                    None => false,
                }
            };
            if cancelled {
                write_json_response(&mut write_half, 200, &json!({"ok": true})).await?;
            } else {
                write_json_response(&mut write_half, 404, &json!({"ok": false})).await?;
            }
        }
        ("POST", "/internal/v1/chat") => {
            let request: SlotChatRequest =
                serde_json::from_slice(&body).context("解析 /internal/v1/chat 请求体失败")?;
            let request_id = headers
                .get("x-slot-request-id")
                .cloned()
                .unwrap_or_else(|| format!("req-{}", state.seq.fetch_add(1, Ordering::Relaxed)));
            let deadline_ms: u64 = headers
                .get("x-slot-deadline-ms")
                .and_then(|value| value.parse().ok())
                .filter(|value| *value > 0)
                .unwrap_or(state.config.request_timeout_secs.saturating_mul(1000));
            let session_id = headers.get("x-slot-session-id").cloned();
            let permit = match state.semaphore.clone().try_acquire_owned() {
                Ok(permit) => permit,
                Err(_) => {
                    let body = json!({"slot_event":"error","kind":"busy","message":"slot concurrency limit reached"});
                    write_response_with_headers(
                        &mut write_half,
                        503,
                        &[
                            ("Retry-After", "1".to_string()),
                            ("Content-Type", "application/json".to_string()),
                        ],
                        &serde_json::to_vec(&body)?,
                    )
                    .await?;
                    return Ok(());
                }
            };
            stream_chat(
                state.clone(),
                &mut write_half,
                request,
                request_id,
                session_id,
                deadline_ms,
            )
            .await?;
            drop(permit);
        }
        _ => {
            write_json_response(&mut write_half, 404, &json!({"error": "not found"})).await?;
        }
    }
    Ok(())
}

async fn write_response_with_headers<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: u16,
    headers: &[(&str, String)],
    body: &[u8],
) -> Result<()> {
    let reason = match status {
        200 => "OK",
        401 => "Unauthorized",
        404 => "Not Found",
        503 => "Service Unavailable",
        _ => "OK",
    };
    let mut head = format!("HTTP/1.1 {status} {reason}\r\n");
    let mut has_length = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("content-length") {
            has_length = true;
        }
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if !has_length {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    writer.write_all(head.as_bytes()).await?;
    writer.write_all(body).await?;
    writer.flush().await?;
    Ok(())
}

async fn write_json_response<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    status: u16,
    value: &Value,
) -> Result<()> {
    write_response_with_headers(
        writer,
        status,
        &[("Content-Type", "application/json".to_string())],
        &serde_json::to_vec(value)?,
    )
    .await
}

#[cfg(unix)]
async fn stream_chat<W: AsyncWriteExt + Unpin>(
    state: Arc<DaemonState>,
    writer: &mut W,
    request: SlotChatRequest,
    request_id: String,
    session_id: Option<String>,
    deadline_ms: u64,
) -> Result<()> {
    writer
        .write_all(
            b"HTTP/1.1 200 OK\r\nContent-Type: application/x-ndjson\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
        )
        .await?;
    writer.flush().await?;

    state.in_flight.fetch_add(1, Ordering::Relaxed);
    state.active_sessions.fetch_add(1, Ordering::Relaxed);
    let cancel_flag = Arc::new(AtomicBool::new(false));
    state
        .cancel_flags
        .lock()
        .insert(request_id.clone(), cancel_flag.clone());

    let result = if state.config.engine.eq_ignore_ascii_case("chat") {
        run_chat_engine(&state, &request, &cancel_flag, deadline_ms, writer).await
    } else {
        let mut prompt_started = false;
        match run_acp_engine(
            &state,
            &request,
            session_id.as_deref(),
            &cancel_flag,
            deadline_ms,
            writer,
            &mut prompt_started,
        )
        .await
        {
            Ok(()) => Ok(()),
            Err(error) if error.is::<super::bridge::ModelRejected>() => {
                write_frame(
                    writer,
                    &SlotStreamFrame::Error {
                        kind: "model_not_supported".into(),
                        message: None,
                    },
                )
                .await
            }
            // The ACP prompt may already be running. In particular a broken
            // UDS writer must not start a second inference via one-shot chat.
            Err(error) if prompt_started => Err(error),
            Err(error) => {
                tracing::warn!(error = %error, "ACP 引擎失败，回退 one-shot chat 引擎");
                run_chat_engine(&state, &request, &cancel_flag, deadline_ms, writer).await
            }
        }
    };

    state.cancel_flags.lock().remove(&request_id);
    state.in_flight.fetch_sub(1, Ordering::Relaxed);
    state.active_sessions.fetch_sub(1, Ordering::Relaxed);

    if let Err(error) = result {
        let frame = SlotStreamFrame::Error {
            kind: "daemon_error".to_string(),
            message: Some(error.to_string()),
        };
        let _ = write_frame(writer, &frame).await;
    }
    let _ = writer.write_all(b"0\r\n\r\n").await;
    let _ = writer.flush().await;
    Ok(())
}

async fn write_frame<W: AsyncWriteExt + Unpin>(
    writer: &mut W,
    frame: &SlotStreamFrame,
) -> Result<()> {
    let mut line = serde_json::to_vec(frame)?;
    line.push(b'\n');
    writer
        .write_all(format!("{:x}\r\n", line.len()).as_bytes())
        .await?;
    writer.write_all(&line).await?;
    writer.write_all(b"\r\n").await?;
    writer.flush().await?;
    Ok(())
}

#[cfg(not(unix))]
async fn stream_chat<W: AsyncWriteExt + Unpin>(
    _state: Arc<DaemonState>,
    _writer: &mut W,
    _request: SlotChatRequest,
    _request_id: String,
    _session_id: Option<String>,
    _deadline_ms: u64,
) -> Result<()> {
    bail!("slot-daemon 只支持 Unix")
}

async fn run_chat_engine<W: AsyncWriteExt + Unpin>(
    state: &Arc<DaemonState>,
    request: &SlotChatRequest,
    cancel_flag: &Arc<AtomicBool>,
    deadline_ms: u64,
    writer: &mut W,
) -> Result<()> {
    let auth = read_auth_file(&state.config.auth_file)?;
    tracing::debug!(
        region = auth.region.as_deref(),
        mode = %auth.mode,
        "one-shot chat 引擎加载认证材料"
    );
    if auth.is_oauth() && auth.api_key().is_none() {
        bail!("one-shot chat 引擎需要 API Key（ksk_）；OAuth 凭据请使用 acp 引擎");
    }
    let mut command = build_chat_command(&state.config, &auth, request)?;
    let mut child = command.spawn().context("启动 kiro-cli chat 子进程失败")?;
    state.child_procs.fetch_add(1, Ordering::Relaxed);
    let stdout = child
        .stdout
        .take()
        .ok_or_else(|| anyhow!("缺少 stdout 管道"))?;
    let stderr = child.stderr.take();
    let stderr_tail: Arc<parking_lot::Mutex<Vec<String>>> =
        Arc::new(parking_lot::Mutex::new(Vec::new()));
    if let Some(stderr) = stderr {
        let tail = stderr_tail.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let mut guard = tail.lock();
                if guard.len() >= 20 {
                    guard.remove(0);
                }
                guard.push(line);
            }
        });
    }

    let deadline = Instant::now() + Duration::from_millis(deadline_ms.max(1));
    let mut lines = BufReader::new(stdout).lines();
    let mut exit_code: i32 = 0;
    let mut cancelled = false;
    let mut timed_out = false;
    let mut ticker = tokio::time::interval(Duration::from_millis(200));
    loop {
        if cancel_flag.load(Ordering::SeqCst) {
            cancelled = true;
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        tokio::select! {
            _ = ticker.tick() => {}
            line = lines.next_line() => {
                match line {
                    Ok(Some(line)) => {
                        let line = line.trim();
                        if line.is_empty() {
                            continue;
                        }
                        match serde_json::from_str::<Value>(line) {
                            Ok(raw) => write_frame(writer, &SlotStreamFrame::Cli { raw }).await?,
                            Err(_) => {
                                write_frame(writer, &SlotStreamFrame::Cli {
                                    raw: json!({"type": "raw", "data": {"text": line}}),
                                }).await?;
                            }
                        }
                    }
                    Ok(None) => break,
                    Err(error) => {
                        tracing::warn!(error = %error, "读取 kiro-cli stdout 失败");
                        break;
                    }
                }
            }
        }
    }
    if cancelled || timed_out {
        let _ = child.kill().await;
    }
    let status = child.wait().await.ok();
    if let Some(status) = &status {
        exit_code = status.code().unwrap_or(1);
    }
    state.child_procs.fetch_sub(1, Ordering::Relaxed);
    state.last_cli_exit.store(exit_code, Ordering::Relaxed);

    if cancelled {
        write_frame(
            writer,
            &SlotStreamFrame::Error {
                kind: "cancelled".to_string(),
                message: None,
            },
        )
        .await?;
        return Ok(());
    }
    if timed_out {
        write_frame(
            writer,
            &SlotStreamFrame::Error {
                kind: "timeout".to_string(),
                message: Some(format!("kiro-cli chat exceeded {deadline_ms} ms")),
            },
        )
        .await?;
        return Ok(());
    }
    let stderr_text = stderr_tail.lock().join("\n");
    if exit_code != 0 && stderr_text.to_ascii_lowercase().contains("not logged in") {
        write_frame(
            writer,
            &SlotStreamFrame::Error {
                kind: "auth_missing".to_string(),
                message: Some(stderr_text),
            },
        )
        .await?;
        return Ok(());
    }
    write_frame(
        writer,
        &SlotStreamFrame::End {
            cli_exit_code: exit_code,
            cli_session: None,
            stop_reason: None,
        },
    )
    .await?;
    Ok(())
}

// ============================================================================
// ACP 引擎（常驻 `kiro-cli acp --agent-engine v3`，JSON-RPC 2.0 over stdio）
// ============================================================================

type AcpPendingMap = Arc<parking_lot::Mutex<HashMap<i64, oneshot::Sender<Value>>>>;
type AcpActiveUpdates = Arc<parking_lot::Mutex<Option<(String, mpsc::UnboundedSender<Value>)>>>;

struct AcpClient {
    _child: Child,
    stdin_tx: mpsc::UnboundedSender<Vec<u8>>,
    pending: AcpPendingMap,
    next_id: AtomicI64,
    active_updates: AcpActiveUpdates,
    workspace_dir: PathBuf,
    initialized: bool,
}

impl AcpClient {
    async fn spawn(config: &SlotDaemonConfig, auth: &SlotAuthFile) -> Result<Self> {
        let mut command = build_acp_command(config, auth);
        let mut child = command.spawn().context("启动 kiro-cli acp 子进程失败")?;
        let mut stdin = child
            .stdin
            .take()
            .ok_or_else(|| anyhow!("缺少 stdin 管道"))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| anyhow!("缺少 stdout 管道"))?;
        if let Some(stderr) = child.stderr.take() {
            tokio::spawn(async move {
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    tracing::debug!(target: "slot_daemon::kiro_cli", "{line}");
                }
            });
        }
        let (stdin_tx, mut stdin_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        tokio::spawn(async move {
            while let Some(line) = stdin_rx.recv().await {
                if stdin.write_all(&line).await.is_err() {
                    break;
                }
                if stdin.flush().await.is_err() {
                    break;
                }
            }
        });
        let pending: AcpPendingMap = Arc::new(parking_lot::Mutex::new(HashMap::new()));
        let active_updates: AcpActiveUpdates = Arc::new(parking_lot::Mutex::new(None));
        let pending_reader = pending.clone();
        let updates_reader = active_updates.clone();
        let auth_file = config.auth_file.clone();
        let stdin_writer = stdin_tx.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(stdout).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                let Ok(message) = serde_json::from_str::<Value>(line) else {
                    tracing::debug!(target: "slot_daemon::acp", "非 JSON 行: {line}");
                    continue;
                };
                if let Some(id) = message.get("id").and_then(Value::as_i64) {
                    if message.get("method").is_some() {
                        // agent → client 请求：按 ACP v3 约定应答（例如 _kiro/auth/getAccessToken）。
                        let response = handle_acp_agent_request(&message, &auth_file).await;
                        if let Ok(mut line) = serde_json::to_vec(&response) {
                            line.push(b'\n');
                            let _ = stdin_writer.send(line);
                        }
                    } else if let Some(sender) = pending_reader.lock().remove(&id) {
                        let _ = sender.send(message);
                    }
                    continue;
                }
                if message.get("method").and_then(Value::as_str) == Some("session/update") {
                    let params = message.get("params").cloned().unwrap_or(Value::Null);
                    let session_id = params
                        .get("sessionId")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_string();
                    let guard = updates_reader.lock();
                    if let Some((active_session, sender)) = guard.as_ref()
                        && active_session == &session_id
                    {
                        let _ = sender.send(params);
                    }
                }
            }
        });
        Ok(Self {
            _child: child,
            stdin_tx,
            pending,
            next_id: AtomicI64::new(1),
            active_updates,
            workspace_dir: config.state_dir.join("workspace"),
            initialized: false,
        })
    }

    async fn send(&mut self, message: &Value) -> Result<()> {
        let mut line = serde_json::to_vec(message)?;
        line.push(b'\n');
        self.stdin_tx
            .send(line)
            .map_err(|_| anyhow!("ACP stdin 写入通道已关闭"))?;
        Ok(())
    }

    async fn request(&mut self, method: &str, params: Value, timeout: Duration) -> Result<Value> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.pending.lock().insert(id, sender);
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(error) = self.send(&message).await {
            self.pending.lock().remove(&id);
            return Err(error);
        }
        match tokio::time::timeout(timeout, receiver).await {
            Ok(Ok(response)) => {
                if let Some(error) = response.get("error") {
                    if error
                        .get("message")
                        .and_then(Value::as_str)
                        .is_some_and(super::bridge::is_model_rejection)
                    {
                        return Err(super::bridge::ModelRejected.into());
                    }
                    bail!(
                        "ACP {method} 返回错误: {}",
                        error
                            .get("message")
                            .and_then(Value::as_str)
                            .unwrap_or("unknown")
                    );
                }
                Ok(response.get("result").cloned().unwrap_or(Value::Null))
            }
            Ok(Err(_)) => {
                self.pending.lock().remove(&id);
                bail!("ACP {method} 响应通道已关闭")
            }
            Err(_) => {
                self.pending.lock().remove(&id);
                bail!("ACP {method} 超时（{}s）", timeout.as_secs());
            }
        }
    }

    async fn ensure_initialized(&mut self) -> Result<()> {
        if self.initialized {
            return Ok(());
        }
        let result = self
            .request(
                "initialize",
                json!({
                    "protocolVersion": 1,
                    "clientCapabilities": {}
                }),
                Duration::from_secs(60),
            )
            .await?;
        tracing::info!(
            protocol = result
                .get("protocolVersion")
                .and_then(|value| value.as_u64()),
            "ACP 初始化完成"
        );
        self.initialized = true;
        Ok(())
    }

    async fn session_new(&mut self, model: &str, effort: Option<&str>) -> Result<String> {
        let workspace = self.workspace_dir.to_string_lossy().to_string();
        let mut meta = serde_json::Map::new();
        if !model.trim().is_empty() {
            meta.insert("modelId".to_string(), json!(model.trim()));
        }
        if let Some(effort) = effort.map(str::trim).filter(|value| !value.is_empty()) {
            meta.insert("effortLevel".to_string(), json!(effort));
        }
        let params = if meta.is_empty() {
            json!({"cwd": workspace, "mcpServers": []})
        } else {
            json!({"cwd": workspace, "mcpServers": [], "_meta": {"kiro": Value::Object(meta)}})
        };
        let result = self
            .request("session/new", params, Duration::from_secs(90))
            .await?;
        let session_id = result
            .get("sessionId")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .ok_or_else(|| anyhow!("ACP session/new 未返回 sessionId"))?
            .to_string();
        if !model.trim().is_empty()
            && let Err(error) = self
                .request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": "model", "value": model.trim()}),
                    Duration::from_secs(10),
                )
                .await
            && error.is::<super::bridge::ModelRejected>()
        {
            return Err(error);
        }
        if let Some(effort) = effort.map(str::trim).filter(|value| !value.is_empty()) {
            let _ = self
                .request(
                    "session/set_config_option",
                    json!({"sessionId": session_id, "configId": "effortLevel", "value": effort}),
                    Duration::from_secs(10),
                )
                .await;
        }
        Ok(session_id)
    }

    async fn prompt_turn<W: AsyncWriteExt + Unpin>(
        &mut self,
        session_id: &str,
        text: &str,
        cancel_flag: &Arc<AtomicBool>,
        deadline_ms: u64,
        writer: &mut W,
    ) -> Result<()> {
        let (update_tx, mut update_rx) = mpsc::unbounded_channel();
        *self.active_updates.lock() = Some((session_id.to_string(), update_tx));
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (sender, mut receiver) = oneshot::channel();
        self.pending.lock().insert(id, sender);
        let message = json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": "session/prompt",
            "params": {
                "sessionId": session_id,
                "prompt": [{"type": "text", "text": text}]
            }
        });
        if let Err(error) = self.send(&message).await {
            self.pending.lock().remove(&id);
            *self.active_updates.lock() = None;
            return Err(error);
        }

        let deadline = Instant::now() + Duration::from_millis(deadline_ms.max(1));
        let mut ticker = tokio::time::interval(Duration::from_millis(200));
        let mut response: Option<Value> = None;
        let mut cancelled = false;
        let mut timed_out = false;
        while response.is_none() {
            if cancel_flag.load(Ordering::SeqCst) {
                cancelled = true;
                break;
            }
            if Instant::now() >= deadline {
                timed_out = true;
                break;
            }
            tokio::select! {
                _ = ticker.tick() => {}
                update = update_rx.recv() => {
                    if let Some(params) = update {
                        let update = params.get("update").cloned().unwrap_or(Value::Null);
                        emit_acp_update(&update, writer).await?;
                    }
                }
                result = &mut receiver => {
                    match result {
                        Ok(value) => response = Some(value),
                        Err(_) => break,
                    }
                }
            }
        }
        *self.active_updates.lock() = None;
        // Notifications and the RPC result have separate channels. Drain
        // already queued updates when the result wins the final select.
        if response.is_some() {
            while let Ok(params) = update_rx.try_recv() {
                if let Some(update) = params.get("update") {
                    emit_acp_update(update, writer).await?;
                }
            }
        }
        if cancelled || timed_out {
            self.pending.lock().remove(&id);
            let _ = self
                .send(&json!({
                    "jsonrpc": "2.0",
                    "method": "session/cancel",
                    "params": {"sessionId": session_id}
                }))
                .await;
            write_frame(
                writer,
                &SlotStreamFrame::Error {
                    kind: if cancelled {
                        "cancelled".to_string()
                    } else {
                        "timeout".to_string()
                    },
                    message: None,
                },
            )
            .await?;
            return Ok(());
        }
        match response {
            Some(response) => {
                if let Some(error) = response.get("error") {
                    write_frame(
                        writer,
                        &SlotStreamFrame::Error {
                            kind: "acp_error".to_string(),
                            message: error
                                .get("message")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        },
                    )
                    .await?;
                    return Ok(());
                }
                let result = response.get("result").cloned().unwrap_or(Value::Null);
                let stop_reason = result
                    .get("stopReason")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                write_frame(
                    writer,
                    &SlotStreamFrame::End {
                        cli_exit_code: 0,
                        cli_session: Some(session_id.to_string()),
                        stop_reason,
                    },
                )
                .await?;
                Ok(())
            }
            None => {
                write_frame(
                    writer,
                    &SlotStreamFrame::Error {
                        kind: "acp_closed".to_string(),
                        message: Some("ACP 进程在响应前关闭".to_string()),
                    },
                )
                .await?;
                Ok(())
            }
        }
    }
}

fn extract_acp_content_text(content: &Value) -> Option<String> {
    match content {
        Value::String(text) => Some(text.clone()),
        Value::Object(map) => map.get("text").and_then(Value::as_str).map(str::to_string),
        Value::Array(items) => {
            let parts: Vec<String> = items
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str).map(str::to_string))
                .collect();
            if parts.is_empty() {
                None
            } else {
                Some(parts.join(""))
            }
        }
        _ => None,
    }
}

/// 解析 v3 `turn_completion` 的 credits。
///
/// 实测 3.14.0：`promptTurnSummaries[0].usage` 直接是数字（如 `0.1711589`）；
/// 旧版/兼容形态可能是 `usage: { value: 1.25 }`；再兜底 `credits[0].usage`。
fn extract_acp_turn_credits(meta: &Value) -> Option<f64> {
    let summary = meta
        .get("promptTurnSummaries")
        .and_then(Value::as_array)
        .and_then(|items| items.first())
        .and_then(|item| item.get("usage"))
        .and_then(|usage| {
            usage
                .as_f64()
                .or_else(|| usage.get("value").and_then(Value::as_f64))
        });
    summary.or_else(|| {
        meta.get("credits")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("usage"))
            .and_then(|usage| {
                usage
                    .as_f64()
                    .or_else(|| usage.get("value").and_then(Value::as_f64))
            })
    })
}

async fn emit_acp_update<W: AsyncWriteExt + Unpin>(update: &Value, writer: &mut W) -> Result<()> {
    let kind = update
        .get("sessionUpdate")
        .and_then(Value::as_str)
        .unwrap_or_default();
    match kind {
        "agent_message_chunk" => {
            if let Some(text) = update.get("content").and_then(extract_acp_content_text)
                && !text.is_empty()
            {
                write_frame(writer, &SlotStreamFrame::Text { text }).await?;
            }
        }
        "agent_thought_chunk" => {
            if let Some(text) = update.get("content").and_then(extract_acp_content_text)
                && !text.is_empty()
            {
                write_frame(writer, &SlotStreamFrame::Thought { text }).await?;
            }
        }
        "session_info_update" => {
            // v3 元数据：turn_completion 里带 credits 用量（只透传，不伪造 token 数）。
            let meta = update.get("_meta").and_then(|value| value.get("kiro"));
            if let Some(meta) = meta
                && meta.get("kind").and_then(Value::as_str) == Some("turn_completion")
                && let Some(credits) = extract_acp_turn_credits(meta)
            {
                write_frame(
                    writer,
                    &SlotStreamFrame::Usage {
                        input_tokens: None,
                        output_tokens: None,
                        credits: Some(credits),
                    },
                )
                .await?;
            }
        }
        _ => {}
    }
    Ok(())
}

async fn handle_acp_agent_request(message: &Value, auth_file: &Path) -> Value {
    let id = message.get("id").cloned().unwrap_or(Value::Null);
    let method = message.get("method").and_then(Value::as_str).unwrap_or("");
    match method {
        "_kiro/auth/getAccessToken" => match read_auth_file(auth_file) {
            Ok(auth) if auth.is_oauth() => {
                if let Some(token) = auth.oauth_access_token() {
                    let expires_at = auth.expires_at.clone().unwrap_or_default();
                    let mut result = json!({
                        "accessToken": token,
                        "expiresAt": expires_at,
                    });
                    if let Some(profile_arn) = auth.profile_arn.as_deref().filter(|v| !v.is_empty())
                    {
                        result["profileArn"] = json!(profile_arn);
                    }
                    if let Some(auth_method) = auth.auth_method.as_deref().filter(|v| !v.is_empty())
                    {
                        result["authMethod"] = json!(auth_method);
                    }
                    if let Some(provider) = auth.provider.as_deref().filter(|v| !v.is_empty()) {
                        result["provider"] = json!(provider);
                    }
                    json!({"jsonrpc": "2.0", "id": id, "result": result})
                } else {
                    json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "slot oauth access token missing"}})
                }
            }
            Ok(_) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": "slot is not in oauth auth mode"}})
            }
            Err(error) => {
                json!({"jsonrpc": "2.0", "id": id, "error": {"code": -32000, "message": error.to_string()}})
            }
        },
        "session/request_permission" => {
            let options = message
                .pointer("/params/options")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let option_id = options
                .iter()
                .find_map(|option| {
                    let id = option.get("optionId").and_then(Value::as_str)?;
                    matches!(id, "allow_once" | "accept" | "allow_always").then(|| id.to_string())
                })
                .or_else(|| {
                    options
                        .first()
                        .and_then(|option| option.get("optionId").and_then(Value::as_str))
                        .map(str::to_string)
                })
                .unwrap_or_else(|| "allow_once".to_string());
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {"outcome": {"outcome": "selected", "optionId": option_id}}
            })
        }
        "_kiro/terminal/shell_type" => {
            json!({"jsonrpc": "2.0", "id": id, "result": {"shellType": "bash"}})
        }
        _ => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": format!("Method not supported: {method}")}
        }),
    }
}

/// 运行 ACP 引擎的一次 prompt 请求。
#[cfg(unix)]
async fn run_acp_engine<W: AsyncWriteExt + Unpin>(
    state: &Arc<DaemonState>,
    request: &SlotChatRequest,
    session_id: Option<&str>,
    cancel_flag: &Arc<AtomicBool>,
    deadline_ms: u64,
    writer: &mut W,
    prompt_started: &mut bool,
) -> Result<()> {
    let auth = read_auth_file(&state.config.auth_file)?;
    tracing::debug!(
        region = auth.region.as_deref(),
        mode = %auth.mode,
        "ACP 引擎加载认证材料"
    );
    let mut guard = state.acp.lock().await;
    if guard.is_none() {
        *guard = Some(AcpClient::spawn(&state.config, &auth).await?);
    }
    let result: Result<()> = async {
        let client = guard.as_mut().expect("acp client 已初始化");
        client.ensure_initialized().await?;
        let mapped = session_id.and_then(|known| state.acp_sessions.lock().get(known).cloned());
        let acp_session = if let Some(mapped) = mapped {
            mapped
        } else {
            let created = client
                .session_new(&request.model, request.effort.as_deref())
                .await?;
            {
                let mut sessions = state.acp_sessions.lock();
                if sessions.len() >= 4096 {
                    sessions.clear();
                }
                if let Some(known) = session_id {
                    sessions.insert(known.to_string(), created.clone());
                }
                sessions.insert(created.clone(), created.clone());
            }
            write_frame(
                writer,
                &SlotStreamFrame::Session {
                    cli_session: created.clone(),
                },
            )
            .await?;
            created
        };
        *prompt_started = true;
        client
            .prompt_turn(
                &acp_session,
                &request.prompt,
                cancel_flag,
                deadline_ms,
                writer,
            )
            .await
    }
    .await;
    if result.is_err() {
        // ACP 子进程可能已死或协议失步：丢弃客户端，下次请求重新 spawn。
        state.acp_sessions.lock().clear();
        *guard = None;
    }
    result
}

#[cfg(not(unix))]
async fn run_acp_engine<W: AsyncWriteExt + Unpin>(
    _state: &Arc<DaemonState>,
    _request: &SlotChatRequest,
    _session_id: Option<&str>,
    _cancel_flag: &Arc<AtomicBool>,
    _deadline_ms: u64,
    _writer: &mut W,
) -> Result<()> {
    bail!("ACP 引擎只支持 Unix 槽位容器")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_config() -> SlotDaemonConfig {
        SlotDaemonConfig {
            slot_id: 7,
            socket_path: PathBuf::from("/tmp/slot-7.sock"),
            auth_file: PathBuf::from("/tmp/slot-7/auth.json"),
            state_dir: std::env::temp_dir().join("kiro-slot-daemon-test"),
            kiro_cli_bin: "kiro-cli".to_string(),
            cli_version: "3.14.0".to_string(),
            engine: "acp".to_string(),
            max_concurrent: 1,
            request_timeout_secs: 300,
            trust_all_tools: true,
        }
    }

    #[test]
    fn auth_file_parses_api_key_and_oauth_modes() {
        let api_key: SlotAuthFile =
            serde_json::from_str(r#"{"mode":"api_key","apiKey":"ksk_abc"}"#).unwrap();
        assert_eq!(api_key.api_key(), Some("ksk_abc"));
        assert!(!api_key.is_oauth());

        let oauth: SlotAuthFile = serde_json::from_str(
            r#"{"mode":"oauth","accessToken":"tok","expiresAt":"2026-12-31T12:00:00Z","profileArn":"arn:aws:codewhisperer:us-east-1:1:profile/X"}"#,
        )
        .unwrap();
        assert!(oauth.is_oauth());
        assert_eq!(oauth.oauth_access_token(), Some("tok"));
        assert_eq!(oauth.expires_at.as_deref(), Some("2026-12-31T12:00:00Z"));
    }

    #[test]
    fn chat_command_has_expected_flags_and_prompt() {
        let config = test_config();
        let auth = SlotAuthFile {
            mode: "api_key".to_string(),
            api_key: Some("ksk_test".to_string()),
            ..Default::default()
        };
        let request = SlotChatRequest {
            prompt: "Reply with exactly: OK".to_string(),
            cli_session: Some("sess_1".to_string()),
            model: "glm-5".to_string(),
            effort: Some("high".to_string()),
            trust_all_tools: true,
            cwd_policy: "neutral".to_string(),
            max_turns: 1,
        };
        let command = build_chat_command(&config, &auth, &request).unwrap();
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert_eq!(
            &args[0..4],
            &["chat", "--no-interactive", "--output-format", "stream-json"]
        );
        assert!(args.windows(2).any(|pair| pair == ["--model", "glm-5"]));
        assert!(args.windows(2).any(|pair| pair == ["--effort", "high"]));
        assert!(
            args.windows(2)
                .any(|pair| pair == ["--resume-id", "sess_1"])
        );
        assert!(args.contains(&"--trust-all-tools".to_string()));
        assert_eq!(
            args.last().map(String::as_str),
            Some("Reply with exactly: OK")
        );
        let envs: HashMap<String, String> = command
            .as_std()
            .get_envs()
            .filter_map(|(key, value)| {
                Some((
                    key.to_string_lossy().to_string(),
                    value?.to_string_lossy().to_string(),
                ))
            })
            .collect();
        assert_eq!(
            envs.get("KIRO_API_KEY").map(String::as_str),
            Some("ksk_test")
        );
        assert_eq!(
            envs.get("KIRO_NO_AUTO_UPDATE").map(String::as_str),
            Some("1")
        );
        assert!(!envs.contains_key("SLOT_EGRESS_SOCKS5"));
        assert!(!envs.contains_key("SLOT_DAEMON_TOKEN"));
        assert!(!envs.contains_key("SLOT_MACHINE_ID"));
        assert!(envs.contains_key("PATH"));
        assert!(envs.contains_key("TZ"));
        assert!(envs.contains_key("LANG"));
        assert!(envs.contains_key("LC_ALL"));
    }

    #[test]
    fn acp_command_switches_auth_method_by_credential_mode() {
        let config = test_config();
        let oauth = SlotAuthFile {
            mode: "oauth".to_string(),
            access_token: Some("tok".to_string()),
            ..Default::default()
        };
        let command = build_acp_command(&config, &oauth);
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert_eq!(
            &args[0..4],
            &["acp", "--agent-engine", "v3", "--auth-method"]
        );
        assert_eq!(args[4], "client");

        let api_key = SlotAuthFile {
            mode: "api_key".to_string(),
            api_key: Some("ksk_test".to_string()),
            ..Default::default()
        };
        let command = build_acp_command(&config, &api_key);
        let args: Vec<String> = command
            .as_std()
            .get_args()
            .map(|arg| arg.to_string_lossy().to_string())
            .collect();
        assert_eq!(args[4], "cli");
    }

    #[tokio::test]
    async fn acp_get_access_token_request_is_answered_from_auth_file() {
        let dir =
            std::env::temp_dir().join(format!("kiro-slot-auth-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).unwrap();
        let auth_path = dir.join("auth.json");
        std::fs::write(
            &auth_path,
            serde_json::to_string(&json!({
                "mode": "oauth",
                "accessToken": "oauth-token-1",
                "expiresAt": "2026-12-31T23:59:59Z",
                "profileArn": "arn:aws:codewhisperer:us-east-1:1:profile/X",
                "provider": "Github"
            }))
            .unwrap(),
        )
        .unwrap();
        let message =
            json!({"jsonrpc":"2.0","id":9,"method":"_kiro/auth/getAccessToken","params":{}});
        let response = handle_acp_agent_request(&message, &auth_path).await;
        assert_eq!(response["id"], 9);
        assert_eq!(response["result"]["accessToken"], "oauth-token-1");
        assert_eq!(response["result"]["expiresAt"], "2026-12-31T23:59:59Z");
        assert_eq!(response["result"]["provider"], "Github");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn acp_permission_request_selects_allow_option() {
        let message = json!({
            "jsonrpc":"2.0","id":3,"method":"session/request_permission",
            "params":{"options":[{"optionId":"reject_once"},{"optionId":"allow_once"}]}
        });
        let response = handle_acp_agent_request(&message, Path::new("/nonexistent")).await;
        assert_eq!(response["result"]["outcome"]["optionId"], "allow_once");
    }

    #[tokio::test]
    async fn acp_update_emits_text_and_usage_frames() {
        let mut out: Vec<u8> = Vec::new();
        emit_acp_update(
            &json!({
                "sessionUpdate": "agent_message_chunk",
                "content": {"type": "text", "text": "ACP-OK"}
            }),
            &mut out,
        )
        .await
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"slot_event\":\"text\""));
        assert!(text.contains("ACP-OK"));

        let mut out: Vec<u8> = Vec::new();
        emit_acp_update(
            &json!({
                "sessionUpdate": "session_info_update",
                "_meta": {"kiro": {"kind": "turn_completion", "promptTurnSummaries": [{"usage": {"value": 1.25, "unit": "credit"}}]}}
            }),
            &mut out,
        )
        .await
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"credits\":1.25"));
    }

    #[tokio::test]
    async fn acp_update_reads_numeric_turn_completion_usage() {
        let mut out: Vec<u8> = Vec::new();
        emit_acp_update(
            &json!({
                "sessionUpdate": "session_info_update",
                "_meta": {"kiro": {"kind": "turn_completion", "promptTurnSummaries": [{"unit": "credit", "unitPlural": "credits", "usage": 0.17115890000000003}]}}
            }),
            &mut out,
        )
        .await
        .unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("\"credits\":0.1711589"));
    }

    #[test]
    fn acp_turn_credits_fall_back_to_session_usage() {
        let meta = json!({"kind": "session_usage", "credits": [{"usage": 0.5, "unit": "credit"}]});
        assert_eq!(extract_acp_turn_credits(&meta), Some(0.5));
        let meta = json!({"kind": "turn_completion", "promptTurnSummaries": []});
        assert_eq!(extract_acp_turn_credits(&meta), None);
    }
}
