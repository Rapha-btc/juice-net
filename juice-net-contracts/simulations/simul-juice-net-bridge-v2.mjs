// simul-juice-net-bridge-v2.mjs
// stxer mainnet-fork harness for contracts/juice-net-bridge-v2.clar (batched
// settlement + dust-phase sweep). Nothing is broadcast.
//
// Deploys the exact ship bytes of the worthless test token and the bridge as
// SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22.juice-net-bridge-v2, reusing the LIVE
// SPV9K21….subnet-traits. Covers: admin setup; deposits (real mainnet STX
// holder, test token); commit-batch tip/miner/range rules, one per Stacks block
// and one per Bitcoin burn block; heartbeat (empty root); withdrawals proven
// leaf -> block root -> batch root over multi-block batches (trees built here
// with the node's hash), challenge window, height-in-range, replay, caps;
// pause/unpause, revoke + rewind-l2 + re-commit; dust-phase sweep (refusals,
// 144-block delay, happy path STX + FT, renounce, expiry); two-step admin; no
// admin path to the escrow other than the fenced sweep.
//
// Run: (cd simulations && npm i && node simul-juice-net-bridge-v2.mjs)
//   STACKS_NODE=<url> overrides; default = Juice box, Hiro if it is down.
import crypto from "node:crypto";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { execFileSync } from "node:child_process";
import { fileURLToPath } from "node:url";
import {
  uintCV, bufferCV, noneCV, someCV, trueCV, falseCV, listCV, tupleCV,
  principalCV, standardPrincipalCV, contractPrincipalCV,
  deserializeCV, cvToString, getAddressFromPrivateKey,
  makeUnsignedContractDeploy, makeUnsignedContractCall, PostConditionMode,
} from "@stacks/transactions";
import { SimulationBuilder, submitSimulationSteps, getNonce, setSender } from "stxer";
import { installChunkedSubmit } from "./_chunked-submit.mjs";
installChunkedSubmit(40);

const HERE = path.dirname(fileURLToPath(import.meta.url));
const ROOT = path.resolve(HERE, "..");
const JUICE = "http://77.42.3.101/stacks-api", HIRO = "https://api.hiro.so";
const D = "SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22"; // chavita.btc, faktory-dao account 0
const STX_WHALE = "SP354663MXNWN2B6HKNBYD8JBNJK2ZNBZE764X1RR";
const mk = (n) => getAddressFromPrivateKey(String(n).repeat(64).slice(0, 64) + "01", "mainnet");
const MINER = mk(2), GUARDIAN = mk(3), STRANGER = mk(4), USER = mk(5), RESCUE = mk(6), RCPT = mk(7), NEW_ADMIN = mk(8);
const NAME = "juice-net-bridge-v2", TRAITS = "subnet-traits", TOKEN = "juice-net-test-token";
const BR = `${D}.${NAME}`, TK = `${D}.${TOKEN}`;
const STX_CAP = 50_000_000n, TK_CAP = 5_000_000n;
const ZERO = "0x" + "00".repeat(32);

