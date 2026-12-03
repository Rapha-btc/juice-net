;; Test-only SIP-010 token (simnet). Never deployed.
(impl-trait 'SP3FBR2AGK5H9QBDH3EEN6DF8EK8JY7RX8QJ5SVTE.sip-010-trait-ft-standard.sip-010-trait)
(define-fungible-token mock)
(define-public (transfer (amount uint) (sender principal) (recipient principal) (memo (optional (buff 34))))
  (begin
    (asserts! (is-eq tx-sender sender) (err u1))
    (try! (ft-transfer? mock amount sender recipient))
    (ok true)))
(define-read-only (get-name) (ok "Mock"))
(define-read-only (get-symbol) (ok "MOCK"))
(define-read-only (get-decimals) (ok u6))
(define-read-only (get-balance (who principal)) (ok (ft-get-balance mock who)))
(define-read-only (get-total-supply) (ok (ft-get-supply mock)))
(define-read-only (get-token-uri) (ok none))
(define-public (mint (amount uint) (to principal)) (ft-mint? mock amount to))
;; Test helper: id-header-hash of a Stacks block (commit-block's target-chain-tip).
(define-read-only (id-at (h uint)) (get-stacks-block-info? id-header-hash h))
