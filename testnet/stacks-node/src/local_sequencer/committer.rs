//! One durable nonce owner. Never discard signed bytes after a failed broadcast.
//! Batched settlement (juice-net-bridge-v2): one `commit-batch` covers an L2
//! range with one batch root, posted only when the range has withdrawals, at
//! most once per Bitcoin burn block / Stacks tenure (JUICE_COMMIT_EVERY_BURN_BLOCKS,
//! default 1), or as a heartbeat after JUICE_HEARTBEAT_SECS (default 6 h).
//! Empty ranges are never posted otherwise.
use super::{
    batch::{self, Cadence},
    claimer, state,
    store::{Batch, Result, Store},
};
use crate::{
    burnchains::commitment::{l1_addr_from_signer, DirectCommitter},
    operations::BurnchainOpSigner,
    Config,
};
use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use stacks::chainstate::stacks::StacksPrivateKey;
use stacks::codec::StacksMessageCodec;
use stacks::net::ExtendedStacksHeader;
use stacks::types::chainstate::{BlockHeaderHash, BurnchainHeaderHash};
use stacks::util::hash::{hex_bytes, to_hex, Sha512Trunc256Sum};
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};
use std::time::Duration;
/// The L1 miner key's single in-flight tx (batch commit or auto-claim).
#[derive(Clone, Serialize, Deserialize)]
pub struct Outbox {
    pub batch_id: u64,
    pub txid: String,
    pub raw: String,
    pub nonce: u64,
    pub fee: u64,
    /// "" (older rows) / "batch" = commit-batch, "claim" = auto-claim withdraw-stx.
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub claim: Option<String>,
    #[serde(default)]
    pub leaf: Option<String>,
    /// The Stacks block a batch targets (id-header-hash at that height).
    /// Absent in outboxes written before reorg safety, and for claims.
    #[serde(default)]
    pub target_height: Option<u64>,
    #[serde(default)]
    pub target_hash: Option<String>,
}

/// What to do with a signed, unconfirmed batch in the outbox.
#[derive(Clone, Debug, PartialEq)]
pub enum OutboxAction {
    /// Still pending: (re)broadcast the identical signed bytes.
    Rebroadcast,
    /// The bridge already holds this range: wait for the receipt at depth.
    Landed,
    /// Our nonce was consumed but the bridge never recorded the range (the tx
    /// aborted, e.g. its target block was orphaned): post a fresh batch.
    Dropped,
    /// Not mined yet, but its target block is no longer canonical, so it can
    /// only abort: replace it (same nonce, higher fee, current target).
    Replace,
}

/// Pure decision for the outbox, from L1 facts. `account_nonce` is the next
/// nonce of the committer account at the L1 tip; `bridge_last_l2_to` is the
/// bridge's `last-l2-to`; `target_canonical` is None when unknown.
pub fn outbox_action(
    outbox_nonce: u64,
    batch_l2_to: u64,
    account_nonce: u64,
    bridge_last_l2_to: u64,
    target_canonical: Option<bool>,
) -> OutboxAction {
    if bridge_last_l2_to >= batch_l2_to {
        OutboxAction::Landed
    } else if account_nonce > outbox_nonce {
        OutboxAction::Dropped
    } else if target_canonical == Some(false) {
        OutboxAction::Replace
    } else {
        OutboxAction::Rebroadcast
    }
}

