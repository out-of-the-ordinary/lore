// SPDX-FileCopyrightText: 2026 Epic Games, Inc.
// SPDX-License-Identifier: MIT
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::sync::mpsc;
use std::time::Duration;

use http::Method;
use lore_aws::aws::dns::CachingResolver;
use lore_aws::aws::http::HttpClient;
use lore_aws::aws::http::HttpRequest;
use lore_aws::clients::HttpClientSettings;
use lore_base::runtime::net_runtime;
use reqwest::dns::Resolve as _;

use crate::aws::test_server::StubResponse;
use crate::aws::test_server::StubServer;

const ADDRESS: SocketAddr = SocketAddr::new(
    std::net::IpAddr::V4(std::net::Ipv4Addr::new(192, 0, 2, 1)),
    0,
);

/// What `resolver` answers for `host`.
async fn resolve(resolver: &CachingResolver, host: &str) -> Result<Vec<SocketAddr>, String> {
    resolver
        .resolve(host.parse().expect("a valid name"))
        .await
        .map(Iterator::collect)
        .map_err(|error| error.to_string())
}

/// A resolver that answers every name with [`ADDRESS`] once `gate` lets it, and the count of the
/// lookups it started.
fn gated_resolver() -> (CachingResolver, mpsc::Sender<()>, Arc<AtomicUsize>) {
    let (open, gate) = mpsc::channel::<()>();
    let gate = parking_lot::Mutex::new(gate);
    let lookups = Arc::new(AtomicUsize::new(0));
    let counted = lookups.clone();
    let resolver = CachingResolver::with_lookup(move |_host| {
        counted.fetch_add(1, Ordering::SeqCst);
        // An error is the sender dropped, which opens the gate for good.
        let _ = gate.lock().recv();
        Ok(vec![ADDRESS])
    });
    (resolver, open, lookups)
}

/// A client's request to an endpoint given by name is answered while the net runtime's one
/// blocking thread is held, as other lookups held it during a large push.
#[tokio::test]
async fn a_request_by_name_does_not_wait_for_the_net_runtimes_blocking_thread() {
    let server = StubServer::start(vec![StubResponse::ok("{}")]).await;
    let mut url = server.endpoint();
    url.set_host(Some("localhost")).expect("a valid host");

    let (release, held) = mpsc::channel::<()>();
    let (holding, started) = tokio::sync::oneshot::channel();
    #[allow(clippy::disallowed_methods)] // The net runtime's own blocking pool is what is tested.
    let holder = net_runtime().spawn_blocking(move || {
        let _ = holding.send(());
        let _ = held.recv();
    });
    started.await.expect("the blocking thread is held");

    let client = HttpClient::new(&HttpClientSettings::default()).expect("a client builds");
    let sent = client
        .send(HttpRequest::new(Method::GET, url), Duration::from_secs(10))
        .await;

    drop(release);
    holder.await.expect("the holder ends");
    let response = sent.expect("the request is answered while the thread is held");
    assert_eq!(response.status, http::StatusCode::OK);
}

/// Connections opened together share one lookup of their name.
#[tokio::test]
async fn requests_waiting_for_one_name_share_its_lookup() {
    let (resolver, open, lookups) = gated_resolver();

    // `resolve` starts the lookup or joins it when called, before its future is awaited.
    let waiting: Vec<_> = (0..1000)
        .map(|_| resolver.resolve("store".parse().expect("a valid name")))
        .collect();
    drop(open);
    for answer in waiting {
        let addresses: Vec<_> = answer.await.expect("an answer").collect();
        assert_eq!(addresses, [ADDRESS]);
    }

    assert_eq!(lookups.load(Ordering::SeqCst), 1);
}

/// The request that started a lookup can be dropped without failing the others waiting for it.
#[tokio::test]
async fn a_lookup_outlives_the_request_that_started_it() {
    let (resolver, open, lookups) = gated_resolver();

    let first = resolver.resolve("store".parse().expect("a valid name"));
    let second = resolver.resolve("store".parse().expect("a valid name"));
    drop(first);
    drop(open);

    assert_eq!(second.await.expect("an answer").count(), 1);
    assert_eq!(lookups.load(Ordering::SeqCst), 1);
}

/// An answer is used until it expires, and a name is then looked up again, so a service that moved
/// is found. A failure is used for a shorter time, and names do not share answers.
#[tokio::test]
async fn an_answer_expires() {
    let lookups = Arc::new(AtomicUsize::new(0));
    let counted = lookups.clone();
    let resolver = CachingResolver::with_lookup(move |host| {
        counted.fetch_add(1, Ordering::SeqCst);
        match host {
            "store" => Ok(vec![ADDRESS]),
            _ => Err(io::Error::other("no such name")),
        }
    });

    // Paused time would run ahead of the blocking thread, so it is paused only to pass the
    // lifetimes, once the answers are in.
    for _ in 0..2 {
        assert_eq!(resolve(&resolver, "store").await, Ok(vec![ADDRESS]));
        assert_eq!(
            resolve(&resolver, "absent").await,
            Err("no such name".to_owned())
        );
    }
    assert_eq!(lookups.load(Ordering::SeqCst), 2);

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(2)).await;
    tokio::time::resume();
    assert_eq!(resolve(&resolver, "store").await, Ok(vec![ADDRESS]));
    assert_eq!(
        lookups.load(Ordering::SeqCst),
        2,
        "the answer is still used"
    );
    assert!(resolve(&resolver, "absent").await.is_err());
    assert_eq!(lookups.load(Ordering::SeqCst), 3, "the failure expired");

    tokio::time::pause();
    tokio::time::advance(Duration::from_secs(5)).await;
    tokio::time::resume();
    assert_eq!(resolve(&resolver, "store").await, Ok(vec![ADDRESS]));
    assert_eq!(lookups.load(Ordering::SeqCst), 4, "the answer expired");
}

/// A lookup that panics fails the requests waiting for it, and the next request looks again.
#[tokio::test]
async fn a_lookup_that_panics_is_not_waited_for_again() {
    let lookups = Arc::new(AtomicUsize::new(0));
    let counted = lookups.clone();
    let resolver = CachingResolver::with_lookup(move |_host| {
        assert!(counted.fetch_add(1, Ordering::SeqCst) > 0, "first lookup");
        Ok(vec![ADDRESS])
    });

    assert!(resolve(&resolver, "store").await.is_err());
    assert_eq!(resolve(&resolver, "store").await, Ok(vec![ADDRESS]));
}
