;; sbtc-l2: sBTC on Juice net (L2). Deployed ON JUICE NET by the L2 operator key.
;; 1:1 with the L1 token SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token, which the L1 bridge holds in escrow:
;; minted only by the subnet node when an L1 deposit-ft-asset lands
;; (deposit-from-burnchain, tx-sender = the L2 boot address), burned only by
;; the boot .subnet contract's ft-withdraw? (burn-for-withdrawal). No owner,
;; no admin mint, no other supply path. Same name, symbol and decimals as L1.
;; Follows Hiro's subnet L2 FT pattern (core-contracts/.../simple-ft-l2.clar).
(impl-trait 'SP000000000000000000002Q6VF78.subnet.ft-trait)
(impl-trait 'SP000000000000000000002Q6VF78.subnet.subnet-asset)

(define-fungible-token sbtc-token)

(define-constant ERR_NOT_AUTHORIZED (err u1001))

;; The L2 boot address (mainnet-format L2; the testnet form is accepted too).
(define-private (is-boot (p principal))
  (or (is-eq p 'SP000000000000000000002Q6VF78) (is-eq p 'ST000000000000000000002AMW42H)))

(define-read-only (get-name) (ok "sBTC"))
(define-read-only (get-symbol) (ok "sBTC"))
(define-read-only (get-decimals) (ok u8))
(define-read-only (get-balance (owner principal)) (ok (ft-get-balance sbtc-token owner)))
(define-read-only (get-total-supply) (ok (ft-get-supply sbtc-token)))
(define-read-only (get-token-uri) (ok none))

(define-public (transfer (amount uint) (sender principal) (recipient principal) (memo (optional (buff 34))))
  (begin
    (asserts! (or (is-eq tx-sender sender) (is-eq contract-caller sender)) ERR_NOT_AUTHORIZED)
    (try! (ft-transfer? sbtc-token amount sender recipient))
    (match memo m (print m) 0x)
    (ok true)))

;; Called by the subnet node for an L1 deposit-ft-asset of SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token.
(define-public (deposit-from-burnchain (amount uint) (recipient principal))
  (begin
    (asserts! (is-boot tx-sender) ERR_NOT_AUTHORIZED)
    (ft-mint? sbtc-token amount recipient)))

;; Called by the boot .subnet contract's ft-withdraw?: burns the owner's
;; tokens; the L1 bridge then pays the same amount of SM3VDXK3WZZSA84XXFKAFAF15NNZX32CTSG82JFQ4.sbtc-token after the proof.
(define-public (burn-for-withdrawal (amount uint) (owner principal))
  (begin
    (asserts! (is-eq tx-sender owner) ERR_NOT_AUTHORIZED)
    (asserts! (or (is-eq contract-caller 'SP000000000000000000002Q6VF78.subnet) (is-eq contract-caller 'ST000000000000000000002AMW42H.subnet)) ERR_NOT_AUTHORIZED)
    (ft-burn? sbtc-token amount owner)))
