use std::convert::Infallible;
use std::sync::Arc;

use stacks::burnchains::events::NewBlock;
use stacks::burnchains::indexer::BurnchainChannel;
use std::thread;
use tokio::sync::oneshot;
use tokio::sync::oneshot::Receiver;
use tokio::sync::oneshot::Sender;
use tokio::task::JoinError;
use warp;
use warp::Filter;

/// Adds in `channel` to downstream functions.
fn with_db(
    channel: Arc<dyn BurnchainChannel>,
) -> impl Filter<Extract = (Arc<dyn BurnchainChannel>,), Error = std::convert::Infallible> + Clone {
    warp::any().map(move || channel.clone())
}

/// Route handler.
async fn handle_new_block(
    block: serde_json::Value,
    channel: Arc<dyn BurnchainChannel>,
) -> Result<impl warp::Reply, Infallible> {
    let parsed_block: NewBlock = match serde_json::from_value(block) {
        Ok(block) => block,
        Err(error) => {
            warn!("Rejected malformed L1 block event: {}", error);
            return Ok(warp::reply::with_status(
                "Invalid block event",
                warp::http::StatusCode::BAD_REQUEST,
            ));
        }
    };
    match channel.push_block(parsed_block) {
        Ok(()) => Ok(warp::reply::with_status("OK", warp::http::StatusCode::OK)),
        Err(error) => {
            warn!("L1 event was not accepted: {:?}", error);
            Ok(warp::reply::with_status(
                "Block event not accepted",
                warp::http::StatusCode::CONFLICT,
            ))
        }
    }
}

async fn handle_any(path: warp::path::FullPath) -> Result<impl warp::Reply, Infallible> {
    // A malformed /new_block body must not be acknowledged by the generic fallback.
    Ok(if path.as_str() == "/new_block" {
        warp::http::StatusCode::BAD_REQUEST
    } else {
        warp::http::StatusCode::OK
    })
}

#[derive(Debug)]
struct Unauthorized;
impl warp::reject::Reject for Unauthorized {}
fn authorized(expected: &str, actual: Option<&str>) -> bool {
    let want = format!("Bearer {}", expected);
    let got = actual.unwrap_or("").as_bytes();
    if got.len() != want.len() {
        return false;
    }
    got.iter()
        .zip(want.as_bytes())
        .fold(0u8, |a, (b, c)| a | (b ^ c))
        == 0
}
fn routes(
    channel: Arc<dyn BurnchainChannel>,
    token: Option<String>,
) -> impl Filter<Extract = (impl warp::Reply,), Error = Infallible> + Clone {
    let auth = warp::header::optional::<String>("authorization")
        .and_then(move |header: Option<String>| {
            let ok = token
                .as_ref()
                .map(|t| authorized(t, header.as_deref()))
                .unwrap_or(true);
            async move {
                if ok {
                    Ok(())
                } else {
                    Err(warp::reject::custom(Unauthorized))
                }
            }
        })
        .untuple_one();
    let new_blocks = warp::path!("new_block")
        .and(warp::post())
        .and(warp::body::content_length_limit(64 * 1024 * 1024))
        .and(warp::body::json())
        .and(with_db(channel))
        .and_then(handle_new_block);
    auth.and(new_blocks.or(warp::post().and(warp::path::full()).and_then(handle_any)))
        .recover(|err: warp::Rejection| async move {
            let status = if err.find::<Unauthorized>().is_some() {
                warp::http::StatusCode::UNAUTHORIZED
            } else if err.find::<warp::reject::PayloadTooLarge>().is_some() {
                warp::http::StatusCode::PAYLOAD_TOO_LARGE
            } else {
                warp::http::StatusCode::BAD_REQUEST
            };
            Ok::<_, Infallible>(warp::reply::with_status(
                "Observer request rejected",
                status,
            ))
        })
}

/// Define and run the `warp` server.
async fn serve(
    signal_receiver: Receiver<()>,
    channel: Arc<dyn BurnchainChannel>,
    observer_port: u16,
) -> Result<(), JoinError> {
    let token = std::env::var("JUICE_OBSERVER_TOKEN_FILE").ok().map(|path| {
        let token = std::fs::read_to_string(path).expect("Cannot read observer token file");
        let token = token.trim().to_string();
        assert!(
            token.len() >= 32
                && token.len() <= 256
                && token
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_".contains(&b)),
            "Use a random URL-safe observer token, 32-256 characters"
        );
        token
    });
    assert!(
        !crate::local_sequencer::isolated_container() || token.is_some(),
        "Container observer requires authentication"
    );
    let all = routes(channel, token);

    info!("Binding warp server.");
    let bind_ip =
        if crate::local_sequencer::enabled() && !crate::local_sequencer::isolated_container() {
            [127, 0, 0, 1]
        } else {
            [0, 0, 0, 0]
        };
    let (_addr, server) =
        warp::serve(all).bind_with_graceful_shutdown((bind_ip, observer_port), async {
            signal_receiver.await.ok();
        });

    // Spawn the server into a runtime
    info!("Spawning warp server");
    tokio::task::spawn(server).await
}

/// Spawn a thread with a `warp` server.
pub fn spawn(channel: Arc<dyn BurnchainChannel>, observer_port: u16) -> Sender<()> {
    let (signal_sender, signal_receiver) = oneshot::channel();
    thread::Builder::new()
        .name("l1-observer".into())
        .spawn(move || {
            let rt = tokio::runtime::Runtime::new().expect("Failed to initialize tokio");
            rt.block_on(serve(signal_receiver, channel, observer_port))
                .expect("block_on failed");
        })
        .expect("`spawn` has failed.");
    signal_sender
}

#[cfg(test)]
mod auth_tests {
    use super::*;
    struct Channel;
    impl BurnchainChannel for Channel {
        fn push_block(&self, _: NewBlock) -> Result<(), stacks::burnchains::Error> {
            Ok(())
        }
    }
    #[tokio::test]
    async fn missing_and_wrong_token_cannot_use_fallback() {
        for path in ["/new_block", "/new_mempool_tx"] {
            let r = warp::test::request()
                .method("POST")
                .path(path)
                .header("authorization", "Bearer wrong")
                .body("{}")
                .reply(&routes(Arc::new(Channel), Some("test-token".into())))
                .await;
            assert_eq!(r.status(), 401);
            let r = warp::test::request()
                .method("POST")
                .path(path)
                .body("{}")
                .reply(&routes(Arc::new(Channel), Some("test-token".into())))
                .await;
            assert_eq!(r.status(), 401);
        }
    }
    #[tokio::test]
    async fn valid_token_still_requires_a_valid_block() {
        let r = warp::test::request()
            .method("POST")
            .path("/new_block")
            .header("authorization", "Bearer test-token")
            .json(&serde_json::json!({"block_height":1}))
            .reply(&routes(Arc::new(Channel), Some("test-token".into())))
            .await;
        assert_eq!(r.status(), 400);
    }
    #[tokio::test]
    async fn valid_authenticated_delivery_and_ignored_endpoint() {
        for path in ["/new_block", "/new_mempool_tx"] {
            let r=warp::test::request().method("POST").path(path).header("authorization","Bearer test-token").json(&serde_json::json!({"block_height":1,"burn_block_time":0,"index_block_hash":format!("0x{}","01".repeat(32)),"parent_index_block_hash":format!("0x{}","00".repeat(32)),"events":[]})).reply(&routes(Arc::new(Channel),Some("test-token".into()))).await;
            assert_eq!(r.status(), 200);
        }
    }
}
