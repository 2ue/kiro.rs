//! P2-1 槽位容器编排的最小 Docker Engine API 客户端。
//!
//! 只走 Docker daemon 的 Unix socket（生产形态是 Linux 容器间通信；Windows 开发机
//! 没有 Docker 时所有调用返回明确错误，由 `DockerApi` trait 的测试替身覆盖编排逻辑）。
//! 请求/响应解析复用 `http1` 模块，不引入额外依赖。

use std::future::Future;
use std::pin::Pin;

use anyhow::{Context, Result, bail};
use serde_json::{Value, json};

pub type BoxFut<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContainerInfo {
    pub id: String,
    pub name: String,
    pub image: String,
    pub state: String,
    pub running: bool,
    pub exit_code: Option<i64>,
    pub started_at: Option<String>,
    pub health: Option<String>,
}

#[derive(Debug, Clone)]
pub struct ContainerSpec {
    pub name: String,
    pub image: String,
    pub hostname: String,
    pub env: Vec<(String, String)>,
    pub labels: Vec<(String, String)>,
    pub binds: Vec<String>,
    pub network: Option<String>,
    pub memory_bytes: Option<i64>,
    pub restart_policy: String,
    pub cmd: Vec<String>,
    pub working_dir: Option<String>,
    pub user: Option<String>,
}

impl ContainerSpec {
    pub fn to_create_body(&self) -> Value {
        let env: Vec<String> = self
            .env
            .iter()
            .map(|(key, value)| format!("{key}={value}"))
            .collect();
        let labels: serde_json::Map<String, Value> = self
            .labels
            .iter()
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect();
        let mut host_config = serde_json::Map::new();
        if !self.binds.is_empty() {
            host_config.insert("Binds".to_string(), json!(self.binds));
        }
        if let Some(network) = &self.network {
            host_config.insert("NetworkMode".to_string(), json!(network));
        }
        if let Some(memory) = self.memory_bytes {
            host_config.insert("Memory".to_string(), json!(memory));
        }
        if !self.restart_policy.is_empty() {
            host_config.insert(
                "RestartPolicy".to_string(),
                json!({ "Name": self.restart_policy }),
            );
        }
        let mut body = serde_json::Map::new();
        body.insert("Image".to_string(), json!(self.image));
        body.insert("Hostname".to_string(), json!(self.hostname));
        body.insert("Env".to_string(), json!(env));
        body.insert("Labels".to_string(), Value::Object(labels));
        if !self.cmd.is_empty() {
            body.insert("Cmd".to_string(), json!(self.cmd));
        }
        if let Some(working_dir) = &self.working_dir {
            body.insert("WorkingDir".to_string(), json!(working_dir));
        }
        if let Some(user) = &self.user {
            body.insert("User".to_string(), json!(user));
        }
        body.insert("HostConfig".to_string(), Value::Object(host_config));
        Value::Object(body)
    }
}

pub trait DockerApi: Send + Sync {
    fn inspect_container(&self, name: &str) -> BoxFut<'_, Result<Option<ContainerInfo>>>;
    fn create_container(&self, spec: &ContainerSpec) -> BoxFut<'_, Result<String>>;
    fn start_container(&self, name: &str) -> BoxFut<'_, Result<()>>;
    fn stop_container(&self, name: &str, timeout_secs: u64) -> BoxFut<'_, Result<()>>;
    fn remove_container(&self, name: &str, force: bool) -> BoxFut<'_, Result<()>>;
    fn container_logs(&self, name: &str, tail: usize) -> BoxFut<'_, Result<String>>;
    fn ensure_network(&self, name: &str, pool_cidr: &str) -> BoxFut<'_, Result<()>>;
    fn remove_network(&self, name: &str) -> BoxFut<'_, Result<()>>;
    fn list_container_names(&self) -> BoxFut<'_, Result<Vec<String>>>;
    fn list_network_names(&self) -> BoxFut<'_, Result<Vec<String>>>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Ipv4Cidr {
    start: u32,
    end: u32,
}

fn parse_ipv4_cidr(value: &str) -> Option<Ipv4Cidr> {
    let (addr, prefix) = value.trim().split_once('/')?;
    let addr = addr.parse::<std::net::Ipv4Addr>().ok()?;
    let prefix = prefix.parse::<u8>().ok()?;
    if prefix > 32 {
        return None;
    }
    let mask = if prefix == 0 {
        0
    } else {
        u32::MAX << (32 - prefix)
    };
    let start = u32::from(addr) & mask;
    let end = start | !mask;
    Some(Ipv4Cidr { start, end })
}

