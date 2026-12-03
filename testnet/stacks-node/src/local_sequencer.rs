//! Opt-in single-process sequencing experiment; RPC/P2P are loopback-bound.
//! The inherited L1 event receiver still requires network isolation.
//! Virtual slots drive the existing full-block validator; these are NOT L1 blocks.
//! L1 checkpoint submission is deliberately outside the mining critical path.
use crate::{burnchains::mock_events::MockController, Config};
use stacks::burnchains::events::{NewBlock, NewBlockTxEvent};
use stacks::burnchains::indexer::BurnchainChannel;
use stacks::burnchains::Error;
use stacks::chainstate::coordinator::comm::CoordinatorChannels;
use stacks::types::chainstate::StacksBlockId;
use stacks::vm::{types::QualifiedContractIdentifier, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

lazy_static! {
    static ref DEPOSITS: Mutex<Vec<NewBlockTxEvent>> = Mutex::new(Vec::new());
}
pub fn enabled() -> bool {
    cfg!(feature = "juice-local-sequencer")
        && std::env::var("JUICE_LOCAL_SEQUENCER").as_deref() == Ok("1")
}
pub fn take_deposits() -> Vec<NewBlockTxEvent> {
    std::mem::take(&mut *DEPOSITS.lock().unwrap())
}
pub struct DepositChannel {
    contract: QualifiedContractIdentifier,
    cursor: Mutex<Option<(u64, StacksBlockId)>>,
}
impl BurnchainChannel for DepositChannel {
    fn push_block(&self, b: NewBlock) -> Result<(), Error> {
        let mut cursor = self.cursor.lock().unwrap();
        if let Some((height, hash)) = cursor.as_ref() {
            if b.block_height == *height && b.index_block_hash == *hash {
                return Ok(());
            }
            if b.block_height != height + 1 || b.parent_index_block_hash != *hash {
                return Err(Error::DownloadError("Local sequencer requires contiguous L1 events; reorg/replay recovery is not implemented".into()));
            }
        }
        let mut deposits = DEPOSITS.lock().unwrap();
        for event in b.events {
            if !event.committed {
                continue;
            }
            let is_deposit = event
                .contract_event
                .as_ref()
                .map(|ce| {
                    if ce.contract_identifier != self.contract {
                        return false;
                    }
                    match &ce.value {
                        Value::Tuple(t) => [
                            "deposit-stx",
                            "deposit-ft",
                            "deposit-nft",
                            "register-contract",
                        ]
                        .iter()
                        .any(|name| {
                            t.data_map.get("event")
                                == Some(
                                    &Value::string_ascii_from_bytes(name.as_bytes().to_vec())
                                        .unwrap(),
                                )
                        }),
                        _ => false,
                    }
                })
                .unwrap_or(false);
            if is_deposit {
                deposits.push(event);
            }
        }
        *cursor = Some((b.block_height, b.index_block_hash));
        Ok(())
    }
}
pub fn start(
    config: &Config,
    coordinator: CoordinatorChannels,
    running: Arc<AtomicBool>,
) -> Arc<dyn BurnchainChannel> {
    assert!(enabled());
    assert_eq!(config.burnchain.chain, "mockstack");
    assert!(!config.is_mainnet());
    assert!(config.node.rpc_bind.starts_with("127.0.0.1:"));
    assert!(config.node.p2p_bind.starts_with("127.0.0.1:"));
    assert!(
        !config.node.mine_microblocks,
        "microblocks must be disabled"
    );
    // Deliberately fail closed on restarts: L1 cursor replay and slot recovery need a durable protocol.
    let marker = std::path::Path::new(&config.node.working_dir).join("juice-sequencer-started");
    std::fs::create_dir_all(&config.node.working_dir).unwrap();
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)
        .expect("Use a fresh local sequencer data directory; restart recovery is not implemented");
    let ms: u64 = std::env::var("JUICE_SLOT_MS")
        .unwrap_or_else(|_| "500".into())
        .parse()
        .unwrap();
    assert!((100..=60000).contains(&ms));
    let mut slots = MockController::new(config.clone(), coordinator);
    std::thread::Builder::new()
        .name("juice-slots".into())
        .spawn(move || {
            slots.next_block(None); // bootstrap one virtual slot
            let period = Duration::from_millis(ms);
            let mut deadline = Instant::now() + period;
            while running.load(Ordering::SeqCst) {
                std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
                if MockController::has_staged_commit() {
                    slots.next_block(None);
                }
                deadline += period;
                // No catch-up burst when the host was stalled.
                if deadline < Instant::now() {
                    deadline = Instant::now() + period;
                }
            }
        })
        .unwrap();
    Arc::new(DepositChannel {
        contract: config.burnchain.contract_identifier.clone(),
        cursor: Mutex::new(None),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use stacks::burnchains::events::{ContractEvent, TxEventType};
    use stacks::burnchains::Txid;
    use stacks::vm::types::TupleData;

    #[test]
    fn deposit_cursor_rejects_gaps_reorgs_and_duplicate_credit() {
        let contract =
            QualifiedContractIdentifier::parse("ST000000000000000000002AMW42H.bridge").unwrap();
        let event = |name: &str, committed, contract_identifier| NewBlockTxEvent {
            txid: Txid([1; 32]),
            event_index: 0,
            committed,
            event_type: TxEventType::ContractEvent,
            contract_event: Some(ContractEvent {
                contract_identifier,
                topic: "print".into(),
                value: Value::Tuple(
                    TupleData::from_data(vec![(
                        "event".try_into().expect("valid test name"),
                        Value::string_ascii_from_bytes(name.as_bytes().to_vec()).unwrap(),
                    )])
                    .unwrap(),
                ),
            }),
        };
        let channel = DepositChannel {
            contract: contract.clone(),
            cursor: Mutex::new(None),
        };
        take_deposits();
        let block = NewBlock {
            block_time: None,
            block_height: 20,
            burn_block_time: 0,
            index_block_hash: StacksBlockId([20; 32]),
            parent_index_block_hash: StacksBlockId([19; 32]),
            events: vec![
                event("deposit-stx", true, contract.clone()),
                event("deposit-stx", false, contract.clone()),
                event("block-commit", true, contract.clone()),
                event(
                    "deposit-stx",
                    true,
                    QualifiedContractIdentifier::parse("ST000000000000000000002AMW42H.other")
                        .unwrap(),
                ),
            ],
        };
        channel.push_block(block.clone()).unwrap();
        channel.push_block(block.clone()).unwrap();
        assert_eq!(take_deposits().len(), 1);
        let mut next = block.clone();
        next.block_height = 22;
        assert!(channel.push_block(next.clone()).is_err());
        next.block_height = 21;
        next.index_block_hash = StacksBlockId([21; 32]);
        assert!(channel.push_block(next.clone()).is_err());
        next.parent_index_block_hash = block.index_block_hash.clone();
        channel.push_block(next).unwrap();
        assert!(channel.push_block(block).is_err());
        assert_eq!(take_deposits().len(), 1);
    }
}
