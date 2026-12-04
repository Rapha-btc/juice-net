//! Per-address L2 transaction index for Juice net wallets.
//!
//! Wallets need what the node RPC cannot answer: incoming transfers, the real
//! status of a tx (success / abort), and where a withdrawal landed (L2 height +
//! withdrawal id, needed for its proof). Fed in-process from every block the
//! node processes (`EventDispatcher::process_chain_tip`), with full receipts.
//! Blocks processed before the index existed are back-filled from chainstate
//! (no receipts there: status "unknown", except withdrawals, which are
//! confirmed against the block's withdrawal Merkle tree).
//!
//! Canonical only: a different block at an already indexed height (fork /
//! rewind) drops every row at and above that height before the new block is
//! recorded. Read-only HTTP: GET /v2/juice/address/{principal}/txs and
//! GET /v2/juice/tx/{txid} (see `serve`).
use clarity::boot_util::boot_code_id;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value as Json};
use stacks::chainstate::stacks::events::{StacksTransactionReceipt, TransactionOrigin};
use stacks::chainstate::stacks::{StacksBlock, StacksTransaction, TransactionPayload};
use stacks::vm::events::StacksTransactionEvent;
use stacks::vm::Value;
use std::path::Path;
use std::sync::{Arc, Mutex};

pub const SCHEMA: &str = "
  PRAGMA journal_mode=WAL;
  CREATE TABLE IF NOT EXISTS blocks(height INTEGER PRIMARY KEY, block_id TEXT NOT NULL, parent TEXT NOT NULL, source TEXT NOT NULL);
  CREATE TABLE IF NOT EXISTS txs(txid TEXT NOT NULL, height INTEGER NOT NULL, block_id TEXT NOT NULL, tx_index INTEGER NOT NULL, body TEXT NOT NULL, PRIMARY KEY(txid, block_id));
  CREATE INDEX IF NOT EXISTS txs_txid ON txs(txid);
  CREATE TABLE IF NOT EXISTS addr(address TEXT NOT NULL, txid TEXT NOT NULL, height INTEGER NOT NULL, tx_index INTEGER NOT NULL, PRIMARY KEY(address, txid, height));
  CREATE INDEX IF NOT EXISTS addr_by_height ON addr(address, height DESC, tx_index DESC);
  CREATE INDEX IF NOT EXISTS addr_height ON addr(height);
";

/// Most (address, tx) events one feed page returns.
pub const FEED_LIMIT: u32 = 500;

/// A successful L2 withdrawal, for auto-claim.
#[derive(Clone, Debug, PartialEq)]
pub struct Withdrawal {
    pub height: u64,
    pub sender: String,
    pub kind: String,
    pub withdrawal_id: u64,
    pub amount: u128,
    /// FT/NFT: the L2 token contract the user withdrew.
    pub asset_contract: Option<String>,
    /// FT/NFT: the L1 token the bridge pays (JUICE_L1_ASSET_MAP).
    pub l1_asset_contract: Option<String>,
}

/// One indexed transaction, the JSON returned to wallets.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub txid: String,
    pub tx_index: u32,
    pub body: Json,
    /// Addresses this tx touches (sender, transfer recipient).
    pub addresses: Vec<String>,
}

pub struct Index {
    db: Connection,
}

