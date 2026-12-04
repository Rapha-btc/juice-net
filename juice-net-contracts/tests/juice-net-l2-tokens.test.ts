import { describe, expect, it } from "vitest";
import { Cl, cvToValue } from "@stacks/transactions";
import { tx } from "@stacks/clarinet-sdk";
import { createHash } from "node:crypto";

const accounts = simnet.getAccounts();
const deployer = accounts.get("deployer")!;
const alice = accounts.get("wallet_1")!;
const guardian = accounts.get("wallet_2")!;
const bob = accounts.get("wallet_3")!;

const C = "juice-net-bridge-v2";
const ZERO = "00".repeat(32);
const ERR = {
  ALREADY_COMMITTED: 1,
  INVALID_MINER: 2,
  MERKLE_ROOT_DOES_NOT_MATCH: 7,
  INVALID_MERKLE_ROOT: 8,
  ALREADY_PROCESSED: 9,
  UNAUTHORIZED: 17,
  PAUSED: 100,
  NOT_PAUSED: 101,
  CHALLENGE_WINDOW: 102,
  NOT_GUARDIAN: 108,
  BAD_RANGE: 110,
  ROOT_REUSED: 111,
  HEIGHT_NOT_IN_BATCH: 112,
  SWEEP_DISABLED: 113,
  SWEEP_NOT_READY: 114,
  NO_SWEEP: 115,
};
const TOKEN = `${deployer}.mock-token`;

const call = (fn: string, args: any[], sender = deployer) => simnet.callPublicFn(C, fn, args, sender).result;
const ro = (fn: string, args: any[]) => simnet.callReadOnlyFn(C, fn, args, deployer).result;
const expectErr = (r: any, code: number) => expect(r).toBeErr(Cl.int(code));

// --- Merkle, exactly as the node (stacks-common MerkleTree) and the bridge fold ---
const h = (tag: number, ...parts: string[]) =>
  createHash("sha512-256").update(Buffer.concat([Buffer.from([tag]), ...parts.map((p) => Buffer.from(p, "hex"))])).digest("hex");
const node = (l: string, r: string) => h(1, l, r);
type Sib = { hash: string; left: boolean };
/** Rows of a tree whose bottom row is `bottom` (already hashed), odd rows duplicate. */
function rows(bottom: string[]): string[][] {
  let row = [...bottom];
  if (row.length === 1) return [row];
  const out: string[][] = [];
  while (true) {
    if (row.length % 2) row.push(row[row.length - 1]);
    out.push(row);
    const next: string[] = [];
    for (let i = 0; i < row.length; i += 2) next.push(node(row[i], row[i + 1]));
    if (next.length === 1) { out.push(next); return out; }
    row = next;
  }
}
const rootOf = (bottom: string[]) => rows(bottom).at(-1)![0];
function pathOf(bottom: string[], index: number): Sib[] {
  const rs = rows(bottom);
  const path: Sib[] = [];
  let i = index;
  for (let level = 0; level < rs.length - 1; level++) {
    const sibling = i % 2 ? i - 1 : i + 1;
    path.push({ hash: rs[level][sibling], left: i % 2 === 1 });
    i = Math.floor(i / 2);
  }
  return path;
}
/** Block withdrawal tree: Hiro duplicates a lone leaf, so 1 leaf -> node(leaf, leaf). */
function blockRows(leaves: string[]): string[] {
  return leaves.length === 1 ? [leaves[0], leaves[0]] : leaves;
}
const sibCV = (p: Sib[]) => Cl.list(p.map((s) => Cl.tuple({ hash: Cl.bufferFromHex(s.hash), "is-left-side": Cl.bool(s.left) })));

function stxLeaf(amount: number, recipient: string, id: number, height: number): string {
  return (ro("leaf-hash-withdraw-stx", [Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height)]) as any).value;
}

/** commit-batch in a fresh Bitcoin burn block (one batch per tenure), as `sender`. */
function commit(from: number, to: number, root: string, sender = deployer, newBurnBlock = true) {
  if (newBurnBlock) simnet.mineEmptyBurnBlocks(1);
  const t = simnet.blockHeight - 1;
  const tip = (simnet.callReadOnlyFn("mock-token", "id-at", [Cl.uint(t)], deployer).result as any).value;
  return call(
    "commit-batch",
    [Cl.uint(from), Cl.uint(to), Cl.bufferFromHex("aa".repeat(32)), tip, Cl.uint(t), Cl.bufferFromHex(root)],
    sender,
  );
}
const withdrawStx = (amount: number, recipient: string, id: number, height: number, root: string, leaf: string, path: Sib[]) =>
  call("withdraw-stx", [Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height), Cl.bufferFromHex(root), Cl.bufferFromHex(leaf), sibCV(path)], recipient);

function fund(amount = 20_000_000) {
  simnet.callPublicFn(C, "deposit-stx", [Cl.uint(amount), Cl.principal(alice)], alice);
  call("set-daily-cap", [Cl.none(), Cl.uint(amount)]);
}

/** Two L2 blocks with withdrawals (heights 3 and 7) inside one batch [1..10]. */
function twoBlockBatch(idBase = 0) {
  const a = [stxLeaf(1_000, bob, idBase, 3), stxLeaf(2_000, alice, idBase + 1, 3)];
  const b = [stxLeaf(3_000, bob, idBase, 7), stxLeaf(4_000, bob, idBase + 1, 7), stxLeaf(5_000, alice, idBase + 2, 7)];
  const rootA = rootOf(blockRows(a));
  const rootB = rootOf(blockRows(b));
  const batch = rootOf([rootA, rootB]);
  // proof for b[1]: leaf -> block B root -> batch root, one sibling list
  const proof = [...pathOf(blockRows(b), 1), ...pathOf([rootA, rootB], 1)];
  return { a, b, rootA, rootB, batch, proof };
}


