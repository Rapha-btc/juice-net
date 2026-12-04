//! Single-operator sequencer. Virtual full-anchor slots are distinct from L1.
//! SQLite journal is authoritative; the inherited indexer is replayed on restart.
pub mod activity;
pub mod batch;
pub mod claimer;
pub mod committer;
pub mod index;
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
    // Per-address L2 index for wallets (history, tx status, withdrawal ids).
    index::start(config, running.clone());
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
                // After an L2 rewind: extend the new slot fork past the orphaned
                // tip at once (empty slots), so the inherited burnchain indexer
                // reorgs to it and the coordinator re-processes sortitions.
                if healthy && state.lock().unwrap().catchup_pending().unwrap_or(false) {
                    while running.load(Ordering::SeqCst)
                        && state.lock().unwrap().catchup_pending().unwrap_or(false)
                    {
                        slots.next_empty_slot();
                    }
                    deadline = Instant::now() + period;
                    continue;
                }
                // Batched settlement: L2 never waits for L1 posting of EMPTY
                // blocks. The brake bounds only accepted blocks that carry
                // withdrawals and aren't in a confirmed batch yet.
                let max = max_unsettled_withdrawal_blocks();
                let backlog = state.lock().unwrap().unsettled_withdrawal_blocks().unwrap();
                let capped = slot_capped(
                    std::env::var("JUICE_L1_KEY_FILE").is_ok(),
                    backlog,
                    max,
                );
                if healthy && !capped && MockController::has_staged_commit() {
                    // Skip empty blocks: produce only when the staged block has
                    // txs, a deposit waits to be credited, a tx was admitted
                    // since the last slot (the staged block may predate it), or
                    // the empty-block heartbeat is due.
                    let st = state.lock().unwrap();
                    let produce = should_produce_slot(SlotInputs {
                        staged_has_txs: st.staged_has_txs().unwrap_or(true),
                        pending_deposits: st.pending_deposits().unwrap_or(1),
                        last_admit_ms: stacks::core::mempool::LAST_MEMPOOL_ADMIT_MS
                            .load(Ordering::SeqCst),
                        last_slot_ms: st.last_slot_ms().unwrap_or(0),
                        now_ms: store::now_ms(),
                        heartbeat_ms: empty_block_heartbeat_ms(),
                    });
                    drop(st);
                    if produce {
                        slots.next_block(None);
                    }
                }
                deadline += period;
                if deadline < Instant::now() {
                    deadline = Instant::now() + period;
                }
            }
        })
        .unwrap();
    let _ = stacks::net::WITHDRAWAL_BATCH_HOOK.set(withdrawal_batch_proof);
    Arc::new(DepositChannel {
        state: self::state(),
    })
}

/// Facts for the skip-empty-blocks decision.
#[derive(Clone, Copy, Debug)]
pub struct SlotInputs {
    pub staged_has_txs: bool,
    pub pending_deposits: u64,
    /// Unix ms of the last mempool admission (0 = none).
    pub last_admit_ms: u64,
    /// Unix ms of the last produced slot (0 = never recorded: produce).
    pub last_slot_ms: u64,
    pub now_ms: u64,
    pub heartbeat_ms: u64,
}

/// Produce the next slot only when there is something to include or the
/// heartbeat is due. A tx admitted after the last slot produces one slot (its
/// staged block may predate the tx: the miner then assembles the next block
/// with it, slotted on the following period).
pub fn should_produce_slot(i: SlotInputs) -> bool {
    i.staged_has_txs
        || i.pending_deposits > 0
        || i.last_slot_ms == 0
        || i.last_admit_ms >= i.last_slot_ms
        || i.now_ms.saturating_sub(i.last_slot_ms) >= i.heartbeat_ms
}

/// JUICE_EMPTY_BLOCK_SECS (default 60): max time between L2 blocks when idle.
/// 0 disables skipping (one block per slot, the old behavior).
pub fn empty_block_heartbeat_ms() -> u64 {
    std::env::var("JUICE_EMPTY_BLOCK_SECS")
        .ok()
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(60)
        .saturating_mul(1000)
}

