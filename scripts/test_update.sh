#!/usr/bin/env sh
# Run the actual CLI against local release fixtures on the Linux CI runner.
set -eu
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT
export SHIYI_VERSION=0.7.0
cargo build --locked -p shiyi -p shiyid
cp "${CARGO_TARGET_DIR:-target}/debug/shiyi" "$work/remote"
cp "${CARGO_TARGET_DIR:-target}/debug/shiyid" "$work/server"
cargo build --locked -p shiyi --no-default-features --features local
cp "${CARGO_TARGET_DIR:-target}/debug/shiyi" "$work/local"

cd "$work"
export PATH="$work:$PATH" HOME="$work" SHIYI_LIBC=gnu
cat >curl <<'MOCK'
#!/usr/bin/env sh
set -eu
case "$2" in
  https://github.com/abwuge/shiyi/releases.atom) echo "<link href=\"https://github.com/abwuge/shiyi/releases/tag/$TAG\"/>" ;;
  https://github.com/abwuge/shiyi/releases/download/"$TAG"/*) cp "${2##*/}" "$4" ;;
  *) exit 1 ;;
esac
MOCK
chmod +x curl

test_update() {
  exe="$work/test $1"
  cp "$1" "$exe"
  export TAG=v0.7.0
  "$exe" update
  cmp "$exe" "$1"

  export TAG=v0.8.0
  archive="$2-x86_64-unknown-linux-gnu.tar.gz"
  printf '#!/bin/sh\necho %s\n' "$2" >"$3"
  tar -czf "$archive" "$3"
  echo "bad  $archive" >SHA256SUMS.txt
  if "$exe" update; then exit 1; fi
  cmp "$exe" "$1"
  sha256sum "$archive" >SHA256SUMS.txt
  "$exe" update
  test "$("$exe")" = "$2"
}

test_update remote shiyi shiyi
test_update local shiyi-local shiyi
test_update server shiyid shiyid
