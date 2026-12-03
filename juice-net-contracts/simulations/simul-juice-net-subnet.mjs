// simul-juice-net-subnet.mjs
// stxer mainnet-fork harness for contracts/juice-net-subnet.clar (Hiro's
// subnet.clar + Juice safety). Nothing is broadcast.
//
// Covers: deploy of the exact ship bytes (traits, worthless test token, bridge);
// admin setup (miner, guardians, challenge window, caps, test token registered);
// deposits (STX from a real mainnet STX holder, test token); commit-block by the
// miner (Nakamoto chain-tip / height arguments, documented); proven withdrawals
// (single-leaf trees built with the contract's own leaf-hash read-onlys) before
// and after the challenge window, replay, daily caps; guardian pause (commits
// still work), unpause delay, revoking a root while paused (and that a revoked
// root stays dead if re-committed); non-miner commit; two-step admin; every
// admin function tried against the escrow.
//
// Deploy bytes = the template method used for juice-trading-v3: whole-line and
// trailing ;; comments stripped -> clarinet format --stdin -> blank lines
// dropped -> trailing "\n\n".
//
// Run: (cd simulations && npm i && node simul-juice-net-subnet.mjs)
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
// Deployer = admin + initial miner of the bridge (the account the real deploy would use).
const D = "SPV9K21TBFAK4KNRJXF5DFP8N7W46G4V9RCJDC22";
const STX_WHALE = "SP354663MXNWN2B6HKNBYD8JBNJK2ZNBZE764X1RR"; // real mainnet STX holder
const mk = (n) => getAddressFromPrivateKey(String(n).repeat(64).slice(0, 64) + "01", "mainnet");
const MINER = mk(2), GUARDIAN = mk(3), STRANGER = mk(4), USER = mk(5), RCPT = mk(7), NEW_ADMIN = mk(8);
const NAME = "juice-net-subnet", TRAITS = "subnet-traits", TOKEN = "juice-net-test-token";
const BR = `${D}.${NAME}`, TK = `${D}.${TOKEN}`;
const STX_CAP = 50_000_000n, TK_CAP = 5_000_000n;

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
let SUBNET_H = 1n;
const commitArgs = (tip, root, block = rnd32()) => [buf(block), uintCV(SUBNET_H++), buf(tip.id), uintCV(tip.h), buf(root)];
// block-commits is keyed by stacks-block-height: one commit per L1 Stacks block.
// stxer keeps every step in the same Stacks block, so move to a new block first.
async function commitOk(label, sender, args) { await advance(1); return tx(label, sender, BR, "commit-block", args, OK); }
// single-leaf tree: root = leaf, no siblings
const leafStx = async (amount, to, id, h) => hx(await evalIn(BR, `(leaf-hash-withdraw-stx u${amount} '${to} u${id} u${h})`));
const leafFt = async (amount, to, id, h) => hx(await evalIn(BR, `(leaf-hash-withdraw-ft '${TK} u${amount} '${to} u${id} u${h})`));
const wStx = (amount, to, id, h, root, leaf, siblings = []) =>
  [uintCV(amount), P_(to), uintCV(id), uintCV(h), buf(root), buf(leaf), listCV(siblings)];
