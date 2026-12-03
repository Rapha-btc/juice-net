//! Current-epoch parity through the subnet MARF adapter; no network or L1 node.
use clarity::vm::clarity::{ClarityConnection, TransactionConnection};
use clarity::vm::database::{NULL_BURN_STATE_DB, NULL_HEADER_DB};
use clarity::vm::types::{PrincipalData, QualifiedContractIdentifier};
use clarity::vm::{ClarityVersion, Value};
use stacks_common::types::chainstate::StacksBlockId;
use stacks_common::util::hash::{MerkleTree, Sha512Trunc256Sum};
use subnet_lib::chainstate::stacks::db::StacksChainState;
use subnet_lib::chainstate::stacks::index::ClarityMarfTrieId;
use subnet_lib::clarity_vm::clarity::{ClarityInstance, ClarityTransactionConnection};
use subnet_lib::clarity_vm::compat::ASTRules;
use subnet_lib::clarity_vm::database::marf::MarfedKV;
use subnet_lib::clarity_vm::withdrawal::{
    convert_withdrawal_key_to_bytes, make_key_for_stx_withdrawal,
};
use subnet_lib::core::{SUBNETS_STACKS_EPOCH, SUBNET_BLOCK_LIMIT, SUBNET_CHAIN_ID};

fn publisher() -> PrincipalData {
    PrincipalData::parse("ST18F1AHKW194BWQ3CEFDPWVRARA79RBGFEWSDQR8").unwrap()
}
fn contract(name: &str) -> QualifiedContractIdentifier {
    QualifiedContractIdentifier::parse(&format!("{}.{}", publisher(), name)).unwrap()
}
fn with_vm<F>(test: F)
where
    F: FnOnce(&mut ClarityTransactionConnection),
{
    let mut vm = ClarityInstance::new(false, SUBNET_CHAIN_ID, MarfedKV::temporary());
    let mut block = vm.begin_genesis_block(
        &StacksBlockId::sentinel(),
        &StacksBlockId([1; 32]),
        &NULL_HEADER_DB,
        &NULL_BURN_STATE_DB,
    );
    block.as_transaction(|tx| {
        StacksChainState::account_genesis_credit(tx, &publisher(), 1_000_000);
        for (name, source) in [
            ("sip010", include_str!("../vm-port/contracts/sip010.clar")),
            (
                "c6-probe",
                include_str!("../vm-port/contracts/c6-probe.clar"),
            ),
            ("sip009", include_str!("../vm-port/contracts/sip009.clar")),
            (
                "nft-probe",
                include_str!("../vm-port/contracts/nft-probe.clar"),
            ),
        ] {
            let id = contract(name);
            let (ast, analysis) = tx
                .analyze_smart_contract(
                    &id,
                    ClarityVersion::Clarity6,
                    source,
                    ASTRules::PrecheckSize,
                )
                .unwrap();
            tx.initialize_smart_contract(
                &id,
                ClarityVersion::Clarity6,
                &ast,
                source,
                None,
                |_, _| false,
            )
            .unwrap();
            tx.save_analysis(&id, &analysis).unwrap();
        }
        test(tx);
    });
}
fn call(tx: &mut ClarityTransactionConnection, name: &str, args: &[Value]) -> Value {
    tx.run_contract_call(
        &publisher(),
        None,
        &contract("c6-probe"),
        name,
        args,
        |_, _| false,
    )
    .unwrap()
    .0
}
#[test]
fn chain_id_and_clarity6_metadata_use_the_subnet_context() {
    with_vm(|tx| {
        assert_eq!(tx.get_epoch(), SUBNETS_STACKS_EPOCH);
        let result = call(tx, "metadata", &[]).expect_tuple().unwrap();
        assert_eq!(
            result.get("chain").unwrap(),
            &Value::UInt(SUBNET_CHAIN_ID.into())
        );
        assert_eq!(
            result.get("contract").unwrap(),
            &Value::Principal(contract("c6-probe").into())
        );
        assert!(result
            .get("encoded")
            .unwrap()
            .clone()
            .expect_optional()
            .unwrap()
            .is_some());
    });
}
#[test]
fn stx_allowance_excess_rolls_back_asset_changes() {
    with_vm(|tx| {
        assert_eq!(call(tx, "fund", &[Value::UInt(1000)]), Value::okay_true());
        let recipient = Value::Principal(publisher());
        assert_eq!(
            call(
                tx,
                "send-stx",
                &[recipient.clone(), Value::UInt(10), Value::UInt(10)]
            ),
            Value::okay_true()
        );
        assert_eq!(
            call(
                tx,
                "send-stx",
                &[recipient, Value::UInt(11), Value::UInt(10)]
            ),
            Value::error(Value::UInt(0)).unwrap()
        );
        let balance = tx.with_clarity_db_readonly(|db| {
            db.get_account_stx_balance(&contract("c6-probe").into())
                .unwrap()
        });
        assert_eq!(balance.amount_unlocked(), 990);
    });
}
#[test]
fn sip010_and_ft_allowance_excess_roll_back_asset_changes() {
    with_vm(|tx| {
        let recipient = Value::Principal(publisher());
        assert_eq!(
            call(
                tx,
                "send-ft",
                &[recipient.clone(), Value::UInt(10), Value::UInt(10)]
            ),
            Value::okay_true()
        );
        assert_eq!(
            call(
                tx,
                "send-ft",
                &[recipient.clone(), Value::UInt(11), Value::UInt(10)]
            ),
            Value::error(Value::UInt(0)).unwrap()
        );
        assert_eq!(
            call(tx, "get-balance", &[recipient]),
            Value::okay(Value::UInt(10)).unwrap()
        );
    });
}
#[test]
fn mainnet_native_cost_model_and_limits_are_selected() {
    with_vm(|tx| {
        tx.with_clarity_db_readonly(|db| {
            use clarity::vm::costs::LimitedCostTracker;
            assert_eq!(
                LimitedCostTracker::default_cost_contract_for_epoch(SUBNETS_STACKS_EPOCH).unwrap(),
                "costs-5"
            );
            let tracker = LimitedCostTracker::new_mid_block(
                false,
                SUBNET_CHAIN_ID,
                SUBNET_BLOCK_LIMIT,
                db,
                SUBNETS_STACKS_EPOCH,
            )
            .unwrap();
            assert_eq!(tracker.get_limit(), SUBNET_BLOCK_LIMIT);
        });
    });
}
#[test]
fn withdrawal_leaf_proof_preserves_height_and_domain_separation() {
    let leaves: Vec<_> = (0..5)
        .map(|id| {
            convert_withdrawal_key_to_bytes(&make_key_for_stx_withdrawal(&publisher(), id, 123, 42))
        })
        .collect();
    let tree = MerkleTree::<Sha512Trunc256Sum>::new(&leaves);
    for (id, leaf) in leaves.iter().enumerate() {
        let proof = tree.path(leaf).unwrap();
        assert!(MerkleTree::path_verify(leaf, &proof, &tree.root()));
        let wrong_height = convert_withdrawal_key_to_bytes(&make_key_for_stx_withdrawal(
            &publisher(),
            id as u32,
            123,
            43,
        ));
        assert!(!MerkleTree::path_verify(
            &wrong_height,
            &proof,
            &tree.root()
        ));
        let wrong_amount = convert_withdrawal_key_to_bytes(&make_key_for_stx_withdrawal(
            &publisher(),
            id as u32,
            124,
            42,
        ));
        assert!(!MerkleTree::path_verify(
            &wrong_amount,
            &proof,
            &tree.root()
        ));
    }
}
#[test]
fn nakamoto_events_keep_stacks_height_and_anchor_timestamp() {
    use subnet_lib::burnchains::{events::NewBlock, StacksSubnetBlock};
    let value = serde_json::json!({"block_height":42,"burn_block_height":9,"tenure_height":7,
        "burn_block_time":1000,"block_time":1010,"index_block_hash":format!("0x{}","ab".repeat(32)),
        "parent_index_block_hash":format!("0x{}","cd".repeat(32)),"signer_bitvec":"00","events":[]});
    let event: NewBlock = serde_json::from_value(value.clone()).unwrap();
    let block = StacksSubnetBlock::from_new_block_event(&contract("bridge"), event);
    assert_eq!(block.block_height, 42);
    assert_eq!(block.burn_block_time, 1010);
    // Nakamoto emits multiple Stacks blocks with the same Bitcoin/tenure height.
    let mut next = value.clone();
    next["block_height"] = serde_json::json!(43);
    next["block_time"] = serde_json::json!(1011);
    next["parent_index_block_hash"] = value["index_block_hash"].clone();
    next["index_block_hash"] = serde_json::json!(format!("0x{}", "ef".repeat(32)));
    let next = StacksSubnetBlock::from_new_block_event(
        &contract("bridge"),
        serde_json::from_value(next).unwrap(),
    );
    assert_eq!(next.block_height, 43);
    assert_eq!(next.burn_block_time, 1011);
    let mut legacy = value.clone();
    legacy["block_time"] = serde_json::Value::Null;
    let block = StacksSubnetBlock::from_new_block_event(
        &contract("bridge"),
        serde_json::from_value(legacy).unwrap(),
    );
    assert_eq!(block.burn_block_time, 1000);
    let mut bad = value;
    bad["index_block_hash"] = serde_json::json!(format!("zz{}", "ab".repeat(32)));
    assert!(serde_json::from_value::<NewBlock>(bad).is_err());
}

