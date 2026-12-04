//! Automatic claims (every user) + daily fee sweep, run inside the L1
//! committer thread so the L1 miner key has ONE nonce owner and ONE outbox.
//!
//! AUTO-CLAIM: every successful L2 STX withdrawal from the L2 index
//! (`index::Index::withdrawals_after`) is tracked in `claims`. Once its block is
//! in a committed batch (the L2 proof carries `batch`), the root is registered
//! on the v2 bridge and the challenge window has passed, the sequencer calls
//! `withdraw-stx` itself, signed by the L1 miner key. The bridge pays the
//! withdrawal's own recipient (permissionless); the miner only pays the fee.
//! Rules: skip while paused; respect the daily cap (retry in an hour); at most
//! one claim per Stacks block and one L1 tx in flight (shared outbox, signed
//! bytes fsynced before broadcast, identical bytes on retry); never claim a
//! spent leaf (bridge `is-leaf-spent` before signing, `claims` dedupe).
//!
//! FEE SWEEP: the L2 block producer (address of JUICE_NODE_KEY_FILE) collects
//! L2 fees. Once per JUICE_FEE_SWEEP_SECS, if its L2 balance reaches
//! JUICE_FEE_SWEEP_MIN, it withdraws (balance - L2 fee) on L2; auto-claim pays
//! it out on L1 to that same address; then the claimed amount (minus the L1
//! fee) is forwarded on L1 to JUICE_TREASURY, signed by the same key.
use super::{
    committer::Outbox,
    index,
    store::{Result, Store},
};
use crate::{burnchains::commitment::DirectCommitter, Config};
use clarity::boot_util::boot_code_id;
use rusqlite::{params, OptionalExtension};
use serde::{Deserialize, Serialize};
use stacks::address::AddressHashMode;
use stacks::chainstate::stacks::{StacksPrivateKey, StacksPublicKey};
use stacks::codec::StacksMessageCodec;
use stacks::types::chainstate::StacksAddress;
use stacks::util::hash::{hex_bytes, to_hex};
use stacks::vm::types::{PrincipalData, QualifiedContractIdentifier};
use stacks::vm::Value;
use std::sync::{Arc, Mutex};

pub const SCHEMA: &str = "CREATE TABLE IF NOT EXISTS claims(key TEXT PRIMARY KEY, height INTEGER NOT NULL, sender TEXT NOT NULL, wid INTEGER NOT NULL, amount TEXT NOT NULL, state TEXT NOT NULL, failures INTEGER NOT NULL DEFAULT 0, next_try INTEGER NOT NULL DEFAULT 0, txid TEXT, forward TEXT);";

fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or(default.into())
}
fn now_secs() -> u64 {
    stacks::util::get_epoch_time_secs()
}
pub fn enabled() -> bool {
    env("JUICE_AUTO_CLAIM", "1") == "1"
}

// ---------------------------------------------------------------- decisions

/// Where a withdrawal stands on L1.
#[derive(Debug, PartialEq)]
pub enum Step {
    /// Its L2 block is not in a committed batch / root not registered yet.
    NotCommitted,
    /// Root registered; payable from burn height `ready_at`.
    InWindow { ready_at: u64 },
    Ready,
    /// Already paid (by us or anyone): never claim again.
    Spent,
    /// Root revoked by the admin: never claimable.
    Revoked,
}

pub fn claim_step(batched: bool, root_burn: Option<u64>, challenge: u64, burn: u64, spent: bool, revoked: bool) -> Step {
    if spent {
        return Step::Spent;
    }
    if revoked {
        return Step::Revoked;
    }
    match (batched, root_burn) {
        (true, Some(b)) => {
            let ready_at = b.saturating_add(challenge);
            if burn >= ready_at {
                Step::Ready
            } else {
                Step::InWindow { ready_at }
            }
        }
        _ => Step::NotCommitted,
    }
}

#[derive(Debug, PartialEq)]
pub enum Cap {
    Ok,
    /// Would exceed today's cap: retry later (next bridge day).
    Exceeded,
    /// No cap set for STX: the bridge refuses every withdrawal.
    NoCap,
}

pub fn cap_check(cap: Option<u128>, used_today: u128, amount: u128) -> Cap {
    match cap {
        None => Cap::NoCap,
        Some(c) if used_today.saturating_add(amount) > c => Cap::Exceeded,
        Some(_) => Cap::Ok,
    }
}

/// Fee sweep: Some(amount to withdraw) when due and above the threshold.
pub fn sweep_amount(now: u64, last: u64, every: u64, balance: u128, min: u128, l2_fee: u128) -> Option<u128> {
    if now < last.saturating_add(every) {
        return None;
    }
    if balance < min || balance <= l2_fee {
        return None;
    }
    Some(balance - l2_fee)
}

/// L1 forward of a claimed fee withdrawal: what reaches the treasury.
pub fn forward_amount(claimed: u128, l1_balance: u128, l1_fee: u128) -> Option<u128> {
    let available = claimed.min(l1_balance);
    (available > l1_fee).then(|| available - l1_fee)
}

// ---------------------------------------------------------------- claims table

