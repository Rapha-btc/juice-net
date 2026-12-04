;; juice-net-bridge-v2: the Juice net bridge on Stacks L1, batched settlement.
;;
;; Based on juice-net-subnet.clar (Hiro's subnet.clar, hirosystems/stacks-subnets
;; develop b0a7227, GPL-3.0, + Juice safety). Deposits, withdrawals, leaf hashes,
;; Merkle checks and every Juice safety addition are unchanged, EXCEPT:
;;
;; - commit-block (one call per L2 block) is replaced by commit-batch: one L1
;;   transaction commits an L2 block range [l2-from, l2-to] with ONE batch root.
;;   Ranges are strictly increasing and never overlap. Empty batches (heartbeats,
;;   root = 32 zero bytes) anchor the L2 tip but register no withdrawal root.
;; - Batch root = a Merkle tree, with the same node hash as the withdrawal tree
;;   (sha512/256(0x01 || left || right), odd rows duplicate their last hash),
;;   whose bottom row is the per-block withdrawal roots of the blocks in the range
;;   that have withdrawals, in height order. A single such block: batch root = its
;;   block root. So a withdrawal proof is ONE sibling list: leaf -> block root ->
;;   batch root, checked by the unchanged check-withdrawal-hashes fold.
;; - A withdrawal's `height` must lie inside its batch root's committed range,
;;   and a leaf can be spent once overall (not once per root), so no leaf can be
;;   claimed twice through two different batches.
;; - The challenge window runs from the batch commit. Revoking a batch root
;;   (paused, admin) works as before; rewind-l2 (paused, admin) lets the
;;   sequencer re-commit a rolled-back range.
;;
;; Unchanged Juice safety: guardian pause, 12-burn-block delayed unpause, revoked
;; roots stay dead, per-asset daily caps, two-step admin, miner-only commits
;; (tx-sender AND contract-caller), one commit per Stacks block, Clarity 4+
;; asset allowances (as-contract? with exact amounts).
;;
;; !! DUST-PHASE EMERGENCY SWEEP (a deliberate, self-destructing backdoor) !!
;; While Juice net holds only dust, the admin can recover the escrow if the
;; sequencer breaks for good: propose-sweep(recipient) while PAUSED, then
;; execute-sweep only after 144 Bitcoin blocks (~1 day, still paused); then the
;; STX and each registered FT / NFT can be swept to that recipient. The admin can
;; cancel-sweep, and renounce-sweep disables it forever (one-way). It EXPIRES by
;; itself at deploy burn height + 8640 (~60 days): after that, propose / execute /
;; sweep always fail. Guardians can't sweep. Outside a sweep, funds only leave
;; through a proven withdrawal.

;; The .subnet contract

(define-constant CONTRACT_ADDRESS current-contract)

;; Versioning of this contract
;; Must follow Semver rules: https://semver.org/
;; NOTE: Versioning was added as of `2.0.0`
;; NOTE: Contract should be deployed with name matching version here
(define-constant VERSION {
    major: u3,
    minor: u0,
    patch: u0,
    prerelease: none,
    metadata: (some "juice-net-batch")
})

;; Error codes
(define-constant ERR_BLOCK_ALREADY_COMMITTED 1)
(define-constant ERR_INVALID_MINER 2)
(define-constant ERR_CONTRACT_CALL_FAILED 3)
(define-constant ERR_TRANSFER_FAILED 4)
(define-constant ERR_DISALLOWED_ASSET 5)
(define-constant ERR_ASSET_ALREADY_ALLOWED 6)
(define-constant ERR_MERKLE_ROOT_DOES_NOT_MATCH 7)
(define-constant ERR_INVALID_MERKLE_ROOT 8)
(define-constant ERR_WITHDRAWAL_ALREADY_PROCESSED 9)
(define-constant ERR_VALIDATION_FAILED 10)
;;; The value supplied for `target-chain-tip` does not match the current chain tip.
(define-constant ERR_INVALID_CHAIN_TIP 11)
;;; The target block height is beyond the current chain tip.
(define-constant ERR_INVALID_CHAIN_HEIGHT 12)
(define-constant ERR_MINT_FAILED 13)
(define-constant ERR_ATTEMPT_TO_TRANSFER_ZERO_AMOUNT 14)
(define-constant ERR_IN_COMPUTATION 15)
;; The contract does not own this NFT to withdraw it.
(define-constant ERR_NFT_NOT_OWNED_BY_CONTRACT 16)
(define-constant ERR_UNAUTHORIZED 17)
(define-constant ERR_VALIDATION_LEAF_FAILED 30)

