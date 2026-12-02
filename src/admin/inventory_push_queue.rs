use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::sync::Arc;

use futures::{StreamExt, stream};
use tokio::sync::Mutex;

pub(super) async fn run_proxy_queues<K, T, R, F, Fut>(
    jobs: Vec<(K, T)>,
    concurrency: usize,
    execute: F,
) -> Vec<R>
where
    K: Eq + std::hash::Hash + Clone,
    F: Fn(T) -> Fut,
    Fut: Future<Output = R>,
{
    if concurrency <= 1 {
        let mut results = Vec::with_capacity(jobs.len());
        for (_, job) in jobs {
            results.push(execute(job).await);
        }
        return results;
    }
    let mut indexes = HashMap::new();
    let mut queues: Vec<(K, VecDeque<T>)> = Vec::new();
    for (key, job) in jobs {
        let index = *indexes.entry(key.clone()).or_insert_with(|| {
            queues.push((key, VecDeque::new()));
            queues.len() - 1
        });
        queues[index].1.push_back(job);
    }
    stream::iter(queues.into_iter().map(|(_, queue)| {
        let execute = &execute;
        async move {
            let mut results = Vec::with_capacity(queue.len());
            for job in queue {
                results.push(execute(job).await);
            }
            results
        }
    }))
    .buffer_unordered(concurrency)
    .collect::<Vec<_>>()
    .await
    .into_iter()
    .flatten()
    .collect()
}

pub(super) type ProxyLane = Arc<Mutex<()>>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    #[tokio::test]
    async fn serial_mode_keeps_input_order_and_one_active_account() {
        let active = AtomicUsize::new(0);
        let seen = std::sync::Mutex::new(Vec::new());
        let result = run_proxy_queues(vec![(1, 1), (2, 2), (1, 3)], 1, |id| {
            let active = &active;
            let seen = &seen;
            async move {
                assert_eq!(active.fetch_add(1, Ordering::SeqCst), 0);
                tokio::task::yield_now().await;
                seen.lock().unwrap().push(id);
                active.fetch_sub(1, Ordering::SeqCst);
                id
            }
        })
        .await;
        assert_eq!(result, [1, 2, 3]);
        assert_eq!(*seen.lock().unwrap(), [1, 2, 3]);
    }

    #[tokio::test]
    async fn different_proxies_overlap_and_same_proxy_is_serial() {
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let per_proxy = [AtomicUsize::new(0), AtomicUsize::new(0)];
        let jobs = vec![(0, (0, 1)), (0, (0, 2)), (1, (1, 3)), (1, (1, 4))];
        let mut results = run_proxy_queues(jobs, 2, |(proxy, id)| {
            let active = &active;
            let peak = &peak;
            let per_proxy = &per_proxy;
            async move {
                assert_eq!(per_proxy[proxy].fetch_add(1, Ordering::SeqCst), 0);
                peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(5)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                per_proxy[proxy].fetch_sub(1, Ordering::SeqCst);
                id
            }
        })
        .await;
        results.sort_unstable();
        assert_eq!(results, [1, 2, 3, 4]);
        assert_eq!(peak.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn concurrent_push_requests_share_the_same_proxy_lane() {
        let lane: ProxyLane = Arc::default();
        let active = AtomicUsize::new(0);
        let work = || async {
            let _guard = lane.lock().await;
            assert_eq!(active.fetch_add(1, Ordering::SeqCst), 0);
            tokio::task::yield_now().await;
            active.fetch_sub(1, Ordering::SeqCst);
        };
        tokio::join!(work(), work());
    }

    #[tokio::test]
    async fn proxy_limit_and_item_failure_do_not_drop_later_accounts() {
        let active = AtomicUsize::new(0);
        let peak = AtomicUsize::new(0);
        let jobs = (0..12).map(|id| (id / 2, id)).collect();
        let results = run_proxy_queues(jobs, 3, |id| {
            let active = &active;
            let peak = &peak;
            async move {
                peak.fetch_max(active.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
                tokio::time::sleep(Duration::from_millis(2)).await;
                active.fetch_sub(1, Ordering::SeqCst);
                if id == 0 { Err(id) } else { Ok(id) }
            }
        })
        .await;
        assert_eq!(results.len(), 12);
        assert_eq!(results.iter().filter(|item| item.is_err()).count(), 1);
        assert!(results.contains(&Ok(1)));
        assert_eq!(peak.load(Ordering::SeqCst), 3);
    }
}