/// The bridge's `last-l2-to` from `get-juice-config`, via the configured L1 RPC.
fn bridge_last_l2_to(client: &reqwest::blocking::Client, l1: &str, bridge: &str) -> Result<u64> {
    let (address, name) = bridge.split_once('.').ok_or("Bad bridge principal")?;
    let r: serde_json::Value = client
        .post(format!(
            "{}/v2/contracts/call-read/{}/{}/get-juice-config",
            l1, address, name
        ))
        .json(&serde_json::json!({ "sender": address, "arguments": [] }))
        .send()?
        .error_for_status()?
        .json()?;
    if r.get("okay").and_then(|v| v.as_bool()) != Some(true) {
        return Err("get-juice-config read failed".into());
    }
    let hex = r.get("result").and_then(|v| v.as_str()).ok_or("No result")?;
    let v = stacks::vm::Value::try_deserialize_hex_untyped(hex)?;
    match v {
        stacks::vm::Value::Tuple(t) => match t.data_map.get("last-l2-to") {
            Some(stacks::vm::Value::UInt(n)) => Ok(u64::try_from(*n)?),
            _ => Err("get-juice-config has no last-l2-to".into()),
        },
        _ => Err("get-juice-config is not a tuple".into()),
    }
}
fn env(name: &str, default: &str) -> String {
    std::env::var(name).unwrap_or(default.into())
}
// The bridge resolves get-stacks-block-info? id-header-hash at this height.
// Never confuse Stacks height with burn height, nor sign against a current/future
// RPC tip (including when the RPC is lagging behind the observer).
fn require_past_stacks_target(height: u64, info: &serde_json::Value) -> Result<()> {
    let tip = info
        .get("stacks_tip_height")
        .and_then(|v| v.as_u64())
        .ok_or("L1 RPC omitted stacks_tip_height; refusing to sign")?;
    if height >= tip {
        return Err(
            "L1 commit target must precede the RPC Stacks tip; waiting for catch-up".into(),
        );
    }
    Ok(())
}
fn now_secs() -> u64 {
    stacks::util::get_epoch_time_secs()
}

/// Canonical L2 headers for heights [from, to], walking back from the L2 tip.
/// Returns (height, block hash, withdrawal root) ascending. No staged or
/// unvalidated root is ever signed: every entry comes from canonical headers,
/// and the block at `to` must be the durable proposal at `to`.
fn canonical_range(
    client: &reqwest::blocking::Client,
    l2: &str,
    from: u64,
    to: u64,
    expected_to_hash: &str,
) -> Result<Vec<(u64, String, String)>> {
    let mut tip = String::new();
    let mut got: Vec<(u64, String, String)> = Vec::new();
    let max_pages = (to.saturating_sub(from) / 100) + 50;
    for _ in 0..max_pages {
        let url = format!(
            "{}/v2/headers/100{}",
            l2,
            if tip.is_empty() {
                String::new()
            } else {
                format!("?tip={}", tip)
            }
        );
        let headers: Vec<ExtendedStacksHeader> =
            client.get(url).send()?.error_for_status()?.json()?;
        if headers.is_empty() {
            break;
        }
        for h in &headers {
            let height = h.header.total_work.work;
            if height >= from && height <= to {
                got.push((
                    height,
                    h.header.block_hash().to_string(),
                    h.header.withdrawal_merkle_root.to_string(),
                ));
            }
        }
        let lowest = headers.last().unwrap().header.total_work.work;
        if lowest <= from {
            got.sort_by_key(|e| e.0);
            got.dedup_by_key(|e| e.0);
            let contiguous = got.len() as u64 == to - from + 1
                && got.first().map(|e| e.0) == Some(from)
                && got.last().map(|e| e.0) == Some(to);
            if !contiguous {
                return Err("L2 headers do not cover the batch range; retry".into());
            }
            if got.last().unwrap().1 != expected_to_hash {
                return Err("L2 tip of the batch is not the durable proposal; waiting".into());
            }
            return Ok(got);
        }
        tip = headers.last().unwrap().parent_block_id.to_string();
    }
    Err("L2 header walk exceeded its bound; lower JUICE_MAX_BATCH_BLOCKS or reconcile".into())
}

/// What the next batch covers: (from, to) with to = the highest accepted L2
/// block, capped at JUICE_MAX_BATCH_BLOCKS per batch.
fn pending_range(s: &Store) -> Result<(u64, u64)> {
    let from = s.settled_to()? + 1;
    let max: u64 = env("JUICE_MAX_BATCH_BLOCKS", "50000").parse()?;
    let tip = s.slotted_tip()?;
    Ok((from, tip.min(from.saturating_add(max).saturating_sub(1))))
}