// ---------------------------------------------------------------------------
const S = { sid: null, passed: 0, checks: 0, group: "", groups: {}, fails: [], notes: [], findings: [], rows: [] };
class Stop extends Error {}
function plain(c) {
  switch (c.type) {
    case "uint": case "int": return BigInt(c.value);
    case "true": return true; case "false": return false;
    case "none": return null; case "some": return plain(c.value);
    case "ok": return { ok: plain(c.value) }; case "err": return { err: plain(c.value) };
    case "tuple": return Object.fromEntries(Object.entries(c.value).map(([k, v]) => [k, plain(v)]));
    case "list": return c.value.map(plain);
    default: return c.value;
  }
}
const show = (v) => JSON.stringify(v, (k, x) => (typeof x === "bigint" ? `u${x}` : x));
const group = (g) => { S.group = g; console.log(`\n=== ${g} ===`); };
function check(label, ok, detail = "") {
  S.checks++; S.groups[S.group] ??= [0, 0]; S.groups[S.group][1]++;
  if (ok) { S.passed++; S.groups[S.group][0]++; } else S.fails.push(`${S.checks}. [${S.group}] ${label}: ${String(detail).slice(0, 400)}`);
  S.rows.push({ n: S.checks, group: S.group, label, passed: !!ok, detail: String(detail).slice(0, 300) });
  console.log(`${ok ? "PASS" : "FAIL"} ${S.checks}. ${label}${detail ? `: ${String(detail).slice(0, 400)}` : ""}`);
  return ok;
}
function must(label, ok, detail = "") { if (!check(label, ok, detail)) throw new Stop(`STOP at check ${S.checks} (${label})`); }
const note = (s) => { S.notes.push(s); console.log(`  note: ${s}`); };
const finding = (s) => { S.findings.push(s); console.log(`  FINDING: ${s}`); };
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));
async function retry(fn) {
  for (let i = 0; ; i++) {
    try { return await fn(); } catch (e) {
      const m = String(e?.message ?? e);
      if (i < 8 && /ECONNRESET|fetch failed|socket hang|timed? ?out|\b(429|500|502|503|504|520|522|524)\b|ETIMEDOUT|EAI_AGAIN|Too Many/i.test(m)) { await sleep(5000 * 2 ** Math.min(i, 4)); continue; }
      throw e;
    }
  }
}
async function evalIn(cid, code) {
  const out = await retry(() => submitSimulationSteps(S.sid, { steps: [{ TenureExtend: { cause: "Extended" } }, { Eval: [D, "", cid, code] }] }));
  const r = out.steps[1];
  if (!r?.Eval || !("Ok" in r.Eval)) throw new Error(`eval failed in ${cid}: ${JSON.stringify(r).slice(0, 300)} :: ${code.slice(0, 200)}`);
  return plain(deserializeCV(r.Eval.Ok));
}
const P_ = (s) => (s.includes(".") ? contractPrincipalCV(...s.split(".")) : standardPrincipalCV(s));
const E = (n) => (v) => v?.err === BigInt(n);
const OK = (v) => v?.ok !== undefined;
async function send(sender, cid, fn, args) {
  const [ca, cn] = cid.split(".");
  const t = await makeUnsignedContractCall({ contractAddress: ca, contractName: cn, functionName: fn, functionArgs: args,
    nonce: await retry(() => getNonce(S.sid, sender)), network: "mainnet", publicKey: "", fee: 0, postConditionMode: PostConditionMode.Allow });
  setSender(t, sender);
  const out = await retry(() => submitSimulationSteps(S.sid, { steps: [{ TenureExtend: { cause: "Extended" } }, { Transaction: t.serialize() }] }));
  const st = out.steps[1]?.Transaction;
  if (!st || "Err" in st) return { res: null, vm: { engine: JSON.stringify(st?.Err ?? st).slice(0, 300) } };
  const ok = st.Ok;
  let res = null;
  try { res = plain(deserializeCV(ok.result)); } catch { res = null; }
  return { res, vm: ok.vm_error ? { vm: ok.vm_error } : null, receipt: ok };
}
async function tx(label, sender, cid, fn, args, want) {
  const r = await send(sender, cid, fn, args);
  const ok = !r.vm && (typeof want === "function" ? want(r.res) : show(r.res) === show(want));
  check(label, ok, r.vm ? `VM ${show(r.vm)}` : show(r.res));
  return r;
}
async function deployRaw(sender, name, code, clarityVersion) {
  const raw = await makeUnsignedContractDeploy({ contractName: name, codeBody: code, clarityVersion, nonce: await retry(() => getNonce(S.sid, sender)), network: "mainnet", publicKey: "", fee: 0, postConditionMode: PostConditionMode.Allow });
  setSender(raw, sender);
  const out = await retry(() => submitSimulationSteps(S.sid, { steps: [{ TenureExtend: { cause: "Extended" } }, { Transaction: raw.serialize() }] }));
  const st = out.steps[1];
  const t = st?.Transaction?.Ok;
  const ok = !!t && !t.vm_error && cvToString(deserializeCV(t.result)).startsWith("(ok");
  return { ok, payloadType: raw.payload.payloadType, detail: JSON.stringify(st).slice(0, 600) };
}
async function advance(n) {
  if (n <= 0) return;
  const out = await retry(() => submitSimulationSteps(S.sid, { steps: [{ AdvanceBlocks: { bitcoin_blocks: n, stacks_blocks_per_bitcoin: 1 } }] }));
  const r = out.steps[0]?.AdvanceBlocks;
  must(`advance ${n} burn blocks`, r && !("Err" in r), JSON.stringify(r).slice(0, 200));
}
const burn = () => evalIn(BR, "burn-block-height");
const stxOf = (w) => evalIn(BR, `(stx-get-balance '${w})`);
const tkOf = async (w) => (await evalIn(TK, `(get-balance '${w})`)).ok;
const buf = (h) => bufferCV(Buffer.from(h.replace(/^0x/, ""), "hex"));
const rnd32 = () => crypto.randomBytes(32).toString("hex");
const hx = (v) => (v == null ? v : "0x" + String(v).replace(/^0x/, ""));