#[test]
fn sip009_and_nft_allowance_excess_roll_back_asset_changes() {
    with_vm(|tx| {
        let id = contract("nft-probe");
        let recipient = Value::Principal(publisher());
        let sent = tx
            .run_contract_call(
                &publisher(),
                None,
                &id,
                "send-nft",
                &[Value::UInt(1), Value::UInt(1), recipient.clone()],
                |_, _| false,
            )
            .unwrap()
            .0;
        assert_eq!(sent, Value::okay_true());
        let denied = tx
            .run_contract_call(
                &publisher(),
                None,
                &id,
                "send-nft",
                &[Value::UInt(2), Value::UInt(1), recipient.clone()],
                |_, _| false,
            )
            .unwrap()
            .0;
        assert_eq!(denied, Value::error(Value::UInt(0)).unwrap());
        for (token, owner) in [(1, publisher()), (2, id.clone().into())] {
            let actual = tx
                .run_contract_call(
                    &publisher(),
                    None,
                    &id,
                    "get-owner",
                    &[Value::UInt(token)],
                    |_, _| false,
                )
                .unwrap()
                .0;
            assert_eq!(
                actual,
                Value::okay(Value::some(Value::Principal(owner)).unwrap()).unwrap()
            );
        }
    });
}

#[test]
fn removed_language_features_are_not_reintroduced_by_the_adapter() {
    with_vm(|tx| {
        for (name, source, version) in [
            ("old-height", "(define-read-only (height) block-height)", ClarityVersion::Clarity6),
            ("old-authority", "(define-public (send) (as-contract (ok tx-sender)))", ClarityVersion::Clarity6),
            ("old-history", "(define-read-only (history) (at-block 0x0000000000000000000000000000000000000000000000000000000000000000 u1))", ClarityVersion::Clarity1),
        ] {
            assert!(tx.analyze_smart_contract(&contract(name), version, source, ASTRules::PrecheckSize).is_err(), "{name} must be rejected at Epoch40");
        }
    });
}

