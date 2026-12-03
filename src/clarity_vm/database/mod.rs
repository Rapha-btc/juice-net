use crate::clarity_vm::compat::{ASTRules, InterpreterResult};
use rusqlite::{Connection, OptionalExtension};

use crate::chainstate::burn::db::sortdb::{
    SortitionDB, SortitionDBConn, SortitionHandleConn, SortitionHandleTx,
};
use crate::chainstate::stacks::db::{MinerPaymentSchedule, StacksHeaderInfo};
use crate::chainstate::stacks::index::MarfTrieId;
use crate::util_lib::db::{DBConn, FromRow};
use clarity::vm::analysis::AnalysisDatabase;
use clarity::vm::database::{
    BurnStateDB, ClarityBackingStore, ClarityDatabase, HeadersDB, SqliteConnection,
    NULL_BURN_STATE_DB, NULL_HEADER_DB,
};
use clarity::vm::errors::RuntimeError;

use crate::chainstate::stacks::db::ChainstateTx;
use crate::chainstate::stacks::index::marf::MarfConnection;
use crate::chainstate::stacks::index::{ClarityMarfTrieId, TrieMerkleProof};
use crate::types::chainstate::StacksBlockId;
use crate::types::chainstate::{BlockHeaderHash, BurnchainHeaderHash, SortitionId};
use crate::types::chainstate::{StacksAddress, VRFSeed};

use crate::core::StacksEpoch;
use crate::core::StacksEpochId;
use std::ops::{Deref, DerefMut};

use crate::clarity_vm::special::handle_contract_call_special_cases;
use clarity::vm::database::SpecialCaseHandler;
use clarity::vm::types::TupleData;
use stacks_common::types::chainstate::ConsensusHash;

pub mod marf;

pub struct HeadersDBConn<'a>(pub &'a Connection);

impl<'a> HeadersDB for HeadersDBConn<'a> {
    fn get_stacks_block_time_for_block(&self, id: &StacksBlockId) -> Option<u64> {
        get_stacks_header_info(self.0, id).map(|h| h.burn_header_timestamp)
    }
    fn get_stacks_height_for_tenure_height(&self, tip: &StacksBlockId, height: u32) -> Option<u32> {
        get_stacks_header_info(self.0, tip).and_then(|h| {
            if u64::from(height) <= h.anchored_header.total_work.work {
                Some(height)
            } else {
                None
            }
        })
    }

    fn get_stacks_block_header_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<BlockHeaderHash> {
        get_stacks_header_info(self.0, id_bhh).map(|x| x.anchored_header.block_hash())
    }

    fn get_burn_header_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
    ) -> Option<BurnchainHeaderHash> {
        get_stacks_header_info(self.0, id_bhh).map(|x| x.burn_header_hash)
    }

    fn get_consensus_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<ConsensusHash> {
        get_stacks_header_info(self.0, id_bhh).map(|x| x.consensus_hash)
    }

    fn get_burn_block_time_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: Option<&StacksEpochId>,
    ) -> Option<u64> {
        get_stacks_header_info(self.0, id_bhh).map(|x| x.burn_header_timestamp)
    }

    fn get_burn_block_height_for_block(&self, id_bhh: &StacksBlockId) -> Option<u32> {
        get_stacks_header_info(self.0, id_bhh).map(|x| x.burn_header_height)
    }

    fn get_vrf_seed_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<VRFSeed> {
        get_stacks_header_info(self.0, id_bhh)
            .map(|x| VRFSeed::from_proof(&x.anchored_header.proof))
    }

    fn get_miner_address(
        &self,
        id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<StacksAddress> {
        get_miner_info(self.0, id_bhh).map(|x| x.address)
    }

    fn get_burnchain_tokens_spent_for_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }

    fn get_burnchain_tokens_spent_for_winning_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }

    fn get_tokens_earned_for_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }
}

