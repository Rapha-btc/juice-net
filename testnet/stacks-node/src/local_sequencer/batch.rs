//! Batched L1 settlement (juice-net-bridge-v2 `commit-batch`).
//!
//! Batch root = Merkle tree, same node hash as the per-block withdrawal tree
//! (sha512/256(0x01 || left || right), an odd row duplicates its last hash), whose
//! bottom row is the withdrawal roots of the blocks in the range that HAVE
//! withdrawals, in height order. A lone block: batch root = its block root. A
//! withdrawal proof is then one sibling list: leaf -> block root -> batch root,
//! which the bridge checks with Hiro's unchanged fold. Cadence: at most one batch
//! per Bitcoin burn block (Stacks tenure), only with pending withdrawals, else a
//! heartbeat every JUICE_HEARTBEAT_SECS (default 6 h). An empty range commits the
//! all-zero root (a heartbeat: anchors the L2 tip, registers no root).
use stacks::util::hash::{MerkleTree, Sha512Trunc256Sum};

pub fn empty_root() -> Sha512Trunc256Sum {
    Sha512Trunc256Sum([0u8; 32])
}

/// Block root as stored in proposals (lowercase hex, no 0x). Empty tree = zeros.
pub fn is_empty_root_hex(root: &str) -> bool {
    root.bytes().all(|b| b == b'0')
}

fn node(l: &Sha512Trunc256Sum, r: &Sha512Trunc256Sum) -> Sha512Trunc256Sum {
    MerkleTree::<Sha512Trunc256Sum>::get_node_hash(l, r)
}

/// Rows from the bottom (block roots) up to the root.
pub fn rows(bottom: &[Sha512Trunc256Sum]) -> Vec<Vec<Sha512Trunc256Sum>> {
    if bottom.len() <= 1 {
        return vec![bottom.to_vec()];
    }
    let mut out = Vec::new();
    let mut row = bottom.to_vec();
    loop {
        if row.len() % 2 == 1 {
            row.push(row[row.len() - 1].clone());
        }
        let next: Vec<_> = row.chunks(2).map(|p| node(&p[0], &p[1])).collect();
        out.push(row);
        if next.len() == 1 {
            out.push(next);
            return out;
        }
        row = next;
    }
}

pub fn root(bottom: &[Sha512Trunc256Sum]) -> Sha512Trunc256Sum {
    if bottom.is_empty() {
        return empty_root();
    }
    rows(bottom).last().unwrap()[0].clone()
}

/// Siblings from bottom[index] up to the root: (sibling hash, sibling is on the left).
pub fn path(bottom: &[Sha512Trunc256Sum], index: usize) -> Vec<(Sha512Trunc256Sum, bool)> {
    let rs = rows(bottom);
    let mut i = index;
    let mut out = Vec::new();
    for level in 0..rs.len().saturating_sub(1) {
        let sibling = if i % 2 == 1 { i - 1 } else { i + 1 };
        out.push((rs[level][sibling].clone(), i % 2 == 1));
        i /= 2;
    }
    out
}