impl Index {
    pub fn open(path: &Path) -> rusqlite::Result<Index> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch(SCHEMA)?;
        db.pragma_update(None, "synchronous", &"FULL")?;
        // L2 block production time (unix secs); additive, no wipe.
        if let Err(e) = db.execute("ALTER TABLE blocks ADD COLUMN time INTEGER", []) {
            if !e.to_string().contains("duplicate column") {
                return Err(e);
            }
        }
        Ok(Index { db })
    }

    /// Set a block's production time (live: now; back-fill: its slot time).
    pub fn set_time(&self, height: u64, time: u64) -> rusqlite::Result<()> {
        self.db.execute("UPDATE blocks SET time=?2 WHERE height=?1", params![height as i64, time as i64])?;
        Ok(())
    }

    pub fn has_time(&self, height: u64) -> rusqlite::Result<bool> {
        Ok(self
            .db
            .query_row("SELECT time IS NOT NULL FROM blocks WHERE height=?1", [height as i64], |r| r.get::<_, bool>(0))
            .optional()?
            .unwrap_or(false))
    }

    /// Block time, or an estimate from the nearest timed block above it
    /// (blocks every 500 ms) while back-fill hasn't reached it.
    pub fn time_of(&self, height: u64) -> rusqlite::Result<Option<u64>> {
        let exact: Option<Option<i64>> = self
            .db
            .query_row("SELECT time FROM blocks WHERE height=?1", [height as i64], |r| r.get(0))
            .optional()?;
        if let Some(Some(t)) = exact {
            return Ok(Some(t as u64));
        }
        let near: Option<(i64, i64)> = self
            .db
            .query_row(
                "SELECT height, time FROM blocks WHERE height>?1 AND time IS NOT NULL ORDER BY height LIMIT 1",
                [height as i64],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        Ok(near.map(|(h, t)| (t as u64).saturating_sub(((h as u64 - height) / 2) as u64)))
    }

    /// Rows of one address strictly before (height, tx_index), newest first,
    /// each with its block time ("time", exact or estimated).
    pub fn address_rows_before(&self, address: &str, before: (u64, u32), limit: u32) -> rusqlite::Result<Vec<Json>> {
        let mut st = self.db.prepare(
            "SELECT t.body FROM addr a JOIN txs t ON t.txid=a.txid AND t.height=a.height
             WHERE a.address=?1 AND (a.height<?2 OR (a.height=?2 AND a.tx_index<?3))
             ORDER BY a.height DESC, a.tx_index DESC LIMIT ?4",
        )?;
        let rows: Vec<Json> = st
            .query_map(params![address, before.0.min(i64::MAX as u64) as i64, before.1, limit], |r| r.get::<_, String>(0))?
            .filter_map(|s| s.ok().and_then(|s| serde_json::from_str(&s).ok()))
            .collect();
        Ok(rows.into_iter().map(|r| self.with_time(r)).collect())
    }

    /// Credited L2 deposit rows by L1 txid (0x-prefixed lowercase).
    pub fn deposit_row(&self, l1_txid: &str) -> rusqlite::Result<Option<Json>> {
        let body: Option<String> = self
            .db
            .query_row("SELECT body FROM txs WHERE txid=?1 AND body LIKE '%\"deposit\"%' ORDER BY height DESC LIMIT 1", [l1_txid], |r| r.get(0))
            .optional()?;
        Ok(body.and_then(|b| serde_json::from_str(&b).ok()).map(|r| self.with_time(r)))
    }

    fn with_time(&self, mut r: Json) -> Json {
        if r.get("time").and_then(|t| t.as_u64()).is_none() {
            if let Some(h) = r["height"].as_u64() {
                if let Ok(Some(t)) = self.time_of(h) {
                    r["time"] = json!(t);
                }
            }
        }
        r
    }

    /// Record a canonical block. Idempotent; a different block at an indexed
    /// height drops that height and everything above it first.
    pub fn record(&mut self, height: u64, block_id: &str, parent: &str, rows: &[Row], source: &str) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        let existing: Option<String> = tx
            .query_row("SELECT block_id FROM blocks WHERE height=?1", [height as i64], |r| r.get(0))
            .optional()?;
        if existing.as_deref() == Some(block_id) {
            return tx.commit();
        }
        if existing.is_some() {
            warn!("Juice index: replacing L2 height {} and above (fork/rewind)", height);
            for t in ["blocks", "txs", "addr"] {
                tx.execute(&format!("DELETE FROM {} WHERE height>=?1", t), [height as i64])?;
            }
        }
        tx.execute(
            "INSERT INTO blocks(height,block_id,parent,source) VALUES (?1,?2,?3,?4)",
            params![height as i64, block_id, parent, source],
        )?;
        for r in rows {
            tx.execute(
                "INSERT OR REPLACE INTO txs(txid,height,block_id,tx_index,body) VALUES (?1,?2,?3,?4,?5)",
                params![r.txid, height as i64, block_id, r.tx_index, r.body.to_string()],
            )?;
            for a in &r.addresses {
                tx.execute(
                    "INSERT OR REPLACE INTO addr(address,txid,height,tx_index) VALUES (?1,?2,?3,?4)",
                    params![a, r.txid, height as i64, r.tx_index],
                )?;
            }
        }
        tx.commit()
    }

    /// Drop everything above `height` (explicit sequencer rewind).
    pub fn truncate_above(&mut self, height: u64) -> rusqlite::Result<()> {
        let tx = self.db.transaction()?;
        for t in ["blocks", "txs", "addr"] {
            tx.execute(&format!("DELETE FROM {} WHERE height>?1", t), [height as i64])?;
        }
        tx.commit()
    }

    pub fn has_height(&self, height: u64) -> rusqlite::Result<bool> {
        Ok(self
            .db
            .query_row("SELECT 1 FROM blocks WHERE height=?1", [height as i64], |_| Ok(()))
            .optional()?
            .is_some())
    }

    pub fn tip(&self) -> rusqlite::Result<Option<(u64, String)>> {
        self.db
            .query_row("SELECT height, block_id FROM blocks ORDER BY height DESC LIMIT 1", [], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get(1)?))
            })
            .optional()
    }

    /// Newest first; `before` = only heights strictly below it.
    pub fn address_txs(&self, address: &str, limit: u32, before: Option<u64>) -> rusqlite::Result<Vec<Json>> {
        let before = before.map(|b| b as i64).unwrap_or(i64::MAX);
        let mut st = self.db.prepare(
            "SELECT t.body FROM addr a JOIN txs t ON t.txid=a.txid AND t.height=a.height
             WHERE a.address=?1 AND a.height<?2 ORDER BY a.height DESC, a.tx_index DESC LIMIT ?3",
        )?;
        let rows: Vec<Json> = st
            .query_map(params![address, before, limit.min(50)], |r| r.get::<_, String>(0))?
            .filter_map(|s| s.ok().and_then(|s| serde_json::from_str(&s).ok()))
            .collect();
        Ok(rows.into_iter().map(|r| self.with_time(r)).collect())
    }

    /// Successful withdrawals strictly above `after`, ascending, at most `limit`
    /// txs. Returns them plus the height scanned up to (the index tip when the
    /// page wasn't full, else just below the last row's height so a partially
    /// read height is read again; dedupe is the caller's job).
    pub fn withdrawals_after(&self, after: u64, limit: u32) -> rusqlite::Result<(Vec<Withdrawal>, u64)> {
        let mut st = self.db.prepare(
            "SELECT height, body FROM txs WHERE height>?1 AND body LIKE '%\"withdrawals\"%' ORDER BY height, tx_index LIMIT ?2",
        )?;
        let rows: Vec<(i64, String)> = st
            .query_map(params![after as i64, limit], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let full = rows.len() as u32 == limit;
        let mut out = vec![];
        let mut last = after;
        for (h, body) in &rows {
            last = *h as u64;
            let j: Json = match serde_json::from_str(body) { Ok(j) => j, Err(_) => continue };
            if j["status"] != "success" { continue; }
            let sender = j["sender"].as_str().unwrap_or("").to_string();
            for w in j["withdrawals"].as_array().cloned().unwrap_or_default() {
                out.push(Withdrawal {
                    height: *h as u64,
                    sender: sender.clone(),
                    kind: w["type"].as_str().unwrap_or("").to_string(),
                    withdrawal_id: w["withdrawal_id"].as_u64().unwrap_or(0),
                    amount: w["amount"].as_str().and_then(|a| a.parse().ok()).unwrap_or(0),
                    asset_contract: w["asset_contract"].as_str().map(|s| s.to_string()),
                    l1_asset_contract: w["l1_asset_contract"].as_str().map(|s| s.to_string()),
                });
            }
        }
        let scanned = if full { last.saturating_sub(1).max(after) } else { self.tip()?.map(|t| t.0).unwrap_or(after).max(last) };
        Ok((out, scanned))
    }

    /// Address events (one per touched address per tx) strictly above `after`,
    /// ascending, at most `limit`. Returns them plus the height the caller should
    /// pass next: the tip when the page wasn't full, else just below the last
    /// row's height (a partially read height is read again; dedupe by
    /// (txid, address) is the caller's job). Feeds the gateway's address streams.
    pub fn feed_after(&self, after: u64, limit: u32) -> rusqlite::Result<(Vec<Json>, u64)> {
        let mut st = self.db.prepare(
            "SELECT a.address, t.body FROM addr a JOIN txs t ON t.txid=a.txid AND t.height=a.height
             WHERE a.height>?1 ORDER BY a.height, a.tx_index LIMIT ?2",
        )?;
        let rows: Vec<(String, String)> = st
            .query_map(params![after as i64, limit], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let full = rows.len() as u32 == limit;
        let mut out = vec![];
        let mut last = after;
        for (address, body) in &rows {
            let j: Json = match serde_json::from_str(body) { Ok(j) => j, Err(_) => continue };
            let h = j["height"].as_u64().unwrap_or(after);
            last = last.max(h);
            out.push(json!({
                "address": address,
                "txid": j["txid"],
                "height": h,
                "kind": j["type"],
                "asset": j["asset"].as_str().unwrap_or("stx"),
                "amount": j["amount"],
                "status": j["status"],
            }));
        }
        let tip = self.tip()?.map(|t| t.0).unwrap_or(0);
        let next = if full { last.saturating_sub(1).max(after) } else { tip };
        Ok((out, next))
    }

    pub fn tx(&self, txid: &str) -> rusqlite::Result<Option<Json>> {
        let body: Option<String> = self
            .db
            .query_row("SELECT body FROM txs WHERE txid=?1 ORDER BY height DESC LIMIT 1", [txid], |r| r.get(0))
            .optional()?;
        Ok(body.and_then(|b| serde_json::from_str(&b).ok()).map(|r| self.with_time(r)))
    }
}

pub fn normalize_txid(txid: &str) -> Option<String> {
    let t = txid.trim_start_matches("0x").to_ascii_lowercase();
    (t.len() == 64 && t.bytes().all(|b| b.is_ascii_hexdigit())).then(|| format!("0x{}", t))
}

fn status(receipt: &StacksTransactionReceipt) -> &'static str {
    if receipt.post_condition_aborted {
        return "abort_by_post_condition";
    }
    match &receipt.result {
        Value::Response(r) if !r.committed => "abort_by_response",
        _ => "success",
    }
}