;; JUICE: error codes for the safety additions (ints, like Hiro's).
(define-constant ERR_PAUSED 100)
(define-constant ERR_NOT_PAUSED 101)
(define-constant ERR_CHALLENGE_WINDOW 102)
(define-constant ERR_NO_DAILY_CAP 103)
(define-constant ERR_DAILY_CAP 104)
(define-constant ERR_NO_PROPOSAL 105)
(define-constant ERR_COOLDOWN 106)
(define-constant ERR_BAD_CONFIG 107)
(define-constant ERR_NOT_GUARDIAN 108)
(define-constant ERR_NOT_PENDING_ADMIN 109)
(define-constant ERR_BAD_RANGE 110)
(define-constant ERR_ROOT_REUSED 111)
(define-constant ERR_HEIGHT_NOT_IN_BATCH 112)
(define-constant ERR_SWEEP_DISABLED 113)
(define-constant ERR_SWEEP_NOT_READY 114)
(define-constant ERR_NO_SWEEP 115)

;; Map from Stacks block height to block commit
(define-map block-commits uint (buff 32))
;; Map recording withdrawal roots
(define-map withdrawal-roots-map (buff 32) bool)
;; Map recording processed withdrawal leaves
(define-map processed-withdrawal-leaves-map { withdrawal-leaf-hash: (buff 32), withdrawal-root-hash: (buff 32) } bool)

;; principal that can commit blocks
(define-data-var miner principal tx-sender)
;; principal that can register contracts
(define-data-var admin principal tx-sender)

;; Map of allowed contracts for asset transfers - maps L1 contract principal to L2 contract principal
(define-map allowed-contracts principal principal)

;; JUICE: time is counted in Bitcoin blocks (~10 min), steady unlike Stacks blocks.
(define-constant BURN_BLOCKS_PER_DAY u144)
(define-constant MIN_CHALLENGE_BLOCKS u3)
(define-constant MAX_CHALLENGE_BLOCKS u1008)
(define-constant UNPAUSE_COOLDOWN u12)

;; JUICE: pause, challenge window, caps, guardians, pending admin.
(define-data-var paused bool false)
(define-data-var unpause-at (optional uint) none)
(define-data-var challenge-blocks uint u6)
(define-data-var pending-admin (optional principal) none)
(define-map guardians principal bool)
;; Bitcoin height at which a withdrawal root was first committed.
(define-map withdrawal-root-burn-height (buff 32) uint)
;; Roots revoked while paused. Permanent: the miner re-committing a revoked
;; root (its challenge window long passed) must not bring it back.
(define-map revoked-roots (buff 32) bool)
;; JUICE batch: highest L2 height covered by a committed batch (0 = none yet).
(define-data-var last-l2-to uint u0)
(define-data-var batch-count uint u0)
(define-constant EMPTY_ROOT 0x0000000000000000000000000000000000000000000000000000000000000000)
;; one batch per Bitcoin burn block (Stacks tenure)
(define-map burn-commits uint bool)
;; batch root -> its committed L2 range (only non-empty roots)
(define-map root-range (buff 32) { l2-from: uint, l2-to: uint })
;; batch id -> what was committed
(define-map batches uint { l2-from: uint, l2-to: uint, l2-tip: (buff 32), batch-root: (buff 32), stacks-height: uint, burn-height: uint })
;; a withdrawal leaf pays out once, whatever root it is proven against
(define-map spent-leaves (buff 32) bool)
;; JUICE dust-phase sweep (see header): expires ~60 days after deploy.
(define-constant SWEEP_DELAY u144)
(define-data-var sweep-expires-at uint (+ burn-block-height u8640))
(define-data-var sweep-renounced bool false)
(define-data-var sweep-proposal (optional { recipient: principal, proposed-at: uint }) none)
(define-data-var sweep-executed-to (optional principal) none)
;; Key none = STX, (some l1-contract) = that FT. Unset = cannot be withdrawn.
(define-map daily-caps (optional principal) uint)
(define-map daily-out { asset: (optional principal), day: uint } uint)

;; Use trait declarations
(use-trait nft-trait 'SP2PABAF9FTAJYNFZH93XENAJ8FVY99RRM50D2JG9.nft-trait.nft-trait)
(use-trait ft-trait 'SP3FBR2AGK5H9QBDH3EEN6DF8EK8JY7RX8QJ5SVTE.sip-010-trait-ft-standard.sip-010-trait)
(use-trait mint-from-subnet-trait .subnet-traits.mint-from-subnet-trait)

;; Get the version of this contract
;; Returns a tuple containing the 5 Semver fields: major, minor, patch, prerelease, and metadata
(define-read-only (get-version)
    VERSION
)

;; Update the miner for this contract.
(define-public (update-miner (new-miner principal))
    (begin
        (asserts! (is-admin tx-sender) (err ERR_UNAUTHORIZED))
        (ok (var-set miner new-miner))
    )
)

;; Update the admin for this contract.
;; JUICE: two-step. This only proposes `new-admin`; it takes over when it calls
;; `accept-admin`. Same signature and return as Hiro's.
(define-public (update-admin (new-admin principal))
    (begin
        (asserts! (is-admin tx-sender) (err ERR_UNAUTHORIZED))
        (ok (var-set pending-admin (some new-admin)))
    )
)

;; JUICE: the proposed admin completes the transfer.
(define-public (accept-admin)
    (begin
        (asserts! (is-eq (some tx-sender) (var-get pending-admin)) (err ERR_NOT_PENDING_ADMIN))
        (var-set admin tx-sender)
        (var-set pending-admin none)
        (print { event: "juice-admin", admin: tx-sender })
        (ok true)
    )
)

;; Register a new FT contract to be supported by this subnet.
(define-public (register-new-ft-contract (ft-contract <ft-trait>) (l2-contract principal))
    (begin
        ;; Verify that tx-sender is an authorized admin
        (asserts! (is-admin tx-sender) (err ERR_UNAUTHORIZED))

        ;; Set up the assets that the contract is allowed to transfer
        (asserts! (map-insert allowed-contracts (contract-of ft-contract) l2-contract)
                  (err ERR_ASSET_ALREADY_ALLOWED))

        (print {
            event: "register-contract",
            asset-type: "ft",
            l1-contract: (contract-of ft-contract),
            l2-contract: l2-contract
        })

        (ok true)
    )
)

;; Register a new NFT contract to be supported by this subnet.
(define-public (register-new-nft-contract (nft-contract <nft-trait>) (l2-contract principal))
    (begin
        ;; Verify that tx-sender is an authorized admin
        (asserts! (is-admin tx-sender) (err ERR_UNAUTHORIZED))

        ;; Set up the assets that the contract is allowed to transfer
        (asserts! (map-insert allowed-contracts (contract-of nft-contract) l2-contract)
                  (err ERR_ASSET_ALREADY_ALLOWED))

        (print {
            event: "register-contract",
            asset-type: "nft",
            l1-contract: (contract-of nft-contract),
            l2-contract: l2-contract
        })

        (ok true)
    )
)

;; Helper function: returns a boolean indicating whether the given principal is a miner
;; Returns bool
(define-private (is-miner (miner-to-check principal))
    (is-eq miner-to-check (var-get miner))
)

;; Helper function: returns a boolean indicating whether the given principal is an admin
;; Returns bool
(define-private (is-admin (addr-to-check principal))
    (is-eq addr-to-check (var-get admin))
)

;; Helper function: determines whether the commit-block operation satisfies pre-conditions
;; listed in `commit-block`.
;; Returns response<bool, int>
(define-private (can-commit-block?
        (l1-block-height uint)
        (target-chain-tip (buff 32))
        (target-chain-height uint)
    )
    (begin
        ;; check no block has been committed at this height
        (asserts! (is-none (map-get? block-commits l1-block-height)) (err ERR_BLOCK_ALREADY_COMMITTED))

        ;; check that `target-chain-tip` matches the block at the specified height
        (asserts! (is-eq
            target-chain-tip
            (unwrap! (get-stacks-block-info? id-header-hash target-chain-height) (err ERR_INVALID_CHAIN_HEIGHT)))
            (err ERR_INVALID_CHAIN_TIP))

        ;; check that the tx sender is one of the miners
        (asserts! (is-miner tx-sender) (err ERR_INVALID_MINER))

        ;; check that the miner called this contract directly
        (asserts! (is-miner contract-caller) (err ERR_INVALID_MINER))

        (ok true)
    )
)

;; JUICE batch: commit an L2 block range [l2-from, l2-to] with one batch root.
;; `l2-tip` is the hash of L2 block `l2-to`. `target-chain-tip` /
;; `target-chain-height` are a PAST Stacks block and its id-header-hash (as in
;; Hiro's commit-block). One commit per Stacks block AND per Bitcoin burn block
;; (Stacks tenure), miner only. Commits stay
;; allowed while paused, so the sequencer keeps L1 in step; pause only stops
;; money moving.
(define-public (commit-batch
        (l2-from uint)
        (l2-to uint)
        (l2-tip (buff 32))
        (target-chain-tip (buff 32))
        (target-chain-height uint)
        (batch-root (buff 32))
    )
    (let (
            (l1-block-height stacks-block-height)
            (id (+ (var-get batch-count) u1))
        )
        (try! (can-commit-block? l1-block-height target-chain-tip target-chain-height))
        (asserts! (and (>= l2-from u1) (<= l2-from l2-to) (> l2-from (var-get last-l2-to))) (err ERR_BAD_RANGE))
        ;; at most one batch per Bitcoin burn block (Stacks tenure)
        (asserts! (map-insert burn-commits burn-block-height true) (err ERR_BLOCK_ALREADY_COMMITTED))
        (map-set block-commits l1-block-height l2-tip)
        (if (is-eq batch-root EMPTY_ROOT)
            true
            (begin
                ;; a root is never reused: every batch root names exactly one range
                (asserts! (is-none (map-get? withdrawal-roots-map batch-root)) (err ERR_ROOT_REUSED))
                (asserts! (is-none (map-get? revoked-roots batch-root)) (err ERR_ROOT_REUSED))
                (asserts! (is-none (map-get? root-range batch-root)) (err ERR_ROOT_REUSED))
                (map-set withdrawal-roots-map batch-root true)
                (map-set withdrawal-root-burn-height batch-root burn-block-height)
                (map-set root-range batch-root { l2-from: l2-from, l2-to: l2-to })
            )
        )
        (var-set last-l2-to l2-to)
        (var-set batch-count id)
        (map-set batches id { l2-from: l2-from, l2-to: l2-to, l2-tip: l2-tip, batch-root: batch-root, stacks-height: l1-block-height, burn-height: burn-block-height })
        (print {
            event: "batch-commit",
            batch-id: id,
            l2-from: l2-from,
            l2-to: l2-to,
            l2-tip: l2-tip,
            batch-root: batch-root,
            l1-block-height: l1-block-height
        })
        (ok id)
    )
)

;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;
;; FOR NFT ASSET TRANSFERS

;; Helper function that transfers the specified NFT from the given sender to the given recipient.
;; Returns response<bool, int>
(define-private (inner-transfer-nft-asset
        (nft-contract <nft-trait>)
        (id uint)
        (sender principal)
        (recipient principal)
    )
    (let (
            (call-result (contract-call? nft-contract transfer id sender recipient))
            (transfer-result (unwrap! call-result (err ERR_CONTRACT_CALL_FAILED)))
        )
        ;; Check that the transfer succeeded
        (asserts! transfer-result (err ERR_TRANSFER_FAILED))

        (ok true)
    )
)

(define-private (inner-mint-nft-asset
        (nft-mint-contract <mint-from-subnet-trait>)
        (id uint)
        (sender principal)
        (recipient principal)
    )
    (let (
            ;; Minting moves none of this contract's assets: no allowance.
            (call-result (unwrap! (as-contract? () (unwrap! (contract-call? nft-mint-contract mint-from-subnet id sender recipient) (err ERR_CONTRACT_CALL_FAILED))) (err ERR_CONTRACT_CALL_FAILED)))
            (mint-result call-result)
        )
        ;; Check that the transfer succeeded
        (asserts! mint-result (err ERR_MINT_FAILED))

        (ok true)
    )
)

(define-private (inner-transfer-or-mint-nft-asset
        (nft-contract <nft-trait>)
        (nft-mint-contract <mint-from-subnet-trait>)
        (id uint)
        (recipient principal)
    )
    (let (
            (call-result (contract-call? nft-contract get-owner id))
            (nft-owner (unwrap! call-result (err ERR_CONTRACT_CALL_FAILED)))
            (contract-owns-nft (is-eq nft-owner (some CONTRACT_ADDRESS)))
            (no-owner (is-eq nft-owner none))
        )

        (if contract-owns-nft
            (inner-transfer-nft-asset nft-contract id CONTRACT_ADDRESS recipient)
            (if no-owner
                ;; Try minting the asset if there is no existing owner of this NFT
                (inner-mint-nft-asset nft-mint-contract id CONTRACT_ADDRESS recipient)
                ;; In this case, a principal other than this contract owns this NFT, so minting is not possible
                (err ERR_MINT_FAILED)
            )
        )
    )
)

;; A user calls this function to deposit an NFT into the contract.
;; The function emits a print with details of this event.
;; Returns response<bool, int>
(define-public (deposit-nft-asset
        (nft-contract <nft-trait>)
        (id uint)
        (sender principal)
    )
    (let (
            ;; Check that the asset belongs to the allowed-contracts map
            (subnet-contract-id (unwrap! (map-get? allowed-contracts (contract-of nft-contract)) (err ERR_DISALLOWED_ASSET)))
        )
        (asserts! (not (var-get paused)) (err ERR_PAUSED)) ;; JUICE

        ;; Try to transfer the NFT to this contract
        (asserts! (try! (inner-transfer-nft-asset nft-contract id sender CONTRACT_ADDRESS)) (err ERR_TRANSFER_FAILED))

        ;; Emit a print event - the node consumes this
        (print {
            event: "deposit-nft",
            l1-contract-id: (contract-of nft-contract),
            nft-id: id,
            sender: sender,
            subnet-contract-id: subnet-contract-id,
        })

        (ok true)
    )
)


;; Helper function for `withdraw-nft-asset`
;; JUICE: private (was public in Hiro's code; see header).
;; Returns response<bool, int>
(define-private (inner-withdraw-nft-asset
        (nft-contract <nft-trait>)
        (l2-contract principal)
        (id uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
        (nft-mint-contract (optional <mint-from-subnet-trait>))
        (withdrawal-root (buff 32))
        (withdrawal-leaf-hash (buff 32))
        (sibling-hashes (list 50 {
            hash: (buff 32),
            is-left-side: bool,
        }))
    )
    (let ((hashes-are-valid (check-withdrawal-hashes height withdrawal-root withdrawal-leaf-hash sibling-hashes)))

        (asserts! (try! hashes-are-valid) (err ERR_VALIDATION_FAILED))

        ;; check that the withdrawal request data matches the supplied leaf hash
        (asserts! (is-eq withdrawal-leaf-hash
                         (leaf-hash-withdraw-nft l2-contract id recipient withdrawal-id height))
                  (err ERR_VALIDATION_LEAF_FAILED))

        (asserts!
            (try!
                (allowance-ok (as-contract? ((with-nft (contract-of nft-contract) "*" (list id)))
                    (match nft-mint-contract
                        mint-contract (try! (inner-transfer-or-mint-nft-asset nft-contract mint-contract id recipient))
                        (try! (inner-transfer-without-mint-nft-asset nft-contract id recipient))
                    )))
            )
            (err ERR_TRANSFER_FAILED)
        )

        (asserts!
            (finish-withdraw { withdrawal-leaf-hash: withdrawal-leaf-hash, withdrawal-root-hash: withdrawal-root })
            (err ERR_WITHDRAWAL_ALREADY_PROCESSED)
        )

        (ok true)
    )
)

;; A user calls this function to withdraw the specified NFT from this contract.
;; In order for this withdrawal to go through, the given withdrawal must have been included
;; in a withdrawal Merkle tree a subnet miner submitted. The user must provide the leaf
;; hash of their withdrawal and the root hash of the specific Merkle tree their withdrawal
;; is included in. They must also provide a list of sibling hashes. The withdraw function
;; uses the provided hashes to ensure the requested withdrawal is valid.
;; The function emits a print with details of this event.
;; Returns response<bool, int>
(define-public (withdraw-nft-asset
        (nft-contract <nft-trait>)
        (id uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
        (nft-mint-contract (optional <mint-from-subnet-trait>))
        (withdrawal-root (buff 32))
        (withdrawal-leaf-hash (buff 32))
        (sibling-hashes (list 50 {
            hash: (buff 32),
            is-left-side: bool,
        }))
    )
    (let (
            ;; Check that the asset belongs to the allowed-contracts map
            (l2-contract (unwrap! (map-get? allowed-contracts (contract-of nft-contract)) (err ERR_DISALLOWED_ASSET)))
        )
        (asserts!
            (try! (inner-withdraw-nft-asset
                nft-contract
                l2-contract
                id
                recipient
                withdrawal-id
                height
                nft-mint-contract
                withdrawal-root
                withdrawal-leaf-hash
                sibling-hashes
            ))
            (err ERR_TRANSFER_FAILED)
        )

        ;; Emit a print event
        (print {
            event: "withdraw-nft",
            l1-contract-id: (contract-of nft-contract),
            nft-id: id,
            recipient: recipient
        })

        (ok true)
    )
)


;; Like `inner-transfer-or-mint-nft-asset but without allowing or requiring a mint function. In order to withdraw, the user must
;; have the appropriate balance.
(define-private (inner-transfer-without-mint-nft-asset
        (nft-contract <nft-trait>)
        (id uint)
        (recipient principal)
    )
    (let (
            (call-result (contract-call? nft-contract get-owner id))
            (nft-owner (unwrap! call-result (err ERR_CONTRACT_CALL_FAILED)))
            (contract-owns-nft (is-eq nft-owner (some CONTRACT_ADDRESS)))
        )

        (asserts! contract-owns-nft (err ERR_NFT_NOT_OWNED_BY_CONTRACT))
        (inner-transfer-nft-asset nft-contract id CONTRACT_ADDRESS recipient)
    )
)

;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;
;; FOR FUNGIBLE TOKEN ASSET TRANSFERS

;; Helper function that transfers a specified amount of the fungible token from the given sender to the given recipient.
;; Returns response<bool, int>
(define-private (inner-transfer-ft-asset
        (ft-contract <ft-trait>)
        (amount uint)
        (sender principal)
        (recipient principal)
        (memo (optional (buff 34)))
    )
    (let (
            (call-result (contract-call? ft-contract transfer amount sender recipient memo))
            (transfer-result (unwrap! call-result (err ERR_CONTRACT_CALL_FAILED)))
        )
        ;; FIXME: SIP-010 doesn't require that transfer returns (ok true) on success, so is this check necessary?
        ;; Check that the transfer succeeded
        (asserts! transfer-result (err ERR_TRANSFER_FAILED))

        (ok true)
    )
)

(define-private (inner-mint-ft-asset
        (ft-mint-contract <mint-from-subnet-trait>)
        (amount uint)
        (sender principal)
        (recipient principal)
    )
    (let (
            ;; Minting moves none of this contract's assets: no allowance.
            (call-result (unwrap! (as-contract? () (unwrap! (contract-call? ft-mint-contract mint-from-subnet amount sender recipient) (err ERR_CONTRACT_CALL_FAILED))) (err ERR_CONTRACT_CALL_FAILED)))
            (mint-result call-result)
        )
        ;; Check that the transfer succeeded
        (asserts! mint-result (err ERR_MINT_FAILED))

        (ok true)
    )
)

(define-private (inner-transfer-or-mint-ft-asset
        (ft-contract <ft-trait>)
        (ft-mint-contract <mint-from-subnet-trait>)
        (amount uint)
        (recipient principal)
        (memo (optional (buff 34)))
    )
    (let (
            (call-result (contract-call? ft-contract get-balance CONTRACT_ADDRESS))
            (contract-ft-balance (unwrap! call-result (err ERR_CONTRACT_CALL_FAILED)))
            (contract-owns-enough (>= contract-ft-balance amount))
            (amount-to-transfer (if contract-owns-enough amount contract-ft-balance))
            (amount-to-mint (- amount amount-to-transfer))
        )

        ;; Check that the total balance between the transfer and mint is equal to the original balance
        (asserts! (is-eq amount (+ amount-to-transfer amount-to-mint)) (err ERR_IN_COMPUTATION))

        (and
            (> amount-to-transfer u0)
            (try! (inner-transfer-ft-asset ft-contract amount-to-transfer CONTRACT_ADDRESS recipient memo))
        )
        (and
            (> amount-to-mint u0)
            (try! (inner-mint-ft-asset ft-mint-contract amount-to-mint CONTRACT_ADDRESS recipient))
        )

        (ok true)
    )
)

;; A user calls this function to deposit a fungible token into the contract.
;; The function emits a print with details of this event.
;; Returns response<bool, int>
(define-public (deposit-ft-asset
        (ft-contract <ft-trait>)
        (amount uint)
        (sender principal)
        (memo (optional (buff 34)))
    )
    (let (
            ;; Check that the asset belongs to the allowed-contracts map
            (subnet-contract-id (unwrap! (map-get? allowed-contracts (contract-of ft-contract)) (err ERR_DISALLOWED_ASSET)))
        )
        (asserts! (not (var-get paused)) (err ERR_PAUSED)) ;; JUICE
        ;; Try to transfer the FT to this contract
        (asserts! (try! (inner-transfer-ft-asset ft-contract amount sender CONTRACT_ADDRESS memo)) (err ERR_TRANSFER_FAILED))

        (let (
                (ft-name (unwrap! (contract-call? ft-contract get-name) (err ERR_CONTRACT_CALL_FAILED)))
            )
            ;; Emit a print event - the node consumes this
            (print {
                event: "deposit-ft",
                l1-contract-id: (contract-of ft-contract),
                ft-name: ft-name,
                ft-amount: amount,
                sender: sender,
                subnet-contract-id: subnet-contract-id,
            })
        )

        (ok true)
    )
)

;; This function performs validity checks related to the withdrawal and performs the withdrawal as well.
;; Returns response<bool, int>
(define-private (inner-withdraw-ft-asset
        (ft-contract <ft-trait>)
        (amount uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
        (memo (optional (buff 34)))
        (ft-mint-contract (optional <mint-from-subnet-trait>))
        (withdrawal-root (buff 32))
        (withdrawal-leaf-hash (buff 32))
        (sibling-hashes (list 50 {
            hash: (buff 32),
            is-left-side: bool,
        }))
    )
    (let ((hashes-are-valid (check-withdrawal-hashes height withdrawal-root withdrawal-leaf-hash sibling-hashes)))
        (asserts! (try! hashes-are-valid) (err ERR_VALIDATION_FAILED))

        ;; check that the withdrawal request data matches the supplied leaf hash
        (asserts! (is-eq withdrawal-leaf-hash
                         (leaf-hash-withdraw-ft (contract-of ft-contract) amount recipient withdrawal-id height))
                  (err ERR_VALIDATION_LEAF_FAILED))

        ;; JUICE: daily cap for this FT
        (try! (spend-daily-cap (some (contract-of ft-contract)) amount))

        (asserts!
            (try!
                (allowance-ok (as-contract? ((with-ft (contract-of ft-contract) "*" amount))
                    (match ft-mint-contract
                        mint-contract (try! (inner-transfer-or-mint-ft-asset ft-contract mint-contract amount recipient memo))
                        (try! (inner-transfer-ft-asset ft-contract amount CONTRACT_ADDRESS recipient memo))
                    )))
            )
            (err ERR_TRANSFER_FAILED)
        )

        (asserts!
          (finish-withdraw { withdrawal-leaf-hash: withdrawal-leaf-hash, withdrawal-root-hash: withdrawal-root })
          (err ERR_WITHDRAWAL_ALREADY_PROCESSED))

        (ok true)
    )
)

;; A user can call this function to withdraw some amount of a fungible token asset from the
;; contract and send it to a recipient.
;; In order for this withdrawal to go through, the given withdrawal must have been included
;; in a withdrawal Merkle tree a subnet miner submitted. The user must provide the leaf
;; hash of their withdrawal and the root hash of the specific Merkle tree their withdrawal
;; is included in. They must also provide a list of sibling hashes. The withdraw function
;; uses the provided hashes to ensure the requested withdrawal is valid.
;; The function emits a print with details of this event.
;; Returns response<bool, int>
(define-public (withdraw-ft-asset
        (ft-contract <ft-trait>)
        (amount uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
        (memo (optional (buff 34)))
        (ft-mint-contract (optional <mint-from-subnet-trait>))
        (withdrawal-root (buff 32))
        (withdrawal-leaf-hash (buff 32))
        (sibling-hashes (list 50 {
            hash: (buff 32),
            is-left-side: bool,
        }))
    )
    (begin
        ;; Check that the withdraw amount is positive
        (asserts! (> amount u0) (err ERR_ATTEMPT_TO_TRANSFER_ZERO_AMOUNT))

        ;; Check that the asset belongs to the allowed-contracts map
        (unwrap! (map-get? allowed-contracts (contract-of ft-contract)) (err ERR_DISALLOWED_ASSET))

        (asserts!
            (try! (inner-withdraw-ft-asset
                ft-contract
                amount
                recipient
                withdrawal-id
                height
                memo
                ft-mint-contract
                withdrawal-root
                withdrawal-leaf-hash
                sibling-hashes))
            (err ERR_TRANSFER_FAILED)
        )

        (let (
                (ft-name (unwrap! (contract-call? ft-contract get-name) (err ERR_CONTRACT_CALL_FAILED)))
            )
            ;; Emit a print event
            (print {
                event: "withdraw-ft",
                l1-contract-id: (contract-of ft-contract),
                ft-name: ft-name,
                ft-amount: amount,
                recipient: recipient,
            })
        )

        (ok true)
    )
)


;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;
;; FOR STX TRANSFERS


;; Helper function that transfers the given amount from the specified fungible token from the given sender to the given recipient.
;; Returns response<bool, int>
(define-private (inner-transfer-stx (amount uint) (sender principal) (recipient principal))
    (let (
            (call-result (stx-transfer? amount sender recipient))
            (transfer-result (unwrap! call-result (err ERR_TRANSFER_FAILED)))
        )
        ;; Check that the transfer succeeded
        (asserts! transfer-result (err ERR_TRANSFER_FAILED))

        (ok true)
    )
)

;; A user calls this function to deposit STX into the contract.
;; The function emits a print with details of this event.
;; Returns response<bool, int>
(define-public (deposit-stx (amount uint) (sender principal))
    (begin
        (asserts! (not (var-get paused)) (err ERR_PAUSED)) ;; JUICE
        ;; Try to transfer the STX to this contract
        (asserts! (try! (inner-transfer-stx amount sender CONTRACT_ADDRESS)) (err ERR_TRANSFER_FAILED))

        ;; Emit a print event - the node consumes this
        (print { event: "deposit-stx", sender: sender, amount: amount })

        (ok true)
    )
)

(define-read-only (leaf-hash-withdraw-stx
        (amount uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
    )
    (sha512/256 (concat 0x00 (unwrap-panic (to-consensus-buff?
        {
            type: "stx",
            amount: amount,
            recipient: recipient,
            withdrawal-id: withdrawal-id,
            height: height
        })))
    )
)

(define-read-only (leaf-hash-withdraw-nft
        (asset-contract principal)
        (nft-id uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
    )
    (sha512/256 (concat 0x00 (unwrap-panic (to-consensus-buff?
        {
            type: "nft",
            nft-id: nft-id,
            asset-contract: asset-contract,
            recipient: recipient,
            withdrawal-id: withdrawal-id,
            height: height
        })))
    )
)

(define-read-only (leaf-hash-withdraw-ft
        (asset-contract principal)
        (amount uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
    )
    (sha512/256 (concat 0x00 (unwrap-panic (to-consensus-buff?
        {
            type: "ft",
            amount: amount,
            asset-contract: asset-contract,
            recipient: recipient,
            withdrawal-id: withdrawal-id,
            height: height
        })))
    )
)

;; A user calls this function to withdraw STX from this contract.
;; In order for this withdrawal to go through, the given withdrawal must have been included
;; in a withdrawal Merkle tree a subnet miner submitted. The user must provide the leaf
;; hash of their withdrawal and the root hash of the specific Merkle tree their withdrawal
;; is included in. They must also provide a list of sibling hashes. The withdraw function
;; uses the provided hashes to ensure the requested withdrawal is valid.
;; The function emits a print with details of this event.
;; Returns response<bool, int>
(define-public (withdraw-stx
        (amount uint)
        (recipient principal)
        (withdrawal-id uint)
        (height uint)
        (withdrawal-root (buff 32))
        (withdrawal-leaf-hash (buff 32))
        (sibling-hashes (list 50 {
            hash: (buff 32),
            is-left-side: bool,
        }))
    )
    (let ((hashes-are-valid (check-withdrawal-hashes height withdrawal-root withdrawal-leaf-hash sibling-hashes)))

        (asserts! (try! hashes-are-valid) (err ERR_VALIDATION_FAILED))
        ;; check that the withdrawal request data matches the supplied leaf hash
        (asserts! (is-eq withdrawal-leaf-hash
                         (leaf-hash-withdraw-stx amount recipient withdrawal-id height))
                  (err ERR_VALIDATION_LEAF_FAILED))

        ;; JUICE: daily cap for STX
        (try! (spend-daily-cap none amount))

        (asserts! (unwrap! (as-contract? ((with-stx amount)) (try! (inner-transfer-stx amount current-contract recipient))) (err ERR_TRANSFER_FAILED)) (err ERR_TRANSFER_FAILED))

        (asserts!
          (finish-withdraw { withdrawal-leaf-hash: withdrawal-leaf-hash, withdrawal-root-hash: withdrawal-root })
          (err ERR_WITHDRAWAL_ALREADY_PROCESSED))

        ;; Emit a print event
        (print { event: "withdraw-stx", recipient: recipient, amount: amount })

        (ok true)
    )
)


;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;
;; GENERAL WITHDRAWAL FUNCTIONS

;; This function concats the two given hashes in the correct order. It also prepends the buff `0x01`, which is
;; a tag denoting a node (versus a leaf).
;; Returns a buff
(define-private (create-node-hash
        (curr-hash (buff 32))
        (sibling-hash (buff 32))
        (is-sibling-left-side bool)
    )
    (let (
            (concatted-hash (if is-sibling-left-side
                    (concat sibling-hash curr-hash)
                    (concat curr-hash sibling-hash)
                ))
          )

          (concat 0x01 concatted-hash)
    )
)

;; This function hashes the curr hash with its sibling hash.
;; Returns (buff 32)
(define-private (hash-help
        (sibling {
            hash: (buff 32),
            is-left-side: bool,
        })
        (curr-node-hash (buff 32))
    )
    (let (
            (sibling-hash (get hash sibling))
            (is-sibling-left-side (get is-left-side sibling))
            (new-buff (create-node-hash curr-node-hash sibling-hash is-sibling-left-side))
        )
       (sha512/256 new-buff)
    )
)

;; This function checks:
;;  - That the provided withdrawal root matches a previously submitted one (passed to the function `commit-block`)
;;  - That the computed withdrawal root matches a previous valid withdrawal root
;;  - That the given withdrawal leaf hash has not been previously processed
;; Returns response<bool, int>
(define-private (check-withdrawal-hashes
        (height uint)
        (withdrawal-root (buff 32))
        (withdrawal-leaf-hash (buff 32))
        (sibling-hashes (list 50 {
            hash: (buff 32),
            is-left-side: bool,
        }))
    )
    (begin
        ;; Check that the user submitted a valid withdrawal root
        (asserts! (is-some (map-get? withdrawal-roots-map withdrawal-root)) (err ERR_INVALID_MERKLE_ROOT))
        ;; JUICE: a revoked root never pays again, even if re-committed.
        (asserts! (is-none (map-get? revoked-roots withdrawal-root)) (err ERR_INVALID_MERKLE_ROOT))
        ;; JUICE batch: the withdrawal's L2 height lies in this root's batch range,
        ;; and the leaf was never paid through any root.
        (asserts!
            (match (map-get? root-range withdrawal-root)
                r (and (>= height (get l2-from r)) (<= height (get l2-to r)))
                false)
            (err ERR_HEIGHT_NOT_IN_BATCH))
        (asserts! (is-none (map-get? spent-leaves withdrawal-leaf-hash)) (err ERR_WITHDRAWAL_ALREADY_PROCESSED))

        ;; JUICE: every withdrawal (STX, FT, NFT) passes here: not while paused,
        ;; and only once the root's challenge window is over.
        (asserts! (not (var-get paused)) (err ERR_PAUSED))
        (asserts!
            (>= burn-block-height
                (+ (unwrap! (map-get? withdrawal-root-burn-height withdrawal-root) (err ERR_INVALID_MERKLE_ROOT))
                   (var-get challenge-blocks)))
            (err ERR_CHALLENGE_WINDOW))

        ;; Check that this withdrawal leaf has not been processed before
        (asserts!
            (is-none
             (map-get? processed-withdrawal-leaves-map
                       { withdrawal-leaf-hash: withdrawal-leaf-hash, withdrawal-root-hash: withdrawal-root }))
            (err ERR_WITHDRAWAL_ALREADY_PROCESSED))

        (let ((calculated-withdrawal-root (fold hash-help sibling-hashes withdrawal-leaf-hash))
              (roots-match (is-eq calculated-withdrawal-root withdrawal-root)))
             (if roots-match
                (ok true)
                (err ERR_MERKLE_ROOT_DOES_NOT_MATCH))
        )
    )
)

;; This function should be called after the asset in question has been transferred.
;; It adds the withdrawal leaf hash to a map of processed leaves. This ensures that
;; this withdrawal leaf can't be used again to withdraw additional funds.
;; Returns bool
(define-private (finish-withdraw
        (withdraw-info {
            withdrawal-leaf-hash: (buff 32),
            withdrawal-root-hash: (buff 32)
        })
    )
    (and
        (map-insert spent-leaves (get withdrawal-leaf-hash withdraw-info) true)
        (map-insert processed-withdrawal-leaves-map withdraw-info true))
)

;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;;
;; JUICE: SAFETY ADDITIONS (none of this is called or read by the subnet node)
;; Our setters check contract-caller (the admin can be a multisig contract,
;; and a phishing contract can't act through the admin's tx-sender).

(define-read-only (get-juice-config)
    {
        admin: (var-get admin),
        pending-admin: (var-get pending-admin),
        miner: (var-get miner),
        paused: (var-get paused),
        unpause-at: (var-get unpause-at),
        challenge-blocks: (var-get challenge-blocks),
        last-l2-to: (var-get last-l2-to),
        batch-count: (var-get batch-count),
    }
)

(define-read-only (get-batch (id uint))
    (map-get? batches id)
)

(define-read-only (get-root-range (batch-root (buff 32)))
    (map-get? root-range batch-root)
)

(define-read-only (is-leaf-spent (withdrawal-leaf-hash (buff 32)))
    (default-to false (map-get? spent-leaves withdrawal-leaf-hash))
)

(define-read-only (is-guardian (who principal))
    (default-to false (map-get? guardians who))
)

(define-read-only (get-withdrawal-root-burn-height (withdrawal-root (buff 32)))
    (map-get? withdrawal-root-burn-height withdrawal-root)
)

(define-read-only (is-root-revoked (withdrawal-root (buff 32)))
    (default-to false (map-get? revoked-roots withdrawal-root))
)

(define-read-only (current-day)
    (/ burn-block-height BURN_BLOCKS_PER_DAY)
)

;; as-contract? fails with a uint (the allowance that was exceeded); Hiro's
;; functions return int errors, so map it to ERR_TRANSFER_FAILED.
(define-private (allowance-ok (r (response bool uint)))
    (match r
        v (ok v)
        e (err ERR_TRANSFER_FAILED)
    )
)

;; asset none = STX, (some l1-contract) = an FT.
(define-read-only (get-daily-cap (asset (optional principal)))
    {
        cap: (map-get? daily-caps asset),
        used-today: (default-to u0 (map-get? daily-out { asset: asset, day: (current-day) })),
    }
)

(define-private (spend-daily-cap (asset (optional principal)) (amount uint))
    (let (
            (cap (unwrap! (map-get? daily-caps asset) (err ERR_NO_DAILY_CAP)))
            (key { asset: asset, day: (current-day) })
            (used (default-to u0 (map-get? daily-out key)))
        )
        (asserts! (<= (+ used amount) cap) (err ERR_DAILY_CAP))
        (map-set daily-out key (+ used amount))
        (ok true)
    )
)

;; Instant, by a guardian or the admin. Calling it again cancels a proposed unpause.
(define-public (pause)
    (begin
        (asserts! (or (is-guardian contract-caller) (is-admin contract-caller)) (err ERR_NOT_GUARDIAN))
        (var-set paused true)
        (var-set unpause-at none)
        (print { event: "juice-pause", by: contract-caller })
        (ok true)
    )
)

(define-public (propose-unpause)
    (let ((at (+ burn-block-height UNPAUSE_COOLDOWN)))
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (var-get paused) (err ERR_NOT_PAUSED))
        (var-set unpause-at (some at))
        (print { event: "juice-propose-unpause", at: at })
        (ok at)
    )
)

(define-public (unpause)
    (let ((at (unwrap! (var-get unpause-at) (err ERR_NO_PROPOSAL))))
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (>= burn-block-height at) (err ERR_COOLDOWN))
        (var-set paused false)
        (var-set unpause-at none)
        (print { event: "juice-unpause", at: at })
        (ok true)
    )
)

;; Rollback, while paused: a bad withdrawal root stops paying out. Withdrawals
;; already paid against it stay paid; the subnet is rolled back off-chain and
;; continues from the last good block.
(define-public (revoke-withdrawal-root (withdrawal-root (buff 32)))
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (var-get paused) (err ERR_NOT_PAUSED))
        (map-delete withdrawal-roots-map withdrawal-root)
        (map-set revoked-roots withdrawal-root true)
        (print { event: "juice-revoke-root", withdrawal-root: withdrawal-root })
        (ok true)
    )
)

(define-public (rewind-l2 (l2-height uint))
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (var-get paused) (err ERR_NOT_PAUSED))
        (asserts! (< l2-height (var-get last-l2-to)) (err ERR_BAD_RANGE))
        (var-set last-l2-to l2-height)
        (print { event: "juice-rewind-l2", l2-height: l2-height })
        (ok true)
    )
)

(define-private (sweep-open)
    (and (not (var-get sweep-renounced)) (< burn-block-height (var-get sweep-expires-at)))
)

(define-public (propose-sweep (recipient principal))
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (sweep-open) (err ERR_SWEEP_DISABLED))
        (asserts! (var-get paused) (err ERR_NOT_PAUSED))
        (var-set sweep-proposal (some { recipient: recipient, proposed-at: burn-block-height }))
        (var-set sweep-executed-to none)
        (print { event: "juice-sweep-proposed", recipient: recipient, executable-at: (+ burn-block-height SWEEP_DELAY), expires-at: (var-get sweep-expires-at) })
        (ok true)
    )
)

(define-public (cancel-sweep)
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (var-set sweep-proposal none)
        (var-set sweep-executed-to none)
        (print { event: "juice-sweep-cancelled" })
        (ok true)
    )
)

;; One-way: the sweep can never be used again.
(define-public (renounce-sweep)
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (var-set sweep-renounced true)
        (var-set sweep-proposal none)
        (var-set sweep-executed-to none)
        (print { event: "juice-sweep-renounced" })
        (ok true)
    )
)

;; Checks shared by every sweep step; returns the recipient.
(define-private (sweep-ready)
    (let ((p (unwrap! (var-get sweep-proposal) (err ERR_NO_SWEEP))))
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (sweep-open) (err ERR_SWEEP_DISABLED))
        (asserts! (var-get paused) (err ERR_NOT_PAUSED))
        (asserts! (>= burn-block-height (+ (get proposed-at p) SWEEP_DELAY)) (err ERR_SWEEP_NOT_READY))
        (ok (get recipient p))
    )
)

;; Sweeps all the STX; afterwards sweep-ft / sweep-nft move the rest.
(define-public (execute-sweep)
    (let (
            (recipient (try! (sweep-ready)))
            (amount (stx-get-balance current-contract))
        )
        (if (> amount u0)
            (asserts! (unwrap! (as-contract? ((with-stx amount)) (try! (inner-transfer-stx amount current-contract recipient))) (err ERR_TRANSFER_FAILED)) (err ERR_TRANSFER_FAILED))
            true
        )
        (var-set sweep-executed-to (some recipient))
        (print { event: "juice-sweep-stx", recipient: recipient, amount: amount })
        (ok amount)
    )
)

(define-public (sweep-ft (ft-contract <ft-trait>))
    (let (
            (recipient (try! (sweep-ready)))
            (amount (unwrap! (contract-call? ft-contract get-balance current-contract) (err ERR_CONTRACT_CALL_FAILED)))
        )
        (asserts! (is-eq (var-get sweep-executed-to) (some recipient)) (err ERR_SWEEP_NOT_READY))
        (asserts! (is-some (map-get? allowed-contracts (contract-of ft-contract))) (err ERR_DISALLOWED_ASSET))
        (if (> amount u0)
            (asserts! (try! (allowance-ok (as-contract? ((with-ft (contract-of ft-contract) "*" amount))
                (try! (inner-transfer-ft-asset ft-contract amount current-contract recipient none)))))
                (err ERR_TRANSFER_FAILED))
            true
        )
        (print { event: "juice-sweep-ft", asset: (contract-of ft-contract), recipient: recipient, amount: amount })
        (ok amount)
    )
)

(define-public (sweep-nft (nft-contract <nft-trait>) (id uint))
    (let ((recipient (try! (sweep-ready))))
        (asserts! (is-eq (var-get sweep-executed-to) (some recipient)) (err ERR_SWEEP_NOT_READY))
        (asserts! (is-some (map-get? allowed-contracts (contract-of nft-contract))) (err ERR_DISALLOWED_ASSET))
        (asserts! (try! (allowance-ok (as-contract? ((with-nft (contract-of nft-contract) "*" (list id)))
            (try! (inner-transfer-without-mint-nft-asset nft-contract id recipient)))))
            (err ERR_TRANSFER_FAILED))
        (print { event: "juice-sweep-nft", asset: (contract-of nft-contract), id: id, recipient: recipient })
        (ok true)
    )
)

(define-read-only (get-sweep-state)
    {
        open: (sweep-open),
        renounced: (var-get sweep-renounced),
        expires-at: (var-get sweep-expires-at),
        proposal: (var-get sweep-proposal),
        executed-to: (var-get sweep-executed-to),
        delay: SWEEP_DELAY,
    }
)

(define-public (set-guardian (who principal) (enabled bool))
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (if enabled (map-set guardians who true) (map-delete guardians who))
        (print { event: "juice-guardian", who: who, enabled: enabled })
        (ok true)
    )
)

(define-public (set-challenge-blocks (blocks uint))
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (asserts! (and (>= blocks MIN_CHALLENGE_BLOCKS) (<= blocks MAX_CHALLENGE_BLOCKS)) (err ERR_BAD_CONFIG))
        (var-set challenge-blocks blocks)
        (print { event: "juice-challenge-blocks", blocks: blocks })
        (ok true)
    )
)

;; asset none = STX, (some l1-contract) = an FT registered with register-new-ft-contract.
(define-public (set-daily-cap (asset (optional principal)) (cap uint))
    (begin
        (asserts! (is-admin contract-caller) (err ERR_UNAUTHORIZED))
        (match asset
            token (asserts! (is-some (map-get? allowed-contracts token)) (err ERR_DISALLOWED_ASSET))
            true
        )
        (map-set daily-caps asset cap)
        (print { event: "juice-daily-cap", asset: asset, cap: cap })
        (ok true)
    )
)
