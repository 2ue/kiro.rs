#[allow(unused_imports)]
use super::*;

pub(crate) fn remaining_shutdown_budget(
    deadline: Instant,
    stage_limit: StdDuration,
) -> StdDuration {
    deadline
        .saturating_duration_since(Instant::now())
        .min(stage_limit)
}

pub(crate) async fn abort_task_with_timeout<T>(
    task_name: &'static str,
    task: tokio::task::JoinHandle<T>,
) {
    task.abort();
    if tokio::time::timeout(ABORTED_TASK_JOIN_TIMEOUT, task)
        .await
        .is_err()
    {
        tracing::warn!(
            task = task_name,
            timeout_ms = ABORTED_TASK_JOIN_TIMEOUT.as_millis() as u64,
            "等待已中止后台任务退出超时，丢弃任务句柄"
        );
    }
}

/// `on_shutdown_signal` runs as soon as the stop signal arrives, before in-flight connections
/// are drained: the container may be killed before draining finishes.
/// Idle time before the first keepalive probe on a client connection, then the probe interval.
pub(crate) const CLIENT_TCP_KEEPALIVE_TIME: StdDuration = StdDuration::from_secs(60);
pub(crate) const CLIENT_TCP_KEEPALIVE_INTERVAL: StdDuration = StdDuration::from_secs(10);

/// A client that vanished without closing (network cut, host gone) is otherwise only noticed
/// when a write fails. While its socket buffer is full nothing writes, the response body is not
/// polled, and the request keeps its credential slot until the kernel gives up retransmitting
/// (about 15 minutes on Linux) or forever. Keepalive probes surface the dead peer in minutes.
pub(crate) fn enable_client_tcp_keepalive(stream: &mut tokio::net::TcpStream) {
    let keepalive = socket2::TcpKeepalive::new()
        .with_time(CLIENT_TCP_KEEPALIVE_TIME)
        .with_interval(CLIENT_TCP_KEEPALIVE_INTERVAL);
    if let Err(err) = socket2::SockRef::from(&*stream).set_tcp_keepalive(&keepalive) {
        tracing::debug!("设置客户端连接 TCP keepalive 失败: {}", err);
    }
}

pub(crate) async fn serve_until_shutdown<L, F, Fut>(
    listener: L,
    app: Router,
    on_shutdown_signal: F,
) -> std::io::Result<()>
where
    L: axum::serve::Listener,
    L::Addr: std::fmt::Debug,
    for<'a> std::net::SocketAddr:
        axum::extract::connect_info::Connected<axum::serve::IncomingStream<'a, L>>,
    F: FnOnce() -> Fut + Send + 'static,
    Fut: std::future::Future<Output = ()> + Send + 'static,
{
    let (shutdown_sender, shutdown_receiver) = tokio::sync::watch::channel(false);
    let signal_task = tokio::spawn(async move {
        shutdown_signal().await;
        let _ = shutdown_sender.send(true);
        on_shutdown_signal().await;
    });

    let mut graceful_receiver = shutdown_receiver.clone();
    let graceful_shutdown = async move {
        wait_for_shutdown_request(&mut graceful_receiver).await;
        tracing::info!("收到停止信号，停止接收新请求");
    };
    let drain_timeout = server_graceful_shutdown_timeout();
    let mut deadline_receiver = shutdown_receiver;
    let shutdown_deadline = async move {
        wait_for_shutdown_request(&mut deadline_receiver).await;
        tokio::time::sleep(drain_timeout).await;
    };

    let mut server = Box::pin(
        // 带上对端地址：管理端认证失败按真实连接地址限速，代理头只作参考记录。
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .with_graceful_shutdown(graceful_shutdown)
        .into_future(),
    );
    let result = tokio::select! {
        result = &mut server => result,
        _ = shutdown_deadline => {
            tracing::warn!(
                timeout_secs = drain_timeout.as_secs(),
                "等待 HTTP 连接排空超时，停止剩余连接"
            );
            Ok(())
        }
    };
    drop(server);
    abort_task_with_timeout("shutdown signal listener", signal_task).await;
    result
}

pub(crate) async fn wait_for_shutdown_request(receiver: &mut tokio::sync::watch::Receiver<bool>) {
    loop {
        if *receiver.borrow() {
            return;
        }
        if receiver.changed().await.is_err() {
            return;
        }
    }
}

pub(crate) async fn shutdown_signal() {
    let ctrl_c = async {
        if let Err(err) = tokio::signal::ctrl_c().await {
            tracing::warn!("监听 Ctrl-C 失败: {}", err);
        }
    };

    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(err) => {
                tracing::warn!("监听 SIGTERM 失败: {}", err);
                std::future::pending::<()>().await;
            }
        }
    };

    #[cfg(unix)]
    tokio::select! {
        _ = ctrl_c => {}
        _ = terminate => {}
    }

    #[cfg(not(unix))]
    ctrl_c.await;
}
