//! The HTTP/1.1 server under both listeners. It does what `axum::serve`
//! does (connection info for the per-IP limits, WebSocket upgrades,
//! graceful shutdown) and adds what that cannot: a deadline for a request's
//! headers, so connections that never finish theirs do not pile up.

use std::net::SocketAddr;
use std::time::Duration;

use axum::extract::ConnectInfo;
use axum::http::Request;
use axum::Router;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::{service_fn, Service as _};
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::sync::watch;

/// Accepts connections until `stop` turns `true`, then lets every
/// connection finish its current request and returns. Upgraded
/// connections (WebSockets) are no longer the server's by then.
pub(crate) async fn serve(
    listener: TcpListener,
    router: Router,
    header_read_timeout: Duration,
    mut stop: watch::Receiver<bool>,
) {
    // Every connection task holds a receiver; the server returns once all
    // of them are gone.
    let (open_tx, open_rx) = watch::channel(());
    loop {
        let (stream, peer) = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok(accepted) => accepted,
                Err(error) => {
                    accept_error(error).await;
                    continue;
                }
            },
            () = stopped(&mut stop) => break,
        };
        let open = open_rx.clone();
        let mut stop = stop.clone();
        let inner = TowerToHyperService::new(router.clone());
        let service = service_fn(move |mut request: Request<Incoming>| {
            request.extensions_mut().insert(ConnectInfo::<SocketAddr>(peer));
            inner.call(request)
        });
        tokio::spawn(async move {
            let _open = open;
            let mut builder = http1::Builder::new();
            builder
                .timer(TokioTimer::new())
                .header_read_timeout(header_read_timeout);
            let connection = builder
                .serve_connection(TokioIo::new(stream), service)
                .with_upgrades();
            tokio::pin!(connection);
            tokio::select! {
                result = connection.as_mut() => {
                    if let Err(error) = result {
                        tracing::trace!(
                            target: "codeg_relay::server",
                            %error,
                            "connection ended with an error"
                        );
                    }
                }
                () = stopped(&mut stop) => {
                    connection.as_mut().graceful_shutdown();
                    let _ = connection.await;
                }
            }
        });
    }
    drop(listener);
    drop(open_rx);
    open_tx.closed().await;
}

/// Resolves once `stop` is `true` (or its sender is gone). Returns nothing,
/// so no lock guard of the channel is held across an `.await`.
async fn stopped(stop: &mut watch::Receiver<bool>) {
    let _ = stop.wait_for(|stopped| *stopped).await;
}

/// What `axum::serve` does on a failed `accept`: errors of one connection
/// are skipped; anything else (out of file descriptors, say) is logged and
/// the loop pauses a second so it does not spin.
async fn accept_error(error: std::io::Error) {
    if matches!(
        error.kind(),
        std::io::ErrorKind::ConnectionRefused
            | std::io::ErrorKind::ConnectionAborted
            | std::io::ErrorKind::ConnectionReset
    ) {
        return;
    }
    tracing::error!(
        target: "codeg_relay::server",
        %error,
        "cannot accept connections; retrying in a second"
    );
    tokio::time::sleep(Duration::from_secs(1)).await;
}
