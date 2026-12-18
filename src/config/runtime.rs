//! 运行时配置快照、持久化与变更订阅。

use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use parking_lot::{Mutex, RwLock};
use tokio::runtime::{Handle, Runtime, RuntimeFlavor};

use futures::future::BoxFuture;

use super::Config;

/// 运行配置的持久化后端。`config` 只定义接口，由 `storage` 实现（PostgreSQL），
/// 这样配置模块不依赖存储模块（docs/platform-refactor/02-总体方案.md 第 4 节）。
pub trait RuntimeConfigPersistence: Send + Sync + 'static {
    /// 读取已保存的运行配置；没有保存过时返回 `None`。
    fn load(&self) -> BoxFuture<'_, anyhow::Result<Option<Config>>>;
    fn load_if_changed(
        &self,
        _revision: Option<i64>,
    ) -> BoxFuture<'_, anyhow::Result<Option<Config>>> {
        self.load()
    }
    /// 保存运行配置，返回保存后的版本号。
    fn save(&self, config: Config) -> BoxFuture<'_, anyhow::Result<i64>>;
    fn save_routes(
        &self,
        _previous: Arc<Config>,
        next: Config,
    ) -> BoxFuture<'_, anyhow::Result<i64>> {
        self.save(next)
    }
}

#[derive(Debug)]
pub(crate) struct ConfigConflict;

impl std::fmt::Display for ConfigConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("配置已更新，请重新加载后再保存")
    }
}

impl std::error::Error for ConfigConflict {}

type Listener = Arc<dyn Fn(&Config, &Config, RuntimeConfigChangeReason) + Send + Sync>;
type Validator = Box<dyn Fn(&Config) -> anyhow::Result<()> + Send + Sync>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuntimeConfigChangeReason {
    Updated,
    Reloaded,
    #[cfg(test)]
    LocalInstall,
}

pub struct RuntimeConfigStore {
    config: RwLock<Arc<Config>>,
    generation: AtomicU64,
    postgres: Option<Arc<dyn RuntimeConfigPersistence>>,
    mutation: Mutex<()>,
    validator: RwLock<Option<Validator>>,
    listeners: RwLock<Vec<Listener>>,
}

