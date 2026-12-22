#!/bin/sh
# Builds target/debian/artsync_<version>_<architecture>.deb. Needs `cargo install cargo-deb`.
# The package runs on systems whose libc is at least as new as the one it was built with.
set -eu
cd "$(dirname "$0")/.."
cargo build --release --locked --workspace
exec cargo deb --no-build --locked -p artsync-gui "$@"