// a Stacks block the chain already has: (height, id-header-hash)
async function chainTip(back = 1n) {
  const h = (await evalIn(BR, "stacks-block-height")) - back;
  const id = hx(await evalIn(BR, `(get-stacks-block-info? id-header-hash u${h})`));
  return { h, id };
}
// --- Merkle, as the node (stacks-common MerkleTree) and the bridge fold ---
const H = (tag, ...parts) => crypto.createHash("sha512-256").update(Buffer.concat([Buffer.from([tag]), ...parts.map((p) => Buffer.from(p.replace(/^0x/, ""), "hex"))])).digest("hex");
const nodeH = (l, r) => "0x" + H(1, l, r);
function rows(bottom) {
  let row = [...bottom];
  if (row.length <= 1) return [row];
  const out = [];
  for (;;) {
    if (row.length % 2) row.push(row[row.length - 1]);
    out.push(row);
    const next = [];
    for (let i = 0; i < row.length; i += 2) next.push(nodeH(row[i], row[i + 1]));
    if (next.length === 1) { out.push(next); return out; }
    row = next;
  }
}
const rootOf = (b) => (b.length ? rows(b).at(-1)[0] : ZERO);
function pathOf(b, index) {
  const rs = rows(b); const p = []; let i = index;
  for (let l = 0; l < rs.length - 1; l++) { const s = i % 2 ? i - 1 : i + 1; p.push({ hash: rs[l][s], left: i % 2 === 1 }); i = Math.floor(i / 2); }
  return p;
}
const blockBottom = (leaves) => (leaves.length === 1 ? [leaves[0], leaves[0]] : leaves); // Hiro duplicates a lone leaf
const sibs = (p) => listCV(p.map((s) => tupleCV({ hash: buf(s.hash), "is-left-side": s.left ? trueCV() : falseCV() })));

let L2_TO = 0n;
const batchArgs = (from, to, tip, root, l2tip = rnd32()) => [uintCV(from), uintCV(to), buf(l2tip), buf(tip.id), uintCV(tip.h), buf(root)];
// one batch per Bitcoin burn block AND per Stacks block: advance one burn block first
async function batchOk(label, sender, from, to, root) { await advance(1); const r = await tx(label, sender, BR, "commit-batch", batchArgs(from, to, await chainTip(1n), root), OK); if (r.res?.ok !== undefined) L2_TO = to; return r; }
const leafStx = async (amount, to, id, h) => hx(await evalIn(BR, `(leaf-hash-withdraw-stx u${amount} '${to} u${id} u${h})`));
const leafFt = async (amount, to, id, h) => hx(await evalIn(BR, `(leaf-hash-withdraw-ft '${TK} u${amount} '${to} u${id} u${h})`));
const wStx = (amount, to, id, h, root, leaf, p = []) => [uintCV(amount), P_(to), uintCV(id), uintCV(h), buf(root), buf(leaf), sibs(p)];
const wFt = (amount, to, id, h, root, leaf, p = []) => [P_(TK), uintCV(amount), P_(to), uintCV(id), uintCV(h), noneCV(), noneCV(), buf(root), buf(leaf), sibs(p)];

