// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
//! Name resolution for the service clients.
//!
//! Without a resolver of its own, reqwest calls `getaddrinfo` in a `spawn_blocking` of the runtime
//! that opens the connection. That is the net runtime, whose blocking pool is one thread, so every
//! new connection of every client in the process waits its turn for one lookup at a time: a push
//! that opens thousands of connections holds back the one request another store sends.
//!
//! [`CachingResolver`] looks a name up once for all the connections that need it, on the core
//! runtime's blocking pool, and keeps the answer for a few seconds.
use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::net::ToSocketAddrs;
use std::sync::Arc;
use std::time::Duration;

use lore_base::lore_spawn_blocking;
use parking_lot::Mutex;
use reqwest::dns::Addrs;
use reqwest::dns::Name;
use reqwest::dns::Resolve;
use reqwest::dns::Resolving;
use tokio::sync::watch;
use tokio::time::Instant;

/// How long an answer is used. Short, so a service that moves to another address, as a recreated
/// container does, is found again within seconds. S3 publishes its names with the same lifetime.
const ANSWER_TTL: Duration = Duration::from_secs(5);

/// How long a failed lookup is answered from memory, so the connections that waited for it fail
/// together rather than each repeating it in turn.
const FAILURE_TTL: Duration = Duration::from_secs(1);

/// Looks a host name up, blocking until it is answered.
type Lookup = dyn Fn(&str) -> io::Result<Vec<SocketAddr>> + Send + Sync;

/// What a lookup ended with, and until when it is used.
#[derive(Clone)]
struct Answer {
    result: Result<Arc<[SocketAddr]>, Arc<io::Error>>,
    expires: Instant,
}

/// The lookup of one name: `None` until it has ended.
type Pending = watch::Receiver<Option<Answer>>;

/// A resolver that runs one lookup at a time for each name and shares its answer.
///
/// It holds one entry for each name it was ever asked for, which for a service client is its
/// endpoint's.
pub struct CachingResolver {
    lookup: Arc<Lookup>,
    names: Mutex<HashMap<String, Pending>>,
}

impl CachingResolver {
    /// A resolver that asks the operating system.
    pub fn system() -> Self {
        Self::with_lookup(|host| Ok((host, 0).to_socket_addrs()?.collect()))
    }

    /// A resolver that asks `lookup`, which runs on a blocking thread.
    #[lore_macro::test_pub]
    fn with_lookup(
        lookup: impl Fn(&str) -> io::Result<Vec<SocketAddr>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            lookup: Arc::new(lookup),
            names: Mutex::default(),
        }
    }

    /// The lookup to wait for: the one running for `host`, or the last one while its answer is
    /// used, or else a new one.
    fn pending(&self, host: &str) -> Pending {
        let mut names = self.names.lock();
        if let Some(pending) = names.get(host) {
            let usable = match &*pending.borrow() {
                Some(answer) => Instant::now() < answer.expires,
                // A lookup that ended without an answer panicked, or its runtime shut down.
                None => pending.has_changed().is_ok(),
            };
            if usable {
                return pending.clone();
            }
        }

        let (answered, pending) = watch::channel(None);
        names.insert(host.to_owned(), pending.clone());
        drop(names);

        // Not tied to the request that started it: the lookup answers every request waiting, so
        // it goes on when that one is dropped.
        let lookup = self.lookup.clone();
        let host = host.to_owned();
        drop(lore_spawn_blocking!(move || {
            let result = lookup(&host);
            let ttl = if result.is_ok() {
                ANSWER_TTL
            } else {
                FAILURE_TTL
            };
            answered.send_replace(Some(Answer {
                result: result.map(Arc::from).map_err(Arc::new),
                expires: Instant::now() + ttl,
            }));
        }));

        pending
    }
}

impl Resolve for CachingResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let mut pending = self.pending(name.as_str());

        Box::pin(async move {
            let answer = pending
                .wait_for(Option::is_some)
                .await
                .map_err(|_closed| io::Error::other("the name lookup did not finish"))?
                .clone();
            match answer.map(|answer| answer.result) {
                Some(Ok(addresses)) => {
                    let addresses = Vec::from(&*addresses);
                    Ok(Box::new(addresses.into_iter()) as Addrs)
                }
                Some(Err(error)) => Err(error.into()),
                None => Err(io::Error::other("the name lookup did not finish").into()),
            }
        })
    }
}
