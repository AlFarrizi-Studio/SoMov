//! Per-key single-flight coordination.
//!
//! A [`SingleFlight`] runs at most one operation per key at a time. Concurrent
//! callers for the same key become followers and receive a clone of the
//! leader's result, whether that result is a success or a failure. Different
//! keys run independently. Internal locks are only taken for short,
//! non-awaiting critical sections, so provider/cache work always runs outside
//! them.
//!
//! If the leader is cancelled or panics, its entry is removed and followers are
//! woken so one of them can retry as the new leader. Cancelling a follower
//! never affects the leader. Completed entries are removed immediately, which
//! bounds the number of in-flight keys and allows a later call to retry.

use std::collections::HashMap;
use std::future::Future;
use std::hash::Hash;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::Notify;

/// Default maximum number of distinct in-flight keys.
pub const DEFAULT_MAX_IN_FLIGHT: usize = 256;

enum CallState<T, E> {
    Pending,
    Completed(Result<T, E>),
    Aborted,
}

struct Call<T, E> {
    state: Mutex<CallState<T, E>>,
    notify: Notify,
}

impl<T, E> Call<T, E> {
    fn new() -> Self {
        Self {
            state: Mutex::new(CallState::Pending),
            notify: Notify::new(),
        }
    }

    fn lock_state(&self) -> MutexGuard<'_, CallState<T, E>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

enum Role<T, E> {
    Leader(Arc<Call<T, E>>),
    Follower(Arc<Call<T, E>>),
    AtCapacity,
}

enum WaitOutcome<T, E> {
    Completed(Result<T, E>),
    Aborted,
}

/// Coordinates one in-flight operation per key.
pub struct SingleFlight<K, T, E> {
    max_in_flight: usize,
    calls: Mutex<HashMap<K, Arc<Call<T, E>>>>,
    capacity: Notify,
}

impl<K, T, E> SingleFlight<K, T, E> {
    /// Creates a single-flight coordinator that tracks at most
    /// `max_in_flight` distinct keys at a time. Zero is treated as one.
    #[must_use]
    pub fn new(max_in_flight: usize) -> Self {
        Self {
            max_in_flight: max_in_flight.max(1),
            calls: Mutex::new(HashMap::new()),
            capacity: Notify::new(),
        }
    }

    /// Returns the configured maximum number of distinct in-flight keys.
    #[must_use]
    pub fn max_in_flight(&self) -> usize {
        self.max_in_flight
    }

    /// Returns the number of distinct keys currently in flight.
    #[must_use]
    pub fn in_flight(&self) -> usize {
        self.lock_calls().len()
    }

    async fn wait_for_capacity(&self) {
        loop {
            let notified = self.capacity.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.in_flight() < self.max_in_flight {
                return;
            }
            notified.await;
        }
    }