// ---------------------------------------------------------------------------
// deploy bytes
const FMT_DIR = fs.mkdtempSync(path.join(os.tmpdir(), "jns-fmt-"));
fs.writeFileSync(`${FMT_DIR}/Clarinet.toml`, '[project]\nname = "fmt"\n');
function stripClarity(src) {
  // whole-line comments dropped, trailing comments cut (string-literal aware)
  const out = [];
  for (const line of src.split("\n")) {
    let inStr = false, cut = -1;
    for (let i = 0; i < line.length; i++) {
      const c = line[i];
      if (c === '"') inStr = !inStr;
      else if (c === ";" && !inStr) { cut = i; break; }
    }
    const code = (cut >= 0 ? line.slice(0, cut) : line).replace(/\s+$/, "");
    if (cut >= 0 && code.trim() === "") continue;
    out.push(code);
  }
  return out.join("\n");
}
function deployForm(src) {
  const fmt = execFileSync("clarinet", ["format", "--stdin"], { input: stripClarity(src), encoding: "utf8", cwd: FMT_DIR, maxBuffer: 1 << 24 });
  return fmt.split("\n").filter((l) => l.trim()).join("\n") + "\n\n";
}
async function pickNode() {
  if (process.env.STACKS_NODE) return process.env.STACKS_NODE;
  try { const r = await fetch(`${JUICE}/v2/info`, { signal: AbortSignal.timeout(6000) }); if (r.ok) return JUICE; } catch {}
  return HIRO;
}
async function liveSource(node, cid) {
  const [a, n] = cid.split(".");
  return retry(async () => {
    const r = await fetch(`${node}/v2/contracts/source/${a}/${n}?proof=0`);
    if (r.status === 429) throw new Error("429");
    if (r.status === 404) return null;
    if (!r.ok) throw new Error(`HTTP ${r.status}`);
    return (await r.json()).source;
  });
}