#[derive(Clone, Debug, PartialEq)]
pub struct Claim {
    pub key: String,
    pub height: u64,
    pub sender: String,
    pub wid: u64,
    pub amount: u128,
    /// "stx" or "ft" (NFT: TODO).
    pub kind: String,
    /// FT: L2 token contract (for the L2 proof path).
    pub asset_l2: Option<String>,
    /// FT: L1 token contract the bridge pays (withdraw-ft-asset, daily cap).
    pub asset_l1: Option<String>,
}

/// Which withdrawals auto-claim handles: STX, and FTs whose L1 token is known.
pub fn claimable(kind: &str, asset_l2: &Option<String>, asset_l1: &Option<String>) -> bool {
    match kind {
        "stx" => true,
        "ft" => asset_l2.is_some() && asset_l1.as_ref().map(|a| a.contains('.')).unwrap_or(false),
        _ => false, // NFT: TODO
    }
}

/// The bridge call that pays a claim: withdraw-stx, or withdraw-ft-asset with
/// the MAPPED L1 token (never the L2 copy), memo none, mint-contract none.
pub fn claim_call(c: &Claim, recipient: PrincipalData, root: Value, leaf: Value, siblings: Value) -> Result<(&'static str, Vec<Value>)> {
    match c.kind.as_str() {
        "stx" => Ok((
            "withdraw-stx",
            vec![Value::UInt(c.amount), Value::Principal(recipient), Value::UInt(c.wid as u128), Value::UInt(c.height as u128), root, leaf, siblings],
        )),
        "ft" => {
            let l1 = c.asset_l1.as_deref().ok_or("ft claim without L1 token")?;
            let token = PrincipalData::parse(l1).map_err(|e| e.to_string())?;
            if !matches!(token, PrincipalData::Contract(_)) {
                return Err("L1 token must be a contract principal".into());
            }
            Ok((
                "withdraw-ft-asset",
                vec![
                    Value::Principal(token),
                    Value::UInt(c.amount),
                    Value::Principal(recipient),
                    Value::UInt(c.wid as u128),
                    Value::UInt(c.height as u128),
                    Value::none(),
                    Value::none(),
                    root,
                    leaf,
                    siblings,
                ],
            ))
        }
        k => Err(format!("auto-claim does not handle {} withdrawals", k).into()),
    }
}

pub fn claim_key(height: u64, sender: &str, wid: u64) -> String {
    format!("{}:{}:{}", height, sender, wid)
}

/// Track new withdrawals (idempotent: a key is inserted once, never reset).
pub fn track(s: &Store, rows: &[Claim]) -> Result<usize> {
    let mut n = 0;
    for c in rows {
        n += s.db.execute(
            "INSERT OR IGNORE INTO claims(key,height,sender,wid,amount,state,kind,asset_l2,asset_l1) VALUES (?1,?2,?3,?4,?5,'pending',?6,?7,?8)",
            params![c.key, c.height as i64, c.sender, c.wid as i64, c.amount.to_string(), c.kind, c.asset_l2, c.asset_l1],
        )?;
    }
    Ok(n)
}

pub fn due(s: &Store, now: u64, limit: u32) -> Result<Vec<Claim>> {
    let mut st = s.db.prepare(
        "SELECT key,height,sender,wid,amount,COALESCE(kind,'stx'),asset_l2,asset_l1 FROM claims WHERE state='pending' AND next_try<=?1 ORDER BY height, wid LIMIT ?2",
    )?;
    let rows = st
        .query_map(params![now as i64, limit], |r| {
            Ok(Claim {
                key: r.get(0)?,
                height: r.get::<_, i64>(1)? as u64,
                sender: r.get(2)?,
                wid: r.get::<_, i64>(3)? as u64,
                amount: r.get::<_, String>(4)?.parse().unwrap_or(0),
                kind: r.get(5)?,
                asset_l2: r.get(6)?,
                asset_l1: r.get(7)?,
            })
        })?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    Ok(rows)
}

pub fn set_state(s: &Store, key: &str, state: &str, txid: Option<&str>) -> Result<()> {
    s.db.execute(
        "UPDATE claims SET state=?2, txid=COALESCE(?3, txid) WHERE key=?1",
        params![key, state, txid],
    )?;
    Ok(())
}

/// Back off; returns the failure count. JUICE-ALERT from the 3rd failure.
pub fn retry_later(s: &Store, key: &str, secs: u64, why: &str) -> Result<i64> {
    s.db.execute(
        "UPDATE claims SET state='pending', failures=failures+1, next_try=?2 WHERE key=?1",
        params![key, (now_secs() + secs) as i64],
    )?;
    let n: i64 = s.db.query_row("SELECT failures FROM claims WHERE key=?1", [key], |r| r.get(0))?;
    if n >= 3 {
        error!("JUICE-ALERT auto-claim failing"; "claim" => key, "failures" => n, "why" => why);
    } else {
        warn!("Juice auto-claim: retry later"; "claim" => key, "why" => why);
    }
    Ok(n)
}

pub fn state_of(s: &Store, key: &str) -> Result<Option<String>> {
    Ok(s.db
        .query_row("SELECT state FROM claims WHERE key=?1", [key], |r| r.get(0))
        .optional()?)
}

// ---------------------------------------------------------------- L1 / L2 reads