/// Withdrawal events emitted by the boot `.subnet` contract in this receipt,
/// after the block processor inserted their `withdrawal-id`.
fn withdrawals(receipt: &StacksTransactionReceipt) -> Vec<Json> {
    let mut out = vec![];
    for e in &receipt.events {
        if let StacksTransactionEvent::SmartContractEvent(d) = e {
            let (contract, topic) = (&d.key.0, &d.key.1);
            if topic != "print" || (contract != &boot_code_id("subnet", true) && contract != &boot_code_id("subnet", false)) {
                continue;
            }
            if let Value::Tuple(t) = &d.value {
                let get = |k: &str| t.data_map.get(k).cloned();
                let kind = get("type").and_then(|v| v.expect_ascii().ok());
                let id = get("withdrawal-id").and_then(|v| v.expect_u128().ok());
                if let (Some(kind), Some(id)) = (kind, id) {
                    out.push(json!({
                        "type": kind,
                        "withdrawal_id": id as u64,
                        "amount": get("amount").and_then(|v| v.expect_u128().ok()).map(|a| a.to_string()),
                        "nft_id": get("id").and_then(|v| v.expect_u128().ok()).map(|a| a.to_string()),
                        "asset_contract": get("asset-contract").map(|v| v.to_string().trim_start_matches('\'').to_string()),
                        // L1 token the bridge pays (JUICE_L1_ASSET_MAP), for withdraw-ft/nft-asset.
                        "l1_asset_contract": get("asset-contract").and_then(|v| v.expect_principal().ok()).and_then(|p| match p {
                            clarity::vm::types::PrincipalData::Contract(c) => Some(stacks::clarity_vm::withdrawal::leaf_asset_contract(&c).to_string()),
                            _ => None,
                        }),
                    }));
                }
            }
        }
    }
    out
}

