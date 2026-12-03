;; juice-net-subnet: the Juice net bridge on Stacks L1.
;;
;; = Hiro's subnet.clar (hirosystems/stacks-subnets develop b0a7227, GPL-3.0,
;;   reference/hiro-subnets/subnet.clar.mustache) rendered for Juice net, so the
;;   UNCHANGED Hiro subnet node can drive it: commit-block, deposit-*, withdraw-*,
;;   register-new-*, leaf-hash-*, their arguments, print events and error codes
;;   are Hiro's.
;; + Juice safety additions (marked ";; JUICE:"), none of which changes what the
;;   node sends or reads:
;;   - guardians pause instantly; only the admin unpauses, 12 Bitcoin blocks
;;     after proposing it;
;;   - challenge window: a withdrawal pays out only `challenge-blocks` Bitcoin
;;     blocks (default 6, min 3) after its withdrawal root was committed;
;;   - while paused the admin can revoke a bad withdrawal root (rollback);
;;   - per-asset daily withdrawal caps (STX and each FT), counted per 144
;;     Bitcoin blocks; an asset with no cap set cannot be withdrawn;
;;   - two-step admin transfer (update-admin proposes, accept-admin completes);
;;   - no sweep: funds only leave through a proven withdrawal.
;;
;; Clarity 4+ changes to Hiro's code (deployed unversioned on Stacks 4.1 =
;; Clarity 7; checked here with the newest Clarity clarinet supports):
;;   - `(as-contract tx-sender)` constant -> `current-contract`;
;;   - `block-height` -> `stacks-block-height`;
;;     `get-block-info? id-header-hash` -> `get-stacks-block-info? id-header-hash`;
;;   - `as-contract` -> `as-contract?` with explicit asset allowances
;;     (with-stx / with-ft / with-nft for the exact amount or id);
;;   - print fields `(as-contract <trait>)` -> `(contract-of <trait>)` (same
;;     principal value in the event);
;;   - `inner-withdraw-nft-asset` was public in Hiro's code (callable directly,
;;     skipping the allowed-contracts check): now private.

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
    metadata: (some "juice-net")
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

;; Helper function: modifies the block-commits map with a new commit and prints related info
;; Returns response<(buff 32), ?>
(define-private (inner-commit-block
        (block (buff 32))
        (subnet-block-height uint)
        (l1-block-height uint)
        (withdrawal-root (buff 32))
    )
    (begin
        (map-set block-commits l1-block-height block)
        (map-set withdrawal-roots-map withdrawal-root true)
        ;; JUICE: start this root's challenge window (first commit of a root wins,
        ;; so re-committing an identical root never shortens or restarts it).
        (map-insert withdrawal-root-burn-height withdrawal-root burn-block-height)
        (print {
            event: "block-commit",
            block-commit: block,
            subnet-block-height: subnet-block-height,
            withdrawal-root: withdrawal-root,
            l1-block-height: l1-block-height
        })
        (ok block)
    )
)

;; The subnet miner calls this function to commit a block at a particular height.
;; `block` is the hash of the block being submitted.
;; `target-chain-tip` is the `id-header-hash` of the burn block (i.e., block on
;;    this chain) that the miner intends to build off.
;;
;; Fails if:
;;  1) we have already committed at this block height
;;  2) `target-chain-tip` is not the burn chain tip (i.e., on this chain)
;;  3) the sender is not a miner
(define-public (commit-block
        (block (buff 32))
        (subnet-block-height uint)
        (target-chain-tip (buff 32))
        (target-chain-height uint)
        (withdrawal-root (buff 32))
    )
    ;; JUICE: commits stay allowed while paused, so the node keeps L1 in step
    ;; with the subnet (a failing commit would stall it); paused only stops
    ;; money moving: deposits and withdrawals.
    (let ((l1-block-height stacks-block-height))
        (try! (can-commit-block? l1-block-height target-chain-tip target-chain-height))
        (inner-commit-block block subnet-block-height l1-block-height withdrawal-root)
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
    (let ((hashes-are-valid (check-withdrawal-hashes withdrawal-root withdrawal-leaf-hash sibling-hashes)))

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
    (let ((hashes-are-valid (check-withdrawal-hashes withdrawal-root withdrawal-leaf-hash sibling-hashes)))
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
    (let ((hashes-are-valid (check-withdrawal-hashes withdrawal-root withdrawal-leaf-hash sibling-hashes)))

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
    (map-insert processed-withdrawal-leaves-map withdraw-info true)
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
    }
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
