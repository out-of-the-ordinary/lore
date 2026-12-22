// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! Bounds how many payload reads the immutable store asks of S3 at once.

use std::num::NonZeroUsize;

use lore_storage::StoreError;
use tokio::sync::Semaphore;

use crate::store::with_backoff;

/// The payload reads a store sends to S3 at once, or no bound when it was given none.
///
/// A service that caps an account's requests refuses the reads past its cap, and counts the
/// refused ones too, so callers that each retry on their own keep it refusing. Under a bound a read
/// keeps its place while it backs off, so the reads sent fall as more of them are refused.
pub struct ReadLimit(Option<Semaphore>);

impl ReadLimit {
    /// A bound of `max` reads, lowered to [`Semaphore::MAX_PERMITS`], or none.
    pub fn new(max: Option<NonZeroUsize>) -> Self {
        Self(max.map(|max| Semaphore::new(max.get().min(Semaphore::MAX_PERMITS))))
    }

    /// Runs `read` once a place is free, and again after a back-off while it answers `SlowDown` and
    /// the store's retry ladder has a wait left. Places are given in the order asked for, and one is
    /// free again when the run ends or is dropped. Without a bound, runs `read` once.
    pub async fn run<T, F, Fut>(&self, mut read: F) -> Result<T, StoreError>
    where
        F: FnMut() -> Fut,
        Fut: Future<Output = Result<T, StoreError>>,
    {
        let Some(places) = &self.0 else {
            return read().await;
        };
        let _place = places.acquire().await.map_err(|closed| {
            StoreError::internal_with_context(closed, "The payload read limit is closed")
        })?;

        with_backoff(StoreError::is_slow_down, read).await
    }
}
