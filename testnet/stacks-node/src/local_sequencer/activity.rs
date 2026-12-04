//! GET /v2/juice/address/{principal}/activity?limit=&before= : one paginated,
//! newest-first list of everything a wallet needs, each item self-contained
//! with its final status:
//! - deposits: L1 txid/height/time, confirmations N/required, credited L2 height
//!   (from the sequencer journal + the L2 index's credited deposit rows);
//! - sends / receives: L2 txid, height, tx_index, time, counterparty, amount, fee, status;
//! - withdrawals: L2 tx, withdrawal_id, amount, batch {id, range, commit L1
//!   height/txid, commit burn height}, challenge_ends_burn, state
//!   (failed / waiting-batch / challenge / ready / claiming / claimed / revoked), claim txid.
//! Order: (time, L2 height, tx_index) descending. The cursor (`next_before`)
//! is "time.height.tx_index"; pass it back as `before`.
use super::index::Index;
use rusqlite::{params, Connection, OptionalExtension};
use serde_json::{json, Value as Json};
use stacks::burnchains::events::NewBlock;
use stacks::vm::types::QualifiedContractIdentifier;

pub type Key = (u64, u64, u32);
pub const TOP: Key = (u64::MAX, u64::MAX, u32::MAX);

pub fn parse_cursor(s: &str) -> Option<Key> {
    let mut it = s.split('.');
    let t = it.next()?.parse().ok()?;
    let h = it.next().map(|x| x.parse().ok()).unwrap_or(Some(u64::MAX))?;
    let i = it.next().map(|x| x.parse().ok()).unwrap_or(Some(u32::MAX))?;
    it.next().is_none().then(|| (t, h, i))
}

fn key_of(item: &Json) -> Key {
    (
        item["time"].as_u64().unwrap_or(0),
        item["height"].as_u64().unwrap_or(0),
        item["tx_index"].as_u64().unwrap_or(0) as u32,
    )
}

/// What the journal knows (None = journal unreadable: L2-only view).
pub struct Journal<'a> {
    pub db: &'a Connection,
}

struct StoreDeposit {
    id: String,
    /// None = STX, Some(L1 token contract) = FT.
    asset_l1: Option<String>,
    l1_txid: String,
    amount: String,
    l1_height: Option<u64>,
    l1_time: Option<u64>,
    final_: bool,
}

