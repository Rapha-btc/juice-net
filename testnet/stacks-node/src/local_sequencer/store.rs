//! Durable authority for observer acknowledgement, deposit assignment and virtual slots.
//! The existing chainstate/indexer are replayable consumers, never the deposit cursor.
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use stacks::burnchains::events::{NewBlock, NewBlockTxEvent};
use stacks::vm::{types::QualifiedContractIdentifier, Value};
use std::path::Path;
pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Policy {
    pub contract: String,
    pub l2_mainnet: bool,
    pub l2_chain_id: u32,
    /// Number of subsequent Stacks blocks, NOT Bitcoin confirmations.
    pub confirmations: u64,
    pub start_height: u64,
    pub start_hash: String,
}
/// A batch the committer posted (or is posting): range, tip, batch root and the
/// bottom row (heights + block roots that have withdrawals), so a confirmed
/// batch can serve withdrawal proofs.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Batch {
    pub id: u64,
    pub l2_from: u64,
    pub l2_to: u64,
    pub tip: String,
    pub root: String,
    pub bottom: Vec<(u64, String)>,
}
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Commit {
    pub height: u64,
    pub hash: String,
    pub root: String,
}
/// L1 reorg handling (deliberately NOT part of `Policy`, so enabling it never
/// looks like a policy change on an existing journal).
///
/// - A reorg below the released boundary that orphans NO credited deposit and
///   NO batch receipt is always followed: the released cursor moves back and the
///   new branch is released normally. No L2 change.
/// - A reorg that orphans a credited deposit rewinds L2 only when `rewind` is
///   on (JUICE_REORG_REWIND=1); otherwise it halts as before. The rewind reuses
///   the inherited burnchain machinery: the virtual slot chain is forked at the
///   first slot that credited an orphaned deposit and the new fork is extended
///   past the old tip, so the DB burnchain indexer reorgs to it and the
///   coordinator re-processes sortitions; L2 blocks anchored on the orphaned
///   slots fall off the canonical chain and their transactions are re-mined
///   from the mempool on the new fork.
#[derive(Clone, Debug, PartialEq)]
pub struct ReorgConfig {
    pub rewind: bool,
    /// Max orphaned released L1 blocks handled automatically (beyond: halt).
    pub max_l1_depth: u64,
    /// Max virtual slots one rewind may undo (beyond: halt).
    pub max_slots: u64,
}
impl ReorgConfig {
    pub fn from_env() -> Self {
        let n = |k: &str, d: &str| -> u64 {
            std::env::var(k)
                .unwrap_or(d.into())
                .parse()
                .unwrap_or_else(|_| panic!("Invalid {}", k))
        };
        Self {
            rewind: std::env::var("JUICE_REORG_REWIND").as_deref() == Ok("1"),
            max_l1_depth: n("JUICE_REORG_MAX_L1_BLOCKS", "144"),
            max_slots: n("JUICE_REORG_MAX_SLOTS", "2400"),
        }
    }
}
/// One journaled L2 rewind (the explicit authorization to re-mine heights).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Rewind {
    pub l1_height: u64,
    pub from_slot: u64,
    pub old_last_slot: u64,
    pub l2_floor: u64,
    pub generation: u64,
    pub orphaned_deposits: Vec<String>,
}
pub struct Store {
    pub db: Connection,
    pub policy: Policy,
    pub reorg: ReorgConfig,
    _lock: std::fs::File,
}
impl Store {
    pub fn open(path: &Path, policy: Policy) -> Result<Self> {
        use std::os::fd::AsRawFd;
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .open(path.with_extension("lock"))?;
        if unsafe { libc::flock(lock.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } != 0 {
            return Err("Another sequencer owns this data directory".into());
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=FULL;
          CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY,v TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS l1(height INTEGER PRIMARY KEY, hash TEXT UNIQUE NOT NULL, body TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS deposits(id TEXT PRIMARY KEY, body TEXT NOT NULL, slot INTEGER);
          CREATE TABLE IF NOT EXISTS slots(height INTEGER PRIMARY KEY, body TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS proposals(height INTEGER PRIMARY KEY, hash TEXT UNIQUE NOT NULL, body TEXT NOT NULL, slot INTEGER, confirmed INTEGER NOT NULL DEFAULT 0);
          CREATE TABLE IF NOT EXISTS candidates(hash TEXT PRIMARY KEY, body TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS outbox(id INTEGER PRIMARY KEY CHECK(id=1), body TEXT NOT NULL);
          CREATE TABLE IF NOT EXISTS batches(id INTEGER PRIMARY KEY, l2_from INTEGER NOT NULL, l2_to INTEGER NOT NULL, tip TEXT NOT NULL, root TEXT NOT NULL, bottom TEXT NOT NULL, confirmed INTEGER NOT NULL DEFAULT 0, l1_id INTEGER);
          CREATE TABLE IF NOT EXISTS rewinds(id INTEGER PRIMARY KEY, body TEXT NOT NULL, created INTEGER NOT NULL);")?;
        // Auto-claim bookkeeping + activity columns + reorg lineage: all
        // additive, so an upgrade needs no data wipe. deposits.l1_height is the
        // L1 block that carried the deposit event (activity AND reorg lineage);
        // l1_hash pins that block (reorg follow-up); batches.receipt_l1_height /
        // status track the batch receipt for reorg handling.
        db.execute_batch(super::claimer::SCHEMA)?;
        for (table, col) in [
            ("deposits", "address TEXT"),
            ("deposits", "amount TEXT"),
            ("deposits", "l1_height INTEGER"),
            ("deposits", "l1_time INTEGER"),
            ("deposits", "l1_hash TEXT"),
            ("batches", "l1_height INTEGER"),
            ("batches", "l1_txid TEXT"),
            ("batches", "l1_time INTEGER"),
            ("batches", "receipt_l1_height INTEGER"),
            ("batches", "status INTEGER NOT NULL DEFAULT 0"),
            ("claims", "batch INTEGER"),
            ("claims", "root_burn INTEGER"),
            ("claims", "ready_at INTEGER"),
            ("claims", "kind TEXT"),
            ("claims", "asset_l2 TEXT"),
            ("claims", "asset_l1 TEXT"),
        ] {
            add_column(&db, table, col)?;
        }
        let encoded = serde_json::to_string(&policy)?;
        let old: Option<String> = db
            .query_row("SELECT v FROM meta WHERE k='policy'", [], |r| r.get(0))
            .optional()?;
        if old.as_ref().map(|s| s != &encoded).unwrap_or(false) {
            return Err(
                "Sequencer policy changed; use an explicit migration, not a new cursor".into(),
            );
        }
        db.execute(
            "INSERT OR IGNORE INTO meta VALUES ('policy',?1)",
            [&encoded],
        )?;
        db.execute(
            "INSERT OR IGNORE INTO meta VALUES ('released',?1)",
            [policy.start_height.to_string()],
        )?;
        // Deposits credited before lineage tracking existed have no L1 hash:
        // a reorg reaching at or below this boundary cannot be followed safely.
        db.execute(
            "INSERT OR IGNORE INTO meta SELECT 'lineage_from', v FROM meta WHERE k='released'",
            [],
        )?;
        let s = Self {
            db,
            policy,
            reorg: ReorgConfig::from_env(),
            _lock: lock,
        };
        if s.meta_u64("l1_refs_v1", 0)? == 0 {
            s.backfill_l1_refs()?;
            s.set_meta("l1_refs_v1", 1)?;
        }
        Ok(s)
    }
    /// One-time fill of the activity columns for rows recorded before they
    /// existed, from the stored L1 blocks (the journal keeps every L1 body).
    fn backfill_l1_refs(&self) -> Result<()> {
        let contract = QualifiedContractIdentifier::parse(&self.policy.contract)?;
        let bodies: Vec<String> = {
            let mut q = self.db.prepare("SELECT body FROM l1 ORDER BY height")?;
            let v = q.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<Vec<_>>>()?;
            v
        };
        let tx = self.db.unchecked_transaction()?;
        for body in bodies {
            let b: NewBlock = match serde_json::from_str(&body) {
                Ok(b) => b,
                Err(_) => continue,
            };
            for e in &b.events {
                if deposit(e, &contract) {
                    let (address, amount) = deposit_fields(e);
                    tx.execute(
                        "UPDATE deposits SET address=?2, amount=?3, l1_height=?4, l1_time=?5 WHERE id=?1 AND l1_height IS NULL",
                        params![format!("{}:{}", e.txid, e.event_index), address, amount, b.block_height, l1_time(&b)],
                    )?;
                }
                if let Some((from, to, _, root, l1_id)) = batch_event(e, &contract) {
                    tx.execute(
                        "UPDATE batches SET l1_height=?3, l1_txid=?4, l1_time=?5 WHERE confirmed=1 AND l1_id=?1 AND root=?2 AND l1_txid IS NULL",
                        params![l1_id, root, b.block_height, format!("0x{}", e.txid), l1_time(&b)],
                    )?;
                    let _ = (from, to);
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn healthy(&self) -> Result<()> {
        let halted: Option<String> = self
            .db
            .query_row("SELECT v FROM meta WHERE k='halted'", [], |r| r.get(0))
            .optional()?;
        if let Some(reason) = halted {
            return Err(reason.into());
        }
        Ok(())
    }
    pub fn halt(&self, reason: &str) -> Result<()> {
        self.db
            .execute("INSERT OR REPLACE INTO meta VALUES ('halted',?1)", [reason])?;
        Ok(())
    }
    pub fn tip(&self) -> Result<(u64, String)> {
        Ok(self
            .db
            .query_row(
                "SELECT height,hash FROM l1 ORDER BY height DESC LIMIT 1",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?
            .unwrap_or((self.policy.start_height, self.policy.start_hash.clone())))
    }
    pub fn released(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT v FROM meta WHERE k='released'", [], |r| {
                r.get::<_, String>(0)
            })?
            .parse()?)
    }
    pub fn meta_u64(&self, k: &str, default: u64) -> Result<u64> {
        let v: Option<String> = self
            .db
            .query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0))
            .optional()?;
        Ok(match v {
            Some(v) => v.parse()?,
            None => default,
        })
    }
    pub fn set_meta(&self, k: &str, v: u64) -> Result<()> {
        self.db.execute(
            "INSERT OR REPLACE INTO meta VALUES (?1,?2)",
            params![k, v.to_string()],
        )?;
        Ok(())
    }
    /// Highest L2 height covered by a confirmed batch (0 = none).
    pub fn settled_to(&self) -> Result<u64> {
        self.meta_u64("settled_to", 0)
    }
    /// Highest L2 height whose proposal is in a durable slot (accepted on L2).
    pub fn slotted_tip(&self) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT COALESCE(MAX(height),0) FROM proposals WHERE slot IS NOT NULL",
            [],
            |r| r.get(0),
        )?)
    }
    pub fn proposal_at(&self, height: u64) -> Result<Option<Commit>> {
        let b: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM proposals WHERE height=?1",
                [height],
                |r| r.get(0),
            )
            .optional()?;
        b.map(|b| serde_json::from_str(&b).map_err(Into::into))
            .transpose()
    }
    /// Does [from, to] contain an accepted L2 block with withdrawals?
    pub fn has_withdrawals(&self, from: u64, to: u64) -> Result<bool> {
        let mut q = self.db.prepare(
            "SELECT body FROM proposals WHERE slot IS NOT NULL AND height BETWEEN ?1 AND ?2",
        )?;
        let rows = q
            .query_map(params![from, to], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for b in rows {
            let c: Commit = serde_json::from_str(&b)?;
            if !super::batch::is_empty_root_hex(&c.root) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// Accepted L2 blocks WITH withdrawals not yet in a confirmed batch. The
    /// slot brake counts only these: empty blocks never stall L2.
    pub fn unsettled_withdrawal_blocks(&self) -> Result<u64> {
        let mut q = self
            .db
            .prepare("SELECT body FROM proposals WHERE slot IS NOT NULL AND confirmed=0")?;
        let rows = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut n = 0;
        for b in rows {
            let c: Commit = serde_json::from_str(&b)?;
            if !super::batch::is_empty_root_hex(&c.root) {
                n += 1;
            }
        }
        Ok(n)
    }
    /// Record a batch about to be signed (unconfirmed). Returns its local id.
    pub fn insert_batch(tx: &rusqlite::Transaction, b: &Batch) -> Result<u64> {
        tx.execute(
            "INSERT INTO batches(l2_from,l2_to,tip,root,bottom) VALUES (?1,?2,?3,?4,?5)",
            params![
                b.l2_from,
                b.l2_to,
                b.tip,
                b.root,
                serde_json::to_string(&b.bottom)?
            ],
        )?;
        Ok(tx.last_insert_rowid() as u64)
    }
    pub fn batch_confirmed(&self, id: u64) -> Result<bool> {
        Ok(self
            .db
            .query_row("SELECT confirmed FROM batches WHERE id=?1", [id], |r| {
                r.get::<_, i64>(0)
            })
            .optional()?
            .map(|c| c == 1)
            .unwrap_or(false))
    }
    /// Proof from a block root up to its confirmed batch root, for the RPC.
    pub fn batch_proof(
        &self,
        height: u64,
        block_root: &str,
    ) -> Result<Option<(Batch, Option<u64>, Vec<(String, bool)>)>> {
        let row: Option<(u64, u64, u64, String, String, String, Option<u64>)> = self
            .db
            .query_row(
                "SELECT id,l2_from,l2_to,tip,root,bottom,l1_id FROM batches WHERE confirmed=1 AND l2_from<=?1 AND l2_to>=?1 ORDER BY id DESC LIMIT 1",
                [height],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?)),
            )
            .optional()?;
        let (id, l2_from, l2_to, tip, root, bottom, l1_id) = match row {
            Some(r) => r,
            None => return Ok(None),
        };
        let bottom: Vec<(u64, String)> = serde_json::from_str(&bottom)?;
        let index = match bottom
            .iter()
            .position(|(h, r)| *h == height && r == block_root)
        {
            Some(i) => i,
            None => return Ok(None),
        };
        let hashes: Vec<_> = bottom
            .iter()
            .map(|(_, r)| stacks::util::hash::Sha512Trunc256Sum::from_hex(r))
            .collect::<std::result::Result<_, _>>()?;
        let path = super::batch::path(&hashes, index)
            .into_iter()
            .map(|(h, left)| (h.to_string(), left))
            .collect();
        Ok(Some((
            Batch {
                id,
                l2_from,
                l2_to,
                tip,
                root,
                bottom,
            },
            l1_id,
            path,
        )))
    }
    pub fn ingest(&mut self, block: NewBlock) -> Result<()> {
        self.healthy()?;
        let hash = block.index_block_hash.to_string();
        let parent = block.parent_index_block_hash.to_string();
        let height = block.block_height;
        // Current stacks-core re-emits its genesis event on every startup. Events
        // before the explicitly trusted checkpoint cannot credit this chain.
        // The checkpoint itself and every successor still require matching hashes.
        if height < self.policy.start_height
            || (height == self.policy.start_height && hash == self.policy.start_hash)
        {
            return Ok(());
        }
        let body = serde_json::to_string(&block)?;
        let existing: Option<(String, String)> = self
            .db
            .query_row("SELECT hash,body FROM l1 WHERE height=?1", [height], |r| {
                Ok((r.get(0)?, r.get(1)?))
            })
            .optional()?;
        if let Some((old, old_body)) = existing {
            if old == hash {
                if old_body != body {
                    return Err("Conflicting payload for L1 block ID".into());
                }
                return Ok(());
            }
        }
        let mut released = self.released()?;
        if height <= released && height <= self.policy.start_height + 1 && parent != self.policy.start_hash {
            self.halt("L1 reorg changed the trusted checkpoint; operator recovery required")?;
            return Err("Checkpoint fork: sequencer halted".into());
        }
        if height <= released {
            // Parent must be the stored common ancestor, else the branch is
            // being delivered out of order: wait for a replay, don't guess.
            let parent_height = height.checked_sub(1).ok_or("Invalid L1 height")?;
            let ancestor: Option<String> = if parent_height == self.policy.start_height {
                Some(self.policy.start_hash.clone())
            } else {
                self.db
                    .query_row("SELECT hash FROM l1 WHERE height=?1", [parent_height], |r| r.get(0))
                    .optional()?
            };
            if ancestor.as_deref() != Some(&parent) {
                return Err(
                    "L1 reorg branch does not attach to a known ancestor: replay the canonical branch from the fork point"
                        .into(),
                );
            }
            self.follow_l1_reorg(height)?;
            released = self.released()?;
        }
        let parent_height = height.checked_sub(1).ok_or("Invalid L1 height")?;
        let expected: Option<String> = if parent_height == self.policy.start_height {
            Some(self.policy.start_hash.clone())
        } else {
            self.db
                .query_row(
                    "SELECT hash FROM l1 WHERE height=?1",
                    [parent_height],
                    |r| r.get(0),
                )
                .optional()?
        };
        if expected.as_deref() != Some(&parent) {
            if parent_height <= released {
                self.halt("L1 reorg changed a released ancestor; operator recovery required")?;
            }
            return Err(
                "Missing L1 parent: replay from persisted cursor/checkpoint before advancing"
                    .into(),
            );
        }
        let contract = QualifiedContractIdentifier::parse(&self.policy.contract)?;
        let tx = self.db.transaction()?;
        // Only the unconfirmed suffix can be replaced. No deposit from it has escaped.
        tx.execute("DELETE FROM l1 WHERE height>=?1", [height])?;
        tx.execute(
            "INSERT INTO l1 VALUES (?1,?2,?3)",
            params![height, hash, body],
        )?;
        let final_height = height
            .saturating_sub(self.policy.confirmations)
            .max(released);
        for h in released + 1..=final_height {
            let body: String =
                tx.query_row("SELECT body FROM l1 WHERE height=?1", [h], |r| r.get(0))?;
            let b: NewBlock = serde_json::from_str(&body)?;
            for event in b.events.clone() {
                if deposit(&event, &contract) {
                    let id = format!("{}:{}", event.txid, event.event_index);
                    let (address, amount) = deposit_fields(&event);
                    tx.execute(
                        "INSERT OR IGNORE INTO deposits(id,body,address,amount,l1_height,l1_time,l1_hash) VALUES (?1,?2,?3,?4,?5,?6,?7)",
                        params![id, serde_json::to_string(&event)?, address, amount, h, l1_time(&b), b.index_block_hash.to_string()],
                    )?;
                }
                // Batch receipt (juice-net-bridge-v2): a successful print from OUR
                // bridge matching a posted batch's range, tip and root, at
                // confirmation depth. Settles every proposal in the range.
                if event.committed {
                    if let Some(ce) = &event.contract_event {
                        if ce.contract_identifier == contract
                            && ce.topic == "print"
                            && named(&ce.value, "batch-commit")
                        {
                            if let Some((from, to, tip, root, l1_id)) = batch_receipt(&ce.value) {
                                let id: Option<u64> = tx
                                    .query_row(
                                        "SELECT id FROM batches WHERE l2_from=?1 AND l2_to=?2 AND tip=?3 AND root=?4 AND confirmed=0 ORDER BY status, id LIMIT 1",
                                        params![from, to, tip, root],
                                        |r| r.get(0),
                                    )
                                    .optional()?;
                                if let Some(id) = id {
                                    tx.execute(
                                        "UPDATE batches SET confirmed=1, l1_id=?2, l1_height=?3, l1_txid=?4, l1_time=?5, receipt_l1_height=?3, status=0 WHERE id=?1",
                                        params![id, l1_id, h, format!("0x{}", event.txid), l1_time(&b)],
                                    )?;
                                    tx.execute(
                                        "UPDATE proposals SET confirmed=1 WHERE height BETWEEN ?1 AND ?2",
                                        params![from, to],
                                    )?;
                                    tx.execute(
                                        "INSERT OR REPLACE INTO meta VALUES ('settled_to',?1)",
                                        [to.to_string()],
                                    )?;
                                }
                            }
                        }
                    }
                }
                // Commit receipt must be a successful print from OUR bridge and must
                // match the stored block/root. A broadcast HTTP 200 is not settlement.
                if event.committed {
                    if let Some(ce) = &event.contract_event {
                        if ce.contract_identifier == contract
                            && ce.topic == "print"
                            && named(&ce.value, "block-commit")
                        {
                            if let Value::Tuple(t) = &ce.value {
                                if let (
                                    Some(Value::Sequence(stacks::vm::types::SequenceData::Buffer(
                                        bh,
                                    ))),
                                    Some(Value::Sequence(stacks::vm::types::SequenceData::Buffer(
                                        root,
                                    ))),
                                ) = (
                                    t.data_map.get("block-commit"),
                                    t.data_map.get("withdrawal-root"),
                                ) {
                                    let hash = stacks::util::hash::to_hex(&bh.data);
                                    let proposal: Option<String> = tx
                                        .query_row(
                                            "SELECT body FROM proposals WHERE hash=?1",
                                            [&hash],
                                            |r| r.get(0),
                                        )
                                        .optional()?;
                                    if let Some(p) = proposal {
                                        let p: Commit = serde_json::from_str(&p)?;
                                        if p.root == stacks::util::hash::to_hex(&root.data)
                                            && t.data_map.get("subnet-block-height")
                                                == Some(&Value::UInt(p.height as u128))
                                        {
                                            tx.execute(
                                                "UPDATE proposals SET confirmed=1 WHERE hash=?1",
                                                [&hash],
                                            )?;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
        tx.execute(
            "UPDATE meta SET v=?1 WHERE k='released'",
            [final_height.to_string()],
        )?;
        tx.commit()?;
        Ok(())
    }
    /// An L1 reorg orphaned released blocks [height, released]. Follow it
    /// (journal-only, or with an L2 rewind) or halt; see `ReorgConfig`.
    pub fn follow_l1_reorg(&mut self, height: u64) -> Result<()> {
        let released = self.released()?;
        let depth = released + 1 - height;
        let fail = |s: &Self, why: String| -> Result<()> {
            alert(&format!("halt: {}", why));
            s.halt(&why)?;
            Err(why.into())
        };
        if depth > self.reorg.max_l1_depth {
            return fail(self, format!(
                "L1 reorg orphaned {} released blocks (limit {}); operator recovery required",
                depth, self.reorg.max_l1_depth
            ));
        }
        if height <= self.meta_u64("lineage_from", 0)? {
            return fail(self, "L1 reorg reaches deposits credited before lineage tracking; operator recovery required".into());
        }
        // Deposits credited from the orphaned blocks.
        let orphaned: Vec<(String, Option<u64>)> = {
            let mut q = self.db.prepare(
                "SELECT id, slot FROM deposits WHERE l1_height>=?1 ORDER BY rowid",
            )?;
            let rows = q
                .query_map([height], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let first_slot = orphaned.iter().filter_map(|(_, s)| *s).min();
        // Batch receipts seen in the orphaned blocks: the batch is no longer
        // settled on L1. Its tx is usually re-mined on the new branch (then the
        // receipt is seen again); otherwise the committer reposts it.
        let unreceipted: Vec<(u64, u64, u64)> = {
            let mut q = self.db.prepare(
                "SELECT id,l2_from,l2_to FROM batches WHERE confirmed=1 AND receipt_l1_height>=?1",
            )?;
            let rows = q
                .query_map([height], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        let mut plan: Option<Rewind> = None;
        if let Some(from_slot) = first_slot {
            if !self.reorg.rewind {
                return fail(self, "L1 reorg orphaned a credited deposit and JUICE_REORG_REWIND is off; operator recovery required".into());
            }
            let old_last_slot = self.last_slot()?;
            if old_last_slot + 1 - from_slot > self.reorg.max_slots {
                return fail(self, format!(
                    "L2 rewind of {} slots exceeds JUICE_REORG_MAX_SLOTS; operator recovery required",
                    old_last_slot + 1 - from_slot
                ));
            }
            // L2 blocks anchored at/after the fork slot are orphaned on L2.
            let l2_floor: Option<u64> = self.db.query_row(
                "SELECT MIN(height) FROM proposals WHERE slot>=?1",
                [from_slot],
                |r| r.get(0),
            )?;
            let l2_floor = l2_floor.unwrap_or(self.slotted_tip()? + 1);
            // Never undo anything a batch committed (settled, or possibly about to
            // be: a posted batch's tx may still land and make orphaned withdrawal
            // roots claimable).
            let covered: Option<u64> = self.db.query_row(
                "SELECT MAX(l2_to) FROM batches WHERE status<>2",
                [],
                |r| r.get(0),
            )?;
            if covered.map(|c| c >= l2_floor).unwrap_or(false) {
                return fail(self, format!(
                    "L2 rewind to height {} would cross a posted batch (covers up to {}); operator recovery required (pause the bridge)",
                    l2_floor, covered.unwrap()
                ));
            }
            plan = Some(Rewind {
                l1_height: height,
                from_slot,
                old_last_slot,
                l2_floor,
                generation: self.meta_u64("slot_gen", 0)? + 1,
                orphaned_deposits: orphaned.iter().map(|(id, _)| id.clone()).collect(),
            });
        }
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM deposits WHERE l1_height>=?1", [height])?;
        for (id, from, to) in &unreceipted {
            tx.execute("UPDATE batches SET confirmed=0, receipt_l1_height=NULL WHERE id=?1", [id])?;
            tx.execute(
                "UPDATE proposals SET confirmed=0 WHERE height BETWEEN ?1 AND ?2",
                params![from, to],
            )?;
        }
        if !unreceipted.is_empty() {
            let settled: Option<u64> =
                tx.query_row("SELECT MAX(l2_to) FROM batches WHERE confirmed=1", [], |r| r.get(0))?;
            tx.execute(
                "INSERT OR REPLACE INTO meta VALUES ('settled_to',?1)",
                [settled.unwrap_or(0).to_string()],
            )?;
        }
        if let Some(r) = &plan {
            // Explicit, journaled authorization for re-mining heights >= l2_floor.
            tx.execute(
                "INSERT INTO rewinds(body,created) VALUES (?1,?2)",
                params![serde_json::to_string(r)?, stacks::util::get_epoch_time_secs()],
            )?;
            // Deposits credited in orphaned slots but NOT orphaned on L1 are
            // credited again on the new fork.
            tx.execute("UPDATE deposits SET slot=NULL WHERE slot>=?1", [r.from_slot])?;
            tx.execute("DELETE FROM slots WHERE height>=?1", [r.from_slot])?;
            tx.execute("DELETE FROM proposals WHERE height>=?1 OR slot IS NULL", [r.l2_floor])?;
            for (k, v) in [
                ("slot_gen", r.generation),
                ("rewind_floor", r.l2_floor),
                // The new fork must pass the old tip for the indexer to reorg.
                ("catchup_to", r.old_last_slot + 1),
            ] {
                tx.execute("INSERT OR REPLACE INTO meta VALUES (?1,?2)", params![k, v.to_string()])?;
            }
        }
        tx.execute("DELETE FROM l1 WHERE height>=?1", [height])?;
        tx.execute(
            "UPDATE meta SET v=?1 WHERE k='released'",
            [(height - 1).to_string()],
        )?;
        tx.commit()?;
        match &plan {
            Some(r) => alert(&format!(
                "L1 reorg at {} orphaned {} credited deposit(s): L2 rewound from slot {} (L2 height {}), new slot generation {}",
                height, r.orphaned_deposits.len(), r.from_slot, r.l2_floor, r.generation
            )),
            None => warn!("Juice net: L1 reorg at {} ({} released blocks) followed without L2 change; {} batch receipt(s) orphaned", height, depth, unreceipted.len()),
        }
        Ok(())
    }
    pub fn rewinds(&self) -> Result<Vec<Rewind>> {
        let mut q = self.db.prepare("SELECT body FROM rewinds ORDER BY id")?;
        let rows = q
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        rows.iter()
            .map(|b| serde_json::from_str(b).map_err(Into::into))
            .collect()
    }
    /// Slot generation for new virtual slot hashes (0 = the original scheme).
    pub fn slot_generation(&self) -> Result<u64> {
        self.meta_u64("slot_gen", 0)
    }
    /// After a rewind, slots to produce (without commits) until the new fork
    /// passes the old tip; None when no catch-up is pending.
    pub fn catchup_pending(&self) -> Result<bool> {
        Ok(self.last_slot()? < self.meta_u64("catchup_to", 0)?)
    }
    /// The staged proposal, unless it was built on a slot that is not on the
    /// journal's canonical slot chain (an orphaned fork after a rewind): such a
    /// stale proposal and its body are dropped, never slotted.
    pub fn take_staged(&mut self) -> Result<Option<Commit>> {
        loop {
            let c = match self.staged()? {
                Some(c) => c,
                None => return Ok(None),
            };
            let burn: Option<String> = self
                .db
                .query_row("SELECT body FROM candidates WHERE hash=?1", [&c.hash], |r| r.get::<_, String>(0))
                .optional()?
                .and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok())
                .and_then(|v| v.get("my_burn_hash").and_then(|h| h.as_str()).map(String::from));
            let on_canonical = match burn {
                None => true,
                Some(h) => {
                    let h = h.trim_start_matches("0x").to_ascii_lowercase();
                    self.slot_hash_is_canonical(&h)?
                }
            };
            if on_canonical {
                return Ok(Some(c));
            }
            warn!("Juice net: dropping staged L2 proposal built on an orphaned slot"; "height" => c.height, "hash" => &c.hash);
            let tx = self.db.transaction()?;
            tx.execute("DELETE FROM proposals WHERE height=?1 AND slot IS NULL", [c.height])?;
            tx.execute("DELETE FROM candidates WHERE hash=?1", [&c.hash])?;
            tx.commit()?;
        }
    }
    fn slot_hash_is_canonical(&self, hash: &str) -> Result<bool> {
        if hash == stacks::util::hash::to_hex(&slot_hash(0, 0).0) {
            return Ok(true);
        }
        let mut q = self.db.prepare("SELECT body FROM slots ORDER BY height DESC LIMIT ?1")?;
        let rows = q
            .query_map([self.reorg.max_slots.max(64)], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for b in rows {
            let nb: NewBlock = serde_json::from_str(&b)?;
            if nb.index_block_hash.to_string() == hash {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn has_proposal_at(&self, height: u64) -> Result<bool> {
        Ok(self.db.query_row(
            "SELECT EXISTS(SELECT 1 FROM proposals WHERE height=?1)",
            [height],
            |r| r.get(0),
        )?)
    }
    pub fn stage(&mut self, c: &Commit) -> Result<()> {
        self.healthy()?;
        let old: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM proposals WHERE height=?1",
                [c.height],
                |r| r.get(0),
            )
            .optional()?;
        if let Some(old) = old {
            if serde_json::from_str::<Commit>(&old)? != *c {
                // Only an explicit journaled rewind authorizes a different body
                // at a durable height, and only while it was never slotted.
                let unslotted: bool = self.db.query_row(
                    "SELECT slot IS NULL FROM proposals WHERE height=?1",
                    [c.height],
                    |r| r.get(0),
                )?;
                let floor = self.meta_u64("rewind_floor", u64::MAX)?;
                if !(unslotted && c.height >= floor) {
                    return Err("Conflicting L2 proposal at durable height".into());
                }
                warn!("Juice net: replacing unslotted proposal after rewind"; "height" => c.height);
                self.db.execute(
                    "UPDATE proposals SET hash=?2, body=?3 WHERE height=?1 AND slot IS NULL",
                    params![c.height, c.hash, serde_json::to_string(c)?],
                )?;
            }
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO proposals(height,hash,body) VALUES (?1,?2,?3)",
            params![c.height, c.hash, serde_json::to_string(c)?],
        )?;
        Ok(())
    }
    /// Released L1 deposits not yet delivered in a slot (credited by the next one).
    pub fn pending_deposits(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT COUNT(*) FROM deposits WHERE slot IS NULL", [], |r| r.get::<_, i64>(0))?
            as u64)
    }
    /// Does the staged L2 block carry anything besides its coinbase? Unknown
    /// body (older rows) counts as non-empty, so nothing is ever held back.
    pub fn staged_has_txs(&self) -> Result<bool> {
        let c = match self.staged()? {
            Some(c) => c,
            None => return Ok(false),
        };
        let body: Option<String> = self
            .db
            .query_row("SELECT body FROM candidates WHERE hash=?1", [&c.hash], |r| r.get(0))
            .optional()?;
        Ok(match body.and_then(|b| serde_json::from_str::<serde_json::Value>(&b).ok()) {
            Some(v) => v
                .get("anchored_block")
                .and_then(|a| a.get("txs"))
                .and_then(|t| t.as_array())
                .map(|t| t.len() > 1)
                .unwrap_or(true),
            None => true,
        })
    }
    /// Unix ms of the last produced slot (0 = never recorded).
    pub fn last_slot_ms(&self) -> Result<u64> {
        self.meta_u64("last_slot_ms", 0)
    }
    pub fn staged(&self) -> Result<Option<Commit>> {
        let body: Option<String> = self
            .db
            .query_row(
                "SELECT body FROM proposals WHERE slot IS NULL ORDER BY height LIMIT 1",
                [],
                |r| r.get(0),
            )
            .optional()?;
        body.map(|b| serde_json::from_str(&b).map_err(Into::into))
            .transpose()
    }
    pub fn next_commit(&self) -> Result<Option<Commit>> {
        let body: Option<String> = self.db.query_row("SELECT body FROM proposals WHERE slot IS NOT NULL AND confirmed=0 ORDER BY height LIMIT 1", [], |r|r.get(0)).optional()?;
        body.map(|b| serde_json::from_str(&b).map_err(Into::into))
            .transpose()
    }
    pub fn last_slot(&self) -> Result<u64> {
        Ok(self
            .db
            .query_row("SELECT COALESCE(MAX(height),0) FROM slots", [], |r| {
                r.get(0)
            })?)
    }
    pub fn slot(&self, height: u64) -> Result<NewBlock> {
        let b: String =
            self.db
                .query_row("SELECT body FROM slots WHERE height=?1", [height], |r| {
                    r.get(0)
                })?;
        Ok(serde_json::from_str(&b)?)
    }
    /// Persist slot and all assigned deposits atomically BEFORE indexer delivery.
    pub fn save_slot(&mut self, mut b: NewBlock, commit: Option<&Commit>) -> Result<NewBlock> {
        self.healthy()?;
        if b.block_height != self.last_slot()? + 1 {
            return Err("Noncontiguous slot".into());
        }
        let tx = self.db.transaction()?;
        let bodies = {
            let mut q = tx.prepare(
                "SELECT body FROM deposits WHERE slot IS NULL ORDER BY rowid LIMIT 1000",
            )?;
            let rows = q
                .query_map([], |r| r.get::<_, String>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            rows
        };
        for body in bodies {
            let e: NewBlockTxEvent = serde_json::from_str(&body)?;
            let id = format!("{}:{}", e.txid, e.event_index);
            b.events.push(e);
            tx.execute(
                "UPDATE deposits SET slot=?1 WHERE id=?2",
                params![b.block_height, id],
            )?;
        }
        tx.execute(
            "INSERT INTO slots VALUES (?1,?2)",
            params![b.block_height, serde_json::to_string(&b)?],
        )?;
        // Skip-empty-blocks: when the last slot was produced (heartbeat timer).
        tx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('last_slot_ms',?1)",
            [now_ms().to_string()],
        )?;
        if let Some(c) = commit {
            let changed = tx.execute(
                "UPDATE proposals SET slot=?1 WHERE height=?2 AND slot IS NULL",
                params![b.block_height, c.height],
            )?;
            if changed != 1 {
                return Err("Proposal assignment changed".into());
            }
        }
        tx.commit()?;
        Ok(b)
    }
}
/// Virtual slot hash: generation in bytes 0..8, slot height in bytes 24..32.
/// Generation 0 is byte-identical to the original scheme, so existing journals
/// and indexer databases are unchanged; a rewind bumps the generation so the
/// new fork's slots never collide with the orphaned ones.
pub fn slot_hash(generation: u64, height: u64) -> stacks::types::chainstate::StacksBlockId {
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&generation.to_be_bytes());
    out[24..32].copy_from_slice(&height.to_be_bytes());
    stacks::types::chainstate::StacksBlockId(out)
}
/// Greppable alert line ("JUICE-ALERT") plus an optional webhook
/// (JUICE_ALERT_WEBHOOK, JSON {"text": ...}); never blocks or fails the caller.
pub fn alert(text: &str) {
    error!("JUICE-ALERT {}", text);
    if let Ok(url) = std::env::var("JUICE_ALERT_WEBHOOK") {
        let body = serde_json::json!({ "text": format!("Juice net: {}", text) });
        std::thread::spawn(move || {
            let _ = reqwest::blocking::Client::builder()
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .and_then(|c| c.post(url).json(&body).send());
        });
    }
}
/// (l2-from, l2-to, l2-tip hex, batch-root hex, batch-id) from a batch-commit print.
fn batch_receipt(v: &Value) -> Option<(u64, u64, String, String, u64)> {
    use stacks::vm::types::SequenceData;
    let t = match v {
        Value::Tuple(t) => t,
        _ => return None,
    };
    let uint = |k: &str| match t.data_map.get(k) {
        Some(Value::UInt(n)) => u64::try_from(*n).ok(),
        _ => None,
    };
    let buf = |k: &str| match t.data_map.get(k) {
        Some(Value::Sequence(SequenceData::Buffer(b))) if b.data.len() == 32 => {
            Some(stacks::util::hash::to_hex(&b.data))
        }
        _ => None,
    };
    Some((
        uint("l2-from")?,
        uint("l2-to")?,
        buf("l2-tip")?,
        buf("batch-root")?,
        uint("batch-id")?,
    ))
}
/// L1 block time: the Nakamoto anchor time when known, else the burn time.
pub(crate) fn l1_time(b: &NewBlock) -> u64 {
    b.block_time.unwrap_or(b.burn_block_time)
}
/// (credited address, amount) of a deposit print, when it carries them.
pub(crate) fn deposit_fields(e: &NewBlockTxEvent) -> (Option<String>, Option<String>) {
    match e.contract_event.as_ref().map(|c| &c.value) {
        Some(Value::Tuple(t)) => (
            match t.data_map.get("sender") {
                Some(Value::Principal(p)) => Some(p.to_string()),
                _ => None,
            },
            // deposit-stx prints `amount`, deposit-ft `ft-amount`.
            match t.data_map.get("amount").or_else(|| t.data_map.get("ft-amount")) {
                Some(Value::UInt(n)) => Some(n.to_string()),
                _ => None,
            },
        ),
        _ => (None, None),
    }
}
/// The L1 token of a deposit print: None = STX, Some(l1-contract-id) = an FT/NFT.
pub(crate) fn deposit_asset(e: &NewBlockTxEvent) -> Option<String> {
    match e.contract_event.as_ref().map(|c| &c.value) {
        Some(Value::Tuple(t)) => match t.data_map.get("l1-contract-id") {
            Some(Value::Principal(p)) => Some(p.to_string()),
            _ => None,
        },
        _ => None,
    }
}
/// A successful batch-commit print from `contract`.
fn batch_event(e: &NewBlockTxEvent, contract: &QualifiedContractIdentifier) -> Option<(u64, u64, String, String, u64)> {
    let ce = e.contract_event.as_ref()?;
    if !e.committed || ce.contract_identifier != *contract || ce.topic != "print" || !named(&ce.value, "batch-commit") {
        return None;
    }
    batch_receipt(&ce.value)
}
/// Deposit print from `contract` (any asset), public for the activity view.
pub(crate) fn is_deposit(e: &NewBlockTxEvent, c: &QualifiedContractIdentifier) -> bool {
    deposit(e, c)
}
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
fn add_column(db: &Connection, table: &str, col: &str) -> Result<()> {
    match db.execute(&format!("ALTER TABLE {} ADD COLUMN {}", table, col), []) {
        Ok(_) => Ok(()),
        Err(e) if e.to_string().contains("duplicate column") => Ok(()),
        Err(e) => Err(e.into()),
    }
}
fn named(v: &Value, name: &str) -> bool {
    if let Value::Tuple(t) = v {
        t.data_map.get("event")
            == Some(&Value::string_ascii_from_bytes(name.as_bytes().to_vec()).unwrap())
    } else {
        false
    }
}
fn deposit(e: &NewBlockTxEvent, c: &QualifiedContractIdentifier) -> bool {
    e.event_type == stacks::burnchains::events::TxEventType::ContractEvent
        && e.committed
        && e.contract_event
            .as_ref()
            .map(|ce| {
                ce.topic == "print"
                    && ce.contract_identifier == *c
                    && [
                        "deposit-stx",
                        "deposit-ft",
                        "deposit-nft",
                        "register-contract",
                    ]
                    .iter()
                    .any(|s| named(&ce.value, s))
            })
            .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use stacks::burnchains::{
        events::{ContractEvent, TxEventType},
        Txid,
    };
    use stacks::types::chainstate::StacksBlockId;
    use stacks::vm::types::TupleData;
    fn policy() -> Policy {
        Policy {
            l2_mainnet: false,
            l2_chain_id: 0x55005500,
            contract: "ST000000000000000000002AMW42H.bridge".into(),
            confirmations: 2,
            start_height: 0,
            start_hash: "00".repeat(32),
        }
    }
    fn path() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("juice-sequencer-{}.sqlite", rand::random::<u64>()))
    }
    fn block(height: u64, hash: u8, parent: u8, events: Vec<NewBlockTxEvent>) -> NewBlock {
        NewBlock {
            block_height: height,
            block_time: Some(height),
            burn_block_time: 1,
            index_block_hash: StacksBlockId([hash; 32]),
            parent_index_block_hash: StacksBlockId([parent; 32]),
            events,
        }
    }
    fn event(id: u8) -> NewBlockTxEvent {
        NewBlockTxEvent {
            txid: Txid([id; 32]),
            event_index: 0,
            committed: true,
            event_type: TxEventType::ContractEvent,
            contract_event: Some(ContractEvent {
                contract_identifier: QualifiedContractIdentifier::parse(&policy().contract)
                    .unwrap(),
                topic: "print".into(),
                value: Value::Tuple(
                    TupleData::from_data(vec![(
                        "event".try_into().unwrap(),
                        Value::string_ascii_from_bytes(b"deposit-ft".to_vec()).unwrap(),
                    )])
                    .unwrap(),
                ),
            }),
        }
    }
    fn count(s: &Store) -> u64 {
        s.db.query_row("SELECT COUNT(*) FROM deposits", [], |r| r.get(0))
            .unwrap()
    }
    #[test]
    fn checkpoint_replay_is_acknowledged_without_historical_credit() {
        let mut s = Store::open(&path(), policy()).unwrap();
        s.ingest(block(0, 0, 0, vec![event(1)])).unwrap();
        assert_eq!(count(&s), 0);
        assert_eq!(s.tip().unwrap().0, 0);
        assert!(s.healthy().is_ok());
    }
    #[test]
    fn native_l1_restart_genesis_is_ignored_but_checkpoint_fork_halts() {
        let mut p = policy();
        p.start_height = 10;
        p.start_hash = "0a".repeat(32);
        let mut s = Store::open(&path(), p).unwrap();
        s.ingest(block(0, 99, 255, vec![event(1)])).unwrap();
        s.ingest(block(9, 9, 8, vec![event(2)])).unwrap();
        s.ingest(block(11, 11, 10, vec![])).unwrap();
        assert_eq!(count(&s), 0);
        assert_eq!(s.tip().unwrap().0, 11);
        assert!(s.ingest(block(10, 99, 9, vec![])).is_err());
        assert!(s.healthy().is_err());
    }
    #[test]
    fn waits_for_descendants_not_same_burn_height() {
        let mut s = Store::open(&path(), policy()).unwrap();
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        s.ingest(block(2, 2, 1, vec![])).unwrap();
        assert_eq!(count(&s), 0);
        s.ingest(block(3, 3, 2, vec![])).unwrap();
        assert_eq!(count(&s), 1);
        assert_eq!(s.released().unwrap(), 1);
    }
    #[test]
    fn restart_after_ack_preserves_cursor_and_unconfirmed_events() {
        let p = path();
        let mut s = Store::open(&p, policy()).unwrap();
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        drop(s);
        let mut s = Store::open(&p, policy()).unwrap();
        assert_eq!(s.tip().unwrap(), (1, "01".repeat(32)));
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        s.ingest(block(2, 2, 1, vec![])).unwrap();
        s.ingest(block(3, 3, 2, vec![])).unwrap();
        assert_eq!(count(&s), 1);
    }
    #[test]
    fn unconfirmed_fork_discards_orphan_deposit() {
        let mut s = Store::open(&path(), policy()).unwrap();
        s.ingest(block(1, 1, 0, vec![])).unwrap();
        s.ingest(block(2, 2, 1, vec![event(1)])).unwrap();
        s.ingest(block(2, 22, 1, vec![event(2)])).unwrap();
        s.ingest(block(3, 33, 22, vec![])).unwrap();
        s.ingest(block(4, 44, 33, vec![])).unwrap();
        assert_eq!(count(&s), 1);
        let id: String =
            s.db.query_row("SELECT id FROM deposits", [], |r| r.get(0))
                .unwrap();
        assert!(id.starts_with(&"02".repeat(32)));
    }
    #[test]
    fn deep_reorg_halts_durably_instead_of_unminting_spent_assets() {
        // A credited deposit orphaned with rewind off: durable halt.
        let p = path();
        let mut s = Store::open(&p, policy()).unwrap();
        s.reorg.rewind = false;
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        for h in 2..=3 {
            s.ingest(block(h, h as u8, h as u8 - 1, vec![])).unwrap();
        }
        s.save_slot(block(1, 11, 0, vec![]), None).unwrap();
        assert!(s.ingest(block(1, 9, 0, vec![])).is_err());
        drop(s);
        let s = Store::open(&p, policy()).unwrap();
        assert!(s.healthy().is_err());
    }
    #[test]
    fn wrong_parent_at_released_boundary_halts() {
        let mut s = Store::open(&path(), policy()).unwrap();
        for h in 1..=3 {
            s.ingest(block(h, h as u8, h as u8 - 1, vec![])).unwrap();
        }
        assert!(s.ingest(block(2, 9, 99, vec![])).is_err());
        assert!(s.healthy().is_err());
    }
    #[test]
    fn gaps_and_conflicting_payloads_do_not_advance_cursor() {
        let mut s = Store::open(&path(), policy()).unwrap();
        assert!(s.ingest(block(3, 3, 2, vec![])).is_err());
        assert_eq!(s.tip().unwrap().0, 0);
        s.ingest(block(1, 1, 0, vec![])).unwrap();
        assert!(s.ingest(block(1, 1, 0, vec![event(1)])).is_err());
        assert_eq!(count(&s), 0);
    }
    #[test]
    fn filters_aborted_wrong_contract_and_non_print_events() {
        let mut s = Store::open(
            &path(),
            Policy {
                confirmations: 0,
                ..policy()
            },
        )
        .unwrap();
        let mut aborted = event(2);
        aborted.committed = false;
        let mut other = event(3);
        other.contract_event.as_mut().unwrap().contract_identifier =
            QualifiedContractIdentifier::parse("ST000000000000000000002AMW42H.other").unwrap();
        let mut topic = event(4);
        topic.contract_event.as_mut().unwrap().topic = "other".into();
        s.ingest(block(1, 1, 0, vec![event(1), aborted, other, topic]))
            .unwrap();
        assert_eq!(count(&s), 1);
    }
    #[test]
    fn deposit_id_deduplicates_across_blocks() {
        let mut s = Store::open(
            &path(),
            Policy {
                confirmations: 0,
                ..policy()
            },
        )
        .unwrap();
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        s.ingest(block(2, 2, 1, vec![event(1)])).unwrap();
        assert_eq!(count(&s), 1);
    }
    #[test]
    fn crash_after_slot_fsync_replays_same_deposit_once() {
        let p = path();
        let policy = Policy {
            confirmations: 0,
            ..policy()
        };
        let mut s = Store::open(&p, policy.clone()).unwrap();
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        let slot = s.save_slot(block(1, 11, 0, vec![]), None).unwrap();
        assert_eq!(slot.events.len(), 1);
        drop(s);
        let mut s = Store::open(&p, policy).unwrap();
        assert_eq!(s.slot(1).unwrap().events.len(), 1);
        assert_eq!(
            s.save_slot(block(2, 12, 11, vec![]), None)
                .unwrap()
                .events
                .len(),
            0
        );
    }
    #[test]
    fn recovered_pending_anchor_blocks_remining_even_under_backpressure() {
        let p = path();
        let commit = Commit {
            height: 217,
            hash: "01".repeat(32),
            root: "02".repeat(32),
        };
        let mut s = Store::open(&p, policy()).unwrap();
        s.stage(&commit).unwrap();
        drop(s);
        let s = Store::open(&p, policy()).unwrap();
        assert!(s.has_proposal_at(217).unwrap());
        assert!(!s.has_proposal_at(218).unwrap());
        assert_eq!(s.staged().unwrap(), Some(commit));
    }
    #[test]
    fn staged_proposal_survives_restart_and_cannot_equivocate() {
        let p = path();
        let mut s = Store::open(&p, policy()).unwrap();
        let c = Commit {
            height: 1,
            hash: "ab".repeat(32),
            root: "cd".repeat(32),
        };
        s.stage(&c).unwrap();
        drop(s);
        let mut s = Store::open(&p, policy()).unwrap();
        assert_eq!(s.staged().unwrap(), Some(c.clone()));
        s.stage(&c).unwrap();
        assert!(s
            .stage(&Commit {
                hash: "ef".repeat(32),
                ..c.clone()
            })
            .is_err());
        s.save_slot(block(1, 1, 0, vec![]), Some(&c)).unwrap();
        assert!(s.staged().unwrap().is_none());
        assert_eq!(s.next_commit().unwrap(), Some(c));
    }
    #[test]
    fn policy_and_process_lock_prevent_accidental_reinitialization() {
        let p = path();
        let s = Store::open(&p, policy()).unwrap();
        assert!(Store::open(&p, policy()).is_err());
        drop(s);
        assert!(Store::open(
            &p,
            Policy {
                confirmations: 1,
                ..policy()
            }
        )
        .is_err());
    }
    #[test]
    fn settlement_requires_matching_height_root_and_confirmation_depth() {
        let mut s = Store::open(&path(), policy()).unwrap();
        let c = Commit {
            height: 7,
            hash: "ab".repeat(32),
            root: "cd".repeat(32),
        };
        s.stage(&c).unwrap();
        s.save_slot(block(1, 11, 0, vec![]), Some(&c)).unwrap();
        let receipt = |height: u128, root: u8| {
            let mut e = event(9);
            e.contract_event.as_mut().unwrap().value = Value::Tuple(
                TupleData::from_data(vec![
                    (
                        "event".try_into().unwrap(),
                        Value::string_ascii_from_bytes(b"block-commit".to_vec()).unwrap(),
                    ),
                    (
                        "block-commit".try_into().unwrap(),
                        Value::buff_from(vec![0xab; 32]).unwrap(),
                    ),
                    (
                        "withdrawal-root".try_into().unwrap(),
                        Value::buff_from(vec![root; 32]).unwrap(),
                    ),
                    (
                        "subnet-block-height".try_into().unwrap(),
                        Value::UInt(height),
                    ),
                ])
                .unwrap(),
            );
            e
        };
        s.ingest(block(1, 1, 0, vec![receipt(8, 0xcd), receipt(7, 0xee)]))
            .unwrap();
        s.ingest(block(2, 2, 1, vec![receipt(7, 0xcd)])).unwrap();
        s.ingest(block(3, 3, 2, vec![])).unwrap();
        assert_eq!(s.next_commit().unwrap(), Some(c));
        s.ingest(block(4, 4, 3, vec![])).unwrap();
        assert!(s.next_commit().unwrap().is_none());
    }
    #[test]
    fn batch_receipt_settles_range_at_depth_and_serves_proofs() {
        let mut s = Store::open(&path(), policy()).unwrap();
        let r = |b: u8| stacks::util::hash::Sha512Trunc256Sum([b; 32]);
        for h in 1..=4u64 {
            let c = Commit {
                height: h,
                hash: format!("{:02x}", h).repeat(32),
                root: if h == 2 || h == 4 { r(h as u8).to_string() } else { "00".repeat(32) },
            };
            s.stage(&c).unwrap();
            s.save_slot(block(h, h as u8, 0, vec![]), Some(&c)).unwrap();
        }
        assert_eq!(s.unsettled_withdrawal_blocks().unwrap(), 2);
        assert!(s.has_withdrawals(1, 4).unwrap());
        assert!(!s.has_withdrawals(3, 3).unwrap());
        let bottom = vec![(2u64, r(2).to_string()), (4u64, r(4).to_string())];
        let root = super::super::batch::root(&[r(2), r(4)]);
        let tx = s.db.transaction().unwrap();
        let id = Store::insert_batch(
            &tx,
            &Batch { id: 0, l2_from: 1, l2_to: 4, tip: "04".repeat(32), root: root.to_string(), bottom },
        )
        .unwrap();
        tx.commit().unwrap();
        let receipt = |tip: u8| {
            let mut e = event(9);
            e.contract_event.as_mut().unwrap().value = Value::Tuple(
                TupleData::from_data(vec![
                    ("event".try_into().unwrap(), Value::string_ascii_from_bytes(b"batch-commit".to_vec()).unwrap()),
                    ("batch-id".try_into().unwrap(), Value::UInt(7)),
                    ("l2-from".try_into().unwrap(), Value::UInt(1)),
                    ("l2-to".try_into().unwrap(), Value::UInt(4)),
                    ("l2-tip".try_into().unwrap(), Value::buff_from(vec![tip; 32]).unwrap()),
                    ("batch-root".try_into().unwrap(), Value::buff_from(root.as_bytes().to_vec()).unwrap()),
                ])
                .unwrap(),
            );
            e
        };
        // wrong tip never settles; right one settles only at confirmation depth (2)
        s.ingest(block(1, 1, 0, vec![receipt(0x05)])).unwrap();
        s.ingest(block(2, 2, 1, vec![receipt(0x04)])).unwrap();
        s.ingest(block(3, 3, 2, vec![])).unwrap();
        assert!(!s.batch_confirmed(id).unwrap());
        assert!(s.batch_proof(4, &r(4).to_string()).unwrap().is_none());
        s.ingest(block(4, 4, 3, vec![])).unwrap();
        assert!(s.batch_confirmed(id).unwrap());
        assert_eq!(s.settled_to().unwrap(), 4);
        assert_eq!(s.unsettled_withdrawal_blocks().unwrap(), 0);
        let (b, l1_id, path) = s.batch_proof(4, &r(4).to_string()).unwrap().unwrap();
        assert_eq!((b.l2_from, b.l2_to, l1_id), (1, 4, Some(7)));
        let path: Vec<_> = path
            .into_iter()
            .map(|(h, l)| (stacks::util::hash::Sha512Trunc256Sum::from_hex(&h).unwrap(), l))
            .collect();
        assert_eq!(super::super::batch::fold(&r(4), &path), root);
        // a block without withdrawals, or the wrong root, has no batch proof
        assert!(s.batch_proof(3, &"00".repeat(32)).unwrap().is_none());
        assert!(s.batch_proof(4, &r(9).to_string()).unwrap().is_none());
    }
    // ---- reorg safety -----------------------------------------------------
    fn follow(p: &std::path::Path, rewind: bool) -> Store {
        let mut s = Store::open(p, policy()).unwrap();
        s.reorg = ReorgConfig { rewind, max_l1_depth: 10, max_slots: 100 };
        s
    }
    fn slotted(s: &Store) -> Vec<(String, Option<u64>)> {
        let mut q = s.db.prepare("SELECT id,slot FROM deposits ORDER BY id").unwrap();
        let rows = q
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        rows
    }
    /// L1 chain 1..=n (hash = height) with `dep` at height `at`.
    fn chain(s: &mut Store, n: u64, at: Option<(u64, NewBlockTxEvent)>) {
        for h in 1..=n {
            let ev = match &at {
                Some((x, e)) if *x == h => vec![e.clone()],
                _ => vec![],
            };
            s.ingest(block(h, h as u8, h as u8 - 1, ev)).unwrap();
        }
    }
    fn slot_and_propose(s: &mut Store, slot: u64, l2: u64) {
        let c = Commit {
            height: l2,
            hash: format!("{:02x}", 0x80 + l2 as u8).repeat(32),
            root: "00".repeat(32),
        };
        s.stage(&c).unwrap();
        s.save_slot(
            NewBlock {
                index_block_hash: slot_hash(s.slot_generation().unwrap(), slot),
                ..block(slot, 0, 0, vec![])
            },
            Some(&c),
        )
        .unwrap();
    }
    #[test]
    fn reorg_touching_no_deposit_follows_without_l2_change() {
        let mut s = follow(&path(), false);
        chain(&mut s, 5, None); // released = 3
        slot_and_propose(&mut s, 1, 1);
        assert_eq!(s.released().unwrap(), 3);
        // L1 reorg replaces released block 3 (and 4, 5): no deposit there.
        s.ingest(block(3, 33, 2, vec![])).unwrap();
        assert!(s.healthy().is_ok());
        assert!(s.rewinds().unwrap().is_empty());
        assert_eq!(s.last_slot().unwrap(), 1);
        assert_eq!(s.tip().unwrap(), (3, "21".repeat(32)));
        assert_eq!(s.released().unwrap(), 2);
        // the new branch releases normally
        s.ingest(block(4, 44, 33, vec![])).unwrap();
        s.ingest(block(5, 55, 44, vec![])).unwrap();
        assert_eq!(s.released().unwrap(), 3);
    }
    #[test]
    fn reorg_orphaning_a_credited_deposit_rewinds_l2_from_its_slot() {
        let mut s = follow(&path(), true);
        chain(&mut s, 4, Some((2, event(1)))); // deposit released at L1 2
        slot_and_propose(&mut s, 1, 1); // credits the deposit (slot 1)
        slot_and_propose(&mut s, 2, 2);
        slot_and_propose(&mut s, 3, 3);
        assert_eq!(slotted(&s)[0].1, Some(1));
        // An independent deposit released earlier stays (credited again).
        s.ingest(block(2, 22, 1, vec![])).unwrap();
        assert!(s.healthy().is_ok());
        let r = s.rewinds().unwrap();
        assert_eq!(r.len(), 1);
        assert_eq!((r[0].from_slot, r[0].old_last_slot, r[0].l2_floor, r[0].generation), (1, 3, 1, 1));
        assert!(slotted(&s).is_empty(), "orphaned deposit removed");
        assert_eq!(s.last_slot().unwrap(), 0);
        assert!(!s.has_proposal_at(1).unwrap(), "orphaned L2 heights may be re-mined");
        assert!(s.catchup_pending().unwrap());
        assert_eq!(s.meta_u64("catchup_to", 0).unwrap(), 4);
        assert_eq!(s.slot_generation().unwrap(), 1);
        // New-generation slots never collide with orphaned ones.
        assert_ne!(slot_hash(1, 1), slot_hash(0, 1));
        assert_eq!(slot_hash(0, 7).0[24..32], 7u64.to_be_bytes());
    }
    #[test]
    fn rewind_keeps_independent_deposits_and_recredits_them_once() {
        let mut s = follow(&path(), true);
        // deposit A at L1 1 (stays canonical), deposit B at L1 2 (orphaned)
        s.ingest(block(1, 1, 0, vec![event(1)])).unwrap();
        s.ingest(block(2, 2, 1, vec![event(2)])).unwrap();
        s.ingest(block(3, 3, 2, vec![])).unwrap();
        s.ingest(block(4, 4, 3, vec![])).unwrap(); // released = 2
        slot_and_propose(&mut s, 1, 1); // credits A and B in slot 1
        s.ingest(block(2, 22, 1, vec![])).unwrap();
        let d = slotted(&s);
        assert_eq!(d.len(), 1, "B removed");
        assert!(d[0].0.starts_with(&"01".repeat(32)));
        assert_eq!(d[0].1, None, "A to be credited again on the new fork");
        // the new fork's first slot credits A exactly once
        let b = s
            .save_slot(NewBlock { index_block_hash: slot_hash(1, 1), ..block(1, 0, 0, vec![]) }, None)
            .unwrap();
        assert_eq!(b.events.len(), 1);
        assert_eq!(slotted(&s)[0].1, Some(1));
    }
    #[test]
    fn deposit_reappearing_on_the_new_branch_is_credited_once() {
        let mut s = follow(&path(), true);
        chain(&mut s, 4, Some((2, event(7))));
        slot_and_propose(&mut s, 1, 1);
        s.ingest(block(2, 22, 1, vec![event(7)])).unwrap(); // same tx re-mined
        assert!(slotted(&s).is_empty());
        s.ingest(block(3, 33, 22, vec![])).unwrap();
        s.ingest(block(4, 44, 33, vec![])).unwrap(); // releases new L1 2
        let d = slotted(&s);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].1, None);
        s.ingest(block(5, 55, 44, vec![])).unwrap();
        assert_eq!(count(&s), 1, "never twice");
    }
    #[test]
    fn rewind_that_would_cross_a_posted_batch_halts() {
        let mut s = follow(&path(), true);
        chain(&mut s, 4, Some((2, event(1))));
        slot_and_propose(&mut s, 1, 1);
        let tx = s.db.transaction().unwrap();
        Store::insert_batch(
            &tx,
            &Batch { id: 0, l2_from: 1, l2_to: 1, tip: "81".repeat(32), root: "00".repeat(32), bottom: vec![] },
        )
        .unwrap();
        tx.commit().unwrap();
        assert!(s.ingest(block(2, 22, 1, vec![])).is_err());
        assert!(s.healthy().is_err());
        assert!(s.rewinds().unwrap().is_empty());
    }
    #[test]
    fn credited_deposit_reorg_halts_when_rewind_is_off_or_too_deep() {
        let mut s = follow(&path(), false);
        chain(&mut s, 4, Some((2, event(1))));
        slot_and_propose(&mut s, 1, 1);
        assert!(s.ingest(block(2, 22, 1, vec![])).is_err());
        assert!(s.healthy().is_err());
        let mut s = follow(&path(), true);
        s.reorg.max_l1_depth = 1;
        chain(&mut s, 5, None); // released 3
        assert!(s.ingest(block(2, 22, 1, vec![])).is_err()); // 2 released blocks
        assert!(s.healthy().is_err());
    }
    #[test]
    fn reorg_orphaning_a_batch_receipt_unsettles_it() {
        let mut s = follow(&path(), false);
        let c = Commit { height: 1, hash: "81".repeat(32), root: "aa".repeat(32) };
        s.stage(&c).unwrap();
        s.save_slot(block(1, 11, 0, vec![]), Some(&c)).unwrap();
        let tx = s.db.transaction().unwrap();
        Store::insert_batch(
            &tx,
            &Batch { id: 0, l2_from: 1, l2_to: 1, tip: "81".repeat(32), root: "bb".repeat(32), bottom: vec![(1, "aa".repeat(32))] },
        )
        .unwrap();
        tx.commit().unwrap();
        let mut e = event(9);
        e.contract_event.as_mut().unwrap().value = Value::Tuple(
            TupleData::from_data(vec![
                ("event".try_into().unwrap(), Value::string_ascii_from_bytes(b"batch-commit".to_vec()).unwrap()),
                ("batch-id".try_into().unwrap(), Value::UInt(1)),
                ("l2-from".try_into().unwrap(), Value::UInt(1)),
                ("l2-to".try_into().unwrap(), Value::UInt(1)),
                ("l2-tip".try_into().unwrap(), Value::buff_from(vec![0x81; 32]).unwrap()),
                ("batch-root".try_into().unwrap(), Value::buff_from(vec![0xbb; 32]).unwrap()),
            ])
            .unwrap(),
        );
        chain(&mut s, 4, Some((2, e)));
        assert_eq!(s.settled_to().unwrap(), 1);
        s.ingest(block(2, 22, 1, vec![])).unwrap(); // receipt orphaned
        assert!(s.healthy().is_ok());
        assert_eq!(s.settled_to().unwrap(), 0);
        assert_eq!(s.next_commit().unwrap(), Some(c));
    }
    #[test]
    fn rewind_authorizes_replacing_only_unslotted_proposals_above_its_floor() {
        let mut s = follow(&path(), true);
        let a = Commit { height: 5, hash: "aa".repeat(32), root: "00".repeat(32) };
        s.stage(&a).unwrap();
        let b = Commit { hash: "bb".repeat(32), ..a.clone() };
        assert!(s.stage(&b).is_err(), "no rewind: equivocation refused");
        s.set_meta("rewind_floor", 5).unwrap();
        s.stage(&b).unwrap();
        assert_eq!(s.staged().unwrap(), Some(b.clone()));
        s.save_slot(block(1, 1, 0, vec![]), Some(&b)).unwrap();
        assert!(s.stage(&Commit { hash: "cc".repeat(32), ..a }).is_err(), "slotted: never");
    }
    #[test]
    fn stale_proposal_built_on_an_orphaned_slot_is_never_slotted() {
        let mut s = follow(&path(), true);
        s.save_slot(NewBlock { index_block_hash: slot_hash(0, 1), ..block(1, 0, 0, vec![]) }, None).unwrap();
        let good = Commit { height: 1, hash: "aa".repeat(32), root: "00".repeat(32) };
        s.db.execute(
            "INSERT INTO candidates VALUES (?1,?2)",
            params![good.hash, serde_json::json!({"my_burn_hash": stacks::util::hash::to_hex(&slot_hash(0, 1).0)}).to_string()],
        ).unwrap();
        s.stage(&good).unwrap();
        assert_eq!(s.take_staged().unwrap(), Some(good.clone()));
        s.db.execute("DELETE FROM proposals", []).unwrap();
        let stale = Commit { height: 1, hash: "bb".repeat(32), root: "00".repeat(32) };
        s.db.execute(
            "INSERT INTO candidates VALUES (?1,?2)",
            params![stale.hash, serde_json::json!({"my_burn_hash": stacks::util::hash::to_hex(&slot_hash(3, 9).0)}).to_string()],
        ).unwrap();
        s.stage(&stale).unwrap();
        assert_eq!(s.take_staged().unwrap(), None);
        assert!(!s.has_proposal_at(1).unwrap());
    }
    #[test]
    fn outbox_survives_restart_with_exact_signed_bytes() {
        let p = path();
        let s = Store::open(&p, policy()).unwrap();
        s.db.execute(
            "INSERT INTO outbox VALUES (1,?1)",
            ["opaque signed transaction fixture"],
        )
        .unwrap();
        drop(s);
        let s = Store::open(&p, policy()).unwrap();
        assert_eq!(
            s.db.query_row("SELECT body FROM outbox", [], |r| r.get::<_, String>(0))
                .unwrap(),
            "opaque signed transaction fixture"
        );
    }
}
