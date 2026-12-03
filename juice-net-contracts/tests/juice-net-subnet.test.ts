import { describe, expect, it } from "vitest";
import { Cl, ClarityType, cvToValue } from "@stacks/transactions";

const accounts = simnet.getAccounts();
const deployer = accounts.get("deployer")!;
const alice = accounts.get("wallet_1")!;
const guardian = accounts.get("wallet_2")!;
const bob = accounts.get("wallet_3")!;

const C = "juice-net-subnet";
const TOKEN = `${deployer}.mock-token`;
const L2_TOKEN = `${deployer}.mock-token-l2`; // any principal: the subnet-side twin

const ERR = {
  INVALID_MINER: 2,
  INVALID_MERKLE_ROOT: 8,
  UNAUTHORIZED: 17,
  PAUSED: 100,
  CHALLENGE_WINDOW: 102,
  NO_DAILY_CAP: 103,
  DAILY_CAP: 104,
  COOLDOWN: 106,
  NOT_GUARDIAN: 108,
};

const call = (fn: string, args: any[], sender = deployer) => simnet.callPublicFn(C, fn, args, sender).result;
const ro = (fn: string, args: any[]) => simnet.callReadOnlyFn(C, fn, args, deployer).result;
const expectErr = (r: any, code: number) => expect(r).toBeErr(Cl.int(code));

/** Commit a subnet block whose withdrawal root is `root`, as the miner. */
function commit(root: Uint8Array | string, sender = deployer) {
  const h = simnet.blockHeight - 1;
  const tip = simnet.callReadOnlyFn("mock-token", "id-at", [Cl.uint(h)], deployer).result as any;
  const tipHash = tip.value; // (some (buff 32))
  return call(
    "commit-block",
    [Cl.bufferFromHex("11".repeat(32)), Cl.uint(1), tipHash, Cl.uint(h), typeof root === "string" ? Cl.bufferFromHex(root) : Cl.buffer(root)],
    sender,
  );
}

/** A single-leaf withdrawal tree: root = leaf, no siblings. */
function stxLeaf(amount: number, recipient: string, id = 0, height = 1): string {
  const r = ro("leaf-hash-withdraw-stx", [Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height)]) as any;
  return r.value as string;
}
function ftLeaf(amount: number, recipient: string, id = 0, height = 1): string {
  const r = ro("leaf-hash-withdraw-ft", [Cl.principal(TOKEN), Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height)]) as any;
  return r.value as string;
}
const withdrawStx = (amount: number, recipient: string, leaf: string, sender = recipient, id = 0, height = 1) =>
  call(
    "withdraw-stx",
    [Cl.uint(amount), Cl.principal(recipient), Cl.uint(id), Cl.uint(height), Cl.bufferFromHex(leaf), Cl.bufferFromHex(leaf), Cl.list([])],
    sender,
  );

describe("juice-net-subnet: Hiro flows", () => {
  it("deposits STX with the node's event", () => {
    const r = simnet.callPublicFn(C, "deposit-stx", [Cl.uint(1_000_000), Cl.principal(alice)], alice);
    expect(r.result).toBeOk(Cl.bool(true));
    const ev = r.events.find((e: any) => e.event === "print_event") as any;
    expect(cvToValue(ev.data.value)).toMatchObject({ event: { value: "deposit-stx" } });
  });

  it("deposits a registered FT", () => {
    expect(call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)])).toBeOk(Cl.bool(true));
    simnet.callPublicFn("mock-token", "mint", [Cl.uint(5_000), Cl.principal(alice)], deployer);
    expect(call("deposit-ft-asset", [Cl.principal(TOKEN), Cl.uint(5_000), Cl.principal(alice), Cl.none()], alice)).toBeOk(Cl.bool(true));
  });

  it("only the miner commits", () => {
    expectErr(commit("22".repeat(32), alice), ERR.INVALID_MINER);
    expect(commit("22".repeat(32))).toBeOk(Cl.bufferFromHex("11".repeat(32)));
  });
});

describe("juice-net-subnet: challenge window and caps", () => {
  it("pays a proven STX withdrawal only after the challenge window, within the daily cap", () => {
    simnet.callPublicFn(C, "deposit-stx", [Cl.uint(10_000_000), Cl.principal(alice)], alice);
    const leaf = stxLeaf(2_000_000, bob);
    expect(commit(leaf)).toBeOk(Cl.bufferFromHex("11".repeat(32)));

    expectErr(withdrawStx(2_000_000, bob, leaf), ERR.CHALLENGE_WINDOW);
    simnet.mineEmptyBurnBlocks(6);
    // No cap set for STX yet: nothing can leave.
    expectErr(withdrawStx(2_000_000, bob, leaf), ERR.NO_DAILY_CAP);
    expect(call("set-daily-cap", [Cl.none(), Cl.uint(1_000_000)])).toBeOk(Cl.bool(true));
    expectErr(withdrawStx(2_000_000, bob, leaf), ERR.DAILY_CAP);
    expect(call("set-daily-cap", [Cl.none(), Cl.uint(5_000_000)])).toBeOk(Cl.bool(true));

    const before = simnet.getAssetsMap().get("STX")!.get(bob)!;
    expect(withdrawStx(2_000_000, bob, leaf)).toBeOk(Cl.bool(true));
    expect(simnet.getAssetsMap().get("STX")!.get(bob)!).toBe(before + 2_000_000n);
    // Same leaf twice: refused (Hiro's processed-leaves check).
    expectErr(withdrawStx(2_000_000, bob, leaf), 9);
  });

  it("pays a proven FT withdrawal after the window, capped", () => {
    call("register-new-ft-contract", [Cl.principal(TOKEN), Cl.principal(L2_TOKEN)]);
    simnet.callPublicFn("mock-token", "mint", [Cl.uint(5_000), Cl.principal(alice)], deployer);
    call("deposit-ft-asset", [Cl.principal(TOKEN), Cl.uint(5_000), Cl.principal(alice), Cl.none()], alice);
    const leaf = ftLeaf(1_000, bob);
    commit(leaf);
    simnet.mineEmptyBurnBlocks(6);
    expect(call("set-daily-cap", [Cl.some(Cl.principal(TOKEN)), Cl.uint(1_000)])).toBeOk(Cl.bool(true));
    const r = call(
      "withdraw-ft-asset",
      [Cl.principal(TOKEN), Cl.uint(1_000), Cl.principal(bob), Cl.uint(0), Cl.uint(1), Cl.none(), Cl.none(), Cl.bufferFromHex(leaf), Cl.bufferFromHex(leaf), Cl.list([])],
      bob,
    );
    expect(r).toBeOk(Cl.bool(true));
    expect(simnet.getAssetsMap().get(".mock-token.mock")!.get(bob)).toBe(1_000n);
  });

  it("rejects a root that was never committed", () => {
    const leaf = stxLeaf(1, bob, 7);
    expectErr(withdrawStx(1, bob, leaf), ERR.INVALID_MERKLE_ROOT);
  });
});