/// Describe one tx; `receipt` is None for back-filled blocks.
pub fn describe(tx: &StacksTransaction, tx_index: u32, height: u64, block_id: &str, receipt: Option<&StacksTransactionReceipt>) -> Row {
    let txid = format!("0x{}", tx.txid());
    let sender = tx.origin_address().to_string();
    let mut addresses = vec![sender.clone()];
    let mut body = json!({
        "txid": txid,
        "height": height,
        "block_id": format!("0x{}", block_id),
        "tx_index": tx_index,
        "sender": sender,
        "nonce": tx.get_origin_nonce(),
        "fee": tx.get_tx_fee().to_string(),
        "status": receipt.map(status).unwrap_or("unknown"),
    });
    match &tx.payload {
        TransactionPayload::TokenTransfer(to, amount, memo) => {
            let to = to.to_string();
            if to != sender {
                addresses.push(to.clone());
            }
            body["type"] = json!("transfer");
            body["recipient"] = json!(to);
            body["amount"] = json!(amount.to_string());
            body["memo"] = json!(format!("0x{}", stacks::util::hash::to_hex(&memo.0)));
        }
        TransactionPayload::ContractCall(cc) => {
            let contract = format!("{}.{}", cc.address, cc.contract_name);
            let is_withdraw = cc.contract_name.as_str() == "subnet" && cc.function_name.as_str().contains("withdraw");
            // SIP-010 transfer(amount, sender, recipient, memo) on an L2 token:
            // index the recipient too, so receives show in their activity.
            let is_ft_transfer = !is_withdraw
                && cc.function_name.as_str() == "transfer"
                && cc.function_args.len() == 4
                && matches!(cc.function_args[0], Value::UInt(_))
                && matches!(cc.function_args[2], Value::Principal(_));
            body["type"] = json!(if is_withdraw { "withdraw" } else if is_ft_transfer { "ft-transfer" } else { "contract-call" });
            body["contract"] = json!(contract);
            body["function"] = json!(cc.function_name.as_str());
            if is_withdraw {
                // stx-withdraw?(amount, sender); ft-withdraw?(asset, amount, sender).
                let ft = cc.function_name.as_str().starts_with("ft-");
                if let Some(Value::UInt(a)) = cc.function_args.get(if ft { 1 } else { 0 }) {
                    body["amount"] = json!(a.to_string());
                }
                if ft {
                    if let Some(Value::Principal(p)) = cc.function_args.first() {
                        body["asset"] = json!(p.to_string());
                    }
                }
            }
            if is_ft_transfer {
                if let (Value::UInt(a), Value::Principal(to)) = (&cc.function_args[0], &cc.function_args[2]) {
                    let to = to.to_string();
                    if to != sender {
                        addresses.push(to.clone());
                    }
                    body["recipient"] = json!(to);
                    body["amount"] = json!(a.to_string());
                    body["asset"] = json!(contract);
                }
            }
            if let Some(r) = receipt {
                let w = withdrawals(r);
                if !w.is_empty() {
                    body["withdrawals"] = json!(w);
                }
            }
        }
        TransactionPayload::SmartContract(sc, _) => {
            body["type"] = json!("smart-contract");
            body["contract"] = json!(format!("{}.{}", sender, sc.name));
        }
        TransactionPayload::Coinbase(_) => body["type"] = json!("coinbase"),
        TransactionPayload::PoisonMicroblock(..) => body["type"] = json!("poison-microblock"),
    }
    Row { txid, tx_index, body, addresses }
}

/// An L1 deposit credited in this L2 block (burn op). txid = the L1 txid.
/// STX and FT deposits (TODO: NFT).
fn deposit_row(op: &stacks::chainstate::burn::operations::BlockstackOperationType, tx_index: u32, height: u64, block_id: &str) -> Option<Row> {
    use stacks::chainstate::burn::operations::BlockstackOperationType as Op;
    match op {
        Op::DepositStx(d) => {
            let txid = format!("0x{}", d.txid);
            let who = d.sender.to_string();
            Some(Row {
                txid: txid.clone(),
                tx_index,
                addresses: vec![who.clone()],
                body: json!({
                    "txid": txid, "height": height, "block_id": format!("0x{}", block_id), "tx_index": tx_index,
                    "type": "deposit", "asset": "stx", "sender": who, "recipient": who,
                    "amount": d.amount.to_string(), "fee": "0", "status": "success",
                }),
            })
        }
        Op::DepositFt(d) => {
            let txid = format!("0x{}", d.txid);
            let who = d.sender.to_string();
            Some(Row {
                txid: txid.clone(),
                tx_index,
                addresses: vec![who.clone()],
                body: json!({
                    "txid": txid, "height": height, "block_id": format!("0x{}", block_id), "tx_index": tx_index,
                    "type": "deposit", "asset": d.subnet_contract_id.to_string(), "l1_asset_contract": d.l1_contract_id.to_string(),
                    "sender": who, "recipient": who, "amount": d.amount.to_string(), "fee": "0", "status": "success",
                }),
            })
        }
        _ => None,
    }
}