impl<'a> Journal<'a> {
    fn meta(&self, k: &str) -> Option<String> {
        self.db.query_row("SELECT v FROM meta WHERE k=?1", [k], |r| r.get(0)).optional().ok().flatten()
    }
    fn required(&self) -> u64 {
        self.meta("policy")
            .and_then(|p| serde_json::from_str::<Json>(&p).ok())
            .and_then(|p| p["confirmations"].as_u64())
            .unwrap_or(12)
    }
    fn l1_tip(&self) -> Option<u64> {
        self.db.query_row("SELECT MAX(height) FROM l1", [], |r| r.get::<_, Option<i64>>(0)).ok().flatten().map(|h| h as u64)
    }
    fn burn_height(&self) -> Option<u64> {
        self.meta("l1_burn_height").and_then(|v| v.parse().ok())
    }
    /// Finalized deposits (journal) + pending ones still in the unreleased L1 suffix.
    fn deposits(&self, address: &str) -> Vec<StoreDeposit> {
        let mut out: Vec<StoreDeposit> = vec![];
        if let Ok(mut st) = self.db.prepare("SELECT id, amount, l1_height, l1_time, body FROM deposits WHERE address=?1") {
            if let Ok(rows) = st.query_map([address], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?, r.get::<_, Option<i64>>(2)?, r.get::<_, Option<i64>>(3)?, r.get::<_, Option<String>>(4)?))
            }) {
                for (id, amount, h, t, body) in rows.flatten() {
                    let l1_txid = format!("0x{}", id.split(':').next().unwrap_or("").to_ascii_lowercase());
                    let asset_l1 = body
                        .and_then(|b| serde_json::from_str::<stacks::burnchains::events::NewBlockTxEvent>(&b).ok())
                        .and_then(|e| super::store::deposit_asset(&e));
                    out.push(StoreDeposit { id, asset_l1, l1_txid, amount: amount.unwrap_or_default(), l1_height: h.map(|x| x as u64), l1_time: t.map(|x| x as u64), final_: true });
                }
            }
        }
        let released: u64 = self.meta("released").and_then(|v| v.parse().ok()).unwrap_or(0);
        let contract = self
            .meta("policy")
            .and_then(|p| serde_json::from_str::<Json>(&p).ok())
            .and_then(|p| p["contract"].as_str().and_then(|c| QualifiedContractIdentifier::parse(c).ok()));
        if let (Some(contract), Ok(mut st)) = (contract, self.db.prepare("SELECT body FROM l1 WHERE height>?1 ORDER BY height")) {
            if let Ok(rows) = st.query_map([released as i64], |r| r.get::<_, String>(0)) {
                for body in rows.flatten() {
                    let b: NewBlock = match serde_json::from_str(&body) {
                        Ok(b) => b,
                        Err(_) => continue,
                    };
                    for e in &b.events {
                        if !super::store::is_deposit(e, &contract) {
                            continue;
                        }
                        let (who, amount) = super::store::deposit_fields(e);
                        let id = format!("{}:{}", e.txid, e.event_index);
                        if who.as_deref() != Some(address) || out.iter().any(|d| d.id == id) {
                            continue;
                        }
                        out.push(StoreDeposit {
                            l1_txid: format!("0x{}", e.txid),
                            asset_l1: super::store::deposit_asset(e),
                            id,
                            amount: amount.unwrap_or_default(),
                            l1_height: Some(b.block_height),
                            l1_time: Some(super::store::l1_time(&b)),
                            final_: false,
                        });
                    }
                }
            }
        }
        out
    }
    /// Confirmed batch covering an L2 height.
    fn batch_for(&self, height: u64) -> Option<Json> {
        self.db
            .query_row(
                "SELECT id, l2_from, l2_to, l1_id, l1_height, l1_txid, l1_time FROM batches WHERE confirmed=1 AND l2_from<=?1 AND l2_to>=?1 ORDER BY id DESC LIMIT 1",
                [height as i64],
                |r| {
                    Ok(json!({
                        "id": r.get::<_, Option<i64>>(3)?.unwrap_or(r.get::<_, i64>(0)?),
                        "l2_from": r.get::<_, i64>(1)?,
                        "l2_to": r.get::<_, i64>(2)?,
                        "commit_stacks_height": r.get::<_, Option<i64>>(4)?,
                        "commit_txid": r.get::<_, Option<String>>(5)?,
                        "commit_time": r.get::<_, Option<i64>>(6)?,
                    }))
                },
            )
            .optional()
            .ok()
            .flatten()
    }
    /// (state, claim txid, root burn, ready_at) of the auto-claim row.
    fn claim(&self, key: &str) -> Option<(String, Option<String>, Option<u64>, Option<u64>)> {
        self.db
            .query_row("SELECT state, txid, root_burn, ready_at FROM claims WHERE key=?1", [key], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get::<_, Option<i64>>(2)?.map(|x| x as u64), r.get::<_, Option<i64>>(3)?.map(|x| x as u64)))
            })
            .optional()
            .ok()
            .flatten()
    }
}

pub fn withdrawal_state(failed: bool, batched: bool, claim_state: Option<&str>, ready_at: Option<u64>, burn: Option<u64>) -> &'static str {
    if failed {
        return "failed";
    }
    match claim_state {
        Some("claimed") | Some("forwarding") | Some("forwarded") => return "claimed",
        Some("claiming") => return "claiming",
        Some("dead") => return "revoked",
        _ => {}
    }
    if !batched {
        return "waiting-batch";
    }
    match (ready_at, burn) {
        (Some(r), Some(b)) if b >= r => "ready",
        _ => "challenge",
    }
}

fn l2_status(s: &str) -> &'static str {
    match s {
        "success" | "unknown" => "success",
        _ => "failed",
    }
}