async function main() {
  const NODE = await pickNode();
  const sha = (s) => crypto.createHash("sha256").update(s).digest("hex");
  const sha512_256 = (s) => crypto.createHash("sha512-256").update(s).digest("hex");
  console.log(`node ${NODE}`);
  if (!(await liveSource(NODE, `${D}.${TRAITS}`))) throw new Error(`${D}.${TRAITS} must already be live (reused)`);
  const src = {}; const toDeploy = [];
  for (const n of [TOKEN, NAME]) {
    const raw = fs.readFileSync(path.join(ROOT, "contracts", `${n}.clar`), "utf8");
    const bytes = deployForm(raw);
    if (bytes.includes(";")) throw new Error(`a ';' survived in ${n}`);
    if (Buffer.byteLength(bytes) >= 100_000) throw new Error(`${n} deploy bytes >= 100000`);
    src[n] = { raw, bytes };
    console.log(`${n}: source ${Buffer.byteLength(raw)} B -> deploy ${Buffer.byteLength(bytes)} B sha256 ${sha(bytes)} sha512/256 ${sha512_256(bytes)}`);
    const live = await liveSource(NODE, `${D}.${n}`);
    if (n === NAME && live) throw new Error(`${D}.${n} already on mainnet`);
    if (!live) toDeploy.push(n);
  }

  const b = SimulationBuilder.new({ stacksNodeAPI: NODE });
  if (process.env.FORK_BLOCK) b.useBlockHeight(Number(process.env.FORK_BLOCK));
  b.withSender(D).addEvalCode(`${D}.${TRAITS}`, "burn-block-height");
  S.sid = await retry(() => b.run());
  const URL = `https://stxer.xyz/simulations/mainnet/${S.sid}`;
  console.log(`View: ${URL}`);

  group("D deploy (exact ship bytes; live subnet-traits reused)");
  let clarity = null;
  for (const n of toDeploy) {
    let done = false;
    for (const v of [null, 6, 5, 4]) {
      const r = await deployRaw(D, n, src[n].bytes, v);
      if (r.ok) { must(`D deploy ${n} (${Buffer.byteLength(src[n].bytes)} B) as ${v == null ? "UNVERSIONED" : `Clarity ${v}`}`, true); if (n === NAME) clarity = v; done = true; break; }
      console.log(`  ${n} as ${v == null ? "unversioned" : `Clarity ${v}`} failed: ${r.detail.slice(0, 200)}`);
    }
    must(`D ${n} deployed`, done);
  }
  if (clarity !== null) note(`fork epoch refused an unversioned deploy; pinned Clarity ${clarity}. Mainnet after Stacks 4.1 (burn 979500) deploys unversioned; stxer can't cross that epoch`);
  const ch = (await evalIn(BR, `(unwrap-panic (contract-hash? '${BR}))`)).replace(/^0x/, "");
  check("D contract-hash? == sha512/256 of the deploy bytes", ch === sha512_256(src[NAME].bytes), ch);
  const cfg0 = await evalIn(BR, "(get-juice-config)");
  check("D initial: admin = miner = deployer, not paused, challenge 6, no batch", cfg0.admin === D && cfg0.miner === D && cfg0.paused === false && cfg0["challenge-blocks"] === 6n && cfg0["last-l2-to"] === 0n, show(cfg0));
  const sw0 = await evalIn(BR, "(get-sweep-state)");
  check("D sweep open, expires = deploy burn + 8640, delay 144", sw0.open === true && sw0.delay === 144n && sw0["expires-at"] === (await burn()) + 8640n, show(sw0));

  group("A admin setup");
  await tx("A1 STRANGER update-miner -> 17", STRANGER, BR, "update-miner", [P_(STRANGER)], E(17));
  await tx("A2 update-miner(MINER)", D, BR, "update-miner", [P_(MINER)], OK);
  await tx("A3 set-guardian(GUARDIAN)", D, BR, "set-guardian", [P_(GUARDIAN), trueCV()], OK);
  await tx("A4 register test token", D, BR, "register-new-ft-contract", [P_(TK), P_(`${D}.l2-test-token`)], OK);
  await tx(`A5 STX cap ${STX_CAP}`, D, BR, "set-daily-cap", [noneCV(), uintCV(STX_CAP)], OK);
  await tx(`A6 test token cap ${TK_CAP}`, D, BR, "set-daily-cap", [someCV(P_(TK)), uintCV(TK_CAP)], OK);
  await tx("A7 mint 100 JNTEST to USER", D, TK, "mint", [uintCV(100_000_000n), P_(USER)], OK);

  group("P deposits (unchanged events)");
  const b0 = await stxOf(BR);
  const dep = await tx("P1 STX_WHALE deposit-stx 120 STX", STX_WHALE, BR, "deposit-stx", [uintCV(120_000_000n), P_(STX_WHALE)], OK);
  check("P2 bridge +120 STX", (await stxOf(BR)) - b0 === 120_000_000n);
  const prints = (dep.receipt?.events ?? []).map((e) => (typeof e === "string" ? JSON.parse(e) : e)).filter((e) => e.contract_event).map((e) => {
    const c = e.contract_event; const raw = c.raw_value ?? c.value?.hex ?? c.value;
    try { return cvToString(deserializeCV(String(raw).replace(/^0x/, ""))); } catch { return String(JSON.stringify(c)); }
  });
  check("P3 deposit print unchanged: {event \"deposit-stx\", sender, amount}", prints.some((p) => p.includes('"deposit-stx"') && p.includes("amount u120000000") && p.includes(STX_WHALE)), show(prints).slice(0, 300));
  await tx("P4 USER deposit-ft-asset 40 JNTEST", USER, BR, "deposit-ft-asset", [P_(TK), uintCV(40_000_000n), P_(USER), noneCV()], OK);

  group("C commit-batch rules");
  {
    const cur = await evalIn(BR, "stacks-block-height");
    await tx("C1 target = current block (no id) -> 12", MINER, BR, "commit-batch", batchArgs(1n, 5n, { h: cur, id: "11".repeat(32) }, rnd32()), E(12));
    const t1 = await chainTip(1n);
    await tx("C2 wrong id-header-hash -> 11", MINER, BR, "commit-batch", batchArgs(1n, 5n, { h: t1.h, id: "22".repeat(32) }, rnd32()), E(11));
    await tx("C3 STRANGER -> 2", STRANGER, BR, "commit-batch", batchArgs(1n, 5n, t1, rnd32()), E(2));
    await tx("C4 admin (not miner) -> 2", D, BR, "commit-batch", batchArgs(1n, 5n, t1, rnd32()), E(2));
    await tx("C5 l2-from 0 -> 110", MINER, BR, "commit-batch", batchArgs(0n, 5n, t1, rnd32()), E(110));
    await tx("C6 from > to -> 110", MINER, BR, "commit-batch", batchArgs(6n, 5n, t1, rnd32()), E(110));
    const R0 = hx(rnd32());
    await batchOk("C7 MINER commit-batch [1..5] -> ok", MINER, 1n, 5n, R0);
    await tx("C8 a second batch in the same Stacks + burn block -> 1", MINER, BR, "commit-batch", batchArgs(6n, 9n, await chainTip(1n), rnd32()), E(1));
    await advance(1);
    await tx("C9 overlapping range [5..9] -> 110", MINER, BR, "commit-batch", batchArgs(5n, 9n, await chainTip(1n), rnd32()), E(110));
    await tx("C10 reusing a committed root -> 111", MINER, BR, "commit-batch", batchArgs(6n, 9n, await chainTip(1n), R0), E(111));
    await batchOk("C11 gap allowed (skipped empty blocks) [20..30]", MINER, 20n, 30n, hx(rnd32()));
    check("C12 get-root-range(R0) = [1,5]", show(await evalIn(BR, `(get-root-range ${R0})`)) === show({ "l2-from": 1n, "l2-to": 5n }));
  }

  group("H heartbeat");
  await batchOk("H1 empty batch [31..5000] with zero root -> ok", MINER, 31n, 5000n, ZERO);
  check("H2 zero root not registered", (await evalIn(BR, `(get-root-range ${ZERO})`)) === null);
  await batchOk("H3 a second heartbeat with the zero root -> ok", MINER, 5001n, 9000n, ZERO);
  check("H4 last-l2-to = 9000", (await evalIn(BR, "(get-juice-config)"))["last-l2-to"] === 9000n);

  group("W withdrawals against batch roots");
  // two L2 blocks with withdrawals (heights 9005, 9010) in batch [9001..9100]
  const a = [await leafStx(1_000_000n, RCPT, 0n, 9005n), await leafStx(2_000_000n, USER, 1n, 9005n), await leafStx(3_000_000n, RCPT, 2n, 9005n)];
  const bl = [await leafStx(4_000_000n, RCPT, 0n, 9010n)];
  const ft = [await leafFt(4_000_000n, RCPT, 1n, 9010n)];
  const bBlock = [...bl, ...ft];
  const rA = rootOf(blockBottom(a)), rB = rootOf(blockBottom(bBlock));
  const batch = rootOf([rA, rB]);
  await batchOk("W1 batch [9001..9100] over 2 withdrawal blocks", MINER, 9001n, 9100n, batch);
  const pA1 = [...pathOf(blockBottom(a), 1), ...pathOf([rA, rB], 0)];
  await tx("W2 right away -> 102", USER, BR, "withdraw-stx", wStx(2_000_000n, USER, 1n, 9005n, batch, a[1], pA1), E(102));
  await advance(6);
  const u0 = await stxOf(USER);
  await tx("W3 a[1] leaf -> block A -> batch root -> ok", STRANGER, BR, "withdraw-stx", wStx(2_000_000n, USER, 1n, 9005n, batch, a[1], pA1), OK);
  check("W4 USER +2 STX", (await stxOf(USER)) - u0 === 2_000_000n);
  await tx("W5 replay -> 9", USER, BR, "withdraw-stx", wStx(2_000_000n, USER, 1n, 9005n, batch, a[1], pA1), E(9));
  const pA2 = [...pathOf(blockBottom(a), 2), ...pathOf([rA, rB], 0)];
  await tx("W6 a[2] (odd-row duplicate path) -> ok", RCPT, BR, "withdraw-stx", wStx(3_000_000n, RCPT, 2n, 9005n, batch, a[2], pA2), OK);
  const pB0 = [...pathOf(blockBottom(bBlock), 0), ...pathOf([rA, rB], 1)];
  await tx("W7 block B STX leaf -> ok", RCPT, BR, "withdraw-stx", wStx(4_000_000n, RCPT, 0n, 9010n, batch, bl[0], pB0), OK);
  const pBF = [...pathOf(blockBottom(bBlock), 1), ...pathOf([rA, rB], 1)];
  await tx("W8 block B FT leaf -> ok", RCPT, BR, "withdraw-ft-asset", wFt(4_000_000n, RCPT, 1n, 9010n, batch, ft[0], pBF), OK);
  check("W9 RCPT holds 4 JNTEST", (await tkOf(RCPT)) === 4_000_000n);
  await tx("W10 wrong sibling side -> 7", RCPT, BR, "withdraw-stx", wStx(1_000_000n, RCPT, 0n, 9005n, batch, a[0], pA1), E(7));
  // height outside the batch range
  const out = [await leafStx(1_000_000n, RCPT, 0n, 9500n), await leafStx(1_000_000n, RCPT, 1n, 9500n)];
  const rOut = rootOf(out);
  await batchOk("W11 batch [9101..9200] whose tree holds a height-9500 leaf", MINER, 9101n, 9200n, rOut);
  await advance(6);
  await tx("W12 leaf height outside its batch range -> 112", RCPT, BR, "withdraw-stx", wStx(1_000_000n, RCPT, 0n, 9500n, rOut, out[0], pathOf(out, 0)), E(112));
  const used = (await evalIn(BR, "(get-daily-cap none)"))["used-today"];
  const big = [await leafStx(STX_CAP, RCPT, 0n, 9300n)];
  const rBig = rootOf(blockBottom(big));
  await batchOk("W13 batch with a 50 STX withdrawal", MINER, 9201n, 9300n, rBig);
  await advance(6);
  if (used + STX_CAP > STX_CAP) await tx("W14 over the daily cap -> 104", RCPT, BR, "withdraw-stx", wStx(STX_CAP, RCPT, 0n, 9300n, rBig, big[0], pathOf(blockBottom(big), 0)), E(104));
  else note("W14 skipped: day rolled over");

  group("X pause, revoke, rewind");
  const bad = [await leafStx(10_000_000n, MINER, 0n, 9350n)];
  const rBad = rootOf(blockBottom(bad));
  await batchOk("X1 bad batch [9301..9400]", MINER, 9301n, 9400n, rBad);
  await tx("X2 GUARDIAN pause", GUARDIAN, BR, "pause", [], OK);
  await tx("X3 paused: deposit -> 100", STX_WHALE, BR, "deposit-stx", [uintCV(1_000_000n), P_(STX_WHALE)], E(100));
  await batchOk("X4 paused: commit-batch heartbeat still works", MINER, 9401n, 9500n, ZERO);
  await tx("X5 GUARDIAN revoke -> 17", GUARDIAN, BR, "revoke-withdrawal-root", [buf(rBad)], E(17));
  await tx("X6 admin revoke rBad", D, BR, "revoke-withdrawal-root", [buf(rBad)], OK);
  await tx("X7 GUARDIAN rewind-l2 -> 17", GUARDIAN, BR, "rewind-l2", [uintCV(9300n)], E(17));
  await tx("X8 admin rewind-l2 9300", D, BR, "rewind-l2", [uintCV(9300n)], OK);
  await advance(1);
  await tx("X9 re-commit the revoked root for the rewound range -> 111", MINER, BR, "commit-batch", batchArgs(9301n, 9500n, await chainTip(1n), rBad), E(111));
  const good = [await leafStx(1_000_000n, RCPT, 0n, 9350n)];
  const rGood = rootOf(blockBottom(good));
  await batchOk("X10 corrected batch [9301..9500]", MINER, 9301n, 9500n, rGood);
  await tx("X11 propose-unpause", D, BR, "propose-unpause", [], OK);
  await advance(12);
  await tx("X12 unpause after 12", D, BR, "unpause", [], OK);
  await advance(6);
  await tx("X13 revoked root never pays -> 8", MINER, BR, "withdraw-stx", wStx(10_000_000n, MINER, 0n, 9350n, rBad, bad[0], pathOf(blockBottom(bad), 0)), E(8));
  await tx("X14 corrected root pays", RCPT, BR, "withdraw-stx", wStx(1_000_000n, RCPT, 0n, 9350n, rGood, good[0], pathOf(blockBottom(good), 0)), (v) => OK(v) || v?.err === 104n);

  group("M two-step admin");
  await tx("M1 update-admin(NEW_ADMIN) proposes", D, BR, "update-admin", [P_(NEW_ADMIN)], OK);
  await tx("M2 STRANGER accept -> 109", STRANGER, BR, "accept-admin", [], E(109));
  await tx("M3 NEW_ADMIN accepts", NEW_ADMIN, BR, "accept-admin", [], OK);
  await tx("M4 old admin set-guardian -> 17", D, BR, "set-guardian", [P_(STRANGER), trueCV()], E(17));
  await tx("M5 hand back", NEW_ADMIN, BR, "update-admin", [P_(D)], OK);
  await tx("M6 deployer accepts", D, BR, "accept-admin", [], OK);

  group("N no admin path to the escrow (except the fenced sweep)");
  const e0 = { stx: await stxOf(BR), tk: await tkOf(BR) };
  await tx("N1 set-daily-cap huge", D, BR, "set-daily-cap", [noneCV(), uintCV(10n ** 15n)], OK);
  await tx("N2 set-challenge-blocks 3", D, BR, "set-challenge-blocks", [uintCV(3)], OK);
  await tx("N3 pause", D, BR, "pause", [], OK);
  await tx("N4 revoke a random root", D, BR, "revoke-withdrawal-root", [buf(rnd32())], OK);
  check("N5 escrow untouched", (await stxOf(BR)) === e0.stx && (await tkOf(BR)) === e0.tk, show([await stxOf(BR), await tkOf(BR), e0]));

  group("S dust-phase sweep (self-destructing)");
  await tx("S1 STRANGER propose-sweep -> 17", STRANGER, BR, "propose-sweep", [P_(RESCUE)], E(17));
  await tx("S2 GUARDIAN propose-sweep -> 17", GUARDIAN, BR, "propose-sweep", [P_(RESCUE)], E(17));
  await tx("S3 admin propose-sweep(RESCUE) while paused", D, BR, "propose-sweep", [P_(RESCUE)], OK);
  await tx("S4 execute right away -> 114", D, BR, "execute-sweep", [], E(114));
  await advance(143);
  await tx("S5 after 143 burn blocks -> 114", D, BR, "execute-sweep", [], E(114));
  await advance(1);
  await tx("S6 sweep-ft before the STX step -> 114", D, BR, "sweep-ft", [P_(TK)], E(114));
  await tx("S7 GUARDIAN execute -> 17", GUARDIAN, BR, "execute-sweep", [], E(17));
  const esc = await stxOf(BR), r0 = await stxOf(RESCUE);
  await tx("S8 admin execute-sweep after 144 -> all STX", D, BR, "execute-sweep", [], (v) => v?.ok === esc);
  check("S9 RESCUE received the whole STX escrow; bridge 0", (await stxOf(RESCUE)) - r0 === esc && (await stxOf(BR)) === 0n, show([esc, await stxOf(BR)]));
  const tkEsc = await tkOf(BR);
  await tx("S10 sweep-ft(test token) -> all of it", D, BR, "sweep-ft", [P_(TK)], (v) => v?.ok === tkEsc);
  check("S11 RESCUE holds the FT escrow", (await tkOf(RESCUE)) === tkEsc && (await tkOf(BR)) === 0n);
  await tx("S12 cancel-sweep", D, BR, "cancel-sweep", [], OK);
  await tx("S13 renounce-sweep (one-way)", D, BR, "renounce-sweep", [], OK);
  await tx("S14 after renounce: propose -> 113", D, BR, "propose-sweep", [P_(RESCUE)], E(113));
  check("S15 get-sweep-state: closed, renounced", (await evalIn(BR, "(get-sweep-state)")).open === false);
  note("Sweep expiry (deploy burn + 8640) is covered by the clarinet test 'expires ~60 days'; stxer advancing 8640 burn blocks is not run here");

  summary(URL, { sha, sha512_256, src, clarity });
}