/// Rows for a block processed live (with receipts).
pub fn rows_from_receipts(height: u64, block_id: &str, receipts: &[StacksTransactionReceipt]) -> Vec<Row> {
    receipts
        .iter()
        .filter_map(|r| match &r.transaction {
            TransactionOrigin::Stacks(tx) => Some(describe(tx, r.tx_index, height, block_id, Some(r))),
            TransactionOrigin::Burn(op) => deposit_row(op, r.tx_index, height, block_id),
        })
        .collect()
}

/// Rows for a back-filled block (no receipts). Withdrawal calls get their ids in
/// block order and are confirmed against the block's withdrawal tree: found =
/// "success", not found = "abort_by_response" (a failed withdraw emits no event).
pub fn rows_from_block(
    height: u64,
    block_id: &str,
    block: &StacksBlock,
    in_tree: &dyn Fn(&str, u64, u128) -> bool,
) -> Vec<Row> {
    let mut next_id: u64 = 0;
    // Back-fill can only verify STX withdrawals against the tree (FT leaves
    // need the asset map). An FT withdraw stays "unknown", is not auto-claimed
    // from back-fill (live blocks carry the real events), and may or may not
    // have taken a withdrawal id: later STX ids are searched over that range.
    let mut unknown_ft: u64 = 0;
    let mut rows = vec![];
    for (i, tx) in block.txs.iter().enumerate() {
        let mut row = describe(tx, i as u32, height, block_id, None);
        if row.body["type"] == "withdraw" && row.body["function"].as_str().map(|f| f.starts_with("ft-")).unwrap_or(false) {
            unknown_ft += 1;
        } else if row.body["type"] == "withdraw" {
            let sender = row.body["sender"].as_str().unwrap_or("").to_string();
            let amount: u128 = row.body["amount"].as_str().and_then(|a| a.parse().ok()).unwrap_or(0);
            if let Some(id) = (next_id..=next_id + unknown_ft).find(|id| in_tree(&sender, *id, amount)) {
                row.body["status"] = json!("success");
                row.body["withdrawals"] = json!([{ "type": "stx", "withdrawal_id": id, "amount": amount.to_string() }]);
                next_id = id + 1;
                unknown_ft = 0;
            } else {
                row.body["status"] = json!("abort_by_response");
            }
        }
        rows.push(row);
    }
    rows
}

lazy_static! {
    static ref INDEX: Mutex<Option<Arc<Mutex<Index>>>> = Mutex::new(None);
}

pub fn init(path: &Path) {
    match Index::open(path) {
        Ok(i) => *INDEX.lock().unwrap() = Some(Arc::new(Mutex::new(i))),
        Err(e) => warn!("Juice index unavailable: {}", e),
    }
}

pub fn handle() -> Option<Arc<Mutex<Index>>> {
    INDEX.lock().unwrap().clone()
}

/// Hook from the event dispatcher: never fails the node, only logs.
pub fn record_live(height: u64, block_id: &str, parent: &str, receipts: &[StacksTransactionReceipt]) {
    if let Some(i) = handle() {
        let mut rows = rows_from_receipts(height, block_id, receipts);
        // Wall-clock time of recording = the block's production time (live
        // blocks are recorded within milliseconds of being made, every 500 ms).
        let now = stacks::util::get_epoch_time_secs();
        for r in rows.iter_mut() {
            r.body["time"] = json!(now);
        }
        let mut i = i.lock().unwrap();
        if let Err(e) = i.record(height, block_id, parent, &rows, "live").and_then(|_| i.set_time(height, now)) {
            warn!("Juice index: failed to record L2 height {}: {}", height, e);
        }
    }
}

// ---------------------------------------------------------------- HTTP

fn principal_ok(p: &str) -> bool {
    let (addr, name) = match p.split_once('.') {
        Some((a, n)) => (a, Some(n)),
        None => (p, None),
    };
    let addr_ok = addr.len() >= 20 && addr.len() <= 43 && addr.starts_with('S') && addr.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit());
    let name_ok = name.map_or(true, |n| !n.is_empty() && n.len() <= 128 && n.as_bytes()[0].is_ascii_alphabetic() && n.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'));
    addr_ok && name_ok
}

/// GET /v2/juice/address/{principal}/txs?limit=&before= and GET /v2/juice/tx/{txid}.
pub fn answer(index: &Index, path: &str, query: &str) -> (u16, Json) {
    answer_with(index, None, path, query)
}

