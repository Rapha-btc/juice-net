;; Disposable, permissionless test contract. Deploy these exact bytes in both VMs.
(impl-trait .sip010.sip-010-trait)
(define-fungible-token juice-token)
(unwrap-panic (ft-mint? juice-token u1000 current-contract))

(define-public (transfer (amount uint) (sender principal) (recipient principal) (memo (optional (buff 34))))
  (begin
    (asserts! (is-eq sender tx-sender) (err u4))
    (ft-transfer? juice-token amount sender recipient)))
(define-read-only (get-name) (ok "Juice parity token"))
(define-read-only (get-symbol) (ok "JPT"))
(define-read-only (get-decimals) (ok u0))
(define-read-only (get-balance (owner principal)) (ok (ft-get-balance juice-token owner)))
(define-read-only (get-total-supply) (ok (ft-get-supply juice-token)))
(define-read-only (get-token-uri) (ok none))

(define-public (fund (amount uint))
  (stx-transfer? amount tx-sender current-contract))
(define-public (send-stx (recipient principal) (amount uint) (limit uint))
  (as-contract? ((with-stx limit))
    (try! (stx-transfer? amount tx-sender recipient))))
(define-public (send-ft (recipient principal) (amount uint) (limit uint))
  (as-contract? ((with-ft current-contract "juice-token" limit))
    (try! (ft-transfer? juice-token amount tx-sender recipient))))
(define-read-only (metadata)
  {contract: current-contract, height: stacks-block-height,
   time: stacks-block-time, chain: chain-id,
   encoded: (to-consensus-buff? {height: stacks-block-height, contract: current-contract})})
(define-read-only (historical (height uint))
  {block: (get-stacks-block-info? id-header-hash height),
   tenure: (get-tenure-info? time height)})
(define-read-only (verify-p256 (digest (buff 32)) (signature (buff 64)) (pubkey (buff 33)))
  (secp256r1-verify digest signature pubkey))