#[test]
fn current_post_conditions_cover_originator_and_maybe_sent() {
    use clarity::vm::contexts::AssetMap;
    use clarity::vm::types::AssetIdentifier;
    use stacks_common::codec::StacksMessageCodec;
    use stacks_common::types::StacksEpochId;
    use subnet_lib::chainstate::stacks::{
        AssetInfo, FungibleConditionCode, NonfungibleConditionCode, PostConditionPrincipal,
        TransactionPostCondition as PC, TransactionPostConditionMode as Mode,
    };

    let origin = publisher();
    let contract_principal = PrincipalData::Contract(contract("c6-probe"));
    let mut assets = AssetMap::new();
    assets.add_stx_transfer(&contract_principal, 5).unwrap();
    let check = |pcs: &[PC], mode| {
        stacks_transactions::check_transaction_postconditions(
            pcs,
            &mode,
            &origin,
            &assets,
            SUBNETS_STACKS_EPOCH,
        )
        .unwrap()
    };
    assert!(check(&[], Mode::Originator).is_none());
    assert!(check(&[], Mode::Deny).is_some());
    assets.add_stx_transfer(&origin, 7).unwrap();
    assert!(stacks_transactions::check_transaction_postconditions(
        &[],
        &Mode::Originator,
        &origin,
        &assets,
        SUBNETS_STACKS_EPOCH,
    )
    .unwrap()
    .is_some());
    assert!(stacks_transactions::check_transaction_postconditions(
        &[PC::STX(
            PostConditionPrincipal::Origin,
            FungibleConditionCode::SentEq,
            7
        )],
        &Mode::Originator,
        &origin,
        &assets,
        SUBNETS_STACKS_EPOCH,
    )
    .unwrap()
    .is_none());

    let nft_id = AssetIdentifier {
        contract_identifier: contract("nft-probe"),
        asset_name: "collectible".try_into().unwrap(),
    };
    let nft_info = AssetInfo {
        contract_address: contract("nft-probe").issuer.clone().into(),
        contract_name: "nft-probe".try_into().unwrap(),
        asset_name: "collectible".try_into().unwrap(),
    };
    let condition = PC::Nonfungible(
        PostConditionPrincipal::Origin,
        nft_info,
        Value::UInt(1),
        NonfungibleConditionCode::MaybeSent,
    );
    let mut wire = vec![];
    condition.consensus_serialize(&mut wire).unwrap();
    assert_eq!(
        PC::consensus_deserialize(&mut &wire[..]).unwrap(),
        condition
    );
    let mut nft_assets = AssetMap::new();
    assert!(stacks_transactions::check_transaction_postconditions(
        &[condition.clone()],
        &Mode::Originator,
        &origin,
        &nft_assets,
        SUBNETS_STACKS_EPOCH,
    )
    .unwrap()
    .is_none());
    nft_assets.add_asset_transfer(&origin, nft_id.clone(), Value::UInt(1));
    assert!(stacks_transactions::check_transaction_postconditions(
        &[condition.clone()],
        &Mode::Originator,
        &origin,
        &nft_assets,
        SUBNETS_STACKS_EPOCH,
    )
    .unwrap()
    .is_none());
    nft_assets.add_asset_transfer(&origin, nft_id, Value::UInt(2));
    assert!(stacks_transactions::check_transaction_postconditions(
        &[condition.clone()],
        &Mode::Originator,
        &origin,
        &nft_assets,
        SUBNETS_STACKS_EPOCH,
    )
    .unwrap()
    .is_some());
    assert!(
        stacks_transactions::check_post_conditions_supported_in_epoch(
            &[condition.clone()],
            &Mode::Originator,
            StacksEpochId::Epoch21,
        )
        .is_err()
    );
    assert!(
        stacks_transactions::check_post_conditions_supported_in_epoch(
            &[condition],
            &Mode::Originator,
            SUBNETS_STACKS_EPOCH,
        )
        .is_ok()
    );
}