pub fn l1_read(
    client: &reqwest::blocking::Client,
    l1: &str,
    contract: &QualifiedContractIdentifier,
    function: &str,
    args: &[Value],
) -> Result<Value> {
    let body = serde_json::json!({
        "sender": contract.issuer.to_string(),
        "arguments": args.iter().map(|a| format!("0x{}", a.serialize_to_hex().unwrap_or_default())).collect::<Vec<_>>(),
    });
    let r: serde_json::Value = client
        .post(format!("{}/v2/contracts/call-read/{}/{}/{}", l1, contract.issuer, contract.name, function))
        .json(&body)
        .send()?
        .error_for_status()?
        .json()?;
    if r.get("okay").and_then(|v| v.as_bool()) != Some(true) {
        return Err(format!("bridge read {} failed: {}", function, r).into());
    }
    let hex = r.get("result").and_then(|v| v.as_str()).ok_or("read result missing")?;
    Ok(Value::try_deserialize_hex_untyped(hex.trim_start_matches("0x")).map_err(|e| e.to_string())?)
}

fn tuple_get(v: &Value, k: &str) -> Option<Value> {
    match v {
        Value::Tuple(t) => t.data_map.get(k).cloned(),
        _ => None,
    }
}
fn as_u128(v: &Value) -> Option<u128> {
    match v {
        Value::UInt(n) => Some(*n),
        _ => None,
    }
}
fn opt_u128(v: &Value) -> Option<u128> {
    match v {
        Value::Optional(o) => o.data.as_deref().and_then(as_u128),
        other => as_u128(other),
    }
}
fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        _ => None,
    }
}

pub fn account(client: &reqwest::blocking::Client, rpc: &str, address: &str) -> Result<(u128, u64)> {
    let j: serde_json::Value = client
        .get(format!("{}/v2/accounts/{}?proof=0", rpc, address))
        .send()?
        .error_for_status()?
        .json()?;
    let balance = j
        .get("balance")
        .and_then(|v| v.as_str())
        .and_then(|h| u128::from_str_radix(h.trim_start_matches("0x"), 16).ok())
        .ok_or("account balance missing")?;
    let nonce = j.get("nonce").and_then(|v| v.as_u64()).ok_or("account nonce missing")?;
    Ok((balance, nonce))
}

pub fn address_of(sk: &StacksPrivateKey, mainnet: bool) -> StacksAddress {
    let hash_mode = AddressHashMode::SerializeP2PKH;
    let version = if mainnet { hash_mode.to_version_mainnet() } else { hash_mode.to_version_testnet() };
    StacksAddress::from_public_keys(version, &hash_mode, 1, &vec![StacksPublicKey::from_private(sk)])
        .expect("address from key")
}

/// L2 proof path: STX, or FT by its L2 token contract (the node maps the leaf to the L1 token).
pub fn proof_path(c: &Claim) -> Result<String> {
    match c.kind.as_str() {
        "stx" => Ok(format!("/v2/withdrawal/stx/{}/{}/{}/{}", c.height, c.sender, c.wid, c.amount)),
        "ft" => {
            let l2 = c.asset_l2.as_ref().ok_or("ft claim without L2 token")?;
            let (addr, name) = l2.split_once('.').ok_or("bad L2 token contract")?;
            Ok(format!("/v2/withdrawal/ft/{}/{}/{}/{}/{}/{}", c.height, c.sender, c.wid, addr, name, c.amount))
        }
        k => Err(format!("auto-claim does not handle {} withdrawals", k).into()),
    }
}

/// The L2 proof (same JSON as GET /v2/withdrawal/...): (root, leaf, siblings, batch id once batched).
fn l2_proof(client: &reqwest::blocking::Client, l2: &str, c: &Claim) -> Result<(Value, Value, Value, Option<u64>)> {
    let j: serde_json::Value = client
        .get(format!("{}{}", l2, proof_path(c)?))
        .send()?
        .error_for_status()?
        .json()?;
    let val = |k: &str| -> Result<Value> {
        let h = j.get(k).and_then(|v| v.as_str()).ok_or(format!("proof field {} missing", k))?;
        Ok(Value::try_deserialize_hex_untyped(h.trim_start_matches("0x")).map_err(|e| e.to_string())?)
    };
    let batch = j.get("batch").and_then(|b| b.get("id")).and_then(|v| v.as_u64());
    Ok((val("withdrawal_root")?, val("withdrawal_leaf_hash")?, val("sibling_hashes")?, batch))
}

// ---------------------------------------------------------------- outbox check

pub enum OutboxCheck {
    /// Settled one way or the other; outbox removed.
    Done,
    /// Still pending: rebroadcast identical bytes.
    Rebroadcast,
}

/// A claim tx counts as done only once the miner nonce passed it (no tx of ours
/// can still occupy that nonce). Mined + leaf spent = claimed; mined + not spent
/// = it aborted (e.g. cap race): retry later.
pub fn decide_outbox(nonce_now: u64, tx_nonce: u64, spent: bool) -> Option<bool> {
    if nonce_now > tx_nonce {
        Some(spent)
    } else {
        None
    }
}