fn next_config_generation() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl RuntimeConfigStore {
    pub fn new(
        mut initial: Config,
        postgres: Option<Arc<dyn RuntimeConfigPersistence>>,
    ) -> Arc<Self> {
        // 旧配置的路由没有 id：首次加载就补齐，保证控制台拿到的每条路由都有稳定标识。
        initial.routes = initial.routes.clone().assign_route_ids();
        initial.compiled_routes = Some(Arc::new(initial.routes.compile_with_config(&initial)));
        Arc::new(Self {
            config: RwLock::new(Arc::new(initial)),
            generation: AtomicU64::new(next_config_generation()),
            postgres,
            mutation: Mutex::new(()),
            validator: RwLock::new(None),
            listeners: RwLock::new(Vec::new()),
        })
    }

    pub fn snapshot(&self) -> Arc<Config> {
        self.config.read().clone()
    }

    pub fn snapshot_with_generation(&self) -> (Arc<Config>, u64) {
        let config = self.config.read();
        (config.clone(), self.generation.load(Ordering::Acquire))
    }

    #[cfg(test)]
    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    pub fn config(&self) -> Config {
        Config::clone(&self.config.read())
    }

    #[cfg(test)]
    pub fn set_validator(&self, validator: Validator) {
        *self.validator.write() = Some(validator);
    }

    pub fn subscribe(&self, listener: Listener) {
        self.listeners.write().push(listener);
    }

    pub fn update(&self, mutate: impl FnOnce(&mut Config)) -> anyhow::Result<Option<i64>> {
        run_config_mutation(|| self.update_inner(None, mutate))
    }

    pub(crate) fn update_routes(
        &self,
        base: &Arc<Config>,
        routes: super::RoutesConfig,
    ) -> anyhow::Result<Option<i64>> {
        run_config_mutation(|| self.update_inner(Some(base), |config| config.routes = routes))
    }

    fn update_inner(
        &self,
        route_base: Option<&Arc<Config>>,
        mutate: impl FnOnce(&mut Config),
    ) -> anyhow::Result<Option<i64>> {
        let _mutation = self.mutation.lock();
        let previous = self.snapshot();
        if route_base.is_some_and(|base| !Arc::ptr_eq(base, &previous)) {
            return Err(ConfigConflict.into());
        }
        let mut updated = previous.as_ref().clone();
        mutate(&mut updated);
        updated.set_config_path_for_runtime(None);
        self.validate(&updated)?;
        let version = if let Some(store) = &self.postgres {
            let store = store.clone();
            updated.storage_revision = previous.storage_revision;
            let to_save = updated.clone();
            let base = route_base.cloned();
            Some(block_on_runtime_pgsql(
                "持久化运行时配置到 PgSQL",
                async move {
                    match base {
                        Some(previous) => store.save_routes(previous, to_save).await,
                        None => store.save(to_save).await,
                    }
                },
            )?)
        } else {
            None
        };
        updated.storage_revision = version;
        if route_base.is_some()
            && previous.routes == updated.routes
            && previous.storage_revision == version
        {
            return Ok(version);
        }
        self.install(previous, updated, RuntimeConfigChangeReason::Updated);
        Ok(version)
    }

    pub fn reload_from_postgres(&self) -> anyhow::Result<bool> {
        run_config_mutation(|| self.reload_from_postgres_inner())
    }

    fn reload_from_postgres_inner(&self) -> anyhow::Result<bool> {
        let Some(store) = self.postgres.clone() else {
            return Ok(false);
        };
        let _mutation = self.mutation.lock();
        let previous = self.snapshot();
        let revision = previous.storage_revision;
        let Some(mut config) = block_on_runtime_pgsql("从 PgSQL 重新加载运行时配置", async move {
            store.load_if_changed(revision).await
        })?
        else {
            return Ok(false);
        };
        config.set_config_path_for_runtime(None);
        self.validate(&config)?;
        self.install(previous, config, RuntimeConfigChangeReason::Reloaded);
        Ok(true)
    }

    #[cfg(test)]
    pub fn install_local(&self, mutate: impl FnOnce(&mut Config)) {
        let _mutation = self.mutation.lock();
        let previous = self.snapshot();
        let mut updated = previous.as_ref().clone();
        mutate(&mut updated);
        self.install(previous, updated, RuntimeConfigChangeReason::LocalInstall);
    }

    fn validate(&self, config: &Config) -> anyhow::Result<()> {
        config
            .routes
            .validate_with_config(config)
            .map_err(anyhow::Error::msg)?;
        if let Some(validate) = self.validator.read().as_ref() {
            validate(config)?;
        }
        Ok(())
    }

    fn install(
        &self,
        previous: Arc<Config>,
        mut config: Config,
        reason: RuntimeConfigChangeReason,
    ) {
        config.routes = config.routes.clone().assign_route_ids();
        config.compiled_routes = Some(Arc::new(config.routes.compile_changes(&config, &previous)));
        let current = Arc::new(config);
        {
            let mut config = self.config.write();
            *config = current.clone();
            self.generation
                .store(next_config_generation(), Ordering::Release);
        }
        // 回调可以读快照或注册订阅；按安装顺序执行，不持有快照/订阅锁。
        let listeners = self.listeners.read().clone();
        for listener in listeners {
            listener(&previous, &current, reason);
        }
    }
}

fn run_config_mutation<T>(mutate: impl FnOnce() -> T) -> T {
    if Handle::try_current()
        .is_ok_and(|handle| handle.runtime_flavor() == RuntimeFlavor::MultiThread)
    {
        // A contending mutation must release its Tokio worker before waiting for the lock.
        tokio::task::block_in_place(mutate)
    } else {
        mutate()
    }
}