impl<'a> HeadersDB for ChainstateTx<'a> {
    fn get_stacks_block_time_for_block(&self, id: &StacksBlockId) -> Option<u64> {
        get_stacks_header_info(self.deref().deref(), id).map(|h| h.burn_header_timestamp)
    }
    fn get_stacks_height_for_tenure_height(&self, tip: &StacksBlockId, height: u32) -> Option<u32> {
        get_stacks_header_info(self.deref().deref(), tip).and_then(|h| {
            if u64::from(height) <= h.anchored_header.total_work.work {
                Some(height)
            } else {
                None
            }
        })
    }

    fn get_stacks_block_header_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<BlockHeaderHash> {
        get_stacks_header_info(self.deref().deref(), id_bhh).map(|x| x.anchored_header.block_hash())
    }

    fn get_burn_header_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
    ) -> Option<BurnchainHeaderHash> {
        get_stacks_header_info(self.deref().deref(), id_bhh).map(|x| x.burn_header_hash)
    }

    fn get_consensus_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<ConsensusHash> {
        get_stacks_header_info(self.deref().deref(), id_bhh).map(|x| x.consensus_hash)
    }

    fn get_burn_block_time_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: Option<&StacksEpochId>,
    ) -> Option<u64> {
        get_stacks_header_info(self.deref().deref(), id_bhh).map(|x| x.burn_header_timestamp)
    }

    fn get_burn_block_height_for_block(&self, id_bhh: &StacksBlockId) -> Option<u32> {
        get_stacks_header_info(self.deref().deref(), id_bhh).map(|x| x.burn_header_height)
    }

    fn get_vrf_seed_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<VRFSeed> {
        get_stacks_header_info(self.deref().deref(), id_bhh)
            .map(|x| VRFSeed::from_proof(&x.anchored_header.proof))
    }

    fn get_miner_address(
        &self,
        id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<StacksAddress> {
        get_miner_info(self.deref().deref(), id_bhh).map(|x| x.address)
    }

    fn get_burnchain_tokens_spent_for_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }

    fn get_burnchain_tokens_spent_for_winning_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }

    fn get_tokens_earned_for_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }
}

impl HeadersDB for crate::chainstate::stacks::index::marf::MARF<StacksBlockId> {
    fn get_stacks_block_time_for_block(&self, id: &StacksBlockId) -> Option<u64> {
        get_stacks_header_info(self.sqlite_conn(), id).map(|h| h.burn_header_timestamp)
    }
    fn get_stacks_height_for_tenure_height(&self, tip: &StacksBlockId, height: u32) -> Option<u32> {
        get_stacks_header_info(self.sqlite_conn(), tip).and_then(|h| {
            if u64::from(height) <= h.anchored_header.total_work.work {
                Some(height)
            } else {
                None
            }
        })
    }

    fn get_stacks_block_header_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<BlockHeaderHash> {
        get_stacks_header_info(self.sqlite_conn(), id_bhh).map(|x| x.anchored_header.block_hash())
    }

    fn get_burn_header_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
    ) -> Option<BurnchainHeaderHash> {
        get_stacks_header_info(self.sqlite_conn(), id_bhh).map(|x| x.burn_header_hash)
    }

    fn get_consensus_hash_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<ConsensusHash> {
        get_stacks_header_info(self.sqlite_conn(), id_bhh).map(|x| x.consensus_hash)
    }

    fn get_burn_block_time_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _epoch: Option<&StacksEpochId>,
    ) -> Option<u64> {
        get_stacks_header_info(self.sqlite_conn(), id_bhh).map(|x| x.burn_header_timestamp)
    }

    fn get_burn_block_height_for_block(&self, id_bhh: &StacksBlockId) -> Option<u32> {
        get_stacks_header_info(self.sqlite_conn(), id_bhh).map(|x| x.burn_header_height)
    }

    fn get_vrf_seed_for_block(
        &self,
        id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<VRFSeed> {
        get_stacks_header_info(self.sqlite_conn(), id_bhh)
            .map(|x| VRFSeed::from_proof(&x.anchored_header.proof))
    }

    fn get_miner_address(
        &self,
        id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<StacksAddress> {
        get_miner_info(self.sqlite_conn(), id_bhh).map(|x| x.address)
    }

    fn get_burnchain_tokens_spent_for_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }

    fn get_burnchain_tokens_spent_for_winning_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }

    fn get_tokens_earned_for_block(
        &self,
        _id_bhh: &StacksBlockId,
        _tip: &StacksBlockId,
        _epoch: &StacksEpochId,
    ) -> Option<u128> {
        None
    }
}