/// Same, plus GET /v2/juice/address/{principal}/activity?limit=&before=
/// (needs the sequencer journal for deposits/batches/claims; L2-only without).
pub fn answer_with(index: &Index, journal: Option<&super::activity::Journal>, path: &str, query: &str) -> (u16, Json) {
    let parts: Vec<&str> = path.trim_start_matches('/').split('/').collect();
    match parts.as_slice() {
        ["v2", "juice", "address", principal, "activity"] if principal_ok(principal) => {
            let mut limit = 20u32;
            let mut before = super::activity::TOP;
            for kv in query.split('&').filter(|s| !s.is_empty()) {
                match kv.split_once('=') {
                    Some(("limit", v)) => match v.parse::<u32>() {
                        Ok(n) if (1..=50).contains(&n) => limit = n,
                        _ => return (400, json!({"error": "limit must be 1..50"})),
                    },
                    Some(("before", v)) => match super::activity::parse_cursor(v) {
                        Some(k) => before = k,
                        None => return (400, json!({"error": "before must be a cursor from next_before"})),
                    },
                    _ => return (400, json!({"error": "unknown query parameter"})),
                }
            }
            match super::activity::activity(index, journal, principal, limit, before) {
                Ok(v) => (200, v),
                Err(_) => (500, json!({"error": "index read failed"})),
            }
        }
        ["v2", "juice", "address", principal, "txs"] if principal_ok(principal) => {
            let mut limit = 50u32;
            let mut before = None;
            for kv in query.split('&').filter(|s| !s.is_empty()) {
                match kv.split_once('=') {
                    Some(("limit", v)) => match v.parse::<u32>() {
                        Ok(n) if (1..=50).contains(&n) => limit = n,
                        _ => return (400, json!({"error": "limit must be 1..50"})),
                    },
                    Some(("before", v)) => match v.parse::<u64>() {
                        Ok(n) => before = Some(n),
                        _ => return (400, json!({"error": "before must be a height"})),
                    },
                    _ => return (400, json!({"error": "unknown query parameter"})),
                }
            }
            match index.address_txs(principal, limit, before) {
                Ok(rows) => {
                    let next = if rows.len() as u32 == limit { rows.last().and_then(|r| r["height"].as_u64()) } else { None };
                    let tip = index.tip().ok().flatten().map(|t| t.0);
                    (200, json!({"address": principal, "results": rows, "next_before": next, "indexed_tip": tip}))
                }
                Err(_) => (500, json!({"error": "index read failed"})),
            }
        }
        // Internal (index port only; the public gateway doesn't route it): the
        // gateway's one shared poll for its address streams. No `after` = tip only.
        ["v2", "juice", "feed"] => {
            let mut after = None;
            for kv in query.split('&').filter(|s| !s.is_empty()) {
                match kv.split_once('=') {
                    Some(("after", v)) => match v.parse::<u64>() {
                        Ok(n) => after = Some(n),
                        _ => return (400, json!({"error": "after must be a height"})),
                    },
                    _ => return (400, json!({"error": "unknown query parameter"})),
                }
            }
            let tip = match index.tip() { Ok(t) => t.map(|t| t.0).unwrap_or(0), Err(_) => return (500, json!({"error": "index read failed"})) };
            match after {
                // Fork/rewind: the gateway's cursor is above the index; restart at the tip.
                None => (200, json!({"tip": tip, "events": [], "next_after": tip})),
                Some(a) if a >= tip => (200, json!({"tip": tip, "events": [], "next_after": tip})),
                Some(a) => match index.feed_after(a, FEED_LIMIT) {
                    Ok((events, next)) => (200, json!({"tip": tip, "events": events, "next_after": next})),
                    Err(_) => (500, json!({"error": "index read failed"})),
                },
            }
        }
        ["v2", "juice", "tx", txid] => match normalize_txid(txid) {
            Some(t) => match index.tx(&t) {
                Ok(Some(body)) => (200, body),
                Ok(None) => (404, json!({"error": "tx not indexed"})),
                Err(_) => (500, json!({"error": "index read failed"})),
            },
            None => (400, json!({"error": "invalid txid"})),
        },
        _ => (404, json!({"error": "not found"})),
    }
}