/// JUICE_MAX_UNSETTLED_WITHDRAWAL_BLOCKS (legacy name JUICE_MAX_UNCOMMITTED), default 200.
pub fn max_unsettled_withdrawal_blocks() -> u64 {
    std::env::var("JUICE_MAX_UNSETTLED_WITHDRAWAL_BLOCKS")
        .or_else(|_| std::env::var("JUICE_MAX_UNCOMMITTED"))
        .unwrap_or("200".into())
        .parse()
        .expect("Invalid JUICE_MAX_UNSETTLED_WITHDRAWAL_BLOCKS")
}

/// Slot production pauses only while too many withdrawal-carrying blocks wait
/// for settlement (and only when an L1 committer exists at all).
pub fn slot_capped(has_committer: bool, unsettled_withdrawal_blocks: u64, max: u64) -> bool {
    has_committer && unsettled_withdrawal_blocks >= max
}

/// RPC hook: the path from a block withdrawal root up to its confirmed batch root.
fn withdrawal_batch_proof(
    height: u64,
    block_root: &stacks::util::hash::Sha512Trunc256Sum,
) -> Option<stacks::net::WithdrawalBatchProof> {
    let found = STATE
        .lock()
        .ok()?
        .as_ref()?
        .clone()
        .lock()
        .ok()?
        .batch_proof(height, &block_root.to_string())
        .ok()??;
    let (b, l1_id, path) = found;
    let root = stacks::util::hash::Sha512Trunc256Sum::from_hex(&b.root).ok()?;
    let siblings = path
        .into_iter()
        .map(|(h, left)| {
            stacks::util::hash::Sha512Trunc256Sum::from_hex(&h)
                .ok()
                .map(|h| (h, left))
        })
        .collect::<Option<Vec<_>>>()?;
    Some(stacks::net::WithdrawalBatchProof {
        info: stacks::net::WithdrawalBatchInfo {
            id: l1_id.unwrap_or(b.id),
            l2_from: b.l2_from,
            l2_to: b.l2_to,
            root: format!("0x{}", b.root),
        },
        root,
        siblings,
    })
}

#[cfg(test)]
mod brake_tests {
    #[test]
    fn skip_empty_blocks_decision() {
        use super::{should_produce_slot, SlotInputs};
        let idle = SlotInputs {
            staged_has_txs: false,
            pending_deposits: 0,
            last_admit_ms: 1_000,
            last_slot_ms: 10_000,
            now_ms: 20_000,
            heartbeat_ms: 60_000,
        };
        // idle: no block until the heartbeat
        assert!(!should_produce_slot(idle));
        assert!(should_produce_slot(SlotInputs { now_ms: 70_000, ..idle }));
        // a tx admitted after the last slot -> next slot
        assert!(should_produce_slot(SlotInputs { last_admit_ms: 15_000, ..idle }));
        // staged block carries txs -> produce
        assert!(should_produce_slot(SlotInputs { staged_has_txs: true, ..idle }));
        // a released deposit waits -> produce (credited by the next slot)
        assert!(should_produce_slot(SlotInputs { pending_deposits: 1, ..idle }));
        // never recorded (first start / upgrade) -> produce
        assert!(should_produce_slot(SlotInputs { last_slot_ms: 0, ..idle }));
        // heartbeat 0 disables skipping
        assert!(should_produce_slot(SlotInputs { heartbeat_ms: 0, ..idle }));
    }

    #[test]
    fn empty_blocks_never_stall_slots() {
        // 10,000 unposted EMPTY blocks count 0 toward the brake.
        assert!(!super::slot_capped(true, 0, 200));
        assert!(!super::slot_capped(true, 199, 200));
        assert!(super::slot_capped(true, 200, 200));
        // no committer configured: never capped
        assert!(!super::slot_capped(false, 10_000, 200));
    }
}
