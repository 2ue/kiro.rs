use super::*;

#[test]
fn gemini_capacity_keys_match_partition_contract() {
    assert_eq!(
        account_global_queue_key(Platform::Gemini),
        "account:platform:gemini:queue_leases:v1"
    );
    let pool = account_in_flight_keys(Platform::Gemini, 7);
    assert_eq!(
        pool.last_seen,
        "account:platform:gemini:inflight:7:last_seen"
    );
    assert_eq!(pool.acquired, "account:platform:gemini:inflight:7:acquired");
    assert_eq!(pool.released, "account:platform:gemini:inflight:7:released");
    let global = account_global_in_flight_keys(Platform::Gemini);
    assert_eq!(
        global.last_seen,
        "account:platform:gemini:inflight:last_seen"
    );
    assert_eq!(global.acquired, "account:platform:gemini:inflight:acquired");
    assert_eq!(global.released, "account:platform:gemini:inflight:released");
}

async fn capacity(
    store: &RedisStore,
    platform: Platform,
    pool_id: u64,
    epoch: &str,
) -> anyhow::Result<AccountCapacityState> {
    Ok(store
        .account_coordinator_snapshot(
            platform,
            pool_id,
            Some(StdDuration::from_secs(60)),
            &[],
            epoch,
        )
        .await?
        .capacity)
}