/// Serve the read-only index on `bind:port` (own thread, own read connection;
/// the sequencer journal is opened read-only per activity request).
pub fn serve(path: std::path::PathBuf, journal: Option<std::path::PathBuf>, bind: &str, port: u16) {
    use warp::Filter;
    let bind_ip: std::net::IpAddr = bind.parse().expect("index bind address");
    std::thread::Builder::new()
        .name("juice-index-rpc".into())
        .spawn(move || {
            let reader = match Index::open(&path) {
                Ok(i) => Arc::new(Mutex::new(i)),
                Err(e) => {
                    warn!("Juice index RPC disabled: {}", e);
                    return;
                }
            };
            let route = warp::get()
                .and(warp::path::full())
                .and(warp::query::raw().or(warp::any().map(String::new)).unify())
                .map(move |p: warp::path::FullPath, q: String| {
                    let j = journal.as_ref().filter(|_| p.as_str().ends_with("/activity")).and_then(|jp| {
                        Connection::open_with_flags(jp, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY | rusqlite::OpenFlags::SQLITE_OPEN_NO_MUTEX).ok()
                    });
                    if let Some(c) = &j {
                        let _ = c.busy_timeout(std::time::Duration::from_secs(2));
                    }
                    let jr = j.as_ref().map(|db| super::activity::Journal { db });
                    let (code, body) = answer_with(&reader.lock().unwrap(), jr.as_ref(), p.as_str(), &q);
                    warp::reply::with_status(
                        warp::reply::json(&body),
                        warp::http::StatusCode::from_u16(code).unwrap_or(warp::http::StatusCode::INTERNAL_SERVER_ERROR),
                    )
                });
            let rt = tokio::runtime::Runtime::new().expect("tokio");
            rt.block_on(warp::serve(route).run((bind_ip, port)));
        })
        .expect("spawn juice index rpc");
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(txid: &str, idx: u32, addrs: &[&str], body: Json) -> Row {
        Row { txid: txid.into(), tx_index: idx, body, addresses: addrs.iter().map(|s| s.to_string()).collect() }
    }

    fn tmp() -> Index {
        let dir = tempfile_dir();
        Index::open(&dir.join("idx.sqlite")).unwrap()
    }

    fn tempfile_dir() -> std::path::PathBuf {
        let p = std::env::temp_dir().join(format!("juice-index-{}-{}", std::process::id(), rand::random::<u64>()));
        std::fs::create_dir_all(&p).unwrap();
        p
    }

    #[test]
    fn records_and_queries_by_address_newest_first() {
        let mut i = tmp();
        i.record(1, "b1", "b0", &[row("0x01", 0, &["SPA", "SPB"], json!({"txid":"0x01","height":1}))], "live").unwrap();
        i.record(2, "b2", "b1", &[row("0x02", 0, &["SPB"], json!({"txid":"0x02","height":2}))], "live").unwrap();
        let b = i.address_txs("SPB", 50, None).unwrap();
        assert_eq!(b.iter().map(|r| r["txid"].as_str().unwrap()).collect::<Vec<_>>(), vec!["0x02", "0x01"]);
        assert_eq!(i.address_txs("SPA", 50, None).unwrap().len(), 1);
        assert_eq!(i.address_txs("SPB", 50, Some(2)).unwrap().len(), 1);
        assert_eq!(i.tx("0x01").unwrap().unwrap()["height"], 1);
    }

    #[test]
    fn same_block_is_idempotent_and_fork_drops_above() {
        let mut i = tmp();
        let r1 = [row("0x01", 0, &["SPA"], json!({"txid":"0x01"}))];
        i.record(1, "b1", "b0", &r1, "live").unwrap();
        i.record(1, "b1", "b0", &r1, "live").unwrap();
        i.record(2, "b2", "b1", &[row("0x02", 0, &["SPA"], json!({"txid":"0x02"}))], "live").unwrap();
        i.record(3, "b3", "b2", &[row("0x03", 0, &["SPA"], json!({"txid":"0x03"}))], "live").unwrap();
        // a different block at height 2: heights 2 and 3 go away
        i.record(2, "b2x", "b1", &[row("0x09", 0, &["SPA"], json!({"txid":"0x09"}))], "live").unwrap();
        let ids: Vec<String> = i.address_txs("SPA", 50, None).unwrap().iter().map(|r| r["txid"].as_str().unwrap().to_string()).collect();
        assert_eq!(ids, vec!["0x09", "0x01"]);
        assert!(i.tx("0x03").unwrap().is_none());
        assert_eq!(i.tip().unwrap().unwrap(), (2, "b2x".to_string()));
        i.truncate_above(1).unwrap();
        assert_eq!(i.tip().unwrap().unwrap().0, 1);
    }

    #[test]
    fn http_answers_validate_inputs() {
        let mut i = tmp();
        i.record(5, "b5", "b4", &[row("0x00000000000000000000000000000000000000000000000000000000000000aa", 0, &["SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T"], json!({"txid":"0xaa","height":5}))], "live").unwrap();
        let (c, b) = answer(&i, "/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs", "limit=10");
        assert_eq!(c, 200);
        assert_eq!(b["results"].as_array().unwrap().len(), 1);
        assert_eq!(b["indexed_tip"], 5);
        assert_eq!(answer(&i, "/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs", "limit=51").0, 400);
        assert_eq!(answer(&i, "/v2/juice/address/sp3cp/txs", "").0, 404);
        assert_eq!(answer(&i, "/v2/juice/address/SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T/txs", "evil=1").0, 400);
        assert_eq!(answer(&i, "/v2/juice/tx/00000000000000000000000000000000000000000000000000000000000000AA", "").0, 200);
        assert_eq!(answer(&i, "/v2/juice/tx/zz", "").0, 400);
        assert_eq!(answer(&i, "/v2/juice/tx/0x00000000000000000000000000000000000000000000000000000000000000bb", "").0, 404);
        assert_eq!(answer(&i, "/v2/info", "").0, 404);
    }

    #[test]
    fn feed_returns_address_events_above_a_height() {
        let mut i = tmp();
        let me = "SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T";
        let you = "SP17JD71999KQ5C0XRT4A6FW1HRSJVJNFMXNJ5P07";
        i.record(5, "b5", "b4", &[row("0x05", 0, &[me], json!({"txid":"0x05","height":5,"type":"deposit","asset":"stx","amount":"9","status":"success"}))], "live").unwrap();
        // No cursor: tip only, no history replay.
        let (c, b) = answer(&i, "/v2/juice/feed", "");
        assert_eq!(c, 200);
        assert_eq!(b["next_after"], 5);
        assert_eq!(b["events"].as_array().unwrap().len(), 0);
        i.record(6, "b6", "b5", &[row("0x06", 0, &[you, me], json!({"txid":"0x06","height":6,"type":"transfer","amount":"3","status":"success"}))], "live").unwrap();
        let (_, b) = answer(&i, "/v2/juice/feed", "after=5");
        let ev = b["events"].as_array().unwrap();
        assert_eq!(ev.len(), 2);
        assert!(ev.iter().any(|e| e["address"] == me && e["kind"] == "transfer" && e["asset"] == "stx" && e["amount"] == "3"));
        assert_eq!(b["next_after"], 6);
        // Cursor above the tip (rewind): restart at the tip.
        assert_eq!(answer(&i, "/v2/juice/feed", "after=99").1["next_after"], 6);
        assert_eq!(answer(&i, "/v2/juice/feed", "after=x").0, 400);
        assert_eq!(answer(&i, "/v2/juice/feed", "evil=1").0, 400);
    }
}