function summary(URL, meta) {
  console.log("\nGroups:");
  for (const [g, [p, n]] of Object.entries(S.groups)) console.log(`  ${p === n ? "PASS" : "FAIL"} ${g}: ${p}/${n}`);
  for (const n of S.notes) console.log(`  note: ${n}`);
  if (S.findings.length) { console.log("\nFindings:"); for (const f of S.findings) console.log(`  ${f}`); }
  if (S.fails.length) { console.log("\nFailing checks:"); for (const f of S.fails) console.log(`  ${f}`); }
  console.log(`\n=== ${S.passed} passed, ${S.checks - S.passed} failed (${S.checks}) ===`);
  console.log(URL ?? `https://stxer.xyz/simulations/mainnet/${S.sid}`);
  if (meta) {
    fs.mkdirSync(path.join(HERE, "fixtures"), { recursive: true });
    fs.writeFileSync(path.join(HERE, "fixtures", "simul-juice-net-bridge-v2-result.json"), JSON.stringify({
      simulation: URL, passed: S.passed, failed: S.checks - S.passed, total: S.checks,
      deployedAs: meta.clarity == null ? "unversioned" : `Clarity ${meta.clarity}`,
      sources: Object.fromEntries(Object.entries(meta.src).map(([n, s]) => [n, {
        sourceSha256: meta.sha(s.raw), sourceBytes: Buffer.byteLength(s.raw),
        deploySha256: meta.sha(s.bytes), deploySha512_256: meta.sha512_256(s.bytes), deployBytes: Buffer.byteLength(s.bytes),
      }])),
      groups: Object.fromEntries(Object.entries(S.groups).map(([g, [p, n]]) => [g, `${p}/${n}`])),
      findings: S.findings, notes: S.notes, rows: S.rows,
    }, null, 1) + "\n");
  }
}

main().catch((e) => {
  if (!(e instanceof Stop)) console.error(e);
  else console.log(e.message);
  if (S.sid) summary(null);
  process.exit(1);
});