describe("juice-net-subnet: pause, unpause, rollback, admin", () => {
  it("guardian pause blocks deposits and withdrawals; unpause needs 12 Bitcoin blocks", () => {
    simnet.callPublicFn(C, "deposit-stx", [Cl.uint(5_000_000), Cl.principal(alice)], alice);
    call("set-daily-cap", [Cl.none(), Cl.uint(5_000_000)]);
    const leaf = stxLeaf(1_000_000, bob, 3);
    commit(leaf);
    simnet.mineEmptyBurnBlocks(6);

    expectErr(call("pause", [], alice), ERR.NOT_GUARDIAN);
    expect(call("set-guardian", [Cl.principal(guardian), Cl.bool(true)])).toBeOk(Cl.bool(true));
    expect(call("pause", [], guardian)).toBeOk(Cl.bool(true));

    expectErr(simnet.callPublicFn(C, "deposit-stx", [Cl.uint(1), Cl.principal(alice)], alice).result, ERR.PAUSED);
    expectErr(withdrawStx(1_000_000, bob, leaf, bob, 3), ERR.PAUSED);
    // Commits keep going while paused (the node must not stall).
    expect(commit("33".repeat(32))).toBeOk(Cl.bufferFromHex("11".repeat(32)));

    expectErr(call("propose-unpause", [], guardian), ERR.UNAUTHORIZED);
    expect(call("propose-unpause", [])).toBeOk(expect.anything());
    expectErr(call("unpause", []), ERR.COOLDOWN);
    simnet.mineEmptyBurnBlocks(12);
    expect(call("unpause", [])).toBeOk(Cl.bool(true));
    expect(withdrawStx(1_000_000, bob, leaf, bob, 3)).toBeOk(Cl.bool(true));
  });

  it("revokes a bad withdrawal root only while paused", () => {
    simnet.callPublicFn(C, "deposit-stx", [Cl.uint(5_000_000), Cl.principal(alice)], alice);
    call("set-daily-cap", [Cl.none(), Cl.uint(5_000_000)]);
    const leaf = stxLeaf(1_000_000, bob, 4);
    commit(leaf);
    expectErr(call("revoke-withdrawal-root", [Cl.bufferFromHex(leaf)]), 101);
    call("pause", []);
    expect(call("revoke-withdrawal-root", [Cl.bufferFromHex(leaf)])).toBeOk(Cl.bool(true));
    call("propose-unpause", []);
    simnet.mineEmptyBurnBlocks(12);
    call("unpause", []);
    expectErr(withdrawStx(1_000_000, bob, leaf, bob, 4), ERR.INVALID_MERKLE_ROOT);
    // The miner re-committing the revoked root (its window long passed) must not revive it.
    simnet.mineEmptyBurnBlocks(1);
    commit(leaf);
    simnet.mineEmptyBurnBlocks(7);
    expect(ro("is-root-revoked", [Cl.bufferFromHex(leaf)])).toStrictEqual(Cl.bool(true));
    expectErr(withdrawStx(1_000_000, bob, leaf, bob, 4), ERR.INVALID_MERKLE_ROOT);
  });

  it("admin transfer is two-step", () => {
    expect(call("update-admin", [Cl.principal(alice)])).toBeOk(Cl.bool(true));
    // Not admin yet: alice can't set a guardian.
    expectErr(call("set-guardian", [Cl.principal(bob), Cl.bool(true)], alice), ERR.UNAUTHORIZED);
    expect(call("accept-admin", [], alice)).toBeOk(Cl.bool(true));
    expect(call("set-guardian", [Cl.principal(bob), Cl.bool(true)], alice)).toBeOk(Cl.bool(true));
    expectErr(call("set-guardian", [Cl.principal(bob), Cl.bool(true)]), ERR.UNAUTHORIZED);
  });

  it("challenge blocks stay within bounds", () => {
    expectErr(call("set-challenge-blocks", [Cl.uint(2)]), 107);
    expect(call("set-challenge-blocks", [Cl.uint(3)])).toBeOk(Cl.bool(true));
  });
});
