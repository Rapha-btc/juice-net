//! Single-operator sequencer. Virtual full-anchor slots are distinct from L1.
//! SQLite journal is authoritative; the inherited indexer is replayed on restart.
pub mod committer;
pub mod store;
use crate::{burnchains::mock_events::MockController, Config};
use stacks::burnchains::events::NewBlock;
use stacks::burnchains::indexer::BurnchainChannel;
use stacks::burnchains::Error;
use stacks::chainstate::coordinator::comm::CoordinatorChannels;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use store::{Policy, Store};
lazy_static! {
    static ref STATE: Mutex<Option<Arc<Mutex<Store>>>> = Mutex::new(None);
}
pub fn enabled() -> bool {
    cfg!(feature = "juice-local-sequencer")
        && std::env::var("JUICE_LOCAL_SEQUENCER").as_deref() == Ok("1")
}
/// Container bridge network only; observer auth remains mandatory.
pub fn isolated_container() -> bool {
    enabled() && std::env::var("JUICE_CONTAINER_ISOLATED").as_deref() == Ok("1")
}
pub fn state() -> Arc<Mutex<Store>> {
    STATE
        .lock()
        .unwrap()
        .as_ref()
        .expect("Sequencer journal not initialized")
        .clone()
}
pub struct DepositChannel {
    state: Arc<Mutex<Store>>,
}
impl BurnchainChannel for DepositChannel {
    fn push_block(&self, b: NewBlock) -> Result<(), Error> {
        self.state
            .lock()
            .unwrap()
            .ingest(b)
            .map_err(|e| Error::DownloadError(e.to_string()))
    }
}
pub fn start(
    config: &Config,
    coordinator: CoordinatorChannels,
    running: Arc<AtomicBool>,
) -> Arc<dyn BurnchainChannel> {
    assert!(enabled());
    assert_eq!(config.burnchain.chain, "mockstack");
    // Mainnet-formatted principals are needed to spend SP deposits on L2.
    // Replay isolation still comes from the distinct subnet chain ID.
    assert!(isolated_container() || config.node.rpc_bind.starts_with("127.0.0.1:"));
    assert!(isolated_container() || config.node.p2p_bind.starts_with("127.0.0.1:"));
    assert!(!config.node.mine_microblocks);
    std::fs::create_dir_all(&config.node.working_dir).unwrap();
    let fake_mainnet = std::env::var("JUICE_SEQUENCER_PROFILE").as_deref() == Ok("fake-mainnet");
    if fake_mainnet {
        for k in [
            "JUICE_L1_START_HEIGHT",
            "JUICE_L1_START_HASH",
            "JUICE_OBSERVER_TOKEN_FILE",
            "JUICE_L1_KEY_FILE",
            "JUICE_L1_RPC",
        ] {
            assert!(std::env::var(k).is_ok(), "Missing {}", k);
        }
    }
    let policy = Policy {
        l2_mainnet: config.is_mainnet(),
        l2_chain_id: config.node.chain_id,
        contract: config.burnchain.contract_identifier.to_string(),
        confirmations: std::env::var("JUICE_L1_CONFIRMATIONS")
            .unwrap_or("12".into())
            .parse()
            .unwrap(),
        start_height: std::env::var("JUICE_L1_START_HEIGHT")
            .unwrap_or("0".into())
            .parse()
            .unwrap(),
        start_hash: std::env::var("JUICE_L1_START_HASH")
            .unwrap_or("00".repeat(32))
            .trim_start_matches("0x")
            .to_ascii_lowercase(),
    };
    assert!(
        policy.start_hash.len() == 64 && policy.start_hash.bytes().all(|b| b.is_ascii_hexdigit())
    );
    if fake_mainnet {
        assert!(policy.confirmations >= 6);
    }
    let path = std::path::Path::new(&config.node.working_dir).join("juice-sequencer.sqlite");
    // Old experimental directories cannot be safely inferred: they had no deposit journal.
    assert!(
        path.exists()
            || !std::path::Path::new(&config.node.working_dir)
                .join("juice-sequencer-started")
                .exists(),
        "Legacy experimental directory needs explicit migration/replay"
    );
    let state = Arc::new(Mutex::new(
        Store::open(&path, policy).expect("Cannot open sequencer journal"),
    ));
    *STATE.lock().unwrap() = Some(state.clone());
    let ms: u64 = std::env::var("JUICE_SLOT_MS")
        .unwrap_or("500".into())
        .parse()
        .unwrap();
    assert!((100..=60000).contains(&ms));
    let mut slots = MockController::new(config.clone(), coordinator);
    slots.restore_sequencer();
    if std::env::var("JUICE_L1_KEY_FILE").is_ok() {
        committer::spawn(config.clone(), running.clone());
    }
    std::thread::Builder::new()
        .name("juice-slots".into())
        .spawn(move || {
            if state.lock().unwrap().last_slot().unwrap() == 0 {
                slots.next_block(None);
            }
            let period = Duration::from_millis(ms);
            let mut deadline = Instant::now() + period;
            while running.load(Ordering::SeqCst) {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                let healthy = state.lock().unwrap().healthy().is_ok();
                let max: u64 = std::env::var("JUICE_MAX_UNCOMMITTED")
                    .unwrap_or("200".into())
                    .parse()
                    .unwrap();
                let backlog: u64 = state
                    .lock()
                    .unwrap()
                    .db
                    .query_row(
                        "SELECT COUNT(*) FROM proposals WHERE confirmed=0",
                        [],
                        |r| r.get(0),
                    )
                    .unwrap();
                let capped = std::env::var("JUICE_L1_KEY_FILE").is_ok() && backlog >= max;
                if healthy && !capped && MockController::has_staged_commit() {
                    slots.next_block(None);
                }
                deadline += period;
                if deadline < Instant::now() {
                    deadline = Instant::now() + period;
                }
            }
        })
        .unwrap();
    Arc::new(DepositChannel {
        state: self::state(),
    })
}