fn get_stacks_header_info(conn: &DBConn, id_bhh: &StacksBlockId) -> Option<StacksHeaderInfo> {
    conn.query_row(
        "SELECT * FROM block_headers WHERE index_block_hash = ?",
        [id_bhh],
        |x| Ok(StacksHeaderInfo::from_row(x).expect("Bad stacks header info in database")),
    )
    .optional()
    .expect("Unexpected SQL failure querying block header table")
}

fn get_miner_info(conn: &DBConn, id_bhh: &StacksBlockId) -> Option<MinerPaymentSchedule> {
    conn.query_row(
        "SELECT * FROM payments WHERE index_block_hash = ? AND miner = 1",
        [id_bhh],
        |x| Ok(MinerPaymentSchedule::from_row(x).expect("Bad payment info in database")),
    )
    .optional()
    .expect("Unexpected SQL failure querying payment table")
}

impl BurnStateDB for SortitionHandleTx<'_> {
    fn get_tip_sortition_id(&self) -> Option<SortitionId> {
        Some(self.context.chain_tip.clone())
    }
    fn get_tip_burn_block_height(&self) -> Option<u32> {
        self.get_tip_sortition_id()
            .and_then(|id| self.get_burn_block_height(&id))
    }
    fn get_v3_unlock_height(&self) -> u32 {
        u32::MAX
    }
    fn get_pox_4_activation_height(&self) -> u32 {
        u32::MAX
    }
    fn get_pox_5_activation_height(&self) -> u32 {
        u32::MAX
    }

    fn get_burn_block_height(&self, sortition_id: &SortitionId) -> Option<u32> {
        match SortitionDB::get_block_snapshot(self.tx(), sortition_id) {
            Ok(Some(x)) => Some(x.block_height as u32),
            _ => return None,
        }
    }

    fn get_burn_header_hash(
        &self,
        height: u32,
        sortition_id: &SortitionId,
    ) -> Option<BurnchainHeaderHash> {
        let readonly_marf = self
            .index()
            .reopen_readonly()
            .expect("BUG: failure trying to get a read-only interface into the sortition db.");
        let mut context = self.context.clone();
        context.chain_tip = sortition_id.clone();
        let db_handle = SortitionHandleConn::new(&readonly_marf, context);
        match db_handle.get_block_snapshot_by_height(height as u64) {
            Ok(Some(x)) => Some(BurnchainHeaderHash(x.burn_header_hash.0)),
            _ => return None,
        }
    }

    fn get_stacks_epoch(&self, height: u32) -> Option<StacksEpoch> {
        SortitionDB::get_stacks_epoch(self.tx(), height as u64)
            .expect("BUG: failed to get epoch for burn block height")
    }

    fn get_stacks_epoch_by_epoch_id(&self, epoch_id: &StacksEpochId) -> Option<StacksEpoch> {
        SortitionDB::get_stacks_epoch_by_epoch_id(self.tx(), epoch_id)
            .expect("BUG: failed to get epoch for epoch id")
    }

    fn get_burn_start_height(&self) -> u32 {
        self.context.first_block_height as u32
    }

    fn get_v1_unlock_height(&self) -> u32 {
        self.context.pox_constants.v1_unlock_height
    }

    fn get_v2_unlock_height(&self) -> u32 {
        self.context.pox_constants.v2_unlock_height
    }

    fn get_pox_3_activation_height(&self) -> u32 {
        self.context.pox_constants.pox_3_activation_height
    }

    fn get_pox_prepare_length(&self) -> u32 {
        self.context.pox_constants.prepare_length
    }

    fn get_pox_reward_cycle_length(&self) -> u32 {
        self.context.pox_constants.reward_cycle_length
    }

    fn get_pox_rejection_fraction(&self) -> u64 {
        self.context.pox_constants.pox_rejection_fraction
    }

    fn get_sortition_id_from_consensus_hash(
        &self,
        consensus_hash: &ConsensusHash,
    ) -> Option<SortitionId> {
        match SortitionDB::get_block_snapshot_consensus(self.tx(), consensus_hash) {
            Ok(Some(x)) => Some(x.sortition_id),
            _ => return None,
        }
    }

    fn get_pox_payout_addrs(
        &self,
        _: u32,
        _: &SortitionId,
    ) -> std::option::Option<(Vec<TupleData>, u128)> {
        None // Juice net has no PoX reward set.
    }
}

