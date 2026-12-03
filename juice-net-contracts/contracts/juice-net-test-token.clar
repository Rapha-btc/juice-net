;; juice-net-test-token: a WORTHLESS test token for the Juice net fake-token
;; phase on mainnet. It has no value, no backing and no sale; only the deployer
;; can mint it. SIP-010.
(impl-trait 'SP3FBR2AGK5H9QBDH3EEN6DF8EK8JY7RX8QJ5SVTE.sip-010-trait-ft-standard.sip-010-trait)

(define-constant DEPLOYER tx-sender)
(define-constant ERR_NOT_SENDER (err u1))
(define-constant ERR_NOT_DEPLOYER (err u2))

(define-fungible-token juice-net-test-token)

(define-public (transfer (amount uint) (sender principal) (recipient principal) (memo (optional (buff 34))))
  (begin
    (asserts! (is-eq tx-sender sender) ERR_NOT_SENDER)
    (try! (ft-transfer? juice-net-test-token amount sender recipient))
    (match memo m (print m) 0x)
    (ok true)))

;; Only the deployer mints. Worthless by design.
(define-public (mint (amount uint) (recipient principal))
  (begin
    (asserts! (is-eq contract-caller DEPLOYER) ERR_NOT_DEPLOYER)
    (ft-mint? juice-net-test-token amount recipient)))

(define-read-only (get-name) (ok "Juice net TEST token (worthless)"))
(define-read-only (get-symbol) (ok "JNTEST"))
(define-read-only (get-decimals) (ok u6))
(define-read-only (get-balance (who principal)) (ok (ft-get-balance juice-net-test-token who)))
(define-read-only (get-total-supply) (ok (ft-get-supply juice-net-test-token)))
(define-read-only (get-token-uri) (ok none))
