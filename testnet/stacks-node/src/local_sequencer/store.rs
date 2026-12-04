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
pub struct Store {
    pub db: Connection,
    pub policy: Policy,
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
          CREATE TABLE IF NOT EXISTS batches(id INTEGER PRIMARY KEY, l2_from INTEGER NOT NULL, l2_to INTEGER NOT NULL, tip TEXT NOT NULL, root TEXT NOT NULL, bottom TEXT NOT NULL, confirmed INTEGER NOT NULL DEFAULT 0, l1_id INTEGER);")?;
        // Auto-claim bookkeeping + activity columns: additive, so an upgrade
        // needs no data wipe.
        db.execute_batch(super::claimer::SCHEMA)?;
        for (table, col) in [
            ("deposits", "address TEXT"),
            ("deposits", "amount TEXT"),
            ("deposits", "l1_height INTEGER"),
            ("deposits", "l1_time INTEGER"),
            ("batches", "l1_height INTEGER"),
            ("batches", "l1_txid TEXT"),
            ("batches", "l1_time INTEGER"),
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
        let s = Self {
            db,
            policy,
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
        let released = self.released()?;
        if height <= released {
            self.halt(
                "L1 reorg crossed the released deposit/commit boundary; operator recovery required",
            )?;
            return Err("Deep L1 reorg: sequencer halted".into());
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
                        "INSERT OR IGNORE INTO deposits(id,body,address,amount,l1_height,l1_time) VALUES (?1,?2,?3,?4,?5,?6)",
                        params![id, serde_json::to_string(&event)?, address, amount, h, l1_time(&b)],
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
                                        "SELECT id FROM batches WHERE l2_from=?1 AND l2_to=?2 AND tip=?3 AND root=?4 AND confirmed=0 ORDER BY id LIMIT 1",
                                        params![from, to, tip, root],
                                        |r| r.get(0),
                                    )
                                    .optional()?;
                                if let Some(id) = id {
                                    tx.execute(
                                        "UPDATE batches SET confirmed=1, l1_id=?2, l1_height=?3, l1_txid=?4, l1_time=?5 WHERE id=?1",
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
                return Err("Conflicting L2 proposal at durable height".into());
            }
            return Ok(());
        }
        self.db.execute(
            "INSERT INTO proposals(height,hash,body) VALUES (?1,?2,?3)",
            params![c.height, c.hash, serde_json::to_string(c)?],
        )?;
        Ok(())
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
        let p = path();
        let mut s = Store::open(&p, policy()).unwrap();
        for h in 1..=3 {
            s.ingest(block(h, h as u8, h as u8 - 1, vec![])).unwrap();
        }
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
