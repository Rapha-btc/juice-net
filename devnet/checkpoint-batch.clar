;; LOCAL EXPERIMENT: trusted sequencer, NOT a validity/fraud proof.
;; Store every block's withdrawal root, not only the Nth block's root.
(define-data-var checkpoint-height uint u0)
(define-read-only (get-checkpoint-height) (var-get checkpoint-height))
(define-private (accept-checkpoint (item {block: (buff 32), height: uint, withdrawal-root: (buff 32)}) (previous (response uint int)))
  (let ((height (try! previous)))
    (asserts! (is-eq (get height item) (+ height u1)) (err 40))
    (map-set withdrawal-roots-map (get withdrawal-root item) true)
    (ok (get height item))))
(define-public (commit-batch
    (blocks (list 20 {block: (buff 32), height: uint, withdrawal-root: (buff 32)}))
    (target-chain-tip (buff 32)) (target-chain-height uint))
  (let ((l1-height stacks-block-height)
        (last (unwrap! (element-at? blocks u19) (err 41))))
    (asserts! (is-eq (len blocks) u20) (err 41))
    (try! (can-commit-block? l1-height target-chain-tip target-chain-height))
    (var-set checkpoint-height (try! (fold accept-checkpoint blocks (ok (var-get checkpoint-height)))))
    (inner-commit-block (get block last) (get height last) l1-height (get withdrawal-root last))))