fn block_on_runtime_pgsql<T: Send>(
    operation: &'static str,
    future: impl Future<Output = anyhow::Result<T>> + Send,
) -> anyhow::Result<T> {
    fn runtime() -> &'static Runtime {
        static RUNTIME: OnceLock<Runtime> = OnceLock::new();
        RUNTIME.get_or_init(|| {
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("runtime-config-storage")
                .enable_all()
                .build()
                .expect("创建运行时配置存储 runtime 失败")
        })
    }
    let started_at = Instant::now();
    let future = async move {
        let timeout = Duration::from_secs(5);
        tokio::time::timeout(timeout, future)
            .await
            .map_err(|_| anyhow::anyhow!("{}超过 {}ms", operation, timeout.as_millis()))?
    };
    let result = if let Ok(handle) = Handle::try_current() {
        match handle.runtime_flavor() {
            RuntimeFlavor::MultiThread => handle.block_on(future),
            _ => std::thread::scope(|scope| {
                scope
                    .spawn(move || runtime().block_on(future))
                    .join()
                    .map_err(|_| anyhow::anyhow!("同步存储线程异常退出"))?
            }),
        }
    } else {
        runtime().block_on(future)
    };
    let elapsed = started_at.elapsed();
    if elapsed >= Duration::from_millis(100) {
        tracing::warn!(
            operation,
            elapsed_ms = elapsed.as_millis() as u64,
            "同步存储操作耗时较长"
        );
    }
    result.map_err(|err| {
        if err.is::<ConfigConflict>() {
            err
        } else {
            anyhow::anyhow!("{}失败: {}", operation, err)
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn snapshots_are_immutable_and_validation_failure_does_not_notify() {
        let store = RuntimeConfigStore::new(Config::default(), None);
        let (original, generation) = store.snapshot_with_generation();
        let changes = Arc::new(Mutex::new(Vec::new()));
        let observed = changes.clone();
        let weak_store = Arc::downgrade(&store);
        store.subscribe(Arc::new(move |previous, current, reason| {
            let store = weak_store.upgrade().unwrap();
            assert_eq!(store.snapshot().port, current.port);
            observed.lock().push((previous.port, current.port, reason));
        }));
        store.set_validator(Box::new(|config| {
            anyhow::ensure!(config.port != 0, "port must be nonzero");
            Ok(())
        }));
        assert!(store.update(|config| config.port = 0).is_err());
        assert_eq!(store.generation(), generation);
        assert!(Arc::ptr_eq(&original, &store.snapshot()));
        assert!(changes.lock().is_empty());
        assert_eq!(store.update(|config| config.port = 19023).unwrap(), None);
        let (updated, next_generation) = store.snapshot_with_generation();
        assert_eq!(updated.port, 19023);
        assert_ne!(next_generation, generation);
        assert_ne!(original.port, updated.port);
        assert_eq!(
            *changes.lock(),
            vec![(original.port, 19023, RuntimeConfigChangeReason::Updated)]
        );
        let mut detached = store.config();
        detached.port = 19024;
        assert_eq!(store.snapshot().port, 19023);
        assert!(!store.reload_from_postgres().unwrap());
        assert_eq!(store.generation(), next_generation);
    }

    #[test]
    fn invalid_route_updates_are_rejected_without_an_optional_validator() {
        let store = RuntimeConfigStore::new(Config::default(), None);
        let original = store.snapshot();
        assert!(
            store
                .update(|config| config
                    .routes
                    .routes
                    .retain(|route| route.prefix != "/claude/cc"))
                .is_err()
        );
        assert!(
            store
                .update(|config| config
                    .routes
                    .routes
                    .push(crate::config::routes::RouteConfig::new(" cc/ ")))
                .is_err()
        );
        assert!(Arc::ptr_eq(&original, &store.snapshot()));
    }

    #[test]
    fn concurrent_updates_and_local_installs_preserve_every_mutation() {
        let config = Config {
            port: 1000,
            ..Config::default()
        };
        let store = RuntimeConfigStore::new(config, None);
        let generations = Arc::new(Mutex::new(Vec::new()));
        let seen = generations.clone();
        let weak_store = Arc::downgrade(&store);
        store.subscribe(Arc::new(move |previous, current, _reason| {
            assert_eq!(current.port, previous.port + 1);
            seen.lock().push(weak_store.upgrade().unwrap().generation());
        }));
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let store = &store;
                scope.spawn(move || {
                    for _ in 0..20 {
                        store.update(|config| config.port += 1).unwrap();
                        store.install_local(|config| config.port += 1);
                    }
                });
            }
        });
        assert_eq!(store.snapshot().port, 1160);
        let generations = generations.lock();
        assert_eq!(generations.len(), 160);
        assert!(generations.windows(2).all(|pair| pair[0] < pair[1]));
    }

    #[derive(Default)]
    struct TestPersistence {
        saved: Mutex<Option<Config>>,
        save_started: tokio::sync::Notify,
        save_release: Option<tokio::sync::Semaphore>,
        runtime_workers: Mutex<Vec<Option<String>>>,
        fail_save: bool,
    }

    impl RuntimeConfigPersistence for TestPersistence {
        fn load(&self) -> BoxFuture<'_, anyhow::Result<Option<Config>>> {
            Box::pin(async move {
                let worker =
                    tokio::spawn(async { std::thread::current().name().map(str::to_string) })
                        .await?;
                self.runtime_workers.lock().push(worker);
                tokio::task::yield_now().await;
                Ok(self.saved.lock().clone())
            })
        }

        fn save(&self, config: Config) -> BoxFuture<'_, anyhow::Result<i64>> {
            Box::pin(async move {
                let worker =
                    tokio::spawn(async { std::thread::current().name().map(str::to_string) })
                        .await?;
                self.runtime_workers.lock().push(worker);
                self.save_started.notify_one();
                if let Some(release) = &self.save_release {
                    release.acquire().await.unwrap().forget();
                }
                tokio::task::yield_now().await;
                anyhow::ensure!(!self.fail_save, "synthetic persistence failure");
                *self.saved.lock() = Some(config);
                Ok(1)
            })
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 1)]
    async fn concurrent_reload_does_not_block_runtime_while_update_waits_for_persistence() {
        let persistence = Arc::new(TestPersistence {
            save_release: Some(tokio::sync::Semaphore::new(0)),
            ..Default::default()
        });
        let store = RuntimeConfigStore::new(Config::default(), Some(persistence.clone()));
        let changes = Arc::new(Mutex::new(Vec::new()));
        let observed = changes.clone();
        store.subscribe(Arc::new(move |_previous, current, reason| {
            observed.lock().push((current.port, reason));
        }));
        let caller_worker =
            tokio::spawn(async { std::thread::current().name().map(str::to_string) })
                .await
                .unwrap();
        let update_store = store.clone();
        let update = tokio::spawn(async move { update_store.update(|config| config.port = 19023) });
        tokio::time::timeout(Duration::from_secs(1), async {
            persistence.save_started.notified().await;
            let reload_store = store.clone();
            let reload_entered = Arc::new(tokio::sync::Notify::new());
            let entered = reload_entered.clone();
            let reload = tokio::spawn(async move {
                entered.notify_one();
                reload_store.reload_from_postgres()
            });
            reload_entered.notified().await;
            let heartbeat = tokio::spawn(async {
                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            });
            heartbeat.await.unwrap();
            assert!(
                !update.is_finished(),
                "save remains held until heartbeat runs"
            );
            assert!(!reload.is_finished(), "reload must serialize after update");
            persistence.save_release.as_ref().unwrap().add_permits(1);
            assert_eq!(update.await.unwrap().unwrap(), Some(1));
            assert!(reload.await.unwrap().unwrap());
        })
        .await
        .expect("one-worker runtime must progress while reload waits for mutation");
        assert_eq!(store.snapshot().port, 19023);
        assert_eq!(
            *changes.lock(),
            vec![
                (19023, RuntimeConfigChangeReason::Updated),
                (19023, RuntimeConfigChangeReason::Reloaded),
            ]
        );
        assert_eq!(*persistence.runtime_workers.lock(), vec![caller_worker; 2]);
    }

    #[test]
    fn synchronous_persistence_without_caller_runtime_preserves_roundtrip_and_failed_update() {
        let persistence = Arc::new(TestPersistence::default());
        let store = RuntimeConfigStore::new(Config::default(), Some(persistence.clone()));
        assert_eq!(store.update(|config| config.port = 19023).unwrap(), Some(1));
        assert!(store.reload_from_postgres().unwrap());
        assert_eq!(store.snapshot().port, 19023);
        assert_eq!(
            *persistence.runtime_workers.lock(),
            vec![Some("runtime-config-storage".into()); 2]
        );

        let failing = Arc::new(TestPersistence {
            fail_save: true,
            ..Default::default()
        });
        let store = RuntimeConfigStore::new(Config::default(), Some(failing));
        let (original, generation) = store.snapshot_with_generation();
        let notifications = Arc::new(AtomicU64::new(0));
        let notified = notifications.clone();
        store.subscribe(Arc::new(move |_, _, _| {
            notified.fetch_add(1, Ordering::SeqCst);
        }));
        assert!(store.update(|config| config.port = 19023).is_err());
        assert!(Arc::ptr_eq(&original, &store.snapshot()));
        assert_eq!(store.generation(), generation);
        assert_eq!(notifications.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn current_thread_persistence_keeps_independent_future_fallback() {
        let persistence = Arc::new(TestPersistence::default());
        let store = RuntimeConfigStore::new(Config::default(), Some(persistence.clone()));
        assert_eq!(store.update(|config| config.port = 19023).unwrap(), Some(1));
        assert!(store.reload_from_postgres().unwrap());
        assert_eq!(store.snapshot().port, 19023);
        assert!(
            persistence
                .runtime_workers
                .lock()
                .iter()
                .all(|name| name.as_deref() == Some("runtime-config-storage"))
        );
    }
}