pub fn check_claim_outbox(
    shared: &Arc<Mutex<Store>>,
    config: &Config,
    client: &reqwest::blocking::Client,
    l1: &str,
    miner: &str,
    p: &Outbox,
) -> Result<OutboxCheck> {
    let leaf = Value::try_deserialize_hex_untyped(p.leaf.as_deref().unwrap_or("").trim_start_matches("0x"))
        .map_err(|e| e.to_string())?;
    let spent = l1_read(client, l1, &config.burnchain.contract_identifier, "is-leaf-spent", &[leaf])
        .ok()
        .and_then(|v| as_bool(&v))
        .unwrap_or(false);
    let (_, nonce_now) = account(client, l1, miner)?;
    let key = p.claim.clone().unwrap_or_default();
    match decide_outbox(nonce_now, p.nonce, spent) {
        None => Ok(OutboxCheck::Rebroadcast),
        Some(spent) => {
            let s = shared.lock().unwrap();
            let dbtx = s.db.unchecked_transaction()?;
            dbtx.execute("DELETE FROM outbox WHERE id=1", [])?;
            dbtx.commit()?;
            if spent {
                set_state(&s, &key, "claimed", Some(&p.txid))?;
                info!("Juice auto-claim confirmed"; "claim" => &key, "txid" => &p.txid);
            } else {
                retry_later(&s, &key, 600, "claim tx mined without paying (aborted)")?;
            }
            Ok(OutboxCheck::Done)
        }
    }
}

/// HTTP 400 on broadcast (rejected, e.g. bad nonce or not enough STX for fee):
/// drop the claim outbox and retry later; never block batches behind it.
pub fn drop_rejected_claim(shared: &Arc<Mutex<Store>>, p: &Outbox, why: &str) -> Result<()> {
    let s = shared.lock().unwrap();
    s.db.execute("DELETE FROM outbox WHERE id=1", [])?;
    retry_later(&s, p.claim.as_deref().unwrap_or(""), 600, why)?;
    Ok(())
}

// ---------------------------------------------------------------- the tick