fn tick(
    shared: &Arc<std::sync::Mutex<Store>>,
    config: &Config,
    client: &reqwest::blocking::Client,
    l1: &str,
    l2: &str,
    signer: &mut BurnchainOpSigner,
    mainnet: bool,
    cadence: &Cadence,
) -> Result<()> {
    let old: Option<String> = {
        let s = shared.lock().unwrap();
        s.healthy()?;
        if s.meta_u64("last_post_secs", u64::MAX)? == u64::MAX {
            // First start: heartbeat timer starts now, not at the epoch.
            s.set_meta("last_post_secs", now_secs())?;
        }
        s.db.query_row("SELECT body FROM outbox WHERE id=1", [], |r| r.get(0))
            .optional()?
    };
    let pending = if let Some(old) = old {
        let p: Outbox = serde_json::from_str(&old)?;
        if p.kind == "claim" {
            // Claims: spent -> claimed, nonce consumed without paying -> retry
            // later (also covers a claim aborted because its batch was orphaned),
            // else rebroadcast identical bytes.
            let miner = l1_addr_from_signer(mainnet, signer).to_string();
            match claimer::check_claim_outbox(shared, config, client, l1, &miner, &p)? {
                claimer::OutboxCheck::Done => return Ok(()),
                claimer::OutboxCheck::Rebroadcast => p,
            }
        } else {
        let (batch_l2_to, target_canonical) = {
            let s = shared.lock().unwrap();
            if s.batch_confirmed(p.batch_id)? {
                s.db.execute("DELETE FROM outbox WHERE id=1", [])?;
                return Ok(());
            }
            let l2_to: u64 =
                s.db.query_row("SELECT l2_to FROM batches WHERE id=?1", [p.batch_id], |r| r.get(0))?;
            let canonical = match (p.target_height, &p.target_hash) {
                (Some(h), Some(hash)) => {
                    let stored: Option<String> = s
                        .db
                        .query_row("SELECT hash FROM l1 WHERE height=?1", [h], |r| r.get(0))
                        .optional()?;
                    // Unknown when the journal no longer holds that height.
                    stored.map(|x| &x == hash)
                }
                _ => None,
            };
            (l2_to, canonical)
        };
        let address = l1_addr_from_signer(mainnet, signer);
        let account: serde_json::Value = client
            .get(format!("{}/v2/accounts/{}?proof=0", l1, address))
            .send()?
            .error_for_status()?
            .json()?;
        let account_nonce = account
            .get("nonce")
            .and_then(|v| v.as_u64())
            .ok_or("Missing account nonce")?;
        let landed_to = bridge_last_l2_to(
            client,
            l1,
            &config.burnchain.contract_identifier.to_string(),
        )?;
        match outbox_action(p.nonce, batch_l2_to, account_nonce, landed_to, target_canonical) {
            OutboxAction::Rebroadcast => p,
            OutboxAction::Landed => return Ok(()),
            action => {
                let s = shared.lock().unwrap();
                let dbtx = s.db.unchecked_transaction()?;
                dbtx.execute("UPDATE batches SET status=2 WHERE id=?1 AND confirmed=0", [p.batch_id])?;
                dbtx.execute("DELETE FROM outbox WHERE id=1", [])?;
                if action == OutboxAction::Replace {
                    // Same nonce must be replaced by a strictly higher fee.
                    dbtx.execute(
                        "INSERT OR REPLACE INTO meta VALUES ('rbf_min_fee',?1)",
                        [(p.fee + p.fee / 4 + 1).to_string()],
                    )?;
                }
                dbtx.commit()?;
                super::store::alert(&format!(
                    "batch {} ({:?}) for L2 up to {}: {}; reposting against the current L1 target",
                    p.batch_id,
                    action,
                    batch_l2_to,
                    if action == OutboxAction::Dropped {
                        "nonce consumed without the bridge recording the range"
                    } else {
                        "its target Stacks block was orphaned before it was mined"
                    }
                ));
                return Ok(());
            }
        }
        }
    } else {
        match build_batch(shared, config, client, l1, l2, signer, mainnet, cadence)? {
            Some(p) => p,
            // No batch due: the same nonce owner may auto-claim instead.
            None => match claimer::claim_tick(shared, config, client, l1, l2, signer.get_sk(), mainnet)? {
                Some(p) => p,
                None => return Ok(()),
            },
        }
    };
    broadcast(shared, client, l1, pending)
}