impl BurnStateDB for SortitionDBConn<'_> {
    fn get_tip_sortition_id(&self) -> Option<SortitionId> {
        SortitionDB::get_canonical_burn_chain_tip(self.conn())
            .ok()
            .map(|h| h.sortition_id)
    }
    fn get_tip_burn_block_height(&self) -> Option<u32> {
        self.get_tip_sortition_id()
            .and_then(|id| self.get_burn_block_height(&id))
    }
    fn get_v3_unlock_height(&self) -> u32 {
        u32::MAX
    }
    fn get_pox_4_activation_height(&self) -> u32 {
        u32::MAX
    }
    fn get_pox_5_activation_height(&self) -> u32 {
        u32::MAX
    }

    fn get_burn_block_height(&self, sortition_id: &SortitionId) -> Option<u32> {
        match SortitionDB::get_block_snapshot(self.conn(), sortition_id) {
            Ok(Some(x)) => Some(x.block_height as u32),
            _ => return None,
        }
    }

    fn get_burn_header_hash(
        &self,
        height: u32,
        sortition_id: &SortitionId,
    ) -> Option<BurnchainHeaderHash> {
        let db_handle = SortitionHandleConn::open_reader(self, &sortition_id).ok()?;
        match db_handle.get_block_snapshot_by_height(height as u64) {
            Ok(Some(x)) => Some(BurnchainHeaderHash(x.burn_header_hash.0)),
            _ => return None,
        }
    }

    fn get_stacks_epoch(&self, height: u32) -> Option<StacksEpoch> {
        SortitionDB::get_stacks_epoch(self.conn(), height as u64)
            .expect("BUG: failed to get epoch for burn block height")
    }

    fn get_stacks_epoch_by_epoch_id(&self, epoch_id: &StacksEpochId) -> Option<StacksEpoch> {
        SortitionDB::get_stacks_epoch_by_epoch_id(self.conn(), epoch_id)
            .expect("BUG: failed to get epoch for epoch id")
    }

    fn get_v1_unlock_height(&self) -> u32 {
        self.context.pox_constants.v1_unlock_height
    }
    fn get_v2_unlock_height(&self) -> u32 {
        self.context.pox_constants.v2_unlock_height
    }
    fn get_pox_3_activation_height(&self) -> u32 {
        self.context.pox_constants.pox_3_activation_height
    }
    fn get_burn_start_height(&self) -> u32 {
        self.context.first_block_height as u32
    }
    fn get_pox_prepare_length(&self) -> u32 {
        self.context.pox_constants.prepare_length
    }
    fn get_pox_reward_cycle_length(&self) -> u32 {
        self.context.pox_constants.reward_cycle_length
    }
    fn get_pox_rejection_fraction(&self) -> u64 {
        self.context.pox_constants.pox_rejection_fraction
    }

    fn get_sortition_id_from_consensus_hash(
        &self,
        consensus_hash: &ConsensusHash,
    ) -> Option<SortitionId> {
        match SortitionDB::get_block_snapshot_consensus(self.conn(), consensus_hash) {
            Ok(Some(x)) => Some(x.sortition_id),
            _ => return None,
        }
    }

    fn get_pox_payout_addrs(
        &self,
        _: u32,
        _: &SortitionId,
    ) -> std::option::Option<(Vec<TupleData>, u128)> {
        None // Juice net has no PoX reward set.
    }
}

// Reuse upstream's fallible SQLite memory store rather than maintaining a fork.
pub use clarity::vm::database::MemoryBackingStore;
