//! One durable nonce owner. Never discard signed bytes after a failed broadcast.
//! Every root is committed separately: Hiro's five-argument ABI has no batch.
use super::{
    state,
    store::{Commit, Result},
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
#[derive(Clone, Serialize, Deserialize)]
struct Outbox {
    commit: Commit,
    txid: String,
    raw: String,
    nonce: u64,
    fee: u64,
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

/// Walk canonical L2 headers, including after a crash before an event callback.
/// No proposed/unvalidated root is ever signed merely because it was staged.
fn canonical(client: &reqwest::blocking::Client, l2: &str, c: &Commit) -> Result<bool> {
    let mut tip = String::new();
    for _ in 0..20 {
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
            return Ok(false);
        }
        for h in &headers {
            if h.header.total_work.work == c.height {
                return Ok(h.header.block_hash().to_string() == c.hash
                    && h.header.withdrawal_merkle_root.to_string() == c.root);
            }
        }
        tip = headers.last().unwrap().parent_block_id.to_string();
    }
    Err("L2 header recovery exceeded 2000 blocks; stop and reconcile backlog".into())
}
fn tick(
    shared: &Arc<std::sync::Mutex<super::store::Store>>,
    config: &Config,
    client: &reqwest::blocking::Client,
    l1: &str,
    l2: &str,
    signer: &mut BurnchainOpSigner,
    mainnet: bool,
) -> Result<()> {
    let old: Option<String> = {
        let s = shared.lock().unwrap();
        s.healthy()?;
        s.db.query_row("SELECT body FROM outbox WHERE id=1", [], |r| r.get(0))
            .optional()?
    };
    let pending = if let Some(old) = old {
        let p: Outbox = serde_json::from_str(&old)?;
        let s = shared.lock().unwrap();
        let done: bool = s.db.query_row(
            "SELECT confirmed FROM proposals WHERE hash=?1",
            [&p.commit.hash],
            |r| r.get(0),
        )?;
        if done {
            s.db.execute("DELETE FROM outbox WHERE id=1", [])?;
            return Ok(());
        }
        p
    } else {
        let (commit, target_height, target_hash) = {
            let s = shared.lock().unwrap();
            s.healthy()?;
            let c = match s.next_commit()? {
                Some(c) => c,
                None => return Ok(()),
            };
            let h = s.released()?;
            // Stored from observer NewBlock.index_block_hash at NewBlock.block_height:
            // Nakamoto id-header-hash and STACKS height, never Bitcoin/burn height
            // or the bare header hash. Both values come from the same released row.
            // Do not target an unconfirmed L1 fork or the startup checkpoint.
            let hash: Option<String> =
                s.db.query_row("SELECT hash FROM l1 WHERE height=?1", [h], |r| r.get(0))
                    .optional()?;
            match hash {
                Some(hash) => (c, h, hash),
                None => return Ok(()),
            }
        };
        if !canonical(client, l2, &commit)? {
            return Ok(());
        }
        let info: serde_json::Value = client
            .get(format!("{}/v2/info", l1))
            .send()?
            .error_for_status()?
            .json()?;
        let expected = if mainnet { 1 } else { 0x80000000u64 };
        if info.get("network_id").and_then(|v| v.as_u64()) != Some(expected) {
            return Err("L1 RPC network does not match configured signing network".into());
        }
        require_past_stacks_target(target_height, &info)?;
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
                .make_mine_contract_call(
                    signer.get_sk(),
                    nonce,
                    fee,
                    BlockHeaderHash::from_hex(&commit.hash).unwrap(),
                    commit.height,
                    BurnchainHeaderHash::from_hex(&target_hash).unwrap(),
                    target_height,
                    Sha512Trunc256Sum::from_hex(&commit.root).unwrap(),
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
        let fee = minimum.max(estimated.unwrap_or(minimum));
        if fee > maximum {
            return Err("L1 fee estimate exceeds configured cap".into());
        }
        let tx = build(fee)?;
        let p = Outbox {
            commit,
            txid: tx.txid().to_string(),
            raw: to_hex(&tx.serialize_to_vec()),
            nonce,
            fee,
        };
        let s = shared.lock().unwrap();
        s.healthy()?;
        // fsync before network I/O. Crash after send only replays the same tx/nonce.
        s.db.execute(
            "INSERT INTO outbox VALUES (1,?1)",
            [serde_json::to_string(&p)?],
        )?;
        p
    };
    {
        shared.lock().unwrap().healthy()?;
    }
    let response = client
        .post(format!("{}/v2/transactions", l1))
        .header("content-type", "application/octet-stream")
        .body(hex_bytes(&pending.raw)?)
        .send()?;
    if !response.status().is_success() {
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
    std::thread::Builder::new()
        .name("juice-l1-committer".into())
        .spawn(move || {
            while running.load(Ordering::SeqCst) {
                if let Err(e) = tick(&state(), &config, &client, &l1, &l2, &mut signer, mainnet) {
                    warn!("L1 commit pending: {}", e);
                }
                std::thread::sleep(Duration::from_millis(poll_ms));
            }
        })
        .unwrap();
}

#[cfg(test)]
mod tests {
    use super::super::store::{Policy, Store};
    use super::*;
    use stacks::burnchains::events::NewBlock;
    use stacks::chainstate::stacks::{
        StacksBlockHeader, StacksTransaction, TransactionPayload, TransactionVersion,
    };
    use stacks::types::chainstate::{ConsensusHash, StacksBlockId};
    use std::io::{Read, Write};
    use std::sync::Mutex;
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
    #[test]
    fn lost_broadcast_ack_reuses_identical_signed_bytes_and_hiro_abi() {
        let mut header = StacksBlockHeader::genesis_block_header();
        header.total_work.work = 1;
        let commit = Commit {
            height: 1,
            hash: header.block_hash().to_string(),
            root: header.withdrawal_merkle_root.to_string(),
        };
        let p = std::env::temp_dir().join(format!("juice-outbox-{}.sqlite", rand::random::<u64>()));
        let policy = Policy {
            contract: "SP000000000000000000002Q6VF78.bridge".into(),
            l2_mainnet: true,
            l2_chain_id: 0x55005500,
            confirmations: 0,
            start_height: 99,
            start_hash: "09".repeat(32),
        };
        let mut s = Store::open(&p, policy.clone()).unwrap();
        // Distinct Stacks/L2/burn heights and block/index hashes expose the
        // common Nakamoto mistakes when decoding the actual signed transaction.
        let b: NewBlock = serde_json::from_value(serde_json::json!({
            "block_height":100, "block_time":1000, "burn_block_time":900,
            "burn_block_height":500, "block_hash":"0x02".to_owned()+&"02".repeat(31),
            "index_block_hash":"0x".to_owned()+&"01".repeat(32),
            "parent_index_block_hash":"0x".to_owned()+&"09".repeat(32), "events":[]
        }))
        .unwrap();
        s.ingest(b.clone()).unwrap();
        s.stage(&commit).unwrap();
        s.save_slot(
            NewBlock {
                block_height: 1,
                ..b
            },
            Some(&commit),
        )
        .unwrap();
        let shared = Arc::new(Mutex::new(s));
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let broadcasts = Arc::new(Mutex::new(Vec::<Vec<u8>>::new()));
        let captured = broadcasts.clone();
        let headers = serde_json::to_string(&vec![ExtendedStacksHeader {
            consensus_hash: ConsensusHash([0; 20]),
            header,
            parent_block_id: StacksBlockId([0; 32]),
        }])
        .unwrap();
        let server = std::thread::spawn(move || {
            // One first attempt (5 requests), then retry from persisted outbox (1).
            for _ in 0..6 {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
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
                    .find_map(|l| {
                        l.to_lowercase()
                            .strip_prefix("content-length:")
                            .map(|v| v.trim().parse::<usize>().unwrap())
                    })
                    .unwrap_or(0);
                while bytes.len() < split + len {
                    let n = stream.read(&mut buf).unwrap();
                    bytes.extend_from_slice(&buf[..n]);
                }
                let (status, body) = if request.contains("/v2/headers/") {
                    ("200 OK", headers.clone())
                } else if request.contains("/v2/info") {
                    (
                        "200 OK",
                        "{\"network_id\":1,\"stacks_tip_height\":101,\"burn_block_height\":500}"
                            .into(),
                    )
                } else if request.contains("/v2/accounts/") {
                    ("200 OK", "{\"nonce\":7}".into())
                } else if request.contains("/v2/fees/") {
                    (
                        "200 OK",
                        "{\"estimations\":[{\"fee\":9000},{\"fee\":12000}]}".into(),
                    )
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
        let mut config=Config::from_config_file(crate::config::ConfigFile::from_str("[burnchain]\nchain = \"mockstack\"\nmode = \"subnet\"\npeer_host = \"127.0.0.1\"\ncontract_identifier = \"SP000000000000000000002Q6VF78.bridge\"\n"));
        config.node.rpc_bind = "127.0.0.1:9".into();
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let mut signer = BurnchainOpSigner::new(StacksPrivateKey::random(), false);
        assert!(tick(&shared, &config, &client, &url, &url, &mut signer, true).is_err());
        drop(shared); // restart before second broadcast
        let shared = Arc::new(Mutex::new(Store::open(&p, policy).unwrap()));
        tick(&shared, &config, &client, &url, &url, &mut signer, true).unwrap();
        server.join().unwrap();
        let sent = broadcasts.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0], sent[1]);
        let tx = StacksTransaction::consensus_deserialize(&mut &sent[0][..]).unwrap();
        assert_eq!(tx.version, TransactionVersion::Mainnet);
        assert_eq!(tx.chain_id, 1);
        assert_eq!(
            tx.origin_address().to_string(),
            l1_addr_from_signer(true, &mut signer).to_string()
        );
        assert!(tx.verify_origin().is_ok());
        if let TransactionPayload::ContractCall(call) = tx.payload {
            assert_eq!(call.function_name.as_str(), "commit-block");
            assert_eq!(call.function_args.len(), 5);
            assert_eq!(call.function_args[1], stacks::vm::Value::UInt(1));
            assert_eq!(
                call.function_args[0],
                stacks::vm::Value::buff_from(hex_bytes(&commit.hash).unwrap()).unwrap()
            );
            assert_eq!(
                call.function_args[2],
                stacks::vm::Value::buff_from(vec![1; 32]).unwrap()
            );
            assert_eq!(call.function_args[3], stacks::vm::Value::UInt(100));
            assert_eq!(
                call.function_args[4],
                stacks::vm::Value::buff_from(hex_bytes(&commit.root).unwrap()).unwrap()
            );
        } else {
            panic!("wrong payload");
        }
        assert!(
            shared.lock().unwrap().next_commit().unwrap().is_some(),
            "HTTP success is not confirmation"
        );
    }
}