/// The batch path: Some(signed, fsynced outbox) when a batch is due.
fn build_batch(
    shared: &Arc<std::sync::Mutex<Store>>,
    config: &Config,
    client: &reqwest::blocking::Client,
    l1: &str,
    l2: &str,
    signer: &mut BurnchainOpSigner,
    mainnet: bool,
    cadence: &Cadence,
) -> Result<Option<Outbox>> {
    {
        let (from, to, has_withdrawals, released, last_burn, last_secs, to_hash, target_hash) = {
            let s = shared.lock().unwrap();
            s.healthy()?;
            let (from, to) = pending_range(&s)?;
            let has_withdrawals = from <= to && s.has_withdrawals(from, to)?;
            let released = s.released()?;
            let last_burn = match s.meta_u64("last_post_burn", u64::MAX)? {
                u64::MAX => None,
                b => Some(b),
            };
            let last_secs = s.meta_u64("last_post_secs", now_secs())?;
            let to_hash = if from <= to {
                s.proposal_at(to)?.map(|c| c.hash)
            } else {
                None
            };
            // Stored from observer NewBlock.index_block_hash at NewBlock.block_height:
            // Nakamoto id-header-hash and STACKS height, never Bitcoin/burn height.
            let target_hash: Option<String> = s
                .db
                .query_row("SELECT hash FROM l1 WHERE height=?1", [released], |r| r.get(0))
                .optional()?;
            (from, to, has_withdrawals, released, last_burn, last_secs, to_hash, target_hash)
        };
        // Nothing to post and no heartbeat due: no network call at all.
        if from > to || (!has_withdrawals && now_secs() < last_secs.saturating_add(cadence.heartbeat_secs)) {
            return Ok(None);
        }
        let info: serde_json::Value = client
            .get(format!("{}/v2/info", l1))
            .send()?
            .error_for_status()?
            .json()?;
        let burn_height = info
            .get("burn_block_height")
            .and_then(|v| v.as_u64())
            .ok_or("L1 RPC omitted burn_block_height")?;
        let reason = match batch::should_post(
            cadence,
            from <= to,
            has_withdrawals,
            burn_height,
            last_burn,
            now_secs(),
            last_secs,
        ) {
            Some(r) => r,
            None => return Ok(None),
        };
        let (to_hash, target_hash) = match (to_hash, target_hash) {
            (Some(a), Some(b)) => (a, b),
            _ => return Ok(None),
        };
        let blocks = canonical_range(client, l2, from, to, &to_hash)?;
        let bottom: Vec<(u64, String)> = blocks
            .iter()
            .filter(|(_, _, r)| !batch::is_empty_root_hex(r))
            .map(|(h, _, r)| (*h, r.clone()))
            .collect();
        let hashes = bottom
            .iter()
            .map(|(_, r)| Sha512Trunc256Sum::from_hex(r))
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let root = batch::root(&hashes);
        let expected = if mainnet { 1 } else { 0x80000000u64 };
        if info.get("network_id").and_then(|v| v.as_u64()) != Some(expected) {
            return Err("L1 RPC network does not match configured signing network".into());
        }
        require_past_stacks_target(released, &info)?;
        let address = l1_addr_from_signer(mainnet, signer);
        let account: serde_json::Value = client
            .get(format!("{}/v2/accounts/{}?proof=0", l1, address))
            .send()?
            .error_for_status()?
            .json()?;
        let nonce = account
            .get("nonce")
            .and_then(|v| v.as_u64())
            .ok_or("Missing account nonce")?;
        let mut burn = config.burnchain.clone();
        burn.chain_id = expected as u32;
        let builder = DirectCommitter { config: burn };
        let build = |fee| {
            builder
                .make_batch_contract_call(
                    signer.get_sk(),
                    nonce,
                    fee,
                    from,
                    to,
                    BlockHeaderHash::from_hex(&to_hash).unwrap(),
                    BurnchainHeaderHash::from_hex(&target_hash).unwrap(),
                    released,
                    root.clone(),
                )
                .map_err(|e| e.to_string())
        };
        let draft = build(3000)?;
        let size = draft.serialize_to_vec().len() as u64;
        let minimum = env("JUICE_L1_FEE_FLOOR", "10000").parse::<u64>()?.max(size);
        let maximum = env("JUICE_L1_FEE_CAP", "100000").parse::<u64>()?;
        let estimate=client.post(format!("{}/v2/fees/transaction",l1)).json(&serde_json::json!({"transaction_payload":format!("0x{}",to_hex(&draft.payload.serialize_to_vec())),"estimated_len":size})).send();
        let estimated = estimate
            .ok()
            .and_then(|r| r.error_for_status().ok())
            .and_then(|r| r.json::<serde_json::Value>().ok())
            .and_then(|j| {
                j.get("estimations")
                    .and_then(|v| v.get(1))
                    .and_then(|v| v.get("fee"))
                    .and_then(|v| v.as_u64())
            });
        let rbf_min = {
            let s = shared.lock().unwrap();
            s.meta_u64("rbf_min_fee", 0)?
        };
        let fee = minimum.max(estimated.unwrap_or(minimum)).max(rbf_min);
        if fee > maximum {
            return Err("L1 fee estimate exceeds configured cap".into());
        }
        let tx = build(fee)?;
        let mut s = shared.lock().unwrap();
        s.healthy()?;
        // batch + signed bytes + cadence marks fsync together BEFORE network I/O.
        // A crash after sending only replays the same tx/nonce.
        let dbtx = s.db.transaction()?;
        let batch_id = Store::insert_batch(
            &dbtx,
            &Batch {
                id: 0,
                l2_from: from,
                l2_to: to,
                tip: to_hash.clone(),
                root: root.to_string(),
                bottom,
            },
        )?;
        let p = Outbox {
            batch_id,
            txid: tx.txid().to_string(),
            raw: to_hex(&tx.serialize_to_vec()),
            nonce,
            fee,
            kind: "batch".into(),
            claim: None,
            leaf: None,
            target_height: Some(released),
            target_hash: Some(target_hash.clone()),
        };
        dbtx.execute("DELETE FROM meta WHERE k='rbf_min_fee'", [])?;
        dbtx.execute(
            "INSERT INTO outbox VALUES (1,?1)",
            [serde_json::to_string(&p)?],
        )?;
        dbtx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('last_post_burn',?1)",
            [burn_height.to_string()],
        )?;
        dbtx.execute(
            "INSERT OR REPLACE INTO meta VALUES ('last_post_secs',?1)",
            [now_secs().to_string()],
        )?;
        dbtx.commit()?;
        info!("Juice net batch signed";
              "reason" => ?reason, "l2_from" => from, "l2_to" => to,
              "withdrawal_blocks" => hashes.len(), "fee" => fee);
        Ok(Some(p))
    }
}