// --- Juice net tokens (sBTC / USDCx): L1 side of the FT path. mock-token stands
// in for the L1 token (sBTC/USDCx behave the same: standard SIP-010 transfer).
const L2_TOKEN = `${deployer}.sbtc-l2`; // the L2 contract principal registered for it
const ERR_FT = { DISALLOWED_ASSET: 5, ASSET_ALREADY_ALLOWED: 6, NO_CAP: 103, CAP: 104 };

function ftLeaf(amount: number, recipient: string, id: number, height: number, asset = TOKEN): string {
  return (ro("leaf-hash-withdraw-ft", [Cl.principal(asset), Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height)]) as any).value;
}
const withdrawFt = (amount: number, recipient: string, id: number, height: number, root: string, leaf: string, path: Sib[]) =>
  call("withdraw-ft-asset", [
    Cl.principal(TOKEN), Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height), Cl.none(), Cl.none(),
    Cl.bufferFromHex(root), Cl.bufferFromHex(leaf), sibCV(path),
  ], recipient);
const tokenBal = (who: string) => (simnet.callReadOnlyFn("mock-token", "get-balance", [Cl.principal(who)], deployer).result as any).value.value;

describe("juice net tokens (sBTC / USDCx): register, deposit, withdraw against a batch", () => {
  it("only the admin registers an L1 token -> L2 contract, once; the node gets the event", () => {
    expectErr(call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)], bob), ERR.UNAUTHORIZED);
    const r = simnet.callPublicFn(C, "register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)], deployer);
    expect(r.result).toBeOk(Cl.bool(true));
    const ev = JSON.stringify(r.events.map((e: any) => e.data?.value).filter(Boolean), (_k, v) => (typeof v === "bigint" ? v.toString() : v));
    expect(ev).toContain("register-contract");
    expectErr(call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)]), ERR_FT.ASSET_ALREADY_ALLOWED);
  });

  it("deposit-ft-asset escrows the token and prints deposit-ft with the L2 contract id", () => {
    expectErr(call("deposit-ft-asset", [Cl.principal(TOKEN), Cl.uint(1), Cl.principal(alice), Cl.none()], alice), ERR_FT.DISALLOWED_ASSET);
    call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)]);
    simnet.callPublicFn("mock-token", "mint", [Cl.uint(50_000), Cl.principal(alice)], alice);
    const r = simnet.callPublicFn(C, "deposit-ft-asset", [Cl.principal(TOKEN), Cl.uint(20_000), Cl.principal(alice), Cl.none()], alice);
    expect(r.result).toBeOk(Cl.bool(true));
    expect(tokenBal(`${deployer}.${C}`)).toBe(20000n);
    expect(tokenBal(alice)).toBe(30000n);
    const print = r.events.find((e: any) => e.event === "print_event")!;
    const v = (print.data.value as any).value;
    expect(v.event.value).toBe("deposit-ft");
    expect(v["subnet-contract-id"].value).toBe(L2_TOKEN);
    expect(v["ft-amount"].value).toBe(20000n);
  });

  it("withdraw-ft-asset: leaf names the L1 token, proven against a batch root, after the window, under the cap, once", () => {
    call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)]);
    simnet.callPublicFn("mock-token", "mint", [Cl.uint(50_000), Cl.principal(alice)], alice);
    simnet.callPublicFn(C, "deposit-ft-asset", [Cl.principal(TOKEN), Cl.uint(50_000), Cl.principal(alice), Cl.none()], alice);
    // two L2 blocks with withdrawals in one batch; the FT leaf sits in block B
    const a = [stxLeaf(1_000, bob, 0, 3)];
    const b = [stxLeaf(2_000, bob, 0, 7), ftLeaf(7_000, bob, 1, 7)];
    const rootA = rootOf(blockRows(a)), rootB = rootOf(blockRows(b));
    const batch = rootOf([rootA, rootB]);
    const proof = [...pathOf(blockRows(b), 1), ...pathOf([rootA, rootB], 1)];
    expect(commit(1, 10, batch)).toBeOk(Cl.uint(1));
    simnet.mineEmptyBurnBlocks(6);
    // no cap set for this token: withdrawals refused
    expectErr(withdrawFt(7_000, bob, 1, 7, batch, b[1], proof), ERR_FT.NO_CAP);
    // cap below the amount: refused; cap set: paid once
    call("set-daily-cap", [Cl.some(Cl.principal(TOKEN)), Cl.uint(6_999)]);
    expectErr(withdrawFt(7_000, bob, 1, 7, batch, b[1], proof), ERR_FT.CAP);
    call("set-daily-cap", [Cl.some(Cl.principal(TOKEN)), Cl.uint(100_000)]);
    // a leaf built with the L2 contract (Hiro's same-principal assumption) does not verify
    const wrong = ftLeaf(7_000, bob, 1, 7, L2_TOKEN.replace("sbtc-l2", C));
    expect(wrong).not.toBe(b[1]);
    expect(withdrawFt(7_000, bob, 1, 7, batch, b[1], proof)).toBeOk(Cl.bool(true));
    expect(tokenBal(bob)).toBe(7000n);
    expect(tokenBal(`${deployer}.${C}`)).toBe(43000n);
    expectErr(withdrawFt(7_000, bob, 1, 7, batch, b[1], proof), ERR.ALREADY_PROCESSED);
  });

  it("the FT cap can only be set for a registered token", () => {
    expectErr(call("set-daily-cap", [Cl.some(Cl.principal(TOKEN)), Cl.uint(1)]), ERR_FT.DISALLOWED_ASSET);
  });
});
