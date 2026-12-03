;; juice-net-bridge
;; Holds the funds of Juice net, a fast Clarity layer run by one sequencer.
;; - Deposits lock STX or an allowed SIP-010 here; the sequencer credits them on Juice net.
;; - The sequencer commits each Juice net state root plus a withdrawal root, in order.
;; - Withdrawals pay out against a committed withdrawal root, only after a challenge window.
;; - Guardians (watchers, the indexer) pause instantly. Only the governor (a multisig)
;;   unpauses, after a cooldown, and only the governor rolls back to the last good commit.
;; - Per-asset daily withdrawal caps: a hack costs a little, not everything.
;; - Nobody can sweep the funds: the only way out is a proven withdrawal.

(use-trait sip-010-trait 'SP3FBR2AGK5H9QBDH3EEN6DF8EK8JY7RX8QJ5SVTE.sip-010-trait-ft-standard.sip-010-trait)

(define-constant ERR_NOT_GOVERNOR (err u4000))
(define-constant ERR_NOT_SEQUENCER (err u4001))
(define-constant ERR_NOT_GUARDIAN (err u4002))
(define-constant ERR_PAUSED (err u4003))
(define-constant ERR_NOT_PAUSED (err u4004))
(define-constant ERR_BAD_AMOUNT (err u4005))
(define-constant ERR_ASSET_NOT_ALLOWED (err u4006))
(define-constant ERR_BAD_HEIGHT (err u4007))
(define-constant ERR_BAD_PARENT (err u4008))
(define-constant ERR_NO_COMMIT (err u4009))
(define-constant ERR_CHALLENGE_WINDOW (err u4010))
(define-constant ERR_BAD_PROOF (err u4011))
(define-constant ERR_ALREADY_WITHDRAWN (err u4012))
(define-constant ERR_DAILY_CAP (err u4013))
(define-constant ERR_NO_PROPOSAL (err u4014))
(define-constant ERR_COOLDOWN (err u4015))
(define-constant ERR_NOT_PENDING_GOVERNOR (err u4016))
(define-constant ERR_BAD_CONFIG (err u4017))

;; Time is counted in Bitcoin blocks (~10 min): steady, unlike fast Stacks blocks.
(define-constant BURN_BLOCKS_PER_DAY u144)
(define-constant MIN_CHALLENGE_BLOCKS u3)
(define-constant UNPAUSE_COOLDOWN u12)
(define-constant GENESIS_ROOT 0x0000000000000000000000000000000000000000000000000000000000000000)

(define-data-var governor principal tx-sender)
(define-data-var pending-governor (optional principal) none)
(define-data-var sequencer principal tx-sender)
(define-data-var paused bool false)
(define-data-var unpause-at (optional uint) none)
(define-data-var challenge-blocks uint u6)
;; Height of the latest valid commit; u0 = genesis (nothing committed yet).
(define-data-var tip-height uint u0)
(define-data-var deposit-nonce uint u0)

(define-map guardians
  principal
  bool
)
;; Key none = STX, (some token) = SIP-010. name = the token's asset name.
(define-map assets
  (optional principal)
  {
    name: (string-ascii 128),
    daily-cap: uint,
  }
)
(define-map daily-out
  {
    asset: (optional principal),
    day: uint,
  }
  uint
)
(define-map commits
  uint
  {
    state-root: (buff 32),
    withdrawal-root: (buff 32),
    parent: (buff 32),
    burn-height: uint,
  }
)
(define-map withdrawn
  (buff 32)
  bool
)

;; ---------- read-only ----------

(define-read-only (get-config)
  {
    governor: (var-get governor),
    pending-governor: (var-get pending-governor),
    sequencer: (var-get sequencer),
    paused: (var-get paused),
    unpause-at: (var-get unpause-at),
    challenge-blocks: (var-get challenge-blocks),
    tip-height: (var-get tip-height),
    deposit-nonce: (var-get deposit-nonce),
  }
)

(define-read-only (get-commit (height uint))
  (map-get? commits height)
)

(define-read-only (get-asset (asset (optional principal)))
  (map-get? assets asset)
)

(define-read-only (is-guardian (who principal))
  (default-to false (map-get? guardians who))
)

(define-read-only (is-withdrawn (leaf (buff 32)))
  (default-to false (map-get? withdrawn leaf))
)

(define-read-only (current-day)
  (/ burn-block-height BURN_BLOCKS_PER_DAY)
)

(define-read-only (get-daily-out (asset (optional principal)))
  (default-to u0
    (map-get? daily-out {
      asset: asset,
      day: (current-day),
    })
  )
)

;; Leaf = sha256(0x00 || consensus-buff of the withdrawal). The 0x00/0x01 prefixes
;; keep leaves and inner nodes apart, so an inner node can't pass as a leaf.
(define-read-only (leaf-hash
    (id uint)
    (recipient principal)
    (asset (optional principal))
    (amount uint)
  )
  (sha256 (concat 0x00
    (unwrap-panic (to-consensus-buff? {
      id: id,
      recipient: recipient,
      asset: asset,
      amount: amount,
    }))
  ))
)

(define-read-only (merkle-root
    (leaf (buff 32))
    (proof (list 32 {
      hash: (buff 32),
      left: bool,
    }))
  )
  (fold merkle-step proof leaf)
)

(define-private (merkle-step
    (node {
      hash: (buff 32),
      left: bool,
    })
    (acc (buff 32))
  )
  (if (get left node)
    (sha256 (concat 0x01 (get hash node) acc))
    (sha256 (concat 0x01 acc (get hash node)))
  )
)

;; ---------- deposits ----------

(define-public (deposit-stx
    (amount uint)
    (l2-recipient principal)
  )
  (begin
    (asserts! (not (var-get paused)) ERR_PAUSED)
    (asserts! (> amount u0) ERR_BAD_AMOUNT)
    (asserts! (is-some (map-get? assets none)) ERR_ASSET_NOT_ALLOWED)
    (try! (stx-transfer? amount tx-sender current-contract))
    (ok (log-deposit none amount l2-recipient))
  )
)

(define-public (deposit-ft
    (token <sip-010-trait>)
    (amount uint)
    (l2-recipient principal)
  )
  (let ((asset (some (contract-of token))))
    (asserts! (not (var-get paused)) ERR_PAUSED)
    (asserts! (> amount u0) ERR_BAD_AMOUNT)
    (asserts! (is-some (map-get? assets asset)) ERR_ASSET_NOT_ALLOWED)
    (try! (contract-call? token transfer amount tx-sender current-contract none))
    (ok (log-deposit asset amount l2-recipient))
  )
)

(define-private (log-deposit
    (asset (optional principal))
    (amount uint)
    (l2-recipient principal)
  )
  (let ((nonce (+ (var-get deposit-nonce) u1)))
    (var-set deposit-nonce nonce)
    (print {
      event: "deposit",
      nonce: nonce,
      asset: asset,
      sender: tx-sender,
      l2-recipient: l2-recipient,
      amount: amount,
    })
    nonce
  )
)

;; ---------- commits (sequencer) ----------

;; Commits must chain: height = tip + 1 and parent = the tip's state root.
(define-public (commit
    (height uint)
    (parent (buff 32))
    (state-root (buff 32))
    (withdrawal-root (buff 32))
  )
  (let ((tip (var-get tip-height)))
    (asserts! (is-eq contract-caller (var-get sequencer)) ERR_NOT_SEQUENCER)
    (asserts! (not (var-get paused)) ERR_PAUSED)
    (asserts! (is-eq height (+ tip u1)) ERR_BAD_HEIGHT)
    (asserts! (is-eq parent (tip-root)) ERR_BAD_PARENT)
    (map-set commits height {
      state-root: state-root,
      withdrawal-root: withdrawal-root,
      parent: parent,
      burn-height: burn-block-height,
    })
    (var-set tip-height height)
    (print {
      event: "commit",
      height: height,
      parent: parent,
      state-root: state-root,
      withdrawal-root: withdrawal-root,
    })
    (ok height)
  )
)

(define-private (tip-root)
  (match (map-get? commits (var-get tip-height))
    c (get state-root c)
    GENESIS_ROOT
  )
)

;; ---------- withdrawals (anyone can relay; funds go to recipient) ----------

(define-public (withdraw-stx
    (height uint)
    (id uint)
    (recipient principal)
    (amount uint)
    (proof (list 32 {
      hash: (buff 32),
      left: bool,
    }))
  )
  (begin
    (try! (check-withdrawal height id recipient none amount proof))
    (try! (as-contract? ((with-stx amount))
      (try! (stx-transfer? amount tx-sender recipient))
    ))
    (ok true)
  )
)

(define-public (withdraw-ft
    (token <sip-010-trait>)
    (height uint)
    (id uint)
    (recipient principal)
    (amount uint)
    (proof (list 32 {
      hash: (buff 32),
      left: bool,
    }))
  )
  (let (
      (asset (some (contract-of token)))
      (name (get name (unwrap! (map-get? assets asset) ERR_ASSET_NOT_ALLOWED)))
    )
    (try! (check-withdrawal height id recipient asset amount proof))
    (try! (as-contract? ((with-ft (contract-of token) name amount))
      (try! (contract-call? token transfer amount tx-sender recipient none))
    ))
    (ok true)
  )
)

;; All checks + bookkeeping for one withdrawal; the caller only moves the funds.
(define-private (check-withdrawal
    (height uint)
    (id uint)
    (recipient principal)
    (asset (optional principal))
    (amount uint)
    (proof (list 32 {
      hash: (buff 32),
      left: bool,
    }))
  )
  (let (
      (c (unwrap! (map-get? commits height) ERR_NO_COMMIT))
      (cfg (unwrap! (map-get? assets asset) ERR_ASSET_NOT_ALLOWED))
      (leaf (leaf-hash id recipient asset amount))
      (key {
        asset: asset,
        day: (current-day),
      })
      (used (default-to u0 (map-get? daily-out key)))
    )
    (asserts! (not (var-get paused)) ERR_PAUSED)
    (asserts! (> amount u0) ERR_BAD_AMOUNT)
    ;; Heights above the tip were rolled back: they don't count.
    (asserts! (<= height (var-get tip-height)) ERR_NO_COMMIT)
    (asserts!
      (>= burn-block-height (+ (get burn-height c) (var-get challenge-blocks)))
      ERR_CHALLENGE_WINDOW
    )
    (asserts! (is-eq (merkle-root leaf proof) (get withdrawal-root c))
      ERR_BAD_PROOF
    )
    (asserts! (not (is-withdrawn leaf)) ERR_ALREADY_WITHDRAWN)
    (asserts! (<= (+ used amount) (get daily-cap cfg)) ERR_DAILY_CAP)
    (map-set withdrawn leaf true)
    (map-set daily-out key (+ used amount))
    (print {
      event: "withdraw",
      height: height,
      id: id,
      recipient: recipient,
      asset: asset,
      amount: amount,
    })
    (ok true)
  )
)

;; ---------- pause / unpause / rollback ----------

;; Instant. Calling it again while paused cancels a proposed unpause.
(define-public (pause)
  (begin
    (asserts! (or (is-guardian contract-caller) (is-governor)) ERR_NOT_GUARDIAN)
    (var-set paused true)
    (var-set unpause-at none)
    (print {
      event: "pause",
      by: contract-caller,
    })
    (ok true)
  )
)

(define-public (propose-unpause)
  (let ((at (+ burn-block-height UNPAUSE_COOLDOWN)))
    (try! (only-governor))
    (asserts! (var-get paused) ERR_NOT_PAUSED)
    (var-set unpause-at (some at))
    (print {
      event: "propose-unpause",
      at: at,
    })
    (ok at)
  )
)

(define-public (unpause)
  (let ((at (unwrap! (var-get unpause-at) ERR_NO_PROPOSAL)))
    (try! (only-governor))
    (asserts! (>= burn-block-height at) ERR_COOLDOWN)
    (var-set paused false)
    (var-set unpause-at none)
    (print { event: "unpause" })
    (ok true)
  )
)

;; Back to the last good commit, while paused. Commits above it stop counting
;; and the sequencer continues from there. Already-paid withdrawals stay paid.
(define-public (rollback-to (height uint))
  (begin
    (try! (only-governor))
    (asserts! (var-get paused) ERR_NOT_PAUSED)
    (asserts! (< height (var-get tip-height)) ERR_BAD_HEIGHT)
    (var-set tip-height height)
    (print {
      event: "rollback",
      height: height,
    })
    (ok true)
  )
)

;; ---------- governor settings ----------

(define-private (is-governor)
  (is-eq contract-caller (var-get governor))
)

(define-private (only-governor)
  (ok (asserts! (is-governor) ERR_NOT_GOVERNOR))
)

(define-public (set-sequencer (who principal))
  (begin
    (try! (only-governor))
    (var-set sequencer who)
    (print {
      event: "set-sequencer",
      sequencer: who,
    })
    (ok true)
  )
)

(define-public (set-guardian
    (who principal)
    (enabled bool)
  )
  (begin
    (try! (only-governor))
    (map-set guardians who enabled)
    (print {
      event: "set-guardian",
      guardian: who,
      enabled: enabled,
    })
    (ok true)
  )
)

;; asset none = STX. Setting a cap of u0 freezes withdrawals of that asset.
(define-public (set-asset
    (asset (optional principal))
    (name (string-ascii 128))
    (daily-cap uint)
  )
  (begin
    (try! (only-governor))
    (map-set assets asset {
      name: name,
      daily-cap: daily-cap,
    })
    (print {
      event: "set-asset",
      asset: asset,
      name: name,
      daily-cap: daily-cap,
    })
    (ok true)
  )
)

(define-public (set-challenge-blocks (blocks uint))
  (begin
    (try! (only-governor))
    (asserts! (>= blocks MIN_CHALLENGE_BLOCKS) ERR_BAD_CONFIG)
    (var-set challenge-blocks blocks)
    (print {
      event: "set-challenge-blocks",
      blocks: blocks,
    })
    (ok true)
  )
)

(define-public (propose-governor (who principal))
  (begin
    (try! (only-governor))
    (var-set pending-governor (some who))
    (print {
      event: "propose-governor",
      governor: who,
    })
    (ok true)
  )
)

(define-public (accept-governor)
  (begin
    (asserts! (is-eq (some contract-caller) (var-get pending-governor))
      ERR_NOT_PENDING_GOVERNOR
    )
    (var-set governor contract-caller)
    (var-set pending-governor none)
    (print {
      event: "accept-governor",
      governor: contract-caller,
    })
    (ok true)
  )
)
