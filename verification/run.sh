#!/usr/bin/env bash
# Runs the proofs. Needs cargo-kani, dafny, java and tla2tools.jar ($TLA2TOOLS).
#   kani   the Rust code itself, for every input within the bounds written there
#   dafny  lz4.dfy, a transcript of basis-protocol/src/lz4.rs, for blocks of any length
#   tla    Login.tla, a model of how logins are admitted, for every order of events
# The transcript is only worth something while it says what the code does. When this script reports
# that lz4.rs has changed, bring lz4.dfy up to date and then store the new hash in lz4.sha256.
set -euo pipefail
cd "$(dirname "$0")/.."

what=${1:-all}
wants() { [[ $what == all || $what == "$1" ]]; }

if wants kani; then
  for crate in basis-wire basis-transport; do
    cargo kani --package "$crate" --lib -Z stubbing
  done
fi

if wants dafny; then
  sed '/^#\[cfg(test)\]/,$d' crates/basis-protocol/src/lz4.rs | sha256sum --check --strict verification/lz4.sha256
  dafny verify verification/lz4.dfy
fi

if wants tla; then
  tla=${TLA2TOOLS:?path of tla2tools.jar}
  scratch=$(mktemp -d)
  trap 'rm -rf "$scratch"' EXIT
  cd verification # TLC wants to be where the model is
  check() {
    java -XX:+UseParallelGC -cp "$tla" tlc2.TLC -noGenerateSpecTE -deadlock \
      -metadir "$scratch/$1" -config "$1.cfg" Login.tla
  }
  check official
  # The model must be able to fail. This one lets unproven logins take up the places, as this
  # server once did, and has to end with the owner locked out.
  if check unproven_count > "$scratch/broken.txt"; then
    echo "the broken policy passed: the model proves nothing" >&2
    exit 1
  fi
  grep -q 'Invariant OwnerNotLockedOut is violated' "$scratch/broken.txt"
fi
