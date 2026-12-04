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

describe("juice-net-bridge-v2: commit-batch", () => {
  it("deposits keep the node's event (unchanged)", () => {
    const r = simnet.callPublicFn(C, "deposit-stx", [Cl.uint(1_000_000), Cl.principal(alice)], alice);
    expect(r.result).toBeOk(Cl.bool(true));
    const ev = r.events.find((e: any) => e.event === "print_event") as any;
    expect(cvToValue(ev.data.value)).toMatchObject({ event: { value: "deposit-stx" }, amount: { value: "1000000" } });
  });

  it("only the miner commits; ranges increase and never overlap", () => {
    expectErr(commit(1, 10, "22".repeat(32), alice), ERR.INVALID_MINER);
    expectErr(commit(0, 10, "22".repeat(32)), ERR.BAD_RANGE);
    expectErr(commit(5, 4, "22".repeat(32)), ERR.BAD_RANGE);
    expect(commit(1, 10, "22".repeat(32))).toBeOk(Cl.uint(1));
    expectErr(commit(10, 20, "23".repeat(32)), ERR.BAD_RANGE); // overlaps 10
    expectErr(commit(11, 20, "22".repeat(32)), ERR.ROOT_REUSED); // same root twice
    expect(commit(15, 20, "24".repeat(32))).toBeOk(Cl.uint(2)); // gaps are fine (skipped empty blocks)
    expect(ro("get-root-range", [Cl.bufferFromHex("24".repeat(32))])).toStrictEqual(
      Cl.some(Cl.tuple({ "l2-from": Cl.uint(15), "l2-to": Cl.uint(20) })),
    );
  });

  it("one commit per Stacks block", () => {
    const t = simnet.blockHeight - 1;
    const tip = (simnet.callReadOnlyFn("mock-token", "id-at", [Cl.uint(t)], deployer).result as any).value;
    const args = (from: number, to: number, root: string) =>
      [Cl.uint(from), Cl.uint(to), Cl.bufferFromHex("aa".repeat(32)), tip, Cl.uint(t), Cl.bufferFromHex(root)];
    const block = simnet.mineBlock([
      tx.callPublicFn(C, "commit-batch", args(1, 5, "31".repeat(32)), deployer),
      tx.callPublicFn(C, "commit-batch", args(6, 9, "32".repeat(32)), deployer),
    ]);
    expect(block[0].result).toBeOk(Cl.uint(1));
    expectErr(block[1].result, ERR.ALREADY_COMMITTED);
  });

  it("one commit per Bitcoin burn block (Stacks tenure)", () => {
    expect(commit(1, 5, "41".repeat(32))).toBeOk(Cl.uint(1));
    expectErr(commit(6, 9, "42".repeat(32), deployer, false), ERR.ALREADY_COMMITTED);
    expect(commit(6, 9, "42".repeat(32))).toBeOk(Cl.uint(2));
  });

  it("heartbeat: an empty batch anchors the tip but registers no root", () => {
    expect(commit(1, 500, ZERO)).toBeOk(Cl.uint(1));
    expect(ro("get-root-range", [Cl.bufferFromHex(ZERO)])).toStrictEqual(Cl.none());
    // a second heartbeat with the same zero root is fine
    expect(commit(501, 900, ZERO)).toBeOk(Cl.uint(2));
    const cfg = cvToValue(ro("get-juice-config", []) as any);
    expect(cfg["last-l2-to"].value).toBe("900");
    expect(cfg["batch-count"].value).toBe("2");
  });
});