/// Called by the committer when no batch is due. Returns a signed claim outbox
/// (already fsynced) for the committer to broadcast, or None.
pub fn claim_tick(
    shared: &Arc<Mutex<Store>>,
    config: &Config,
    client: &reqwest::blocking::Client,
    l1: &str,
    l2: &str,
    signer_sk: &StacksPrivateKey,
    mainnet: bool,
) -> Result<Option<Outbox>> {
    if !enabled() {
        return Ok(None);
    }
    if let Err(e) = fee_sweep_tick(shared, config, client, l2) {
        warn!("Juice fee sweep pending: {}", e);
    }
    if let Err(e) = forward_tick(shared, config, client, l1, mainnet) {
        warn!("Juice fee forward pending: {}", e);
    }
    // 1. new withdrawals from the L2 index
    if let Some(ix) = index::handle() {
        let after = shared.lock().unwrap().meta_u64("claim_scan_height", 0)?;
        let (rows, scanned_to) = ix.lock().unwrap().withdrawals_after(after, 500)?;
        let claims: Vec<Claim> = rows
            .into_iter()
            .filter(|w| claimable(&w.kind, &w.asset_contract, &w.l1_asset_contract))
            .map(|w| Claim {
                key: claim_key(w.height, &w.sender, w.withdrawal_id),
                height: w.height,
                sender: w.sender,
                wid: w.withdrawal_id,
                amount: w.amount,
                kind: w.kind,
                asset_l2: w.asset_contract,
                asset_l1: w.l1_asset_contract,
            })
            .collect();
        let s = shared.lock().unwrap();
        let n = track(&s, &claims)?;
        if n > 0 {
            info!("Juice auto-claim: tracking {} new withdrawal(s)", n);
        }
        s.set_meta("claim_scan_height", scanned_to.max(after))?;
    }
    let candidates = due(&shared.lock().unwrap(), now_secs(), 5)?;
    if candidates.is_empty() {
        return Ok(None);
    }
    // 2. L1 state: one claim per Stacks block, nothing while paused
    let info: serde_json::Value = client.get(format!("{}/v2/info", l1)).send()?.error_for_status()?.json()?;
    let burn = info.get("burn_block_height").and_then(|v| v.as_u64()).ok_or("L1 burn height missing")?;
    // For the activity view's challenge countdown.
    shared.lock().unwrap().set_meta("l1_burn_height", burn)?;
    let stacks_tip = info.get("stacks_tip_height").and_then(|v| v.as_u64()).ok_or("L1 Stacks tip missing")?;
    if shared.lock().unwrap().meta_u64("last_claim_stacks", 0)? >= stacks_tip {
        return Ok(None);
    }
    let bridge = config.burnchain.contract_identifier.clone();
    let cfg = l1_read(client, l1, &bridge, "get-juice-config", &[])?;
    if tuple_get(&cfg, "paused").and_then(|v| as_bool(&v)) == Some(true) {
        debug!("Juice auto-claim: bridge paused, waiting");
        return Ok(None);
    }
    let challenge = tuple_get(&cfg, "challenge-blocks").and_then(|v| as_u128(&v)).unwrap_or(6) as u64;
    for c in candidates {
        let (root, leaf, siblings, batch_id) = match l2_proof(client, l2, &c) {
            Ok(p) => p,
            Err(e) => {
                retry_later(&shared.lock().unwrap(), &c.key, 60, &format!("proof: {}", e))?;
                continue;
            }
        };
        if batch_id.is_none() {
            backoff(shared, &c.key, 30)?;
            continue;
        }
        let root_burn = l1_read(client, l1, &bridge, "get-withdrawal-root-burn-height", &[root.clone()])
            .ok()
            .and_then(|v| opt_u128(&v))
            .map(|b| b as u64);
        let revoked = l1_read(client, l1, &bridge, "is-root-revoked", &[root.clone()]).ok().and_then(|v| as_bool(&v)).unwrap_or(false);
        let spent = l1_read(client, l1, &bridge, "is-leaf-spent", &[leaf.clone()]).ok().and_then(|v| as_bool(&v)).unwrap_or(false);
        if let Some(rb) = root_burn {
            shared.lock().unwrap().db.execute(
                "UPDATE claims SET root_burn=?2, ready_at=?3, batch=COALESCE(?4, batch) WHERE key=?1",
                params![c.key, rb as i64, (rb + challenge) as i64, batch_id.map(|b| b as i64)],
            )?;
        }
        match claim_step(true, root_burn, challenge, burn, spent, revoked) {
            Step::Spent => {
                set_state(&shared.lock().unwrap(), &c.key, "claimed", None)?;
                continue;
            }
            Step::Revoked => {
                error!("JUICE-ALERT withdrawal root revoked; claim abandoned"; "claim" => &c.key);
                set_state(&shared.lock().unwrap(), &c.key, "dead", None)?;
                continue;
            }
            Step::NotCommitted => {
                backoff(shared, &c.key, 30)?;
                continue;
            }
            Step::InWindow { .. } => {
                backoff(shared, &c.key, 60)?;
                continue;
            }
            Step::Ready => {}
        }
        // Per-asset cap: none = STX, (some <L1 token>) = that FT.
        let cap_asset = match c.kind.as_str() {
            "ft" => Value::some(Value::Principal(PrincipalData::parse(c.asset_l1.as_deref().unwrap_or("")).map_err(|e| e.to_string())?))
                .map_err(|e| e.to_string())?,
            _ => Value::none(),
        };
        let daily = l1_read(client, l1, &bridge, "get-daily-cap", &[cap_asset])?;
        let cap = tuple_get(&daily, "cap").and_then(|v| opt_u128(&v));
        let used = tuple_get(&daily, "used-today").and_then(|v| as_u128(&v)).unwrap_or(0);
        match cap_check(cap, used, c.amount) {
            Cap::Exceeded => {
                warn!("Juice auto-claim: daily cap reached, retrying later"; "claim" => &c.key);
                shared.lock().unwrap().db.execute("UPDATE claims SET next_try=?2 WHERE key=?1", params![c.key, (now_secs() + 3600) as i64])?;
                continue;
            }
            Cap::NoCap => {
                error!("JUICE-ALERT bridge has no daily cap set for this asset; withdrawals cannot be paid"; "claim" => &c.key, "asset" => c.asset_l1.as_deref().unwrap_or("STX"));
                shared.lock().unwrap().db.execute("UPDATE claims SET next_try=?2 WHERE key=?1", params![c.key, (now_secs() + 3600) as i64])?;
                continue;
            }
            Cap::Ok => {}
        }
        // 3. sign, fsync, hand to the committer for broadcast
        let recipient = PrincipalData::parse(&c.sender).map_err(|e| e.to_string())?;
        let (function, args) = claim_call(&c, recipient, root, leaf.clone(), siblings)?;
        let miner = address_of(signer_sk, mainnet).to_string();
        let (_, nonce) = account(client, l1, &miner)?;
        let mut burn_cfg = config.burnchain.clone();
        burn_cfg.chain_id = if mainnet { 1 } else { 0x80000000 };
        let builder = DirectCommitter { config: burn_cfg };
        let draft = builder.make_bridge_call(signer_sk, nonce, 3000, function, args.clone()).map_err(|e| format!("{:?}", e))?;
        let size = draft.serialize_to_vec().len() as u64;
        let fee = env("JUICE_CLAIM_FEE_FLOOR", "10000").parse::<u64>()?.max(size);
        let cap_fee = env("JUICE_CLAIM_FEE_CAP", "100000").parse::<u64>()?;
        if fee > cap_fee {
            return Err("claim fee exceeds JUICE_CLAIM_FEE_CAP".into());
        }
        let tx = builder.make_bridge_call(signer_sk, nonce, fee, function, args).map_err(|e| format!("{:?}", e))?;
        let p = Outbox {
            batch_id: 0,
            txid: tx.txid().to_string(),
            raw: to_hex(&tx.serialize_to_vec()),
            nonce,
            fee,
            kind: "claim".into(),
            claim: Some(c.key.clone()),
            leaf: Some(format!("0x{}", leaf.serialize_to_hex().unwrap_or_default())),
            target_height: None,
            target_hash: None,
        };
        let s = shared.lock().unwrap();
        s.healthy()?;
        let dbtx = s.db.unchecked_transaction()?;
        dbtx.execute("INSERT INTO outbox VALUES (1,?1)", [serde_json::to_string(&p)?])?;
        dbtx.execute("UPDATE claims SET state='claiming', txid=?2 WHERE key=?1", params![c.key, p.txid])?;
        dbtx.execute("INSERT OR REPLACE INTO meta VALUES ('last_claim_stacks',?1)", [stacks_tip.to_string()])?;
        dbtx.commit()?;
        info!("Juice auto-claim signed"; "claim" => &c.key, "amount" => c.amount, "fee" => fee, "txid" => &p.txid);
        return Ok(Some(p));
    }
    Ok(None)
}

