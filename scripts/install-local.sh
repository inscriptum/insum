#!/usr/bin/env bash
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
install_dir=${INSUM_INSTALL_DIR:-"$HOME/.insum/bin"}
case "$install_dir" in *:*|*'
'*) echo 'Installation path contains unsupported characters for PATH.' >&2; exit 1;; esac
mkdir -p "$install_dir"
install_dir=$(cd "$install_dir" && printf '%s.' "$PWD")
install_dir=${install_dir%.}
case "$install_dir" in *:*|*'
'*) echo 'Installation path contains unsupported characters for PATH.' >&2; exit 1;; esac
work=$(mktemp -d "$install_dir/.insum-install.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
cargo build --release -p insum
cp "$root/target/release/insum" "$work/insum"
# Preserve the existing renderer during a binary-only install.
restore=1
cleanup() {
 if [ "$restore" = 1 ]; then
   [ ! -e "$work/installed-insum" ] || rm -f "$install_dir/insum"
   [ ! -e "$work/old-insum" ] || mv "$work/old-insum" "$install_dir/insum"
 fi
 rm -rf "$work"
}
trap cleanup EXIT
[ ! -e "$install_dir/insum" ] || mv "$install_dir/insum" "$work/old-insum"
touch "$work/installed-insum"; mv "$work/insum" "$install_dir/insum"
restore=0
. "$root/scripts/path-setup.sh"
setup_insum_path
printf 'Installed insum in %s; run insum install render-kit for HTML export\n' "$install_dir"