describe("juice-net-bridge-v2: withdrawals against a batch root", () => {
  it("proves leaf -> block root -> batch root with one sibling list, after the window", () => {
    fund();
    const { b, batch, proof } = twoBlockBatch();
    expect(commit(1, 10, batch)).toBeOk(Cl.uint(1));
    expectErr(withdrawStx(4_000, bob, 1, 7, batch, b[1], proof), ERR.CHALLENGE_WINDOW);
    simnet.mineEmptyBurnBlocks(6);
    const before = simnet.getAssetsMap().get("STX")!.get(bob)!;
    expect(withdrawStx(4_000, bob, 1, 7, batch, b[1], proof)).toBeOk(Cl.bool(true));
    expect(simnet.getAssetsMap().get("STX")!.get(bob)!).toBe(before + 4_000n);
    expectErr(withdrawStx(4_000, bob, 1, 7, batch, b[1], proof), ERR.ALREADY_PROCESSED);
    expect(ro("is-leaf-spent", [Cl.bufferFromHex(b[1])])).toStrictEqual(Cl.bool(true));
  });

  it("a withdrawal from the first block in the batch also verifies", () => {
    fund();
    const { a, rootA, rootB, batch } = twoBlockBatch();
    commit(1, 10, batch);
    simnet.mineEmptyBurnBlocks(6);
    const proof = [...pathOf(blockRows(a), 0), ...pathOf([rootA, rootB], 0)];
    expect(withdrawStx(1_000, bob, 0, 3, batch, a[0], proof)).toBeOk(Cl.bool(true));
  });

  it("a single-block batch: batch root = that block's root", () => {
    fund();
    const leaves = [stxLeaf(7_000, bob, 0, 4)];
    const root = rootOf(blockRows(leaves));
    commit(1, 4, root);
    simnet.mineEmptyBurnBlocks(6);
    expect(withdrawStx(7_000, bob, 0, 4, root, leaves[0], pathOf(blockRows(leaves), 0))).toBeOk(Cl.bool(true));
  });

  it("refuses a leaf whose L2 height is outside its batch's range", () => {
    fund();
    const leaves = [stxLeaf(1_000, bob, 0, 12), stxLeaf(1_000, bob, 1, 12)];
    const root = rootOf(leaves);
    commit(1, 10, root); // range ends at 10, leaf says height 12
    simnet.mineEmptyBurnBlocks(6);
    expectErr(withdrawStx(1_000, bob, 0, 12, root, leaves[0], pathOf(leaves, 0)), ERR.HEIGHT_NOT_IN_BATCH);
  });

  it("refuses a wrong proof and an uncommitted root", () => {
    fund();
    const { b, batch, proof } = twoBlockBatch();
    commit(1, 10, batch);
    simnet.mineEmptyBurnBlocks(6);
    const bad = proof.map((s, i) => (i === 0 ? { ...s, left: !s.left } : s));
    expectErr(withdrawStx(4_000, bob, 1, 7, batch, b[1], bad), ERR.MERKLE_ROOT_DOES_NOT_MATCH);
    expectErr(withdrawStx(4_000, bob, 1, 7, "77".repeat(32), b[1], proof), ERR.INVALID_MERKLE_ROOT);
  });
});

describe("juice-net-bridge-v2: pause, revoke, rewind", () => {
  it("pause blocks withdrawals and deposits; commits continue; unpause after 12", () => {
    fund();
    const { b, batch, proof } = twoBlockBatch();
    commit(1, 10, batch);
    simnet.mineEmptyBurnBlocks(6);
    expect(call("set-guardian", [Cl.principal(guardian), Cl.bool(true)])).toBeOk(Cl.bool(true));
    expect(call("pause", [], guardian)).toBeOk(Cl.bool(true));
    expectErr(withdrawStx(4_000, bob, 1, 7, batch, b[1], proof), ERR.PAUSED);
    expectErr(simnet.callPublicFn(C, "deposit-stx", [Cl.uint(1), Cl.principal(alice)], alice).result, ERR.PAUSED);
    expect(commit(11, 20, ZERO)).toBeOk(Cl.uint(2));
    call("propose-unpause", []);
    simnet.mineEmptyBurnBlocks(12);
    expect(call("unpause", [])).toBeOk(Cl.bool(true));
    expect(withdrawStx(4_000, bob, 1, 7, batch, b[1], proof)).toBeOk(Cl.bool(true));
  });

  it("revoked batch roots stay dead; rewind lets the range be re-committed", () => {
    fund();
    const { b, batch } = twoBlockBatch();
    commit(1, 10, batch);
    expectErr(call("rewind-l2", [Cl.uint(0)]), ERR.NOT_PAUSED);
    call("pause", []);
    expect(call("revoke-withdrawal-root", [Cl.bufferFromHex(batch)])).toBeOk(Cl.bool(true));
    expectErr(call("rewind-l2", [Cl.uint(0)], alice), ERR.UNAUTHORIZED);
    expect(call("rewind-l2", [Cl.uint(0)])).toBeOk(Cl.bool(true));
    // the same revoked root can never come back, even for the rewound range
    expectErr(commit(1, 10, batch), ERR.ROOT_REUSED);
    // a corrected batch for the same range is accepted
    const fixed = [stxLeaf(3_000, bob, 0, 7), stxLeaf(9_999, bob, 1, 7)];
    const fixedRoot = rootOf(fixed);
    expect(commit(1, 10, fixedRoot)).toBeOk(Cl.uint(2));
    call("propose-unpause", []);
    simnet.mineEmptyBurnBlocks(12);
    call("unpause", []);
    expect(withdrawStx(3_000, bob, 0, 7, fixedRoot, fixed[0], pathOf(fixed, 0))).toBeOk(Cl.bool(true));
    // a leaf paid once can't be paid again through another root
    expect(ro("is-leaf-spent", [Cl.bufferFromHex(b[1])])).toStrictEqual(Cl.bool(false));
    expect(ro("is-leaf-spent", [Cl.bufferFromHex(fixed[0])])).toStrictEqual(Cl.bool(true));
  });

  it("no admin path outside the fenced sweep takes escrowed funds", () => {
    fund();
    const before = simnet.getAssetsMap().get("STX")!.get(`${deployer}.${C}`)!;
    for (const [fn, args] of [
      ["set-daily-cap", [Cl.none(), Cl.uint(1)]],
      ["set-challenge-blocks", [Cl.uint(3)]],
      ["set-guardian", [Cl.principal(bob), Cl.bool(true)]],
      ["update-miner", [Cl.principal(deployer)]],
    ] as const) call(fn, args as any);
    expect(simnet.getAssetsMap().get("STX")!.get(`${deployer}.${C}`)!).toBe(before);
  });
});

