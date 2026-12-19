#!/bin/sh
set -eu

# AlyDeskAi has no published releases yet, and this installer must never
# silently fetch the upstream DeskDive binary (security audit H7).
# Until fork releases exist, build from this fork:
#   cargo build --release --locked
#   ./target/release/alydeskai doctor
# Once AlyDeskAi releases exist, point ALYDESKAI_BASE_URL at the HTTPS base
# URL of a AlyDeskAi release you trust, e.g.
#   ALYDESKAI_BASE_URL=https://github.com/axox1990/AlyDeskAi/releases/download/v0.1.0 sh install.sh
fail() {
    printf 'AlyDeskAi: %s\n' "$1" >&2
    exit 1
}

base=${ALYDESKAI_BASE_URL:-${MUSADESK_BASE_URL:-}}
[ -n "$base" ] || fail 'ALYDESKAI_BASE_URL is not set. AlyDeskAi has no published releases yet; build from this fork with: cargo build --release --locked'
case "$base" in
    https://*) ;;
    *) fail 'ALYDESKAI_BASE_URL must be an https:// URL; refusing to download over plaintext.' ;;
esac
base=${base%/}
bin=${ALYDESKAI_INSTALL_DIR:-${MUSADESK_INSTALL_DIR:-${XDG_BIN_HOME:-$HOME/.local/bin}}}

case "$(uname -s)" in
    Linux) platform=unknown-linux-gnu ;;
    Darwin) platform=apple-darwin ;;
    *) fail "Unsupported operating system: $(uname -s)" ;;
esac
case "$(uname -m)" in
    x86_64|amd64) arch=x86_64 ;;
    arm64|aarch64) arch=aarch64 ;;
    *) fail "Unsupported architecture: $(uname -m)" ;;
esac
asset=alydeskai-$arch-$platform.tar.gz
mkdir -p "$bin"
bin=$(CDPATH='' cd "$bin" && pwd)
[ ! -d "$bin/alydeskai" ] || fail "$bin/alydeskai is a directory"
stage=$(mktemp -d "$bin/.alydeskai.XXXXXXXX")
trap 'rm -rf "$stage"' 0
trap 'exit 1' HUP INT TERM

fetch() {
    url=$base/$1
    if command -v curl >/dev/null 2>&1; then
        # --proto '=https' also refuses redirects that downgrade to http.
        curl -fsSL --proto '=https' --proto-redir '=https' -o "$stage/$1" "$url"
    elif command -v wget >/dev/null 2>&1; then
        wget --https-only -O "$stage/$1" "$url"
    else
        fail 'Install curl or wget to download AlyDeskAi.'
    fi
}

# No source-build fallback: building unpinned HEAD of some other repo is
# exactly what audit H7 flagged. A failed download is a failed install.
fetch "$asset" || fail "Could not download $asset from ALYDESKAI_BASE_URL."
fetch SHA256SUMS || fail 'Could not download SHA256SUMS.'
expected=$(awk -v name="$asset" '
    { sub(/\r$/, ""); sub(/^\*/, "", $2); sub(/^\.\//, "", $2) }
    NF == 2 && $2 == name { n++; hash=tolower($1) }
    END { if (n != 1 || length(hash) != 64 || hash ~ /[^0-9a-f]/) exit 1; print hash }
' "$stage/SHA256SUMS") || fail "Missing or invalid SHA256SUMS entry for $asset."
if command -v sha256sum >/dev/null 2>&1; then
    actual=$(sha256sum <"$stage/$asset")
elif command -v shasum >/dev/null 2>&1; then
    actual=$(shasum -a 256 <"$stage/$asset")
else
    fail 'Install sha256sum or shasum to verify the download.'
fi
[ "${actual%% *}" = "$expected" ] || fail "SHA256 mismatch for $asset."
printf 'SHA256 verified: %s\n' "$asset"
# Extract only the binary, whether at the root or in a release directory.
tar -tzf "$stage/$asset" >"$stage/contents"
entry=$(awk -F/ '$NF == "alydeskai" { n++; file=$0 } END { if (n != 1) exit 1; print file }' "$stage/contents") ||
    fail "Expected one alydeskai executable in $asset."
tar -xOzf "$stage/$asset" -- "$entry" >"$stage/alydeskai"

[ -s "$stage/alydeskai" ] || fail 'The downloaded executable is empty.'
chmod 755 "$stage/alydeskai"
mv -f "$stage/alydeskai" "$bin/alydeskai"
printf 'Installed %s/alydeskai\n' "$bin"
case ":${PATH:-}:" in
    *":$bin:"*) ;;
    *)
        quoted=$(printf '%s' "$bin" | sed "s/'/'\\\\''/g")
        printf "Install directory is not on PATH. Run:\nexport PATH='%s':\$PATH\n" "$quoted" >&2
        ;;
esac
printf 'Next step: alydeskai doctor\n'