/// Not an error: just look again in `secs` (keeps L1 reads low while waiting).
fn backoff(shared: &Arc<Mutex<Store>>, key: &str, secs: u64) -> Result<()> {
    shared.lock().unwrap().db.execute(
        "UPDATE claims SET next_try=?2 WHERE key=?1 AND state='pending'",
        params![key, (now_secs() + secs) as i64],
    )?;
    Ok(())
}

// ---------------------------------------------------------------- fee sweep

fn l2_key() -> Option<StacksPrivateKey> {
    let path = std::env::var("JUICE_NODE_KEY_FILE").ok()?;
    let k = std::fs::read_to_string(path).ok()?;
    StacksPrivateKey::from_hex(k.trim()).ok()
}

/// Nonce for a tx signed by the L2 miner (producer) key itself.
///
/// Every L2 block starts with the miner's coinbase, which takes the account
/// nonce. At the tip the miner's nonce is N, and the next block is normally
/// already assembled and staged with coinbase N. The block after it opens with
/// coinbase N + 1, so N + 1 is never free for a mempool tx: the miner's own tx
/// must use N + 2 (it lands right after that coinbase, ~1 s later: its
/// admission makes the sequencer produce the staged slot, then the block that
/// carries it). If no block is staged yet, N + 2 still lands one block later.
/// Only a slot produced between the nonce read and the admission can make it
/// stale; callers retry.
pub fn miner_tx_nonce(account_nonce: u64) -> u64 {
    account_nonce + 2
}

/// L2 withdraw of the producer's fees, signed by the producer (miner) key at
/// `miner_tx_nonce`; a miss is simply retried.
fn fee_sweep_tick(shared: &Arc<Mutex<Store>>, config: &Config, client: &reqwest::blocking::Client, l2: &str) -> Result<()> {
    let sk = match l2_key() {
        Some(k) => k,
        None => return Ok(()),
    };
    let every: u64 = env("JUICE_FEE_SWEEP_SECS", "86400").parse()?;
    let min: u128 = env("JUICE_FEE_SWEEP_MIN", "1000000").parse()?;
    let l2_fee: u128 = env("JUICE_L2_FEE", "400").parse()?;
    let (last, last_try) = {
        let s = shared.lock().unwrap();
        (s.meta_u64("last_fee_sweep_secs", 0)?, s.meta_u64("last_fee_sweep_try", 0)?)
    };
    if now_secs() < last.saturating_add(every) || now_secs() < last_try.saturating_add(15) {
        return Ok(());
    }
    let producer = address_of(&sk, config.is_mainnet()).to_string();
    let (balance, nonce) = account(client, l2, &producer)?;
    let amount = match sweep_amount(now_secs(), last, every, balance, min, l2_fee) {
        Some(a) => a,
        None => {
            // below threshold (or just swept): done for this period
            let s = shared.lock().unwrap();
            s.set_meta("last_fee_sweep_secs", now_secs())?;
            s.set_meta("fee_sweep_tries", 0)?;
            return Ok(());
        }
    };
    let tries = shared.lock().unwrap().meta_u64("fee_sweep_tries", 0)?;
    if tries >= 40 {
        error!("JUICE-ALERT fee sweep could not land after 40 tries; next attempt next period"; "producer" => &producer);
        let s = shared.lock().unwrap();
        s.set_meta("last_fee_sweep_secs", now_secs())?;
        s.set_meta("fee_sweep_tries", 0)?;
        return Ok(());
    }
    let mut cfg = config.burnchain.clone();
    cfg.chain_id = config.node.chain_id;
    cfg.contract_identifier = boot_code_id("subnet", config.is_mainnet());
    let builder = DirectCommitter { config: cfg };
    let producer_p = PrincipalData::parse(&producer).map_err(|e| e.to_string())?;
    let tx = builder
        .make_bridge_call(&sk, miner_tx_nonce(nonce), l2_fee as u64, "stx-withdraw?", vec![Value::UInt(amount), Value::Principal(producer_p)])
        .map_err(|e| format!("{:?}", e))?;
    {
        let s = shared.lock().unwrap();
        s.set_meta("last_fee_sweep_try", now_secs())?;
        s.set_meta("fee_sweep_tries", tries + 1)?;
    }
    let r = client
        .post(format!("{}/v2/transactions", l2))
        .header("content-type", "application/octet-stream")
        .body(tx.serialize_to_vec())
        .send()?;
    info!("Juice fee sweep submitted on L2"; "amount" => amount, "status" => r.status().as_u16(), "txid" => %tx.txid());
    Ok(())
}

#[derive(Clone, Serialize, Deserialize)]
struct Forward {
    txid: String,
    raw: String,
    nonce: u64,
    amount: String,
}

