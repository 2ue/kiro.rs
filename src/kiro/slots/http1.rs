//! 最小 HTTP/1.1 工具：槽位进程总线（UDS）与 Docker Engine API 共用。
//!
//! 只覆盖本项目需要的部分：请求行 + 头 + 定长 body；响应状态行 + 头 +
//! Content-Length / chunked / 读到 EOF 三种 body 形态，以及 chunked 流式逐行读取。

use std::collections::HashMap;

use anyhow::{Context, Result, bail};
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

#[derive(Debug, Clone)]
pub struct HttpResponseHead {
    pub status: u16,
    #[allow(dead_code)]
    pub reason: String,
    pub headers: HashMap<String, String>,
}

impl HttpResponseHead {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(String::as_str)
    }

    pub fn is_chunked(&self) -> bool {
        self.header("transfer-encoding")
            .is_some_and(|value| value.to_ascii_lowercase().contains("chunked"))
    }

    pub fn content_length(&self) -> Option<usize> {
        self.header("content-length")
            .and_then(|value| value.trim().parse().ok())
    }
}

pub async fn write_http_request<W: AsyncWrite + Unpin>(
    writer: &mut W,
    method: &str,
    path: &str,
    headers: &[(&str, String)],
    body: &[u8],
) -> Result<()> {
    let mut head = format!("{method} {path} HTTP/1.1\r\n");
    let mut has_host = false;
    let mut has_length = false;
    for (name, value) in headers {
        if name.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        if name.eq_ignore_ascii_case("content-length") {
            has_length = true;
        }
        head.push_str(name);
        head.push_str(": ");
        head.push_str(value);
        head.push_str("\r\n");
    }
    if !has_host {
        head.push_str("Host: localhost\r\n");
    }
    if !has_length {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("\r\n");
    writer.write_all(head.as_bytes()).await?;
    if !body.is_empty() {
        writer.write_all(body).await?;
    }
    writer.flush().await?;
    Ok(())
}

pub async fn read_response_head<R: AsyncBufRead + Unpin>(
    reader: &mut R,
) -> Result<HttpResponseHead> {
    let mut line = String::new();
    let read = reader.read_line(&mut line).await?;
    if read == 0 {
        bail!("连接在响应头之前关闭");
    }
    let trimmed = line.trim_end_matches(['\r', '\n']);
    let mut parts = trimmed.splitn(3, ' ');
    let version = parts.next().unwrap_or("");
    if !version.starts_with("HTTP/") {
        bail!("无效的 HTTP 状态行: {trimmed}");
    }
    let status: u16 = parts
        .next()
        .unwrap_or("")
        .parse()
        .with_context(|| format!("无效的 HTTP 状态码: {trimmed}"))?;
    let reason = parts.next().unwrap_or("").to_string();
    let mut headers = HashMap::new();
    loop {
        let mut header_line = String::new();
        let read = reader.read_line(&mut header_line).await?;
        if read == 0 {
            break;
        }
        let header = header_line.trim_end_matches(['\r', '\n']);
        if header.is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':') {
            headers.insert(name.trim().to_ascii_lowercase(), value.trim().to_string());
        }
    }
    Ok(HttpResponseHead {
        status,
        reason,
        headers,
    })
}

pub async fn read_response_body<R: AsyncBufRead + Unpin>(
    reader: &mut R,
    head: &HttpResponseHead,
) -> Result<Vec<u8>> {
    if head.is_chunked() {
        return read_chunked_body(reader).await;
    }
    if let Some(length) = head.content_length() {
        let mut buf = vec![0u8; length];
        reader.read_exact(&mut buf).await?;
        return Ok(buf);
    }
    let mut buf = Vec::new();
    reader.read_to_end(&mut buf).await?;
    Ok(buf)
}

pub async fn read_chunked_body<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    loop {
        let mut size_line = String::new();
        let read = reader.read_line(&mut size_line).await?;
        if read == 0 {
            break;
        }
        let size_text = size_line.trim().split(';').next().unwrap_or("");
        let size = usize::from_str_radix(size_text.trim(), 16)
            .with_context(|| format!("无效的 chunk 长度: {size_text:?}"))?;
        if size == 0 {
            consume_chunked_trailers(reader).await?;
            break;
        }
        let mut chunk = vec![0u8; size];
        reader.read_exact(&mut chunk).await?;
        out.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader.read_exact(&mut crlf).await?;
    }
    Ok(out)
}

async fn consume_chunked_trailers<R: AsyncBufRead + Unpin>(reader: &mut R) -> Result<()> {
    loop {
        let mut trailer = String::new();
        let read = reader.read_line(&mut trailer).await?;
        if read == 0 || trailer.trim().is_empty() {
            break;
        }
    }
    Ok(())
}

/// 按行读取 chunked 流（跨 chunk 边界拼接），用于总线 NDJSON 事件流。
pub struct ChunkedLineReader<R: AsyncBufRead + Unpin> {
    reader: R,
    remaining: usize,
    done: bool,
    pending: Vec<u8>,
}

