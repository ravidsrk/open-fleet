#!/bin/sh
# Standalone zero-Python installer for the `open-fleet` Rust engine binary.
#
# Usage:
#   curl -fsSL https://raw.githubusercontent.com/ravidsrk/open-fleet/main/scripts/install-engine.sh | sh
#
# Optional environment overrides:
#   OPEN_FLEET_VERSION      Pin a specific release version (default: ENGINE_VERSION at release)
#   OPEN_FLEET_INSTALL_DIR  Destination directory (default: $HOME/.local/bin)
#   OPEN_FLEET_REPO         GitHub owner/repo (default: ravidsrk/open-fleet)
#
# Exit status: 0 installed and verified; 2 usage or environment (HOME unset with no
# OPEN_FLEET_INSTALL_DIR, unsupported OS or architecture, a non-HTTPS URL, no curl or wget, no
# SHA-256 tool); 3 SHA-256 checksum mismatch or empty `.sha256`, nothing installed. Any other
# non-zero status is the failing command's own (a failed download exits with curl's or wget's).
set -eu

DEFAULT_VERSION="1.1.1"
VERSION="${OPEN_FLEET_VERSION:-$DEFAULT_VERSION}"
REPO="${OPEN_FLEET_REPO:-ravidsrk/open-fleet}"
if [ -n "${OPEN_FLEET_INSTALL_DIR:-}" ]; then
    INSTALL_DIR="$OPEN_FLEET_INSTALL_DIR"
elif [ -n "${HOME:-}" ]; then
    INSTALL_DIR="${HOME}/.local/bin"
else
    echo "open-fleet install: HOME is unset and OPEN_FLEET_INSTALL_DIR is not specified; refusing to fall back to /tmp" >&2
    exit 2
fi

detect_os() {
    case "$(uname -s)" in
        Darwin) echo "darwin" ;;
        Linux)  echo "linux" ;;
        *)
            echo "open-fleet install: unsupported OS '$(uname -s)' (use Windows release asset open-fleet-windows-x64.exe)" >&2
            exit 2
            ;;
    esac
}

detect_arch() {
    case "$(uname -m)" in
        arm64|aarch64) echo "arm64" ;;
        x86_64|amd64)  echo "x64" ;;
        *)
            echo "open-fleet install: unsupported architecture '$(uname -m)'" >&2
            exit 2
            ;;
    esac
}

download() {
    url="$1"
    dest="$2"
    case "$url" in
        https://*) ;;
        *)
            echo "open-fleet install: refusing non-HTTPS URL '${url}'" >&2
            exit 2
            ;;
    esac
    if command -v curl >/dev/null 2>&1; then
        curl -fsSL --proto '=https' --tlsv1.2 --connect-timeout 15 --max-time 300 --retry 3 --retry-max-time 300 -o "$dest" "$url"
    elif command -v wget >/dev/null 2>&1; then
        if wget --help 2>&1 | grep -q -- '--https-only'; then
            wget --https-only --secure-protocol=TLSv1_2 --timeout=30 --tries=4 -qO "$dest" "$url"
        else
            wget -T 30 -qO "$dest" "$url"
        fi
    else
        echo "open-fleet install: neither curl nor wget is available" >&2
        exit 2
    fi
}

compute_sha256() {
    file="$1"
    if command -v sha256sum >/dev/null 2>&1; then
        sha256sum "$file" | awk '{print $1}'
    elif command -v shasum >/dev/null 2>&1; then
        shasum -a 256 "$file" | awk '{print $1}'
    elif command -v openssl >/dev/null 2>&1; then
        openssl dgst -sha256 "$file" | awk '{print $NF}'
    else
        echo "open-fleet install: no SHA-256 tool (sha256sum, shasum, or openssl) available" >&2
        exit 2
    fi
}

OS="$(detect_os)"
ARCH="$(detect_arch)"
ASSET="open-fleet-${OS}-${ARCH}"
BASE_URL="https://github.com/${REPO}/releases/download/engine-v${VERSION}"

TMP_DIR="$(mktemp -d "${TMPDIR:-/tmp}/open-fleet-install.XXXXXX")"
STAGE_BIN=""
cleanup() {
    rm -rf "$TMP_DIR"
    [ -z "$STAGE_BIN" ] || rm -f "$STAGE_BIN"
}
trap cleanup EXIT INT TERM

BIN_TMP="$TMP_DIR/$ASSET"
SUM_TMP="$TMP_DIR/$ASSET.sha256"

echo "Installing open-fleet v${VERSION} (${OS}-${ARCH}) from ${REPO}..."
download "${BASE_URL}/${ASSET}" "$BIN_TMP"
download "${BASE_URL}/${ASSET}.sha256" "$SUM_TMP"

EXPECTED="$(awk '{print $1}' "$SUM_TMP" | tr 'A-F' 'a-f')"
ACTUAL="$(compute_sha256 "$BIN_TMP" | tr 'A-F' 'a-f')"

if [ -z "$EXPECTED" ] || [ "$ACTUAL" != "$EXPECTED" ]; then
    echo "open-fleet install: SHA-256 checksum mismatch for ${ASSET} (expected ${EXPECTED:-empty}, got ${ACTUAL:-empty})" >&2
    exit 3
fi

mkdir -p "$INSTALL_DIR"
TARGET="${INSTALL_DIR}/open-fleet"
STAGE_BIN="$(mktemp "${INSTALL_DIR}/.open-fleet.tmp.XXXXXX")"
cp "$BIN_TMP" "$STAGE_BIN"
chmod 755 "$STAGE_BIN"
mv -f "$STAGE_BIN" "$TARGET"
STAGE_BIN=""

echo "Installed open-fleet v${VERSION} -> ${TARGET} (sha256 verified: ${ACTUAL})"

case ":${PATH:-}:" in
    *":${INSTALL_DIR}:"*) ;;
    *)
        echo ""
        echo "Add ${INSTALL_DIR} to your PATH:"
        echo "  export PATH=\"${INSTALL_DIR}:\$PATH\""
        ;;
esac

echo ""
echo "Next steps:"
echo "  open-fleet doctor"
echo "  open-fleet init --harness claude,cursor"