describe("juice-net-bridge-v2: dust-phase emergency sweep (self-destructing)", () => {
  const stxOf = (who: string) => simnet.getAssetsMap().get("STX")!.get(who) ?? 0n;
  function setup() {
    simnet.callPublicFn(C, "deposit-stx", [Cl.uint(5_000_000), Cl.principal(alice)], alice);
    call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(`${deployer}.mock-token-l2`)]);
    simnet.callPublicFn("mock-token", "mint", [Cl.uint(4_000), Cl.principal(alice)], deployer);
    call("deposit-ft-asset", [Cl.principal(TOKEN), Cl.uint(4_000), Cl.principal(alice), Cl.none()], alice);
  }

  it("happy path: paused, proposed, 144 blocks later STX then FT go to the recipient", () => {
    setup();
    const rescue = guardian; // any principal
    expectErr(call("propose-sweep", [Cl.principal(rescue)]), ERR.NOT_PAUSED);
    call("pause", []);
    expect(call("propose-sweep", [Cl.principal(rescue)])).toBeOk(Cl.bool(true));
    expectErr(call("execute-sweep", []), ERR.SWEEP_NOT_READY);
    simnet.mineEmptyBurnBlocks(143);
    expectErr(call("execute-sweep", []), ERR.SWEEP_NOT_READY);
    simnet.mineEmptyBurnBlocks(1);
    // FT can't go before the STX step
    expectErr(call("sweep-ft", [Cl.principal(TOKEN)]), ERR.SWEEP_NOT_READY);
    const before = stxOf(rescue);
    expect(call("execute-sweep", [])).toBeOk(Cl.uint(5_000_000));
    expect(stxOf(rescue)).toBe(before + 5_000_000n);
    expect(stxOf(`${deployer}.${C}`)).toBe(0n);
    expect(call("sweep-ft", [Cl.principal(TOKEN)])).toBeOk(Cl.uint(4_000));
    expect(simnet.getAssetsMap().get(".mock-token.mock")!.get(rescue)).toBe(4_000n);
  });

  it("refused: not admin, guardians, unpaused at execution", () => {
    setup();
    call("set-guardian", [Cl.principal(guardian), Cl.bool(true)]);
    call("pause", [], guardian);
    expectErr(call("propose-sweep", [Cl.principal(guardian)], guardian), ERR.UNAUTHORIZED);
    expectErr(call("propose-sweep", [Cl.principal(bob)], bob), ERR.UNAUTHORIZED);
    expect(call("propose-sweep", [Cl.principal(bob)])).toBeOk(Cl.bool(true));
    simnet.mineEmptyBurnBlocks(144);
    expectErr(call("execute-sweep", [], guardian), ERR.UNAUTHORIZED);
    call("propose-unpause", []);
    simnet.mineEmptyBurnBlocks(12);
    call("unpause", []);
    expectErr(call("execute-sweep", []), ERR.NOT_PAUSED);
  });

  it("cancel removes the proposal; renounce disables it forever", () => {
    setup();
    call("pause", []);
    call("propose-sweep", [Cl.principal(bob)]);
    expect(call("cancel-sweep", [])).toBeOk(Cl.bool(true));
    simnet.mineEmptyBurnBlocks(144);
    expectErr(call("execute-sweep", []), ERR.NO_SWEEP);
    expectErr(call("renounce-sweep", [], bob), ERR.UNAUTHORIZED);
    expect(call("renounce-sweep", [])).toBeOk(Cl.bool(true));
    expectErr(call("propose-sweep", [Cl.principal(bob)]), ERR.SWEEP_DISABLED);
    expect(cvToValue(ro("get-sweep-state", []) as any)).toMatchObject({ open: { value: false }, renounced: { value: true } });
  });

  it("expires ~60 days (8640 burn blocks) after deploy", () => {
    setup();
    call("pause", []);
    call("propose-sweep", [Cl.principal(bob)]);
    simnet.mineEmptyBurnBlocks(8640);
    expectErr(call("execute-sweep", []), ERR.SWEEP_DISABLED);
    expectErr(call("propose-sweep", [Cl.principal(bob)]), ERR.SWEEP_DISABLED);
  });
});