    fn lock_calls(&self) -> MutexGuard<'_, HashMap<K, Arc<Call<T, E>>>> {
        self.calls.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl<K, T, E> SingleFlight<K, T, E>
where
    K: Eq + Hash + Clone + Send,
    T: Clone + Send,
    E: Clone + Send,
{
    /// Runs `operation` for `key`, or awaits the concurrent leader's result.
    ///
    /// The operation is executed at most once while the key is in flight;
    /// follower operations are dropped without being invoked. Success and
    /// failure results are cloned for every follower, and the entry is removed
    /// once the leader finishes, so a later call retries.
    ///
    /// If the leader future is cancelled or panics, the entry is removed and
    /// woken followers retry, with one of them becoming the new leader.
    ///
    /// The leader's operation must not call [`SingleFlight::run`] for the same
    /// key, because that call would wait for the leader to finish.
    pub async fn run<F, Fut>(&self, key: K, operation: F) -> Result<T, E>
    where
        F: FnOnce() -> Fut + Send,
        Fut: Future<Output = Result<T, E>> + Send,
    {
        let mut operation = Some(operation);
        loop {
            match self.acquire(&key) {
                Role::Leader(call) => {
                    let operation = operation.take().expect("leader operation is used once");
                    return self.lead(key, call, operation).await;
                }
                Role::Follower(call) => match wait_for(&call).await {
                    WaitOutcome::Completed(result) => return result,
                    WaitOutcome::Aborted => {}
                },
                Role::AtCapacity => self.wait_for_capacity().await,
            }
        }
    }

    fn acquire(&self, key: &K) -> Role<T, E> {
        let mut calls = self.lock_calls();
        if let Some(call) = calls.get(key) {
            return Role::Follower(Arc::clone(call));
        }
        if calls.len() >= self.max_in_flight {
            return Role::AtCapacity;
        }
        let call = Arc::new(Call::new());
        calls.insert(key.clone(), Arc::clone(&call));
        Role::Leader(call)
    }

    async fn lead<F, Fut>(&self, key: K, call: Arc<Call<T, E>>, operation: F) -> Result<T, E>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<T, E>>,
    {
        let guard = LeaderGuard {
            flight: self,
            key,
            call: Arc::clone(&call),
        };
        let result = operation().await;
        *call.lock_state() = CallState::Completed(result.clone());
        drop(guard);
        result
    }
}

impl<K, T, E> Default for SingleFlight<K, T, E> {
    fn default() -> Self {
        Self::new(DEFAULT_MAX_IN_FLIGHT)
    }
}

async fn wait_for<T, E>(call: &Call<T, E>) -> WaitOutcome<T, E>
where
    T: Clone,
    E: Clone,
{
    loop {
        let notified = call.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        let outcome = {
            let state = call.lock_state();
            match &*state {
                CallState::Pending => None,
                CallState::Completed(result) => Some(WaitOutcome::Completed(result.clone())),
                CallState::Aborted => Some(WaitOutcome::Aborted),
            }
        };
        match outcome {
            Some(outcome) => return outcome,
            None => notified.await,
        }
    }
}

struct LeaderGuard<'a, K, T, E>
where
    K: Eq + Hash,
{
    flight: &'a SingleFlight<K, T, E>,
    key: K,
    call: Arc<Call<T, E>>,
}

impl<K, T, E> Drop for LeaderGuard<'_, K, T, E>
where
    K: Eq + Hash,
{
    fn drop(&mut self) {
        {
            let mut state = self.call.lock_state();
            if matches!(*state, CallState::Pending) {
                *state = CallState::Aborted;
            }
        }
        {
            let mut calls = self.flight.lock_calls();
            if calls
                .get(&self.key)
                .is_some_and(|call| Arc::ptr_eq(call, &self.call))
            {
                calls.remove(&self.key);
            }
        }
        self.call.notify.notify_waiters();
        self.flight.capacity.notify_waiters();
    }
}

#[cfg(test)]
mod tests {
    use std::pin::Pin;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::task::{Context, Poll, Waker};
    use std::time::Duration;

    use tokio::sync::Notify;

    use super::*;

    #[derive(Debug, Clone, PartialEq, Eq)]
    struct TestError(&'static str);

    type TestResult = Result<i32, TestError>;

    fn poll_once<F>(future: Pin<&mut F>) -> Poll<F::Output>
    where
        F: Future + ?Sized,
    {
        let waker = Waker::noop();
        let mut context = Context::from_waker(waker);
        future.poll(&mut context)
    }

    fn panic_result() -> TestResult {
        panic!("leader panic");
    }

    #[tokio::test]
    async fn identical_concurrent_misses_share_one_operation() {
        let flight = SingleFlight::new(8);
        let calls = Arc::new(AtomicUsize::new(0));
        let gate = Notify::new();

        let leader_calls = Arc::clone(&calls);
        let leader = flight.run("key", || async {
            leader_calls.fetch_add(1, Ordering::SeqCst);
            gate.notified().await;
            Ok::<_, TestError>(42)
        });
        let follower_a = flight.run("key", || async { panic!("follower operation ran") });
        let follower_b = flight.run("key", || async { panic!("follower operation ran") });
        let follower_c = flight.run("key", || async { panic!("follower operation ran") });
        let release = async {
            tokio::task::yield_now().await;
            gate.notify_waiters();
        };

        let (leader, follower_a, follower_b, follower_c, ()) =
            tokio::join!(leader, follower_a, follower_b, follower_c, release);
        assert_eq!(leader, Ok(42));
        assert_eq!(follower_a, Ok(42));
        assert_eq!(follower_b, Ok(42));
        assert_eq!(follower_c, Ok(42));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(flight.in_flight(), 0);
    }

    #[tokio::test]
    async fn coordinator_is_shareable_across_spawned_tasks() {
        let flight = Arc::new(SingleFlight::new(4));
        let gate = Arc::new(Notify::new());
        let calls = Arc::new(AtomicUsize::new(0));

        let leader = {
            let flight = Arc::clone(&flight);
            let gate = Arc::clone(&gate);
            let calls = Arc::clone(&calls);
            tokio::spawn(async move {
                flight
                    .run("key", || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        gate.notified().await;
                        Ok::<_, TestError>(13)
                    })
                    .await
            })
        };
        while flight.in_flight() == 0 {
            tokio::task::yield_now().await;
        }

        let follower = {
            let flight = Arc::clone(&flight);
            tokio::spawn(async move {
                flight
                    .run("key", || async { panic!("follower operation ran") })
                    .await
            })
        };
        tokio::task::yield_now().await;

        gate.notify_waiters();
        let leader = leader.await.expect("leader task");
        let follower = follower.await.expect("follower task");
        assert_eq!(leader, Ok(13));
        assert_eq!(follower, Ok(13));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(flight.in_flight(), 0);
    }