fn format_ipv4_cidr(value: u32, prefix: u8) -> String {
    format!("{}/{}", std::net::Ipv4Addr::from(value), prefix)
}

fn cidr_overlaps(a: Ipv4Cidr, b: Ipv4Cidr) -> bool {
    a.start <= b.end && b.start <= a.end
}

fn pick_free_slot_subnet(pool_cidr: &str, used: &[Ipv4Cidr]) -> Result<String> {
    let pool = parse_ipv4_cidr(pool_cidr)
        .ok_or_else(|| anyhow::anyhow!("无效的槽位网络地址池: {pool_cidr}"))?;
    if !pool_cidr
        .trim()
        .split_once('/')
        .and_then(|(_, prefix)| prefix.parse::<u8>().ok())
        .is_some_and(|prefix| (8..=24).contains(&prefix))
    {
        bail!("槽位网络地址池 {pool_cidr} 前缀必须在 8..=24");
    }
    let mut candidate = pool.start;
    loop {
        if candidate > pool.end || candidate.checked_add(255).is_none() {
            break;
        }
        let block = Ipv4Cidr {
            start: candidate,
            end: candidate + 255,
        };
        if !used.iter().any(|used| cidr_overlaps(block, *used)) {
            return Ok(format_ipv4_cidr(candidate, 24));
        }
        let Some(next) = candidate.checked_add(256) else {
            break;
        };
        if next <= candidate {
            break;
        }
        candidate = next;
    }
    bail!("槽位网络地址池 {pool_cidr} 内没有空闲的 /24 子网")
}

fn parse_network_subnets(body: &[u8]) -> Vec<Ipv4Cidr> {
    let Ok(value) = serde_json::from_slice::<Value>(body) else {
        return Vec::new();
    };
    let mut used = Vec::new();
    let Some(networks) = value.as_array() else {
        return used;
    };
    for network in networks {
        let Some(configs) = network.pointer("/IPAM/Config").and_then(Value::as_array) else {
            continue;
        };
        for config in configs {
            if let Some(subnet) = config.get("Subnet").and_then(Value::as_str)
                && let Some(cidr) = parse_ipv4_cidr(subnet)
            {
                used.push(cidr);
            }
        }
    }
    used
}

pub struct DockerClient {
    socket_path: String,
}

impl DockerClient {
    pub fn new(socket_path: impl Into<String>) -> Self {
        Self {
            socket_path: socket_path.into(),
        }
    }

    #[cfg(unix)]
    async fn request(
        &self,
        method: &str,
        path: &str,
        body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>)> {
        use tokio::io::BufReader;

        use super::http1::{read_response_body, read_response_head, write_http_request};

        let stream = tokio::net::UnixStream::connect(&self.socket_path)
            .await
            .with_context(|| format!("连接 Docker socket 失败: {}", self.socket_path))?;
        let (read_half, mut write_half) = tokio::io::split(stream);
        let body_bytes = match body {
            Some(value) => serde_json::to_vec(value)?,
            None => Vec::new(),
        };
        let headers = vec![
            ("Host", "docker".to_string()),
            ("Content-Type", "application/json".to_string()),
            ("Connection", "close".to_string()),
        ];
        write_http_request(&mut write_half, method, path, &headers, &body_bytes).await?;
        let mut reader = BufReader::new(read_half);
        let head = read_response_head(&mut reader).await?;
        let response_body = read_response_body(&mut reader, &head).await?;
        Ok((head.status, response_body))
    }

    #[cfg(not(unix))]
    async fn request(
        &self,
        _method: &str,
        _path: &str,
        _body: Option<&Value>,
    ) -> Result<(u16, Vec<u8>)> {
        bail!(
            "当前平台不支持 Docker Unix socket 编排（socket: {}）；请在 Linux 宿主机运行槽位编排",
            self.socket_path
        )
    }
}

