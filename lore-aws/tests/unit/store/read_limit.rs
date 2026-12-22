// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
use std::num::NonZeroUsize;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use futures::future::join_all;
use lore_aws::store::read_limit::ReadLimit;
use lore_storage::SlowDown;
use lore_storage::StoreError;

/// Counts the reads running at once and the most there were.
#[derive(Default)]
struct Gauge {
    running: AtomicUsize,
    most: AtomicUsize,
}

impl Gauge {
    async fn read(&self) -> Result<(), StoreError> {
        let running = self.running.fetch_add(1, Ordering::Relaxed) + 1;
        self.most.fetch_max(running, Ordering::Relaxed);
        tokio::time::sleep(Duration::from_millis(10)).await;
        self.running.fetch_sub(1, Ordering::Relaxed);
        Ok(())
    }
}

/// The most reads that ran at once of 20 asked for together.
async fn most_at_once(limit: &ReadLimit) -> usize {
    let gauge = Gauge::default();
    for outcome in join_all((0..20).map(|_| limit.run(|| gauge.read()))).await {
        outcome.expect("every read is served");
    }
    gauge.most.into_inner()
}

#[tokio::test(start_paused = true)]
async fn reads_past_the_bound_wait() {
    assert_eq!(most_at_once(&ReadLimit::new(NonZeroUsize::new(3))).await, 3);
}

#[tokio::test(start_paused = true)]
async fn reads_without_a_bound_run_together() {
    assert_eq!(most_at_once(&ReadLimit::new(None)).await, 20);
}

/// A refused read keeps its place while it backs off, so no other read is sent in its stead.
#[tokio::test(start_paused = true)]
async fn a_refused_read_backs_off_in_its_place() {
    let limit = ReadLimit::new(NonZeroUsize::new(1));
    let attempts = AtomicUsize::new(0);
    let order = std::sync::Mutex::new(Vec::new());

    let (refused, other) = tokio::join!(
        limit.run(|| async {
            order.lock().unwrap().push("refused");
            if attempts.fetch_add(1, Ordering::Relaxed) < 2 {
                return Err(StoreError::from(SlowDown));
            }
            Ok(())
        }),
        limit.run(|| async {
            order.lock().unwrap().push("other");
            Ok(())
        }),
    );

    refused.expect("the read is sent again until it is served");
    other.expect("the read is served");
    assert_eq!(
        order.into_inner().unwrap(),
        ["refused", "refused", "refused", "other"]
    );
}

/// A read refused until the retry ladder ends is reported as such, and frees its place.
#[tokio::test(start_paused = true)]
async fn a_read_refused_to_the_end_reports_it_and_frees_its_place() {
    let limit = ReadLimit::new(NonZeroUsize::new(1));

    let error = limit
        .run(|| async { Err::<(), _>(StoreError::from(SlowDown)) })
        .await
        .expect_err("the read is never served");

    assert!(error.is_slow_down());
    limit.run(|| async { Ok(()) }).await.expect("a free place");
}

/// Without a bound the caller's own ladder is the only one, as it always was.
#[tokio::test(start_paused = true)]
async fn a_refused_read_without_a_bound_is_reported_at_once() {
    let attempts = AtomicUsize::new(0);

    let outcome = ReadLimit::new(None)
        .run(|| async {
            attempts.fetch_add(1, Ordering::Relaxed);
            Err::<(), _>(StoreError::from(SlowDown))
        })
        .await;

    assert!(outcome.expect_err("refused").is_slow_down());
    assert_eq!(attempts.into_inner(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_dropped_read_frees_its_place() {
    let limit = ReadLimit::new(NonZeroUsize::new(1));

    tokio::time::timeout(
        Duration::from_millis(1),
        limit.run(std::future::pending::<Result<(), StoreError>>),
    )
    .await
    .expect_err("the read never ends");

    limit.run(|| async { Ok(()) }).await.expect("a free place");
}