/// Back-fill heights the live hook never saw (blocks processed before the index
/// existed), walking the canonical chain back from the newest live-indexed block.
/// Idempotent: heights already indexed are skipped. Runs once per start.
pub fn spawn_backfill(config: crate::Config, running: Arc<std::sync::atomic::AtomicBool>) {
    use stacks::chainstate::stacks::db::StacksChainState;
    use stacks::clarity_vm::withdrawal::make_key_for_stx_withdrawal;
    use stacks::types::chainstate::StacksBlockId;
    use stacks::vm::types::PrincipalData;
    use std::sync::atomic::Ordering;
    std::thread::Builder::new()
        .name("juice-index-backfill".into())
        .spawn(move || {
            // Wait for the first live block: it gives a canonical tip to walk from.
            let tip = loop {
                if !running.load(Ordering::SeqCst) {
                    return;
                }
                if let Some(i) = handle() {
                    if let Ok(Some(t)) = i.lock().unwrap().tip() {
                        break t;
                    }
                }
                std::thread::sleep(std::time::Duration::from_secs(2));
            };
            let (mut chainstate, _) = match StacksChainState::open(
                config.is_mainnet(),
                config.node.chain_id,
                &config.get_chainstate_path_str(),
                Some(config.node.get_marf_opts()),
            ) {
                Ok(c) => c,
                Err(e) => {
                    warn!("Juice index back-fill: cannot open chainstate: {:?}", e);
                    return;
                }
            };
            let tip_id = match StacksBlockId::from_hex(&tip.1) {
                Ok(t) => t,
                Err(_) => return,
            };
            let mut filled = 0u64;
            for height in (1..tip.0).rev() {
                if !running.load(Ordering::SeqCst) {
                    return;
                }
                let idx = match handle() {
                    Some(i) => i,
                    None => return,
                };
                let (indexed, timed) = {
                    let i = idx.lock().unwrap();
                    (i.has_height(height).unwrap_or(false), i.has_time(height).unwrap_or(false))
                };
                if indexed && timed {
                    continue;
                }
                let block_id = match chainstate.index_conn().ok().and_then(|c| c.get_ancestor_block_hash(height, &tip_id).ok().flatten()) {
                    Some(b) => b,
                    None => continue,
                };
                let info = match StacksChainState::get_stacks_block_header_info_by_index_block_hash(chainstate.db(), &block_id) {
                    Ok(Some(i)) => i,
                    _ => continue,
                };
                // The slot's virtual burn time = when the sequencer made it.
                if indexed {
                    let _ = idx.lock().unwrap().set_time(height, info.burn_header_timestamp);
                    continue;
                }
                let block = match StacksChainState::load_block(&chainstate.blocks_path, &info.consensus_hash, &info.anchored_header.block_hash()) {
                    Ok(Some(b)) => b,
                    _ => continue,
                };
                let parent = chainstate
                    .index_conn()
                    .ok()
                    .and_then(|c| if height > 1 { c.get_ancestor_block_hash(height - 1, &tip_id).ok().flatten() } else { None })
                    .map(|p| p.to_string())
                    .unwrap_or_default();
                let tree = info.withdrawal_tree.clone();
                let in_tree = |sender: &str, id: u64, amount: u128| -> bool {
                    match PrincipalData::parse(sender) {
                        Ok(p) => {
                            let key = make_key_for_stx_withdrawal(&p, id as u32, amount, height);
                            key.serialize_to_vec().ok().map_or(false, |b| tree.path(&b).is_some())
                        }
                        Err(_) => false,
                    }
                };
                let rows = rows_from_block(height, &block_id.to_string(), &block, &in_tree);
                let written = {
                    let mut i = idx.lock().unwrap();
                    i.record(height, &block_id.to_string(), &parent, &rows, "backfill").and_then(|_| i.set_time(height, info.burn_header_timestamp))
                };
                if let Err(e) = written {
                    warn!("Juice index back-fill: height {}: {}", height, e);
                    continue;
                }
                filled += 1;
                if filled % 1000 == 0 {
                    info!("Juice index back-fill: {} heights", filled);
                }
            }
            info!("Juice index back-fill complete: {} heights", filled);
        })
        .expect("spawn juice index backfill");
}

/// Open the index next to the sequencer data, start its RPC and back-fill.
pub fn start(config: &crate::Config, running: Arc<std::sync::atomic::AtomicBool>) {
    let path = Path::new(&config.node.working_dir).join("juice-index.sqlite");
    init(&path);
    let bind = if super::isolated_container() { "0.0.0.0" } else { "127.0.0.1" };
    let port: u16 = std::env::var("JUICE_INDEX_PORT").ok().and_then(|p| p.parse().ok()).unwrap_or(30446);
    let journal = Path::new(&config.node.working_dir).join("juice-sequencer.sqlite");
    serve(path, journal.exists().then(|| journal), bind, port);
    spawn_backfill(config.clone(), running);
}