impl<R: AsyncBufRead + Unpin> ChunkedLineReader<R> {
    pub fn new(reader: R) -> Self {
        Self {
            reader,
            remaining: 0,
            done: false,
            pending: Vec::new(),
        }
    }

    pub async fn next_line(&mut self) -> Result<Option<String>> {
        loop {
            if let Some(position) = self.pending.iter().position(|byte| *byte == b'\n') {
                let line: Vec<u8> = self.pending.drain(..=position).collect();
                let text = String::from_utf8_lossy(&line)
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                return Ok(Some(text));
            }
            if self.done {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let rest = std::mem::take(&mut self.pending);
                let text = String::from_utf8_lossy(&rest)
                    .trim_end_matches(['\r', '\n'])
                    .to_string();
                return Ok(Some(text));
            }
            if self.remaining == 0 {
                let mut size_line = String::new();
                let read = self.reader.read_line(&mut size_line).await?;
                if read == 0 {
                    self.done = true;
                    continue;
                }
                let size_text = size_line.trim().split(';').next().unwrap_or("");
                let size = usize::from_str_radix(size_text.trim(), 16)
                    .with_context(|| format!("无效的 chunk 长度: {size_text:?}"))?;
                if size == 0 {
                    consume_chunked_trailers(&mut self.reader).await?;
                    self.done = true;
                    continue;
                }
                self.remaining = size;
            }
            let to_read = self.remaining.min(8192);
            let mut chunk = vec![0u8; to_read];
            let read = self.reader.read(&mut chunk).await?;
            if read == 0 {
                self.done = true;
                continue;
            }
            self.pending.extend_from_slice(&chunk[..read]);
            self.remaining -= read;
            if self.remaining == 0 {
                let mut crlf = [0u8; 2];
                if let Err(error) = self.reader.read_exact(&mut crlf).await {
                    self.done = true;
                    if !self.pending.is_empty() {
                        tracing::debug!(error = %error, "chunked 流结尾缺少 CRLF");
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{BufReader, duplex};

    #[tokio::test]
    async fn request_and_response_roundtrip_over_duplex() {
        let (mut client, server) = duplex(64 * 1024);
        let server_task = tokio::spawn(async move {
            let (read_half, mut write_half) = tokio::io::split(server);
            let mut reader = BufReader::new(read_half);
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert_eq!(line.trim(), "POST /internal/v1/chat HTTP/1.1");
            let mut content_length = 0usize;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).await.unwrap();
                let header = header.trim_end_matches(['\r', '\n']);
                if header.is_empty() {
                    break;
                }
                if let Some((name, value)) = header.split_once(':')
                    && name.eq_ignore_ascii_case("content-length")
                {
                    content_length = value.trim().parse().unwrap();
                }
            }
            let mut body = vec![0u8; content_length];
            reader.read_exact(&mut body).await.unwrap();
            assert_eq!(body, b"{\"ok\":true}");
            write_half
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
        });

        write_http_request(
            &mut client,
            "POST",
            "/internal/v1/chat",
            &[("Content-Type", "application/json".to_string())],
            b"{\"ok\":true}",
        )
        .await
        .unwrap();
        let (read_half, _write_half) = tokio::io::split(client);
        let mut reader = BufReader::new(read_half);
        let head = read_response_head(&mut reader).await.unwrap();
        assert_eq!(head.status, 200);
        assert_eq!(head.content_length(), Some(2));
        let body = read_response_body(&mut reader, &head).await.unwrap();
        assert_eq!(body, b"ok");
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn chunked_lines_split_across_chunks_are_reassembled() {
        let payload = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\n{\"a\":1\r\n6\r\n,\"b\":2\r\n1\r\n}\r\n1\r\n\n\r\n0\r\n\r\n";
        let mut reader = BufReader::new(std::io::Cursor::new(payload.to_vec()));
        let head = read_response_head(&mut reader).await.unwrap();
        assert!(head.is_chunked());
        let mut lines = ChunkedLineReader::new(reader);
        assert_eq!(
            lines.next_line().await.unwrap().as_deref(),
            Some("{\"a\":1,\"b\":2}")
        );
        assert_eq!(lines.next_line().await.unwrap(), None);
    }

    #[tokio::test]
    async fn read_chunked_body_collects_all_chunks() {
        let payload = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
        let mut reader = BufReader::new(std::io::Cursor::new(payload.to_vec()));
        let head = read_response_head(&mut reader).await.unwrap();
        let body = read_response_body(&mut reader, &head).await.unwrap();
        assert_eq!(body, b"hello world");
    }

    #[tokio::test]
    async fn rejects_invalid_status_line() {
        let mut reader = BufReader::new(std::io::Cursor::new(b"garbage\r\n".to_vec()));
        assert!(read_response_head(&mut reader).await.is_err());
    }
}
