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

/// Define and run the `warp` server.
async fn serve(
    signal_receiver: Receiver<()>,
    channel: Arc<dyn BurnchainChannel>,
    observer_port: u16,
) -> Result<(), JoinError> {
    let new_blocks = warp::path!("new_block")
        .and(warp::post())
        .and(warp::body::json())
        .and(with_db(channel))
        .and_then(handle_new_block);

    // create a fall-through handler so that if any of the
    // other endpoints are invoked, the observer just returns 200
    // to the dispatcher
    let all = new_blocks.or(warp::post().and(warp::path::full()).and_then(handle_any));

    info!("Binding warp server.");
    let bind_ip = if crate::local_sequencer::enabled() {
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