    #[tokio::test]
    async fn different_keys_run_independently() {
        let flight = SingleFlight::new(8);
        let started = Arc::new(AtomicUsize::new(0));
        let gate_a = Notify::new();
        let gate_b = Notify::new();

        let started_a = Arc::clone(&started);
        let leader_a = flight.run("a", || async {
            started_a.fetch_add(1, Ordering::SeqCst);
            gate_a.notified().await;
            Ok::<_, TestError>(1)
        });
        let started_b = Arc::clone(&started);
        let leader_b = flight.run("b", || async {
            started_b.fetch_add(1, Ordering::SeqCst);
            gate_b.notified().await;
            Ok::<_, TestError>(2)
        });
        let release = async {
            tokio::task::yield_now().await;
            gate_a.notify_waiters();
            gate_b.notify_waiters();
        };

        let (result_a, result_b, ()) = tokio::join!(leader_a, leader_b, release);
        assert_eq!(result_a, Ok(1));
        assert_eq!(result_b, Ok(2));
        assert_eq!(started.load(Ordering::SeqCst), 2);
        assert_eq!(flight.in_flight(), 0);
    }

    #[tokio::test]
    async fn failed_leader_shares_error_and_allows_retry() {
        let flight = SingleFlight::new(4);
        let gate = Notify::new();

        let leader = flight.run("key", || async {
            gate.notified().await;
            Err::<i32, _>(TestError("provider failed"))
        });
        let follower = flight.run("key", || async { panic!("follower operation ran") });
        let release = async {
            tokio::task::yield_now().await;
            gate.notify_waiters();
        };

        let (leader, follower, ()) = tokio::join!(leader, follower, release);
        assert_eq!(leader, Err(TestError("provider failed")));
        assert_eq!(follower, Err(TestError("provider failed")));
        assert_eq!(flight.in_flight(), 0);

        let retried = flight.run("key", || async { Ok::<_, TestError>(7) }).await;
        assert_eq!(retried, Ok(7));
        assert_eq!(flight.in_flight(), 0);
    }

    #[test]
    fn leader_cancellation_wakes_followers_to_retry() {
        let flight = SingleFlight::new(4);
        let gate = Notify::new();

        let mut leader = Box::pin(flight.run("key", || async {
            gate.notified().await;
            Ok::<_, TestError>(1)
        }));
        assert!(poll_once(leader.as_mut()).is_pending());

        let mut follower = Box::pin(flight.run("key", || async { Ok::<_, TestError>(9) }));
        assert!(poll_once(follower.as_mut()).is_pending());
        assert_eq!(flight.in_flight(), 1);

        drop(leader);
        assert_eq!(flight.in_flight(), 0);
        assert_eq!(poll_once(follower.as_mut()), Poll::Ready(Ok(9)));
        assert_eq!(flight.in_flight(), 0);
    }

    #[tokio::test]
    async fn leader_timeout_removes_entry_and_allows_retry() {
        let flight = SingleFlight::new(4);

        let timed_out = tokio::time::timeout(
            Duration::from_millis(20),
            flight.run("key", || async {
                std::future::pending::<TestResult>().await
            }),
        )
        .await;
        assert!(timed_out.is_err());
        assert_eq!(flight.in_flight(), 0);

        let retried = flight.run("key", || async { Ok::<_, TestError>(5) }).await;
        assert_eq!(retried, Ok(5));
        assert_eq!(flight.in_flight(), 0);
    }

    #[test]
    fn follower_cancellation_does_not_cancel_leader() {
        let flight = SingleFlight::new(4);
        let gate = Notify::new();

        let mut leader = Box::pin(flight.run("key", || async {
            gate.notified().await;
            Ok::<_, TestError>(5)
        }));
        assert!(poll_once(leader.as_mut()).is_pending());

        let mut follower =
            Box::pin(flight.run("key", || async { panic!("follower operation ran") }));
        assert!(poll_once(follower.as_mut()).is_pending());
        assert_eq!(flight.in_flight(), 1);

        drop(follower);
        assert_eq!(flight.in_flight(), 1);

        gate.notify_waiters();
        assert_eq!(poll_once(leader.as_mut()), Poll::Ready(Ok(5)));
        assert_eq!(flight.in_flight(), 0);
    }

    #[test]
    fn leader_panic_wakes_followers_and_retry_succeeds() {
        let flight = SingleFlight::new(4);
        let gate = Notify::new();

        let mut leader = Box::pin(flight.run("key", || async {
            gate.notified().await;
            panic_result()
        }));
        assert!(poll_once(leader.as_mut()).is_pending());

        let mut follower = Box::pin(flight.run("key", || async { Ok::<_, TestError>(11) }));
        assert!(poll_once(follower.as_mut()).is_pending());

        gate.notify_waiters();
        let panicked =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| poll_once(leader.as_mut())));
        assert!(panicked.is_err());
        assert_eq!(flight.in_flight(), 0);
        assert_eq!(poll_once(follower.as_mut()), Poll::Ready(Ok(11)));
        assert_eq!(flight.in_flight(), 0);
    }