#[tokio::test]
async fn redis_dual_platform_capacity_and_release_remain_independent_for_identical_ids() {
    let Some(url) = crate::storage::integration_test_url("CLAUDE_POOL_TEST_REDIS_URL") else {
        eprintln!("跳过 Redis 集成测试：未设置 CLAUDE_POOL_TEST_REDIS_URL");
        return;
    };
    let mut config = Config::default();
    config.redis.url = Some(url);
    config.redis.key_prefix = format!("claude_pool:test:g2-capacity:{}", uuid::Uuid::new_v4());
    let store = RedisStore::connect(&config).await.unwrap();
    let result: anyhow::Result<()> = async {
        let epoch = "g2-dual-platform";
        let installed = store
            .install_account_coordinator_guard(epoch, StdDuration::ZERO)
            .await?;
        anyhow::ensure!(
            matches!(installed, AccountCoordinatorGuardState::Ready { .. }),
            "coordinator not ready: {installed:?}"
        );
        let same_queue_id = "same-queue-id";
        anyhow::ensure!(
            store
                .try_enter_account_dispatch_queue(Platform::Gemini, same_queue_id, 1, 60)
                .await?
        );
        anyhow::ensure!(
            !store
                .try_enter_account_dispatch_queue(Platform::Gemini, "gemini-blocked", 1, 60)
                .await?
        );
        anyhow::ensure!(
            store
                .try_enter_account_dispatch_queue(Platform::Claude, same_queue_id, 1, 60)
                .await?
        );
        anyhow::ensure!(
            !store
                .try_enter_account_dispatch_queue(Platform::Claude, "claude-blocked", 1, 60)
                .await?
        );
        anyhow::ensure!(
            store
                .leave_account_dispatch_queue(Platform::Gemini, same_queue_id)
                .await?
        );
        anyhow::ensure!(store.account_dispatch_queue_size(Platform::Gemini).await? == 0);
        anyhow::ensure!(store.account_dispatch_queue_size(Platform::Claude).await? == 1);
        anyhow::ensure!(
            store
                .renew_account_dispatch_queue(Platform::Claude, same_queue_id, 120)
                .await?
        );
        anyhow::ensure!(
            !store
                .renew_account_dispatch_queue(Platform::Gemini, same_queue_id, 120)
                .await?
        );
        anyhow::ensure!(
            store
                .try_enter_account_dispatch_queue(Platform::Gemini, "gemini-next", 1, 60)
                .await?
        );
        anyhow::ensure!(store.account_dispatch_queue_size(Platform::Claude).await? == 1);

        let cooldown = vec!["account:7:cooldown".to_string()];
        for platform in [Platform::Gemini, Platform::Claude] {
            let acquired = store
                .acquire_account_lease(
                    platform,
                    7,
                    "same-lease-id",
                    epoch,
                    1,
                    1,
                    Some(StdDuration::from_secs(60)),
                    &cooldown,
                )
                .await?;
            anyhow::ensure!(
                matches!(
                    acquired,
                    AccountLeaseAcquireResult::Acquired {
                        pool_in_flight_requests: 1,
                        global_in_flight_requests: 1,
                        ..
                    }
                ),
                "{platform:?}: {acquired:?}"
            );
            let blocked = store
                .acquire_account_lease(
                    platform,
                    8,
                    "another-pool",
                    epoch,
                    1,
                    1,
                    Some(StdDuration::from_secs(60)),
                    &["account:8:cooldown".to_string()],
                )
                .await?;
            anyhow::ensure!(
                matches!(
                    blocked,
                    AccountLeaseAcquireResult::GlobalCapacityFull {
                        in_flight_requests: 1
                    }
                ),
                "{platform:?}: {blocked:?}"
            );
        }
        let released = store
            .release_account_leases_batch(&[AccountLeaseReleaseRequest {
                platform: Platform::Gemini,
                pool_id: 7,
                lease_id: "same-lease-id".to_string(),
                pending: true,
            }])
            .await?;
        anyhow::ensure!(released.len() == 1 && released[0].completed && released[0].removed);
        anyhow::ensure!(
            capacity(&store, Platform::Gemini, 7, epoch).await? == AccountCapacityState::default()
        );
        anyhow::ensure!(
            capacity(&store, Platform::Claude, 7, epoch).await?
                == AccountCapacityState {
                    pool_in_flight_requests: 1,
                    global_in_flight_requests: 1
                }
        );
        let tombstoned = store
            .acquire_account_lease(
                Platform::Gemini,
                7,
                "same-lease-id",
                epoch,
                1,
                1,
                Some(StdDuration::from_secs(60)),
                &cooldown,
            )
            .await?;
        anyhow::ensure!(
            matches!(tombstoned, AccountLeaseAcquireResult::Released),
            "Gemini release must retain its tombstone: {tombstoned:?}"
        );
        anyhow::ensure!(
            store
                .release_account_confirmed_lease(Platform::Claude, 7, "same-lease-id")
                .await?
        );
        let reacquired = store
            .acquire_account_lease(
                Platform::Claude,
                7,
                "same-lease-id",
                epoch,
                1,
                1,
                Some(StdDuration::from_secs(60)),
                &cooldown,
            )
            .await?;
        anyhow::ensure!(
            matches!(reacquired, AccountLeaseAcquireResult::Acquired { .. }),
            "Gemini tombstone must not block Claude: {reacquired:?}"
        );
        let gemini_next = store
            .acquire_account_lease(
                Platform::Gemini,
                7,
                "new-lease-id",
                epoch,
                1,
                1,
                Some(StdDuration::from_secs(60)),
                &cooldown,
            )
            .await?;
        anyhow::ensure!(
            matches!(gemini_next, AccountLeaseAcquireResult::Acquired { .. }),
            "Claude occupancy must not block Gemini: {gemini_next:?}"
        );
        anyhow::ensure!(
            store
                .release_account_confirmed_lease(Platform::Claude, 7, "same-lease-id")
                .await?
        );
        anyhow::ensure!(
            capacity(&store, Platform::Claude, 7, epoch).await? == AccountCapacityState::default()
        );
        anyhow::ensure!(
            capacity(&store, Platform::Gemini, 7, epoch).await?
                == AccountCapacityState {
                    pool_in_flight_requests: 1,
                    global_in_flight_requests: 1
                }
        );
        Ok(())
    }
    .await;
    let cleanup = store.del_pattern("*").await;
    result.unwrap();
    cleanup.unwrap();
}