const wFt = (amount, to, id, h, root, leaf, siblings = []) =>
  [P_(TK), uintCV(amount), P_(to), uintCV(id), uintCV(h), noneCV(), noneCV(), buf(root), buf(leaf), listCV(siblings)];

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
  const src = {};
  for (const n of [TRAITS, TOKEN, NAME]) {
    const raw = fs.readFileSync(path.join(ROOT, "contracts", `${n}.clar`), "utf8");
    const bytes = deployForm(raw);
    if (bytes.includes(";")) throw new Error(`a ';' survived in ${n}`);
    if (Buffer.byteLength(bytes) >= 100_000) throw new Error(`${n} deploy bytes >= 100000`);
    src[n] = { raw, bytes };
    console.log(`${n}: source ${Buffer.byteLength(raw)} B -> deploy ${Buffer.byteLength(bytes)} B sha256 ${sha(bytes)}`);
    if (await liveSource(NODE, `${D}.${n}`)) throw new Error(`${D}.${n} already on mainnet`);
  }

  const b = SimulationBuilder.new({ stacksNodeAPI: NODE });
  if (process.env.FORK_BLOCK) b.useBlockHeight(Number(process.env.FORK_BLOCK));
  b.withSender(D).addEvalCode(`${D}.gas-station`, "burn-block-height");
  S.sid = await retry(() => b.run());
  const URL = `https://stxer.xyz/simulations/mainnet/${S.sid}`;
  console.log(`View: ${URL}`);

  // =========================================================================
  group("D deploy (exact ship bytes)");
  let clarity = null;
  {
    // unversioned first (Stacks 4.1 refuses version-pinned deploys); fall back to the highest pinned version the fork's epoch accepts
    const tryDeploy = async (n) => {
      for (const v of [null, 6, 5, 4]) {
        const r = await deployRaw(D, n, src[n].bytes, v);
        if (r.ok) return { v, r };
        console.log(`  ${n} deploy as ${v == null ? "unversioned" : `Clarity ${v}`} failed: ${r.detail.slice(0, 250)}`);
      }
      return { v: undefined, r: { ok: false, detail: "no version accepted" } };
    };
    for (const n of [TRAITS, TOKEN, NAME]) {
      const { v, r } = await tryDeploy(n);
      must(`D deploy ${n} (${Buffer.byteLength(src[n].bytes)} B) as ${v == null ? "UNVERSIONED" : `Clarity ${v}`}`, r.ok, r.detail);
      if (n === NAME) clarity = v;
    }
    if (clarity !== null) note(`the fork's epoch refused an unversioned deploy of ${NAME}; deployed pinned Clarity ${clarity}. Mainnet Stacks 4.1 (burn 979500) will need it unversioned (= newest Clarity); stxer cannot cross that epoch boundary`);
    const ch = (await evalIn(BR, `(unwrap-panic (contract-hash? '${BR}))`)).replace(/^0x/, "");
    check(`D on-chain contract-hash? == sha512/256 of the deploy bytes`, ch === sha512_256(src[NAME].bytes), ch);
    const cfg = await evalIn(BR, "(get-juice-config)");
    check("D initial config: admin = miner = deployer, not paused, challenge 6", cfg.admin === D && cfg.miner === D && cfg.paused === false && cfg["challenge-blocks"] === 6n, show(cfg));
  }

  group("A admin setup");
  await tx("A1 STRANGER update-miner -> 17", STRANGER, BR, "update-miner", [P_(STRANGER)], E(17));
  await tx("A2 admin update-miner(MINER)", D, BR, "update-miner", [P_(MINER)], OK);
  await tx("A3 STRANGER set-guardian -> 17", STRANGER, BR, "set-guardian", [P_(STRANGER), trueCV()], E(17));
  await tx("A4 admin set-guardian(GUARDIAN)", D, BR, "set-guardian", [P_(GUARDIAN), trueCV()], OK);
  await tx("A5 set-challenge-blocks 2 (below min 3) -> 107", D, BR, "set-challenge-blocks", [uintCV(2)], E(107));
  await tx("A6 set-challenge-blocks 1009 (above max 1008) -> 107", D, BR, "set-challenge-blocks", [uintCV(1009)], E(107));
  await tx("A7 set-challenge-blocks 6", D, BR, "set-challenge-blocks", [uintCV(6)], OK);
  await tx("A8 set-daily-cap(test token) before it is registered -> 5", D, BR, "set-daily-cap", [someCV(P_(TK)), uintCV(TK_CAP)], E(5));
  await tx("A9 STRANGER register-new-ft-contract -> 17", STRANGER, BR, "register-new-ft-contract", [P_(TK), P_(`${D}.l2-test-token`)], E(17));
  await tx("A10 admin register-new-ft-contract(test token)", D, BR, "register-new-ft-contract", [P_(TK), P_(`${D}.l2-test-token`)], OK);
  await tx("A11 register it again -> 6", D, BR, "register-new-ft-contract", [P_(TK), P_(`${D}.l2-test-token`)], E(6));
  await tx(`A12 set-daily-cap(STX) ${STX_CAP}`, D, BR, "set-daily-cap", [noneCV(), uintCV(STX_CAP)], OK);
  await tx(`A13 set-daily-cap(test token) ${TK_CAP}`, D, BR, "set-daily-cap", [someCV(P_(TK)), uintCV(TK_CAP)], OK);
  await tx("A14 STRANGER mints test token -> u2 (deployer only)", STRANGER, TK, "mint", [uintCV(1), P_(STRANGER)], E(2));
  await tx("A15 deployer mints 100 JNTEST to USER", D, TK, "mint", [uintCV(100_000_000n), P_(USER)], OK);

  group("P deposits");
  const bStx0 = await stxOf(BR);
  await tx("P1 STX_WHALE (real mainnet holder) deposit-stx 120 STX", STX_WHALE, BR, "deposit-stx", [uintCV(120_000_000n), P_(STX_WHALE)], OK);
  check("P2 bridge holds +120 STX", (await stxOf(BR)) - bStx0 === 120_000_000n, show(await stxOf(BR)));
  await tx("P3 STRANGER deposit-stx naming STX_WHALE as sender -> fails (stx-transfer needs tx-sender)", STRANGER, BR, "deposit-stx", [uintCV(1n), P_(STX_WHALE)], (v) => v?.err !== undefined);
  await tx("P4 USER deposit-ft-asset 40 JNTEST", USER, BR, "deposit-ft-asset", [P_(TK), uintCV(40_000_000n), P_(USER), noneCV()], OK);
  check("P5 bridge holds 40 JNTEST", (await tkOf(BR)) === 40_000_000n, show(await tkOf(BR)));
  await tx("P6 deposit-ft-asset of an unregistered token -> 5", USER, BR, "deposit-ft-asset", [P_(`${D}.${TRAITS}`), uintCV(1), P_(USER), noneCV()], (v) => v?.err !== undefined);

  group("C commit-block (Nakamoto chain-tip / height)");
  const cur = await evalIn(BR, "stacks-block-height");
  const curId = await evalIn(BR, `(get-stacks-block-info? id-header-hash u${cur})`);
  note(`stacks-block-height in the sim = ${cur}; (get-stacks-block-info? id-header-hash stacks-block-height) = ${curId === null ? "none (the current block has no id yet)" : curId}`);
  {
    const zero = "00".repeat(32);
    const tipNow = { h: cur, id: curId ?? "11".repeat(32) };
    await tx("C1 target-chain-height = the current block (no id yet) -> 12", MINER, BR, "commit-block", commitArgs(tipNow, zero), E(12));
    const far = { h: cur + 1000n, id: "11".repeat(32) };
    await tx("C2 target-chain-height in the future -> 12", MINER, BR, "commit-block", commitArgs(far, zero), E(12));
    const t1 = await chainTip(1n);
    await tx("C3 right height, wrong id-header-hash -> 11", MINER, BR, "commit-block", commitArgs({ h: t1.h, id: "22".repeat(32) }, zero), E(11));
    await tx("C4 STRANGER commits (valid tip) -> 2", STRANGER, BR, "commit-block", commitArgs(await chainTip(1n), zero), E(2));
    await tx("C5 admin (not the miner) commits -> 2", D, BR, "commit-block", commitArgs(await chainTip(1n), zero), E(2));
    const r = await commitOk("C6 MINER commits with tip = (stacks-block-height - 1, its id-header-hash) -> ok", MINER, commitArgs(await chainTip(1n), zero));
    await tx("C6b a second commit in the same L1 Stacks block -> 1", MINER, BR, "commit-block", commitArgs(await chainTip(1n), zero), E(1));
    const t5 = await chainTip(5n);
    await commitOk("C7 MINER commits with an older tip (height - 5) -> ok (any past block passes)", MINER, commitArgs(t5, zero));
    note(`commit-block accepts any PAST Stacks block: target-chain-height < stacks-block-height and target-chain-tip = its id-header-hash (Nakamoto index block hash, StacksBlockId). The current block (no id yet) and future heights give 12, a wrong hash 11. One commit per L1 Stacks block (block-commits is keyed by stacks-block-height; a second commit in the same block -> 1)`);
    if (r.res?.ok) check("C8 commit returns the block hash it stored", typeof r.res.ok === "string", show(r.res));
  }

  group("W withdrawals (challenge window, replay, caps)");
  const T = { burn0: await burn() };
  // STX withdrawal of 30 STX to RCPT, single-leaf root
  const L1 = await leafStx(30_000_000n, RCPT, 1n, 10n);
  await commitOk("W1 MINER commits root L1 (30 STX -> RCPT)", MINER, commitArgs(await chainTip(1n), L1));
  const h1 = await evalIn(BR, `(get-withdrawal-root-burn-height ${L1})`);
  check("W2 root L1 burn height recorded = current burn height", h1 === (await burn()), show(h1));
  await tx("W3 withdraw-stx right away -> 102 (challenge window)", RCPT, BR, "withdraw-stx", wStx(30_000_000n, RCPT, 1n, 10n, L1, L1), E(102));
  await tx("W4 withdraw against an uncommitted root -> 8", RCPT, BR, "withdraw-stx", wStx(1n, RCPT, 9n, 10n, rnd32(), rnd32()), E(8));
  await advance(5);
  await tx("W5 after 5 burn blocks -> still 102", RCPT, BR, "withdraw-stx", wStx(30_000_000n, RCPT, 1n, 10n, L1, L1), E(102));
  await advance(1);
  await tx("W6 wrong amount for the leaf -> 30", RCPT, BR, "withdraw-stx", wStx(31_000_000n, RCPT, 1n, 10n, L1, L1), E(30));
  const r0 = await stxOf(RCPT);
  await tx("W7 after 6 burn blocks -> ok, 30 STX paid", STRANGER, BR, "withdraw-stx", wStx(30_000_000n, RCPT, 1n, 10n, L1, L1), OK);
  check("W8 RCPT +30 STX (anyone can submit; it always pays the leaf's recipient)", (await stxOf(RCPT)) - r0 === 30_000_000n, show(await stxOf(RCPT)));
  await tx("W9 replay the same leaf -> 9", RCPT, BR, "withdraw-stx", wStx(30_000_000n, RCPT, 1n, 10n, L1, L1), E(9));
  // over the STX daily cap (50 STX; 30 already out today)
  const L2 = await leafStx(25_000_000n, RCPT, 2n, 11n);
  await commitOk("W10 MINER commits root L2 (25 STX)", MINER, commitArgs(await chainTip(1n), L2));
  await advance(6);
  const day = await evalIn(BR, "(current-day)");
  const used = (await evalIn(BR, "(get-daily-cap none)"))["used-today"];
  if (used + 25_000_000n > STX_CAP) await tx("W11 25 STX more today (cap 50) -> 104", RCPT, BR, "withdraw-stx", wStx(25_000_000n, RCPT, 2n, 11n, L2, L2), E(104));
  else note(`W11 skipped: the day rolled over (day ${day}, used ${used}) before the over-cap try`);
  // two-leaf tree: proves the sibling path, not only single leaves
  const La = await leafStx(1_000_000n, RCPT, 3n, 12n), Lb = await leafStx(2_000_000n, USER, 4n, 12n);
  const node = "0x" + crypto.createHash("sha512-256").update(Buffer.concat([Buffer.from("01", "hex"), Buffer.from(La.slice(2), "hex"), Buffer.from(Lb.slice(2), "hex")])).digest("hex");
  await commitOk("W12 MINER commits a 2-leaf root", MINER, commitArgs(await chainTip(1n), node));
  await advance(6);
  const sib = (h, left) => tupleCV({ hash: buf(h), "is-left-side": left ? trueCV() : falseCV() });
  await tx("W13 leaf a with sibling b (right) -> ok", RCPT, BR, "withdraw-stx", wStx(1_000_000n, RCPT, 3n, 12n, node, La, [sib(Lb, false)]), OK);
  await tx("W14 leaf b with a wrong-side sibling -> 7", USER, BR, "withdraw-stx", wStx(2_000_000n, USER, 4n, 12n, node, Lb, [sib(La, false)]), E(7));
  await tx("W15 leaf b with sibling a (left) -> ok", USER, BR, "withdraw-stx", wStx(2_000_000n, USER, 4n, 12n, node, Lb, [sib(La, true)]), OK);
  // test token withdrawal
  const LF = await leafFt(4_000_000n, RCPT, 5n, 13n);
  await commitOk("W16 MINER commits root LF (4 JNTEST -> RCPT)", MINER, commitArgs(await chainTip(1n), LF));
  await tx("W17 withdraw-ft-asset right away -> 102", RCPT, BR, "withdraw-ft-asset", wFt(4_000_000n, RCPT, 5n, 13n, LF, LF), E(102));
  await advance(6);
  await tx("W18 withdraw-ft-asset after the window -> ok", RCPT, BR, "withdraw-ft-asset", wFt(4_000_000n, RCPT, 5n, 13n, LF, LF), OK);
  check("W19 RCPT holds 4 JNTEST, bridge 36", (await tkOf(RCPT)) === 4_000_000n && (await tkOf(BR)) === 36_000_000n, show([await tkOf(RCPT), await tkOf(BR)]));
  const LF2 = await leafFt(2_000_000n, RCPT, 6n, 13n);
  await commitOk("W20 MINER commits root LF2 (2 JNTEST)", MINER, commitArgs(await chainTip(1n), LF2));
  await advance(6);
  const usedT = (await evalIn(BR, `(get-daily-cap (some '${TK}))`))["used-today"];
  if (usedT + 2_000_000n > TK_CAP) await tx("W21 over the JNTEST daily cap (5) -> 104", RCPT, BR, "withdraw-ft-asset", wFt(2_000_000n, RCPT, 6n, 13n, LF2, LF2), E(104));
  else { note(`W21: JNTEST day rolled over (used ${usedT}); withdrawing within the new day`); await tx("W21 withdraw LF2 within the new day's cap -> ok", RCPT, BR, "withdraw-ft-asset", wFt(2_000_000n, RCPT, 6n, 13n, LF2, LF2), OK); }

  group("X pause, unpause, revoke");
  const LP = await leafStx(5_000_000n, RCPT, 7n, 14n);
  await commitOk("X1 MINER commits root LP (5 STX)", MINER, commitArgs(await chainTip(1n), LP));
  await advance(6);
  await tx("X2 STRANGER pause -> 108", STRANGER, BR, "pause", [], E(108));
  await tx("X3 GUARDIAN pause -> ok", GUARDIAN, BR, "pause", [], OK);
  await tx("X4 paused: deposit-stx -> 100", STX_WHALE, BR, "deposit-stx", [uintCV(1_000_000n), P_(STX_WHALE)], E(100));
  await tx("X5 paused: deposit-ft-asset -> 100", USER, BR, "deposit-ft-asset", [P_(TK), uintCV(1n), P_(USER), noneCV()], E(100));
  await tx("X6 paused: withdraw-stx (window passed) -> 100", RCPT, BR, "withdraw-stx", wStx(5_000_000n, RCPT, 7n, 14n, LP, LP), E(100));
  const LBad = await leafStx(10_000_000n, MINER, 8n, 15n); // within the daily cap, so only the revoke can stop it
  await commitOk("X7 paused: MINER commit-block still works (node never stalls)", MINER, commitArgs(await chainTip(1n), LBad));
  await tx("X8 GUARDIAN propose-unpause -> 17 (admin only)", GUARDIAN, BR, "propose-unpause", [], E(17));
  await tx("X9 GUARDIAN revoke-withdrawal-root -> 17", GUARDIAN, BR, "revoke-withdrawal-root", [buf(LBad)], E(17));
  await tx("X10 admin revoke-withdrawal-root(LBad) while paused -> ok", D, BR, "revoke-withdrawal-root", [buf(LBad)], OK);
  await tx("X11 unpause with no proposal -> 105", D, BR, "unpause", [], E(105));
  await tx("X12 admin propose-unpause -> ok (burn + 12)", D, BR, "propose-unpause", [], OK);
  await tx("X13 unpause right away -> 106", D, BR, "unpause", [], E(106));
  await advance(11);
  await tx("X14 after 11 burn blocks -> 106", D, BR, "unpause", [], E(106));
  await tx("X15 GUARDIAN pauses again (cancels the proposal)", GUARDIAN, BR, "pause", [], OK);
  check("X16 proposal cleared by the pause", (await evalIn(BR, "(get-juice-config)"))["unpause-at"] === null);
  await tx("X17 propose-unpause again", D, BR, "propose-unpause", [], OK);
  await advance(12);
  await tx("X18 unpause after 12 burn blocks -> ok", D, BR, "unpause", [], OK);
  await tx("X19 revoke while not paused -> 101", D, BR, "revoke-withdrawal-root", [buf(LP)], E(101));
  await tx("X20 revoked root LBad: withdraw -> 8", MINER, BR, "withdraw-stx", wStx(10_000_000n, MINER, 8n, 15n, LBad, LBad), E(8));
  await commitOk("X21 MINER re-commits the revoked root LBad", MINER, commitArgs(await chainTip(1n), LBad));
  await advance(6);
  await tx("X22 re-committed revoked root, after a full challenge window: withdraw -> 8 (revoked roots stay dead)", MINER, BR, "withdraw-stx", wStx(10_000_000n, MINER, 8n, 15n, LBad, LBad), E(8));
  await tx("X23 good root LP pays after unpause", RCPT, BR, "withdraw-stx", wStx(5_000_000n, RCPT, 7n, 14n, LP, LP), (v) => OK(v) || v?.err === 104n);

  group("M two-step admin");
  await tx("M1 STRANGER update-admin -> 17", STRANGER, BR, "update-admin", [P_(STRANGER)], E(17));
  await tx("M2 admin update-admin(NEW_ADMIN) proposes", D, BR, "update-admin", [P_(NEW_ADMIN)], OK);
  check("M3 admin unchanged until accepted", (await evalIn(BR, "(get-juice-config)")).admin === D);
  await tx("M4 STRANGER accept-admin -> 109", STRANGER, BR, "accept-admin", [], E(109));
  await tx("M5 NEW_ADMIN accept-admin", NEW_ADMIN, BR, "accept-admin", [], OK);
  const cfgM = await evalIn(BR, "(get-juice-config)");
  check("M6 admin = NEW_ADMIN, pending cleared", cfgM.admin === NEW_ADMIN && cfgM["pending-admin"] === null, show(cfgM));
  await tx("M7 old admin set-guardian -> 17", D, BR, "set-guardian", [P_(STRANGER), trueCV()], E(17));
  await tx("M8 NEW_ADMIN hands admin back (update + accept)", NEW_ADMIN, BR, "update-admin", [P_(D)], OK);
  await tx("M9 deployer accept-admin", D, BR, "accept-admin", [], OK);

  group("N no admin path to the escrow");
  const escrow0 = { stx: await stxOf(BR), tk: await tkOf(BR) };
  await tx("N1 set-daily-cap(STX) huge", D, BR, "set-daily-cap", [noneCV(), uintCV(10n ** 15n)], OK);
  await tx("N2 set-challenge-blocks 3 (min)", D, BR, "set-challenge-blocks", [uintCV(3)], OK);
  await tx("N3 set-guardian(D) + pause + propose-unpause", D, BR, "set-guardian", [P_(D), trueCV()], OK);
  await tx("N4 pause", D, BR, "pause", [], OK);
  await tx("N5 revoke a random root", D, BR, "revoke-withdrawal-root", [buf(rnd32())], OK);
  await tx("N6 propose-unpause", D, BR, "propose-unpause", [], OK);
  await advance(12);
  await tx("N7 unpause", D, BR, "unpause", [], OK);
  await tx("N8 register-new-nft-contract (any)", D, BR, "register-new-nft-contract", [P_(`${D}.${TRAITS}`), P_(D)], (v) => v !== undefined);
  check("N9 escrow untouched by every admin function", (await stxOf(BR)) === escrow0.stx && (await tkOf(BR)) === escrow0.tk, show([await stxOf(BR), await tkOf(BR), escrow0]));
  // the remaining admin power: make itself miner and commit a root paying itself
  await tx("N10 admin update-miner(admin) is immediate", D, BR, "update-miner", [P_(D)], OK);
  const LSteal = await leafStx(40_000_000n, D, 99n, 99n);
  await commitOk("N11 admin-as-miner commits a root paying itself", D, commitArgs(await chainTip(1n), LSteal));
  await tx("N12 it cannot pay inside the challenge window -> 102", D, BR, "withdraw-stx", wStx(40_000_000n, D, 99n, 99n, LSteal, LSteal), E(102));
  await tx("N13 a GUARDIAN pauses inside the window", GUARDIAN, BR, "pause", [], OK);
  await tx("N14 paused: the self-paying withdrawal -> 100", D, BR, "withdraw-stx", wStx(40_000_000n, D, 99n, 99n, LSteal, LSteal), E(100));
  finding("Admin power to steal = update-miner (immediate) + commit a self-paying root. Only the challenge window (min 3 burn blocks) and an independent guardian pausing in time stop it; the admin can also pause/revoke itself. For mainnet: admin = multisig, guardians = parties other than the admin, and consider a delay on update-miner like unpause.");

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
    fs.writeFileSync(path.join(HERE, "fixtures", "simul-juice-net-subnet-result.json"), JSON.stringify({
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