/// One L2 index row -> activity item (None = not wallet activity, e.g. coinbase).
/// Known Juice net tokens (static, by L1 or L2 contract name). Anything else:
/// symbol/decimals null, contracts as given.
pub fn asset_info(l1: Option<&str>, l2: Option<&str>) -> Json {
    let any = |suffix: &str| l1.map(|c| c.ends_with(suffix)).unwrap_or(false);
    let any2 = |suffix: &str| l2.map(|c| c.ends_with(suffix)).unwrap_or(false);
    let (symbol, decimals) = if l1.is_none() && l2.is_none() {
        (Some("STX"), Some(6))
    } else if any("SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token") || any2(".sbtc-l2") {
        (Some("sBTC"), Some(8))
    } else if any("SP120SBRBQJ00MCWS7TM5R8WJNTTKD5K0HFRC2CNE.usdcx") || any2(".usdcx-l2") {
        (Some("USDCx"), Some(6))
    } else {
        (None, None)
    };
    json!({ "symbol": symbol, "decimals": decimals, "l1_contract": l1, "l2_contract": l2 })
}

fn l2_item(address: &str, r: &Json, j: Option<&Journal>) -> Option<Json> {
    let kind = r["type"].as_str().unwrap_or("");
    let sender = r["sender"].as_str().unwrap_or("");
    let status = l2_status(r["status"].as_str().unwrap_or(""));
    // "stx" or the L2 token contract; the L1 token comes from the withdrawal/deposit row.
    let l2_asset = r["asset"].as_str().filter(|a| *a != "stx").map(|a| a.to_string());
    let l1_asset = r["l1_asset_contract"]
        .as_str()
        .or_else(|| r["withdrawals"].as_array().and_then(|a| a.first()).and_then(|w| w["l1_asset_contract"].as_str()))
        .map(|a| a.to_string());
    let mut item = json!({
        "txid": r["txid"], "height": r["height"], "tx_index": r["tx_index"], "time": r["time"],
        "status": status, "amount": r["amount"], "fee": r["fee"],
        "asset": if l2_asset.is_some() { "ft" } else { "stx" },
        "asset_info": asset_info(l1_asset.as_deref(), l2_asset.as_deref()),
    });
    match kind {
        "ft-transfer" if sender == address => {
            item["kind"] = json!("send");
            item["counterparty"] = r["recipient"].clone();
        }
        "ft-transfer" => {
            item["kind"] = json!("receive");
            item["counterparty"] = json!(sender);
        }
        "transfer" if sender == address => {
            item["kind"] = json!("send");
            item["counterparty"] = r["recipient"].clone();
        }
        "transfer" => {
            item["kind"] = json!("receive");
            item["counterparty"] = json!(sender);
        }
        "deposit" => {
            item["kind"] = json!("deposit");
            item["fee"] = json!("0");
            let l1 = r["txid"].as_str().unwrap_or("").to_string();
            let d = j.and_then(|j| j.deposits(address).into_iter().find(|d| d.l1_txid == l1));
            let required = j.map(|j| j.required()).unwrap_or(12);
            item["deposit"] = json!({
                "l1_txid": l1,
                "l1_height": d.as_ref().and_then(|d| d.l1_height),
                "l1_time": d.as_ref().and_then(|d| d.l1_time),
                "confirmations": required, "required": required,
                "credited_height": r["height"],
            });
        }
        "withdraw" if sender == address => {
            item["kind"] = json!("withdrawal");
            let h = r["height"].as_u64().unwrap_or(0);
            let w = r["withdrawals"].as_array().and_then(|a| a.iter().find(|w| w["type"] == "stx" || w["type"] == "ft")).cloned();
            let wid = w.as_ref().and_then(|w| w["withdrawal_id"].as_u64());
            let batch = j.and_then(|j| j.batch_for(h));
            let claim = wid.and_then(|wid| j.and_then(|j| j.claim(&super::claimer::claim_key(h, sender, wid))));
            let burn = j.and_then(|j| j.burn_height());
            let (cstate, ctx, root_burn, ready_at) = match &claim {
                Some((s, t, rb, ra)) => (Some(s.as_str()), t.clone(), *rb, *ra),
                None => (None, None, None, None),
            };
            let mut batch = batch;
            if let (Some(b), Some(rb)) = (batch.as_mut(), root_burn) {
                b["commit_burn_height"] = json!(rb);
            }
            let state = withdrawal_state(status == "failed" || wid.is_none(), batch.is_some(), cstate, ready_at, burn);
            item["status"] = json!(match state {
                "claimed" => "success",
                "failed" | "revoked" => "failed",
                _ => "pending",
            });
            item["withdrawal"] = json!({
                "withdrawal_id": wid, "state": state, "batch": batch,
                "challenge_ends_burn": ready_at, "burn_height": burn,
                "claim_txid": if state == "claimed" || state == "claiming" { ctx } else { None },
            });
        }
        "coinbase" | "poison-microblock" => return None,
        _ => {
            item["kind"] = json!("call");
            item["contract"] = r["contract"].clone();
            item["function"] = r["function"].clone();
        }
    }
    Some(item)
}