fn parse_inspect(body: &[u8]) -> Result<ContainerInfo> {
    let value: Value = serde_json::from_slice(body).context("解析 Docker inspect 响应失败")?;
    let id = value
        .get("Id")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let name = value
        .get("Name")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim_start_matches('/')
        .to_string();
    let image = value
        .pointer("/Config/Image")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let state = value
        .pointer("/State/Status")
        .and_then(Value::as_str)
        .unwrap_or("unknown")
        .to_string();
    let running = value
        .pointer("/State/Running")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let exit_code = value.pointer("/State/ExitCode").and_then(Value::as_i64);
    let started_at = value
        .pointer("/State/StartedAt")
        .and_then(Value::as_str)
        .map(str::to_string);
    let health = value
        .pointer("/State/Health/Status")
        .and_then(Value::as_str)
        .map(str::to_string);
    Ok(ContainerInfo {
        id,
        name,
        image,
        state,
        running,
        exit_code,
        started_at,
        health,
    })
}

/// 解码 Docker logs 的多路复用帧（8 字节头 + payload）。
pub fn decode_docker_log_frames(raw: &[u8]) -> String {
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset + 8 <= raw.len() {
        let size = u32::from_be_bytes([
            raw[offset + 4],
            raw[offset + 5],
            raw[offset + 6],
            raw[offset + 7],
        ]) as usize;
        offset += 8;
        if offset + size > raw.len() {
            out.extend_from_slice(&raw[offset..]);
            break;
        }
        out.extend_from_slice(&raw[offset..offset + size]);
        offset += size;
    }
    if offset == 0 {
        return String::from_utf8_lossy(raw).to_string();
    }
    String::from_utf8_lossy(&out).to_string()
}

fn error_snippet(status: u16, body: &[u8]) -> String {
    let text = String::from_utf8_lossy(body);
    let text = text.trim();
    if text.len() > 300 {
        format!("HTTP {status}: {}…", &text[..300])
    } else if text.is_empty() {
        format!("HTTP {status}")
    } else {
        format!("HTTP {status}: {text}")
    }
}