    async fn cached_fetch(
        flight: &SingleFlight<&'static str, i32, TestError>,
        cache: &Mutex<Option<i32>>,
        provider_calls: &AtomicUsize,
        gate: &Notify,
    ) -> TestResult {
        if let Some(value) = *cache.lock().expect("cache lock") {
            return Ok(value);
        }
        flight
            .run("key", || async {
                if let Some(value) = *cache.lock().expect("cache lock") {
                    return Ok(value);
                }
                provider_calls.fetch_add(1, Ordering::SeqCst);
                gate.notified().await;
                *cache.lock().expect("cache lock") = Some(41);
                Ok(41)
            })
            .await
    }

    #[tokio::test]
    async fn cache_populated_by_leader_satisfies_recheck_and_later_callers() {
        let flight = SingleFlight::new(4);
        let cache = Mutex::new(None);
        let provider_calls = AtomicUsize::new(0);
        let gate = Notify::new();

        let first = cached_fetch(&flight, &cache, &provider_calls, &gate);
        let second = cached_fetch(&flight, &cache, &provider_calls, &gate);
        let release = async {
            tokio::task::yield_now().await;
            gate.notify_waiters();
        };

        let (first, second, ()) = tokio::join!(first, second, release);
        assert_eq!(first, Ok(41));
        assert_eq!(second, Ok(41));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
        assert_eq!(*cache.lock().expect("cache lock"), Some(41));
        assert_eq!(flight.in_flight(), 0);

        let third = cached_fetch(&flight, &cache, &provider_calls, &gate).await;
        assert_eq!(third, Ok(41));
        assert_eq!(provider_calls.load(Ordering::SeqCst), 1);
        assert_eq!(flight.in_flight(), 0);
    }

    #[test]
    fn high_contention_runs_leader_once_for_all_followers() {
        const CALLERS: usize = 64;

        let flight = SingleFlight::new(CALLERS * 2);
        let gate = Notify::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let mut futures = Vec::with_capacity(CALLERS);

        for _ in 0..CALLERS {
            let calls = Arc::clone(&calls);
            let flight = &flight;
            let gate = &gate;
            futures.push(Box::pin(async move {
                flight
                    .run("hot", || async move {
                        calls.fetch_add(1, Ordering::SeqCst);
                        gate.notified().await;
                        Ok::<_, TestError>(77)
                    })
                    .await
            }));
        }

        for future in &mut futures {
            assert!(poll_once(future.as_mut()).is_pending());
        }
        assert_eq!(flight.in_flight(), 1);

        gate.notify_waiters();
        for future in &mut futures {
            assert_eq!(poll_once(future.as_mut()), Poll::Ready(Ok(77)));
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(flight.in_flight(), 0);
    }

    #[test]
    fn in_flight_count_is_bounded_and_waits_for_capacity() {
        let flight = SingleFlight::new(2);
        let gate = Notify::new();

        let mut first = Box::pin(flight.run("a", || async {
            gate.notified().await;
            Ok::<_, TestError>(1)
        }));
        let mut second = Box::pin(flight.run("b", || async {
            gate.notified().await;
            Ok::<_, TestError>(2)
        }));
        let third_calls = Arc::new(AtomicUsize::new(0));
        let third_counter = Arc::clone(&third_calls);
        let mut third = Box::pin(flight.run("c", || async move {
            third_counter.fetch_add(1, Ordering::SeqCst);
            Ok::<_, TestError>(3)
        }));

        assert!(poll_once(first.as_mut()).is_pending());
        assert!(poll_once(second.as_mut()).is_pending());
        assert_eq!(flight.in_flight(), 2);
        assert!(poll_once(third.as_mut()).is_pending());
        assert_eq!(flight.in_flight(), 2);
        assert_eq!(third_calls.load(Ordering::SeqCst), 0);

        gate.notify_waiters();
        assert_eq!(poll_once(first.as_mut()), Poll::Ready(Ok(1)));
        assert_eq!(poll_once(second.as_mut()), Poll::Ready(Ok(2)));
        assert_eq!(poll_once(third.as_mut()), Poll::Ready(Ok(3)));
        assert_eq!(third_calls.load(Ordering::SeqCst), 1);
        assert_eq!(flight.in_flight(), 0);
    }

    #[test]
    fn zero_max_in_flight_is_clamped_to_one() {
        let flight: SingleFlight<&str, i32, TestError> = SingleFlight::new(0);
        assert_eq!(flight.max_in_flight(), 1);
    }
}