/// Fold a path back to a root, exactly like the bridge's `hash-help` fold.
pub fn fold(start: &Sha512Trunc256Sum, path: &[(Sha512Trunc256Sum, bool)]) -> Sha512Trunc256Sum {
    path.iter().fold(start.clone(), |acc, (sib, left)| {
        if *left {
            node(sib, &acc)
        } else {
            node(&acc, sib)
        }
    })
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Cadence {
    /// Withdrawal-driven posts at most once per this many Bitcoin burn blocks
    /// (default 1 = the first opportunity in each new Stacks tenure).
    pub every_burn_blocks: u64,
    /// Heartbeat: post the current range even with no withdrawals after this long.
    pub heartbeat_secs: u64,
}

impl Cadence {
    pub fn from_env() -> Cadence {
        let get = |k: &str, d: &str| -> u64 {
            std::env::var(k)
                .unwrap_or(d.into())
                .parse()
                .unwrap_or_else(|_| panic!("Invalid {}", k))
        };
        let c = Cadence {
            every_burn_blocks: get("JUICE_COMMIT_EVERY_BURN_BLOCKS", "1"),
            heartbeat_secs: get("JUICE_HEARTBEAT_SECS", "21600"),
        };
        assert!(c.every_burn_blocks >= 1, "JUICE_COMMIT_EVERY_BURN_BLOCKS >= 1");
        assert!(c.heartbeat_secs >= 60, "JUICE_HEARTBEAT_SECS >= 60");
        c
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Reason {
    Withdrawals,
    Heartbeat,
}

/// Should the committer post the pending range [from, to] now?
/// Never when the range is empty (no new L2 block since the last batch).
pub fn should_post(
    c: &Cadence,
    range_nonempty: bool,
    has_withdrawals: bool,
    burn_height: u64,
    last_post_burn: Option<u64>,
    now_secs: u64,
    last_post_secs: u64,
) -> Option<Reason> {
    if !range_nonempty {
        return None;
    }
    let new_tenure = match last_post_burn {
        None => true,
        Some(last) => burn_height >= last.saturating_add(c.every_burn_blocks),
    };
    if has_withdrawals && new_tenure {
        return Some(Reason::Withdrawals);
    }
    if now_secs >= last_post_secs.saturating_add(c.heartbeat_secs) {
        return Some(Reason::Heartbeat);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    fn h(b: u8) -> Sha512Trunc256Sum {
        Sha512Trunc256Sum([b; 32])
    }
    #[test]
    fn empty_withdrawal_tree_is_the_zero_root() {
        let t = MerkleTree::<Sha512Trunc256Sum>::new(&[]);
        assert_eq!(t.root(), empty_root());
        assert!(is_empty_root_hex(&t.root().to_string()));
        assert_eq!(root(&[]), empty_root());
    }
    #[test]
    fn lone_block_batch_root_is_the_block_root() {
        assert_eq!(root(&[h(7)]), h(7));
        assert!(path(&[h(7)], 0).is_empty());
    }
    #[test]
    fn every_position_folds_back_to_the_root() {
        for n in 1..=9usize {
            let bottom: Vec<_> = (0..n as u8).map(|i| h(i + 1)).collect();
            let r = root(&bottom);
            for i in 0..n {
                assert_eq!(fold(&bottom[i], &path(&bottom, i)), r, "n={} i={}", n, i);
            }
        }
    }
    #[test]
    fn leaf_to_block_to_batch_is_one_sibling_list() {
        // A real block withdrawal tree, then that block inside a 3-block batch.
        let items: Vec<Vec<u8>> = vec![b"w0".to_vec(), b"w1".to_vec(), b"w2".to_vec()];
        let tree = MerkleTree::<Sha512Trunc256Sum>::new(&items);
        let leaf = MerkleTree::<Sha512Trunc256Sum>::get_leaf_hash(b"w1");
        let block_path: Vec<_> = tree
            .path(b"w1")
            .unwrap()
            .into_iter()
            .map(|p| (p.hash, p.order == stacks::util::hash::MerklePathOrder::Right))
            .collect();
        let bottom = vec![h(1), tree.root(), h(3)];
        let mut full = block_path.clone();
        full.extend(path(&bottom, 1));
        assert_eq!(fold(&leaf, &block_path), tree.root());
        assert_eq!(fold(&leaf, &full), root(&bottom));
    }
    #[test]
    fn cadence_posts_withdrawals_on_schedule_and_heartbeats_otherwise() {
        let c = Cadence {
            every_burn_blocks: 1,
            heartbeat_secs: 21600,
        };
        // nothing new on L2: never post
        assert_eq!(should_post(&c, false, true, 1000, Some(990), 1_000_000, 0), None);
        // empty blocks only, before the heartbeat: skip (no fee)
        assert_eq!(should_post(&c, true, false, 1000, Some(990), 100, 0), None);
        // withdrawals: first ever, or the first chance in a NEW burn block
        assert_eq!(should_post(&c, true, true, 1000, None, 100, 0), Some(Reason::Withdrawals));
        assert_eq!(should_post(&c, true, true, 1000, Some(1000), 100, 0), None);
        assert_eq!(should_post(&c, true, true, 1001, Some(1000), 100, 0), Some(Reason::Withdrawals));
        // slower override: every 3 burn blocks
        let slow = Cadence { every_burn_blocks: 3, ..c };
        assert_eq!(should_post(&slow, true, true, 1002, Some(1000), 100, 0), None);
        assert_eq!(should_post(&slow, true, true, 1003, Some(1000), 100, 0), Some(Reason::Withdrawals));
        // heartbeat after 6 hours with no withdrawals
        assert_eq!(
            should_post(&c, true, false, 1000, Some(990), 21600, 0),
            Some(Reason::Heartbeat)
        );
        // tightened heartbeat (1 hour)
        let hourly = Cadence {
            heartbeat_secs: 3600,
            ..c
        };
        assert_eq!(
            should_post(&hourly, true, false, 0, Some(0), 3600, 0),
            Some(Reason::Heartbeat)
        );
    }
}