impl DockerApi for DockerClient {
    fn inspect_container(&self, name: &str) -> BoxFut<'_, Result<Option<ContainerInfo>>> {
        let name = name.to_string();
        Box::pin(async move {
            let (status, body) = self
                .request("GET", &format!("/containers/{name}/json"), None)
                .await?;
            if status == 404 {
                return Ok(None);
            }
            if status != 200 {
                bail!("inspect 容器 {name} 失败: {}", error_snippet(status, &body));
            }
            parse_inspect(&body).map(Some)
        })
    }

    fn create_container(&self, spec: &ContainerSpec) -> BoxFut<'_, Result<String>> {
        let spec = spec.clone();
        Box::pin(async move {
            let body = spec.to_create_body();
            let (status, response) = self
                .request(
                    "POST",
                    &format!("/containers/create?name={}", spec.name),
                    Some(&body),
                )
                .await?;
            if status != 201 {
                bail!(
                    "创建容器 {} 失败: {}",
                    spec.name,
                    error_snippet(status, &response)
                );
            }
            let value: Value =
                serde_json::from_slice(&response).context("解析 Docker create 响应失败")?;
            let id = value
                .get("Id")
                .and_then(Value::as_str)
                .filter(|id| !id.is_empty())
                .ok_or_else(|| anyhow::anyhow!("Docker create 响应缺少容器 ID"))?;
            Ok(id.to_string())
        })
    }

    fn start_container(&self, name: &str) -> BoxFut<'_, Result<()>> {
        let name = name.to_string();
        Box::pin(async move {
            let (status, body) = self
                .request("POST", &format!("/containers/{name}/start"), None)
                .await?;
            if status == 204 || status == 304 || status == 200 {
                Ok(())
            } else {
                bail!("启动容器 {name} 失败: {}", error_snippet(status, &body));
            }
        })
    }

    fn stop_container(&self, name: &str, timeout_secs: u64) -> BoxFut<'_, Result<()>> {
        let name = name.to_string();
        Box::pin(async move {
            let (status, body) = self
                .request(
                    "POST",
                    &format!("/containers/{name}/stop?t={timeout_secs}"),
                    None,
                )
                .await?;
            if status == 204 || status == 304 || status == 200 {
                Ok(())
            } else {
                bail!("停止容器 {name} 失败: {}", error_snippet(status, &body));
            }
        })
    }

    fn remove_container(&self, name: &str, force: bool) -> BoxFut<'_, Result<()>> {
        let name = name.to_string();
        Box::pin(async move {
            let force = if force { "true" } else { "false" };
            let (status, body) = self
                .request("DELETE", &format!("/containers/{name}?force={force}"), None)
                .await?;
            if status == 204 || status == 404 || status == 200 {
                Ok(())
            } else {
                bail!("删除容器 {name} 失败: {}", error_snippet(status, &body));
            }
        })
    }

    fn container_logs(&self, name: &str, tail: usize) -> BoxFut<'_, Result<String>> {
        let name = name.to_string();
        Box::pin(async move {
            let (status, body) = self
                .request(
                    "GET",
                    &format!("/containers/{name}/logs?stdout=1&stderr=1&tail={tail}"),
                    None,
                )
                .await?;
            if status != 200 {
                bail!("读取容器 {name} 日志失败: {}", error_snippet(status, &body));
            }
            Ok(decode_docker_log_frames(&body))
        })
    }

    fn ensure_network(&self, name: &str, pool_cidr: &str) -> BoxFut<'_, Result<()>> {
        let name = name.to_string();
        let pool_cidr = pool_cidr.to_string();
        Box::pin(async move {
            let (status, body) = self
                .request("GET", &format!("/networks/{name}"), None)
                .await?;
            if status == 200 {
                return Ok(());
            }
            if status != 404 {
                bail!("查询槽位网络 {name} 失败: {}", error_snippet(status, &body));
            }
            let mut rejected: Vec<Ipv4Cidr> = Vec::new();
            for _ in 0..64 {
                let (status, networks_body) = self.request("GET", "/networks", None).await?;
                if status != 200 {
                    bail!(
                        "列出现有 Docker 网络失败: {}",
                        error_snippet(status, &networks_body)
                    );
                }
                let mut used = parse_network_subnets(&networks_body);
                used.extend(rejected.iter().copied());
                let subnet = pick_free_slot_subnet(&pool_cidr, &used)?;
                let body = json!({
                    "Name": name,
                    "Driver": "bridge",
                    "CheckDuplicate": true,
                    "IPAM": {
                        "Driver": "default",
                        "Config": [{ "Subnet": subnet }]
                    }
                });
                let (status, response) = self
                    .request("POST", "/networks/create", Some(&body))
                    .await?;
                if status == 201 || status == 200 {
                    return Ok(());
                }
                let response_text = String::from_utf8_lossy(&response);
                if status == 409 || response_text.contains("already exists") {
                    return Ok(());
                }
                let lowered = response_text.to_ascii_lowercase();
                let retryable_subnet_error = status == 400
                    && (lowered.contains("overlap")
                        || lowered.contains("address pool")
                        || lowered.contains("subnet")
                        || lowered.contains("pool"));
                if retryable_subnet_error && let Some(cidr) = parse_ipv4_cidr(&subnet) {
                    rejected.push(cidr);
                    continue;
                }
                bail!(
                    "创建槽位网络 {name} 失败: {}",
                    error_snippet(status, &response)
                );
            }
            bail!("创建槽位网络 {name} 失败: 地址池 {pool_cidr} 内没有可用的 /24 子网");
        })
    }

    fn remove_network(&self, name: &str) -> BoxFut<'_, Result<()>> {
        let name = name.to_string();
        Box::pin(async move {
            let (status, body) = self
                .request("DELETE", &format!("/networks/{name}"), None)
                .await?;
            if status == 204 || status == 404 || status == 200 {
                return Ok(());
            }
            bail!("删除槽位网络 {name} 失败: {}", error_snippet(status, &body));
        })
    }

    fn list_container_names(&self) -> BoxFut<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let (status, body) = self.request("GET", "/containers/json?all=1", None).await?;
            if status != 200 {
                bail!("列出槽位容器失败: {}", error_snippet(status, &body));
            }
            let value: Value = serde_json::from_slice(&body).context("解析 Docker 容器列表失败")?;
            let mut names = Vec::new();
            for container in value.as_array().into_iter().flatten() {
                for name in container
                    .get("Names")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                {
                    names.push(name.trim_start_matches('/').to_string());
                }
            }
            Ok(names)
        })
    }

    fn list_network_names(&self) -> BoxFut<'_, Result<Vec<String>>> {
        Box::pin(async move {
            let (status, body) = self.request("GET", "/networks", None).await?;
            if status != 200 {
                bail!("列出槽位网络失败: {}", error_snippet(status, &body));
            }
            let value: Value = serde_json::from_slice(&body).context("解析 Docker 网络列表失败")?;
            let mut names = Vec::new();
            for network in value.as_array().into_iter().flatten() {
                if let Some(name) = network.get("Name").and_then(Value::as_str) {
                    names.push(name.to_string());
                }
            }
            Ok(names)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn create_body_contains_identity_env_binds_and_restart_policy() {
        let spec = ContainerSpec {
            name: "kiro-slot-7".to_string(),
            image: "kiro-slot-base:3.14.0".to_string(),
            hostname: "alexchen-1a2b".to_string(),
            env: vec![
                ("SLOT_ID".to_string(), "7".to_string()),
                (
                    "SLOT_MACHINE_ID".to_string(),
                    "0123456789abcdef0123456789abcdef".to_string(),
                ),
            ],
            labels: vec![("kiro.slot".to_string(), "7".to_string())],
            binds: vec![
                "/run/kiro/slots:/run/kiro-slot".to_string(),
                "/var/lib/kiro-rs/slots/7:/var/lib/kiro-slot".to_string(),
            ],
            network: Some("kiro-slot-net-7".to_string()),
            memory_bytes: Some(512 * 1024 * 1024),
            restart_policy: "unless-stopped".to_string(),
            cmd: vec!["kiro-rs".to_string(), "slot-daemon".to_string()],
            working_dir: Some("/home/kiro".to_string()),
            user: None,
        };
        let body = spec.to_create_body();
        assert_eq!(body["Hostname"], "alexchen-1a2b");
        assert_eq!(body["Env"][0], "SLOT_ID=7");
        assert_eq!(body["Labels"]["kiro.slot"], "7");
        assert_eq!(
            body["HostConfig"]["Binds"][0],
            "/run/kiro/slots:/run/kiro-slot"
        );
        assert_eq!(body["HostConfig"]["NetworkMode"], "kiro-slot-net-7");
        assert_eq!(body["HostConfig"]["Memory"], 512 * 1024 * 1024u64);
        assert_eq!(
            body["HostConfig"]["RestartPolicy"]["Name"],
            "unless-stopped"
        );
        assert_eq!(body["Cmd"][0], "kiro-rs");
        assert_eq!(body["Cmd"][1], "slot-daemon");
    }

    #[test]
    fn inspect_parser_reads_state_and_health() {
        let raw = br#"{
            "Id": "abc123",
            "Name": "/kiro-slot-9",
            "Config": {"Image": "kiro-slot-base:3.14.0"},
            "State": {"Status": "running", "Running": true, "ExitCode": 0,
                      "StartedAt": "2026-12-31T00:00:00Z", "Health": {"Status": "healthy"}}
        }"#;
        let info = parse_inspect(raw).unwrap();
        assert_eq!(info.id, "abc123");
        assert_eq!(info.name, "kiro-slot-9");
        assert!(info.running);
        assert_eq!(info.health.as_deref(), Some("healthy"));
    }

    #[test]
    fn docker_log_frames_are_demultiplexed() {
        let mut raw = Vec::new();
        for payload in [b"hello ".as_slice(), b"world\n".as_slice()] {
            raw.push(1);
            raw.extend_from_slice(&[0, 0, 0]);
            raw.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            raw.extend_from_slice(payload);
        }
        assert_eq!(decode_docker_log_frames(&raw), "hello world\n");
    }

    #[test]
    fn subnet_allocator_skips_used_and_invalid_networks() {
        let used = parse_network_subnets(
            br#"[
                {"IPAM":{"Config":[{"Subnet":"10.64.0.0/24"}]}},
                {"IPAM":{"Config":[{"Subnet":"10.64.1.0/24"}]}},
                {"IPAM":{"Config":[{"Subnet":"172.18.0.0/16"}]}}
            ]"#,
        );
        assert_eq!(used.len(), 3);
        assert_eq!(
            pick_free_slot_subnet("10.64.0.0/10", &used).unwrap(),
            "10.64.2.0/24"
        );
        assert_eq!(
            pick_free_slot_subnet("10.64.0.0/22", &used).unwrap(),
            "10.64.2.0/24"
        );
        assert!(pick_free_slot_subnet("10.64.0.0/25", &used).is_err());
        assert!(pick_free_slot_subnet("not-a-cidr", &used).is_err());
    }

    #[test]
    fn subnet_allocator_exhaustion_is_explicit() {
        let used = vec![
            parse_ipv4_cidr("10.64.0.0/24").unwrap(),
            parse_ipv4_cidr("10.64.1.0/24").unwrap(),
        ];
        assert!(pick_free_slot_subnet("10.64.0.0/23", &used).is_err());
    }
}