fn broadcast(
    shared: &Arc<std::sync::Mutex<Store>>,
    client: &reqwest::blocking::Client,
    l1: &str,
    pending: Outbox,
) -> Result<()> {
    {
        shared.lock().unwrap().healthy()?;
    }
    let response = client
        .post(format!("{}/v2/transactions", l1))
        .header("content-type", "application/octet-stream")
        .body(hex_bytes(&pending.raw)?)
        .send()?;
    if !response.status().is_success() {
        // A rejected claim must never block batches behind it.
        if pending.kind == "claim" && response.status().as_u16() == 400 {
            let body = response.text().unwrap_or_default();
            // Still ours in the mempool: keep the outbox, check again next tick.
            if body.contains("AlreadyInMempool") || body.contains("ConflictingNonceInMempool") {
                return Ok(());
            }
            claimer::drop_rejected_claim(shared, &pending, &format!("L1 rejected claim: {}", body))?;
            return Ok(());
        }
        return Err(format!(
            "L1 broadcast HTTP {}; signed outbox retained",
            response.status()
        )
        .into());
    }
    let txid: String = response.json()?;
    if txid.trim_start_matches("0x") != pending.txid {
        return Err("L1 returned a different transaction ID; outbox retained".into());
    }
    Ok(())
}
pub fn spawn(config: Config, running: Arc<AtomicBool>) {
    // No network or key read unless explicitly enabled by the operator.
    if env("JUICE_L1_BROADCAST", "0") != "1" {
        warn!("L1 committer disabled; set JUICE_L1_BROADCAST=1 only after deployment review");
        return;
    }
    let l1 = std::env::var("JUICE_L1_RPC").expect("Explicit L1 RPC required");
    let l2 = format!(
        "http://127.0.0.1:{}",
        config.node.rpc_bind.rsplit(':').next().unwrap()
    );
    let mainnet = match env("JUICE_L1_NETWORK", "testnet").as_str() {
        "mainnet" => true,
        "testnet" => false,
        _ => panic!("Invalid L1 network"),
    };
    let key_path = std::env::var("JUICE_L1_KEY_FILE").expect("L1 key file required");
    let key = std::fs::read_to_string(&key_path).expect("Cannot read mounted L1 key");
    let secret = StacksPrivateKey::from_hex(key.trim()).expect("Invalid mounted L1 key");
    let mut signer = BurnchainOpSigner::new(secret, false);
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap();
    // A source pin binds broadcasts to the reviewed bridge deployment.
    // This preflight uses ONLY the explicitly configured L1 RPC, never a fallback.
    if matches!(
        env("JUICE_SEQUENCER_PROFILE", "").as_str(),
        "fake-mainnet" | "fake-testnet"
    ) {
        let expected = std::env::var("JUICE_BRIDGE_SOURCE_SHA256")
            .expect("Run requires reviewed bridge source SHA-256");
        let principal = config.burnchain.contract_identifier.to_string();
        let (address, name) = principal.split_once('.').unwrap();
        let source: serde_json::Value = client
            .get(format!(
                "{}/v2/contracts/source/{}/{}?proof=0",
                l1, address, name
            ))
            .send()
            .expect("Bridge preflight RPC")
            .error_for_status()
            .expect("Bridge must already be deployed")
            .json()
            .expect("Bridge source response");
        let source = source
            .get("source")
            .and_then(|v| v.as_str())
            .expect("Bridge source missing");
        assert_eq!(
            stacks::util::hash::Sha256Sum::from_data(source.as_bytes()).to_string(),
            expected,
            "Bridge source pin mismatch; no signing"
        );
    }
    let poll_ms: u64 = env("JUICE_L1_POLL_MS", "5000")
        .parse()
        .expect("Invalid committer poll interval");
    assert!(
        (100..=60000).contains(&poll_ms),
        "Committer poll interval must be 100..60000 ms"
    );
    let cadence = Cadence::from_env();
    std::thread::Builder::new()
        .name("juice-l1-committer".into())
        .spawn(move || {
            while running.load(Ordering::SeqCst) {
                if let Err(e) = tick(&state(), &config, &client, &l1, &l2, &mut signer, mainnet, &cadence) {
                    warn!("L1 commit pending: {}", e);
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
            }
        })
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::super::store::{Commit, Policy, Store};
    use super::*;
    use stacks::burnchains::events::NewBlock;
    use stacks::chainstate::stacks::{
        StacksBlockHeader, StacksTransaction, TransactionPayload, TransactionVersion,
    };
    use stacks::types::chainstate::{ConsensusHash, StacksBlockId};
    use std::io::{Read, Write};
    use std::sync::Mutex;
    #[test]
    fn dropped_batch_is_reposted_once_and_a_live_one_never() {
        use super::OutboxAction::*;
        // Still pending, target fine: rebroadcast identical bytes.
        assert_eq!(outbox_action(5, 10, 5, 0, Some(true)), Rebroadcast);
        assert_eq!(outbox_action(5, 10, 5, 0, None), Rebroadcast);
        // The bridge holds the range (alive, even if its receipt isn't at depth
        // yet, or our nonce view lags): never repost.
        assert_eq!(outbox_action(5, 10, 6, 10, Some(false)), Landed);
        assert_eq!(outbox_action(5, 10, 5, 12, None), Landed);
        // Nonce consumed but the bridge never recorded it: aborted -> repost.
        assert_eq!(outbox_action(5, 10, 6, 0, Some(true)), Dropped);
        // Not mined, target orphaned by a reorg: replace (same nonce, higher fee).
        assert_eq!(outbox_action(5, 10, 5, 0, Some(false)), Replace);
    }
    #[test]
    fn current_future_or_lagging_rpc_targets_are_not_signed() {
        let info = serde_json::json!({"stacks_tip_height": 100, "burn_block_height": 999});
        assert!(require_past_stacks_target(99, &info).is_ok());
        assert!(require_past_stacks_target(100, &info).is_err());
        assert!(require_past_stacks_target(101, &info).is_err());
    }
    #[test]
    fn burn_height_or_missing_height_cannot_substitute_for_stacks_height() {
        assert!(
            require_past_stacks_target(1, &serde_json::json!({"burn_block_height": 999})).is_err()
        );
        assert!(
            require_past_stacks_target(1, &serde_json::json!({"stacks_tip_height": "100"}))
                .is_err()
        );
    }
    fn policy() -> Policy {
        Policy {
            contract: "SP000000000000000000002Q6VF78.bridge".into(),
            l2_mainnet: true,
            l2_chain_id: 0x55005500,
            confirmations: 0,
            start_height: 99,
            start_hash: "09".repeat(32),
        }
    }
    fn l1_block(height: u64) -> NewBlock {
        serde_json::from_value(serde_json::json!({
            "block_height":height, "block_time":1000, "burn_block_time":900,
            "burn_block_height":500, "block_hash":"0x02".to_owned()+&"02".repeat(31),
            "index_block_hash":"0x".to_owned()+&"01".repeat(32),
            "parent_index_block_hash":"0x".to_owned()+&"09".repeat(32), "events":[]
        }))
        .unwrap()
    }
    /// Three accepted L2 blocks: 1 and 3 empty, 2 with withdrawals.
    fn store_with_blocks(p: &std::path::Path) -> (Store, Vec<StacksBlockHeader>) {
        let mut s = Store::open(p, policy()).unwrap();
        s.ingest(l1_block(100)).unwrap();
        let mut headers = Vec::new();
        for h in 1..=3u64 {
            let mut header = StacksBlockHeader::genesis_block_header();
            header.total_work.work = h;
            header.withdrawal_merkle_root = if h == 2 {
                Sha512Trunc256Sum([0x22; 32])
            } else {
                batch::empty_root()
            };
            let c = Commit {
                height: h,
                hash: header.block_hash().to_string(),
                root: header.withdrawal_merkle_root.to_string(),
            };
            s.stage(&c).unwrap();
            s.save_slot(
                NewBlock {
                    block_height: h,
                    ..l1_block(100)
                },
                Some(&c),
            )
            .unwrap();
            headers.push(header);
        }
        (s, headers)
    }
    fn cadence() -> Cadence {
        Cadence {
            every_burn_blocks: 1,
            heartbeat_secs: 1_000_000_000,
        }
    }
    fn config() -> Config {
        let mut config=Config::from_config_file(crate::config::ConfigFile::from_str("[burnchain]\nchain = \"mockstack\"\nmode = \"subnet\"\npeer_host = \"127.0.0.1\"\ncontract_identifier = \"SP000000000000000000002Q6VF78.bridge\"\n"));
        config.node.rpc_bind = "127.0.0.1:9".into();
        config
    }
    #[test]
    fn empty_ranges_are_not_posted_before_the_heartbeat() {
        let p = std::env::temp_dir().join(format!("juice-batch-{}.sqlite", rand::random::<u64>()));
        let mut s = Store::open(&p, policy()).unwrap();
        s.ingest(l1_block(100)).unwrap();
        let c = Commit {
            height: 1,
            hash: "ab".repeat(32),
            root: batch::empty_root().to_string(),
        };
        s.stage(&c).unwrap();
        s.save_slot(NewBlock { block_height: 1, ..l1_block(100) }, Some(&c)).unwrap();
        let shared = Arc::new(Mutex::new(s));
        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(2)).build().unwrap();
        let mut signer = BurnchainOpSigner::new(StacksPrivateKey::random(), false);
        // A closed port: any network call would error. None happens.
        let dead = "http://127.0.0.1:9";
        tick(&shared, &config(), &client, dead, dead, &mut signer, true, &cadence()).unwrap();
        assert!(shared.lock().unwrap().db.query_row("SELECT COUNT(*) FROM outbox", [], |r| r.get::<_, i64>(0)).unwrap() == 0);
    }
    #[test]
    fn batch_over_a_range_reuses_identical_signed_bytes_after_a_lost_ack() {
        let p = std::env::temp_dir().join(format!("juice-batch-{}.sqlite", rand::random::<u64>()));
        let (s, headers) = store_with_blocks(&p);
        let shared = Arc::new(Mutex::new(s));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let broadcasts = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let captured = broadcasts.clone();
        let ext: Vec<ExtendedStacksHeader> = headers
            .iter()
            .rev()
            .map(|h| ExtendedStacksHeader {
                consensus_hash: ConsensusHash([0; 20]),
                header: h.clone(),
                parent_block_id: StacksBlockId([0; 32]),
            })
            .collect();
        let body_headers = serde_json::to_string(&ext).unwrap();
        // get-juice-config with last-l2-to = 0: the batch hasn't landed.
        let config_hex = stacks::vm::Value::Tuple(
            stacks::vm::types::TupleData::from_data(vec![(
                "last-l2-to".try_into().unwrap(),
                stacks::vm::Value::UInt(0),
            )])
            .unwrap(),
        )
        .serialize_to_hex()
        .unwrap();
        let server = std::thread::spawn(move || {
            // First attempt: headers, info, accounts, fees, tx (5).
            // Retry: accounts, bridge read, tx (3) — nonce unused, range not landed.
            for _ in 0..8 {
                let (mut stream, _) = listener.accept().unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
                let mut bytes = Vec::new();
                let mut buf = [0u8; 1024];
                let split = loop {
                    let n = stream.read(&mut buf).unwrap();
                    assert!(n > 0);
                    bytes.extend_from_slice(&buf[..n]);
                    if let Some(i) = bytes.windows(4).position(|w| w == b"\r\n\r\n") {
                        break i + 4;
                    }
                };
                let text = String::from_utf8_lossy(&bytes[..split]).to_string();
                let request = text.lines().next().unwrap().to_string();
                let len = text
                    .lines()
                    .find_map(|l| l.to_lowercase().strip_prefix("content-length:").map(|v| v.trim().parse::<usize>().unwrap()))
                    .unwrap_or(0);
                while bytes.len() < split + len {
                    let n = stream.read(&mut buf).unwrap();
                    bytes.extend_from_slice(&buf[..n]);
                }
                let (status, body) = if request.contains("/v2/headers/") {
                    ("200 OK", body_headers.clone())
                } else if request.contains("/v2/info") {
                    ("200 OK", "{\"network_id\":1,\"stacks_tip_height\":101,\"burn_block_height\":500}".into())
                } else if request.contains("/v2/accounts/") {
                    ("200 OK", "{\"nonce\":7}".into())
                } else if request.contains("/v2/fees/") {
                    ("200 OK", "{\"estimations\":[{\"fee\":9000},{\"fee\":12000}]}".into())
                } else if request.contains("/call-read/") {
                    ("200 OK", format!("{{\"okay\":true,\"result\":\"0x{}\"}}", config_hex))
                } else {
                    let raw = bytes[split..split + len].to_vec();
                    let tx = StacksTransaction::consensus_deserialize(&mut &raw[..]).unwrap();
                    captured.lock().unwrap().push(raw);
                    if captured.lock().unwrap().len() == 1 {
                        ("503 Unavailable", "{}".into())
                    } else {
                        ("200 OK", format!("\"0x{}\"", tx.txid()))
                    }
                };
                write!(stream,"HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",status,body.len(),body).unwrap();
            }
        });
        let client = reqwest::blocking::Client::builder().timeout(Duration::from_secs(5)).build().unwrap();
        let mut signer = BurnchainOpSigner::new(StacksPrivateKey::random(), false);
        assert!(tick(&shared, &config(), &client, &url, &url, &mut signer, true, &cadence()).is_err());
        drop(shared); // restart before the second broadcast
        let shared = Arc::new(Mutex::new(Store::open(&p, policy()).unwrap()));
        tick(&shared, &config(), &client, &url, &url, &mut signer, true, &cadence()).unwrap();
        server.join().unwrap();
        let sent = broadcasts.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
        let tx = StacksTransaction::consensus_deserialize(&mut &sent[0][..]).unwrap();
        assert_eq!(tx.version, TransactionVersion::Mainnet);
        assert_eq!(tx.chain_id, 1);
        assert!(tx.verify_origin().is_ok());
        if let TransactionPayload::ContractCall(call) = tx.payload {
            assert_eq!(call.function_name.as_str(), "commit-batch");
            assert_eq!(call.function_args.len(), 6);
            assert_eq!(call.function_args[0], stacks::vm::Value::UInt(1));
            assert_eq!(call.function_args[1], stacks::vm::Value::UInt(3));
            assert_eq!(
                call.function_args[2],
                stacks::vm::Value::buff_from(headers[2].block_hash().as_bytes().to_vec()).unwrap()
            );
            assert_eq!(call.function_args[3], stacks::vm::Value::buff_from(vec![1; 32]).unwrap());
            assert_eq!(call.function_args[4], stacks::vm::Value::UInt(100));
            // only block 2 has withdrawals: lone block -> batch root = its root
            assert_eq!(call.function_args[5], stacks::vm::Value::buff_from(vec![0x22; 32]).unwrap());
        } else {
            panic!("wrong payload");
        }
        // HTTP success is not settlement: the batch stays unconfirmed.
        let s = shared.lock().unwrap();
        assert!(!s.batch_confirmed(1).unwrap());
        assert_eq!(s.settled_to().unwrap(), 0);
    }
}