pub fn activity(index: &Index, journal: Option<&Journal>, address: &str, limit: u32, before: Key) -> rusqlite::Result<Json> {
    let limit = limit.clamp(1, 50);
    // L2 items strictly below the cursor, newest first.
    let mut items: Vec<Json> = vec![];
    let mut pos: (u64, u32) = if before.1 == u64::MAX { (u64::MAX >> 1, u32::MAX) } else { (before.1, before.2) };
    'page: loop {
        let rows = index.address_rows_before(address, pos, 100)?;
        if rows.is_empty() {
            break;
        }
        for r in &rows {
            pos = (r["height"].as_u64().unwrap_or(0), r["tx_index"].as_u64().unwrap_or(0) as u32);
            if let Some(it) = l2_item(address, r, journal) {
                if key_of(&it) < before {
                    items.push(it);
                    if items.len() as u32 >= limit {
                        break 'page;
                    }
                }
            }
        }
        if rows.len() < 100 {
            break;
        }
    }
    // L1 deposits not credited on L2 yet (or credited before the index existed).
    if let Some(j) = journal {
        let tip = j.l1_tip();
        let required = j.required();
        for d in j.deposits(address) {
            if index.deposit_row(&d.l1_txid)?.is_some() {
                continue;
            }
            let conf = match (tip, d.l1_height) {
                (Some(t), Some(h)) => t.saturating_sub(h).min(required),
                _ => 0,
            };
            let it = json!({
                "kind": "deposit", "txid": d.l1_txid, "height": null, "tx_index": 0,
                "time": d.l1_time, "asset": if d.asset_l1.is_some() { "ft" } else { "stx" }, "amount": d.amount, "fee": "0",
                "asset_info": asset_info(d.asset_l1.as_deref(), None),
                // Final in the journal = credited by the next L2 block.
                "status": if d.final_ { "success" } else { "pending" },
                "deposit": {
                    "l1_txid": d.l1_txid, "l1_height": d.l1_height, "l1_time": d.l1_time,
                    "confirmations": if d.final_ { required } else { conf }, "required": required,
                    "credited_height": null,
                },
            });
            if key_of(&it) < before {
                items.push(it);
            }
        }
    }
    items.sort_by(|a, b| key_of(b).cmp(&key_of(a)));
    items.truncate(limit as usize);
    let next = (items.len() as u32 == limit).then(|| {
        let k = key_of(items.last().unwrap());
        format!("{}.{}.{}", k.0, k.1, k.2)
    });
    Ok(json!({
        "address": address,
        "results": items,
        "next_before": next,
        "indexed_tip": index.tip()?.map(|t| t.0),
        "burn_height": journal.and_then(|j| j.burn_height()),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::local_sequencer::index::Row;

    const ME: &str = "SP3CP58H6VHKXZN6TSDJBWQRYKPXBPV1N0NEJWY1T";
    const YOU: &str = "SP2J6ZY48GV1EZ5V2V5RB9MP66SW86PYKKNRV9EJ7";

    fn idx() -> Index {
        let p = std::env::temp_dir().join(format!("juice-act-{}.sqlite", rand::random::<u64>()));
        Index::open(&p).unwrap()
    }
    fn row(txid: &str, i: u32, addrs: &[&str], body: Json) -> Row {
        Row { txid: txid.into(), tx_index: i, body, addresses: addrs.iter().map(|s| s.to_string()).collect() }
    }
    fn journal() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE meta(k TEXT PRIMARY KEY,v TEXT NOT NULL);
             CREATE TABLE l1(height INTEGER PRIMARY KEY, hash TEXT UNIQUE NOT NULL, body TEXT NOT NULL);
             CREATE TABLE deposits(id TEXT PRIMARY KEY, body TEXT NOT NULL, slot INTEGER, address TEXT, amount TEXT, l1_height INTEGER, l1_time INTEGER);
             CREATE TABLE batches(id INTEGER PRIMARY KEY, l2_from INTEGER NOT NULL, l2_to INTEGER NOT NULL, tip TEXT NOT NULL, root TEXT NOT NULL, bottom TEXT NOT NULL, confirmed INTEGER NOT NULL DEFAULT 0, l1_id INTEGER, l1_height INTEGER, l1_txid TEXT, l1_time INTEGER);",
        )
        .unwrap();
        db.execute_batch(super::super::claimer::SCHEMA).unwrap();
        for c in ["batch INTEGER", "root_burn INTEGER", "ready_at INTEGER"] {
            db.execute(&format!("ALTER TABLE claims ADD COLUMN {}", c), []).unwrap();
        }
        db.execute("INSERT INTO meta VALUES ('policy', ?1)", [json!({"contract": "SP000000000000000000002Q6VF78.bridge", "confirmations": 12}).to_string()]).unwrap();
        db.execute("INSERT INTO meta VALUES ('released','100')", []).unwrap();
        db
    }

    fn fixture() -> (Index, Connection) {
        let mut i = idx();
        // h=10: deposit credited (L1 tx aa), h=20: receive, h=30: send, h=40: withdrawal
        i.record(10, "b10", "b9", &[row(&format!("0x{}", "aa".repeat(32)), 0, &[ME], json!({"txid": format!("0x{}", "aa".repeat(32)), "height": 10, "tx_index": 0, "type": "deposit", "sender": ME, "recipient": ME, "amount": "5000000", "status": "success"}))], "live").unwrap();
        i.set_time(10, 1_000).unwrap();
        i.record(20, "b20", "b10", &[row("0x20", 1, &[YOU, ME], json!({"txid": "0x20", "height": 20, "tx_index": 1, "type": "transfer", "sender": YOU, "recipient": ME, "amount": "7", "fee": "400", "status": "success"}))], "backfill").unwrap();
        i.set_time(20, 1_005).unwrap();
        i.record(30, "b30", "b20", &[
            row("0x30c", 0, &[YOU], json!({"txid": "0x30c", "height": 30, "tx_index": 0, "type": "coinbase", "sender": YOU})),
            row("0x30", 1, &[ME, YOU], json!({"txid": "0x30", "height": 30, "tx_index": 1, "type": "transfer", "sender": ME, "recipient": YOU, "amount": "3", "fee": "400", "status": "success"})),
        ], "live").unwrap();
        i.set_time(30, 1_010).unwrap();
        i.record(40, "b40", "b30", &[row("0x40", 0, &[ME], json!({"txid": "0x40", "height": 40, "tx_index": 0, "type": "withdraw", "sender": ME, "amount": "8000", "fee": "400", "status": "success", "withdrawals": [{"type": "stx", "withdrawal_id": 0, "amount": "8000"}]}))], "live").unwrap();
        i.set_time(40, 1_015).unwrap();
        let j = journal();
        j.execute("INSERT INTO deposits(id,body,slot,address,amount,l1_height,l1_time) VALUES (?1,'{}',9,?2,'5000000',90,900)", params![format!("{}:0", "aa".repeat(32)), ME]).unwrap();
        // a final deposit the index never saw (credited before the index existed)
        j.execute("INSERT INTO deposits(id,body,slot,address,amount,l1_height,l1_time) VALUES (?1,'{}',2,?2,'1000000',50,500)", params![format!("{}:1", "bb".repeat(32)), ME]).unwrap();
        (i, j)
    }

    #[test]
    fn one_list_newest_first_with_final_states() {
        let (i, db) = fixture();
        let j = Journal { db: &db };
        let a = activity(&i, Some(&j), ME, 50, TOP).unwrap();
        let kinds: Vec<&str> = a["results"].as_array().unwrap().iter().map(|r| r["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, vec!["withdrawal", "send", "receive", "deposit", "deposit"]);
        let r = &a["results"];
        assert_eq!(r[0]["withdrawal"]["state"], "waiting-batch");
        assert_eq!(r[1]["counterparty"], YOU);
        assert_eq!(r[2]["counterparty"], YOU);
        assert_eq!(r[3]["deposit"]["l1_height"], 90);
        assert_eq!(r[3]["deposit"]["credited_height"], 10);
        assert_eq!(r[4]["deposit"]["credited_height"], Json::Null);
        assert_eq!(r[4]["status"], "success");
        assert!(a["next_before"].is_null());
    }

    #[test]
    fn withdrawal_advances_through_batch_challenge_ready_claimed() {
        let (i, db) = fixture();
        db.execute("INSERT INTO batches(id,l2_from,l2_to,tip,root,bottom,confirmed,l1_id,l1_height,l1_txid,l1_time) VALUES (1,1,45,'t','r','b',1,1,7000,'0xcc',1020)", []).unwrap();
        let key = super::super::claimer::claim_key(40, ME, 0);
        db.execute("INSERT INTO claims(key,height,sender,wid,amount,state,root_burn,ready_at) VALUES (?1,40,?2,0,'8000','pending',100,106)", params![key, ME]).unwrap();
        db.execute("INSERT INTO meta VALUES ('l1_burn_height','104')", []).unwrap();
        let w = |db: &Connection| activity(&i, Some(&Journal { db }), ME, 1, TOP).unwrap()["results"][0]["withdrawal"].clone();
        let v = w(&db);
        assert_eq!(v["state"], "challenge");
        assert_eq!(v["batch"]["id"], 1);
        assert_eq!(v["batch"]["commit_txid"], "0xcc");
        assert_eq!(v["batch"]["commit_burn_height"], 100);
        assert_eq!(v["challenge_ends_burn"], 106);
        db.execute("UPDATE meta SET v='106' WHERE k='l1_burn_height'", []).unwrap();
        assert_eq!(w(&db)["state"], "ready");
        db.execute("UPDATE claims SET state='claiming', txid='0xdd'", []).unwrap();
        assert_eq!(w(&db)["state"], "claiming");
        db.execute("UPDATE claims SET state='claimed'", []).unwrap();
        let v = w(&db);
        assert_eq!(v["state"], "claimed");
        assert_eq!(v["claim_txid"], "0xdd");
    }

    #[test]
    fn pages_by_cursor_without_gaps_or_repeats() {
        let (i, db) = fixture();
        let j = Journal { db: &db };
        let mut seen = vec![];
        let mut before = TOP;
        loop {
            let a = activity(&i, Some(&j), ME, 2, before).unwrap();
            for r in a["results"].as_array().unwrap() {
                seen.push(r["txid"].as_str().unwrap().to_string());
            }
            match a["next_before"].as_str() {
                Some(c) => before = parse_cursor(c).unwrap(),
                None => break,
            }
        }
        assert_eq!(seen.len(), 5);
        let mut d = seen.clone();
        d.dedup();
        assert_eq!(d.len(), 5);
    }

    #[test]
    fn works_without_journal_and_parses_cursors() {
        let (i, _) = fixture();
        let a = activity(&i, None, ME, 50, TOP).unwrap();
        assert_eq!(a["results"].as_array().unwrap().len(), 4);
        assert_eq!(parse_cursor("1015.40.0"), Some((1015, 40, 0)));
        assert_eq!(parse_cursor("1015"), Some((1015, u64::MAX, u32::MAX)));
        assert_eq!(parse_cursor("x"), None);
        assert_eq!(parse_cursor("1.2.3.4"), None);
    }

    #[test]
    fn withdrawal_state_rules() {
        assert_eq!(withdrawal_state(true, true, Some("claimed"), None, None), "failed");
        assert_eq!(withdrawal_state(false, false, None, None, Some(5)), "waiting-batch");
        assert_eq!(withdrawal_state(false, true, None, None, Some(5)), "challenge");
        assert_eq!(withdrawal_state(false, true, None, Some(6), Some(5)), "challenge");
        assert_eq!(withdrawal_state(false, true, None, Some(6), Some(6)), "ready");
        assert_eq!(withdrawal_state(false, true, Some("dead"), Some(6), Some(9)), "revoked");
        assert_eq!(withdrawal_state(false, true, Some("forwarded"), None, None), "claimed");
    }

    #[test]
    fn ft_receive_withdraw_and_deposit_carry_asset_info() {
        const SBTC_L2: &str = "SPXZZE18W5CB42N8V353MNYT6Z62DVN2T1R2Z55B.sbtc-l2";
        const SBTC_L1: &str = "SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token";
        let mut i = idx();
        i.record(50, "b50", "b49", &[row("0x50", 0, &[ME], json!({"txid": "0x50", "height": 50, "tx_index": 0, "type": "deposit", "asset": SBTC_L2, "l1_asset_contract": SBTC_L1, "sender": ME, "recipient": ME, "amount": "1000", "status": "success"}))], "live").unwrap();
        i.set_time(50, 2_000).unwrap();
        i.record(60, "b60", "b50", &[row("0x60", 0, &[YOU, ME], json!({"txid": "0x60", "height": 60, "tx_index": 0, "type": "ft-transfer", "contract": SBTC_L2, "asset": SBTC_L2, "sender": YOU, "recipient": ME, "amount": "300", "fee": "400", "status": "success"}))], "live").unwrap();
        i.set_time(60, 2_010).unwrap();
        i.record(70, "b70", "b60", &[row("0x70", 0, &[ME], json!({"txid": "0x70", "height": 70, "tx_index": 0, "type": "withdraw", "function": "ft-withdraw?", "asset": SBTC_L2, "sender": ME, "amount": "500", "fee": "400", "status": "success", "withdrawals": [{"type": "ft", "withdrawal_id": 0, "amount": "500", "asset_contract": SBTC_L2, "l1_asset_contract": SBTC_L1}]}))], "live").unwrap();
        i.set_time(70, 2_020).unwrap();
        let j = journal();
        let a = activity(&i, Some(&Journal { db: &j }), ME, 10, (u64::MAX, u64::MAX, u32::MAX)).unwrap();
        let r = a["results"].as_array().unwrap();
        let kinds: Vec<&str> = r.iter().map(|x| x["kind"].as_str().unwrap()).collect();
        assert_eq!(kinds, vec!["withdrawal", "receive", "deposit"]);
        for x in r {
            assert_eq!(x["asset"], "ft");
            assert_eq!(x["asset_info"]["symbol"], "sBTC");
            assert_eq!(x["asset_info"]["decimals"], 8);
        }
        assert_eq!(r[0]["asset_info"]["l1_contract"], SBTC_L1);
        assert_eq!(r[1]["counterparty"], YOU);
        assert_eq!(r[0]["withdrawal"]["withdrawal_id"], 0);
        assert_eq!(asset_info(None, None)["symbol"], "STX");
        assert_eq!(asset_info(Some("SP120SBRBQJ00MCWS7TM5R8WJNTTKD5K0HFRC2CNE.usdcx"), None)["decimals"], 6);
        assert!(asset_info(Some("SP1.unknown"), None)["symbol"].is_null());
    }
}
