#!/bin/sh
# Compile-check the L2 token contracts with clarinet. The L2 boot `.subnet`
# contract (traits) only exists on Juice net, so a throwaway project stands in a
# mock with the same traits; the boot principal is rewritten in temp copies only.
set -e
D=$(mktemp -d); trap 'rm -rf "$D"' EXIT
mkdir -p "$D/contracts"
cat > "$D/Clarinet.toml" <<T
[project]
name = "l2check"
[contracts.subnet]
path = "contracts/subnet.clar"
clarity_version = 2
epoch = "latest"
[contracts.sbtc-l2]
path = "contracts/sbtc-l2.clar"
clarity_version = 2
epoch = "latest"
[contracts.usdcx-l2]
path = "contracts/usdcx-l2.clar"
clarity_version = 2
epoch = "latest"
T
H=$(dirname "$0")
sed -n '/^(define-trait ft-trait/,/^)$/p;/^(define-trait subnet-asset/,/^)$/p' "$H/../../src/chainstate/stacks/boot/subnet.clar" > "$D/contracts/subnet.clar"
for n in sbtc-l2 usdcx-l2; do
  sed "s/'SP000000000000000000002Q6VF78\.subnet/.subnet/g; s/'ST000000000000000000002AMW42H\.subnet/.subnet/g" "$H/$n.clar" > "$D/contracts/$n.clar"
done
mkdir -p "$D/settings" && printf '[network]\nname = "devnet"\n[accounts.deployer]\nmnemonic = "twice kind fence tip hidden tilt action fragile skin nothing glory cousin green tomorrow spring wrist shed math olympic multiply hip blue scout claw"\n' > "$D/settings/Devnet.toml"
cd "$D" && clarinet check