/// Forward claimed fee withdrawals (sender = producer) from the producer's L1
/// address to the treasury. Signed bytes stored before broadcast; done once the
/// L1 nonce passed them.
fn forward_tick(shared: &Arc<Mutex<Store>>, config: &Config, client: &reqwest::blocking::Client, l1: &str, mainnet: bool) -> Result<()> {
    let sk = match l2_key() {
        Some(k) => k,
        None => return Ok(()),
    };
    let producer = address_of(&sk, mainnet).to_string();
    let rows: Vec<(String, String, String, Option<String>)> = {
        let s = shared.lock().unwrap();
        let mut st = s.db.prepare("SELECT key,amount,state,forward FROM claims WHERE sender=?1 AND state IN ('claimed','forwarding') ORDER BY height LIMIT 3")?;
        let v = st
            .query_map([&producer], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)))?
            .collect::<std::result::Result<Vec<_>, _>>()?;
        v
    };
    if rows.is_empty() {
        return Ok(());
    }
    let (l1_balance, l1_nonce) = account(client, l1, &producer)?;
    for (key, amount, state, fwd) in rows {
        if state == "forwarding" {
            let f: Forward = serde_json::from_str(fwd.as_deref().unwrap_or("{}"))?;
            if l1_nonce > f.nonce {
                set_state(&shared.lock().unwrap(), &key, "forwarded", None)?;
                info!("Juice fee forward confirmed"; "claim" => &key, "amount" => &f.amount, "txid" => &f.txid);
            } else {
                let _ = client
                    .post(format!("{}/v2/transactions", l1))
                    .header("content-type", "application/octet-stream")
                    .body(hex_bytes(&f.raw)?)
                    .send();
            }
            return Ok(()); // one forward in flight per producer nonce
        }
        let treasury = PrincipalData::parse(&env("JUICE_TREASURY", "SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22")).map_err(|e| e.to_string())?;
        let l1_fee: u128 = env("JUICE_FORWARD_FEE", "10000").parse()?;
        let send = match forward_amount(amount.parse().unwrap_or(0), l1_balance, l1_fee) {
            Some(a) => a,
            None => {
                warn!("Juice fee forward: balance too small to forward"; "claim" => &key);
                set_state(&shared.lock().unwrap(), &key, "forwarded", None)?;
                continue;
            }
        };
        let mut cfg = config.burnchain.clone();
        cfg.chain_id = if mainnet { 1 } else { 0x80000000 };
        let builder = DirectCommitter { config: cfg };
        let tx = builder.make_stx_transfer(&sk, l1_nonce, l1_fee as u64, treasury, send as u64).map_err(|e| format!("{:?}", e))?;
        let f = Forward { txid: tx.txid().to_string(), raw: to_hex(&tx.serialize_to_vec()), nonce: l1_nonce, amount: send.to_string() };
        shared.lock().unwrap().db.execute(
            "UPDATE claims SET state='forwarding', forward=?2 WHERE key=?1",
            params![key, serde_json::to_string(&f)?],
        )?;
        let _ = client
            .post(format!("{}/v2/transactions", l1))
            .header("content-type", "application/octet-stream")
            .body(tx.serialize_to_vec())
            .send();
        info!("Juice fee forward signed"; "claim" => &key, "amount" => send, "txid" => &f.txid);
        return Ok(());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claim_decision_covers_every_state() {
        assert_eq!(claim_step(false, None, 6, 100, false, false), Step::NotCommitted);
        assert_eq!(claim_step(true, None, 6, 100, false, false), Step::NotCommitted);
        assert_eq!(claim_step(true, Some(98), 6, 100, false, false), Step::InWindow { ready_at: 104 });
        assert_eq!(claim_step(true, Some(94), 6, 100, false, false), Step::Ready);
        assert_eq!(claim_step(true, Some(94), 6, 100, true, false), Step::Spent);
        assert_eq!(claim_step(true, Some(94), 6, 100, false, true), Step::Revoked);
        // spent wins over everything (never pay twice)
        assert_eq!(claim_step(false, None, 6, 100, true, true), Step::Spent);
    }
    #[test]
    fn daily_cap_rules() {
        assert_eq!(cap_check(None, 0, 1), Cap::NoCap);
        assert_eq!(cap_check(Some(10), 5, 5), Cap::Ok);
        assert_eq!(cap_check(Some(10), 5, 6), Cap::Exceeded);
        assert_eq!(cap_check(Some(10), u128::MAX, 1), Cap::Exceeded);
    }
    #[test]
    fn miner_tx_skips_staged_and_next_coinbase() {
        // tip nonce N: staged block's coinbase = N, next block's coinbase = N + 1
        let n = 20732;
        let staged_coinbase = n;
        let next_coinbase = n + 1;
        let t = miner_tx_nonce(n);
        assert!(t != staged_coinbase && t != next_coinbase);
        // and it is exactly the first nonce after the next coinbase (no gap)
        assert_eq!(t, next_coinbase + 1);
    }

    #[test]
    fn outbox_done_only_after_nonce_passed() {
        assert_eq!(decide_outbox(7, 7, true), None); // still ours in flight
        assert_eq!(decide_outbox(8, 7, true), Some(true)); // mined, paid
        assert_eq!(decide_outbox(8, 7, false), Some(false)); // mined, aborted
    }
    #[test]
    fn fee_sweep_threshold_and_cadence() {
        let day = 86_400;
        assert_eq!(sweep_amount(1_000, 0, day, 5_000_000, 1_000_000, 400), None); // not due yet
        assert_eq!(sweep_amount(day, 0, day, 999_999, 1_000_000, 400), None); // below min
        assert_eq!(sweep_amount(day, 0, day, 1_000_000, 1_000_000, 400), Some(999_600));
        assert_eq!(sweep_amount(day + 5, 0, day, 400, 0, 400), None); // can't pay the fee
    }
    #[test]
    fn forward_amount_keeps_the_fee() {
        assert_eq!(forward_amount(1_000_000, 2_000_000, 10_000), Some(990_000));
        assert_eq!(forward_amount(1_000_000, 500_000, 10_000), Some(490_000));
        assert_eq!(forward_amount(5_000, 5_000, 10_000), None);
    }
    fn store() -> Store {
        let p = std::env::temp_dir().join(format!("juice-claims-{}.sqlite", rand::random::<u64>()));
        Store::open(
            &p,
            super::super::store::Policy {
                contract: "SP000000000000000000002Q6VF78.bridge".into(),
                l2_mainnet: true,
                l2_chain_id: 0x55005500,
                confirmations: 0,
                start_height: 99,
                start_hash: "09".repeat(32),
            },
        )
        .unwrap()
    }
    #[test]
    fn claims_are_tracked_once_and_never_reset() {
        let s = store();
        let c = Claim { key: claim_key(5, "SP1", 0), height: 5, sender: "SP1".into(), wid: 0, amount: 100, kind: "stx".into(), asset_l2: None, asset_l1: None };
        assert_eq!(track(&s, &[c.clone(), c.clone()]).unwrap(), 1);
        set_state(&s, &c.key, "claimed", Some("ab")).unwrap();
        assert_eq!(track(&s, &[c.clone()]).unwrap(), 0);
        assert_eq!(state_of(&s, &c.key).unwrap().as_deref(), Some("claimed"));
        assert!(due(&s, now_secs(), 5).unwrap().is_empty());
    }
    #[test]
    fn retry_backs_off_and_counts() {
        let s = store();
        let c = Claim { key: claim_key(6, "SP2", 1), height: 6, sender: "SP2".into(), wid: 1, amount: 1, kind: "stx".into(), asset_l2: None, asset_l1: None };
        track(&s, &[c.clone()]).unwrap();
        assert_eq!(due(&s, now_secs(), 5).unwrap().len(), 1);
        assert_eq!(retry_later(&s, &c.key, 600, "test").unwrap(), 1);
        assert!(due(&s, now_secs(), 5).unwrap().is_empty());
        assert_eq!(due(&s, now_secs() + 601, 5).unwrap().len(), 1);
    }

    const L2: &str = "SPXZZE18W5CB42N8V353MNYT6Z62DVN2T1R2Z55B.sbtc-l2";
    const L1: &str = "SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token";
    const ME: &str = "SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T";

    fn ft(l2: Option<&str>, l1: Option<&str>) -> Claim {
        Claim { key: claim_key(9, ME, 2), height: 9, sender: ME.into(), wid: 2, amount: 50_000, kind: "ft".into(), asset_l2: l2.map(|s| s.into()), asset_l1: l1.map(|s| s.into()) }
    }

    #[test]
    fn ft_withdrawals_are_claimable_only_with_a_mapped_l1_token() {
        assert!(claimable("stx", &None, &None));
        assert!(claimable("ft", &Some(L2.into()), &Some(L1.into())));
        assert!(!claimable("ft", &Some(L2.into()), &None), "unmapped FT: never claimed");
        assert!(!claimable("ft", &None, &Some(L1.into())));
        assert!(!claimable("nft", &Some(L2.into()), &Some(L1.into())), "NFT: TODO");
    }

    #[test]
    fn ft_proof_path_uses_the_l2_token() {
        assert_eq!(proof_path(&ft(Some(L2), Some(L1))).unwrap(), format!("/v2/withdrawal/ft/9/{}/2/SPXZZE18W5CB42N8V353MNYT6Z62DVN2T1R2Z55B/sbtc-l2/50000", ME));
        assert!(proof_path(&ft(None, Some(L1))).is_err());
    }

    #[test]
    fn ft_claim_pays_with_the_mapped_l1_token_never_the_l2_one() {
        let me = PrincipalData::parse(ME).unwrap();
        let (f, args) = claim_call(&ft(Some(L2), Some(L1)), me.clone(), Value::UInt(1), Value::UInt(2), Value::UInt(3)).unwrap();
        assert_eq!(f, "withdraw-ft-asset");
        assert_eq!(args.len(), 10);
        assert_eq!(args[0], Value::Principal(PrincipalData::parse(L1).unwrap()));
        assert_ne!(args[0], Value::Principal(PrincipalData::parse(L2).unwrap()));
        assert_eq!(args[1], Value::UInt(50_000));
        assert_eq!(args[2], Value::Principal(me.clone()));
        assert_eq!(args[3], Value::UInt(2));
        assert_eq!(args[4], Value::UInt(9));
        assert_eq!(args[5], Value::none());
        assert_eq!(args[6], Value::none());
        assert!(claim_call(&ft(Some(L2), Some(ME)), me.clone(), Value::UInt(1), Value::UInt(2), Value::UInt(3)).is_err(), "L1 token must be a contract");
        let (f, args) = claim_call(&Claim { kind: "stx".into(), asset_l2: None, asset_l1: None, ..ft(None, None) }, me, Value::UInt(1), Value::UInt(2), Value::UInt(3)).unwrap();
        assert_eq!((f, args.len()), ("withdraw-stx", 7));
    }

    #[test]
    fn ft_claims_track_and_reload_their_assets() {
        let s = store();
        let c = ft(Some(L2), Some(L1));
        assert_eq!(track(&s, &[c.clone()]).unwrap(), 1);
        assert_eq!(track(&s, &[c.clone()]).unwrap(), 0, "never reset");
        let due = due(&s, u64::MAX / 2, 10).unwrap();
        assert_eq!(due, vec![c]);
    }
}
