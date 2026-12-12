#!/usr/bin/env bash
# ==============================================================================
# The Sleepy Labs // Sleepy Mail Sorter - Installer (Linux and macOS)
# ==============================================================================
# Installs for the current user only (no root needed):
#   ~/.local/bin/sleepy-mail-sorter
#   Linux: app menu entry + icon
# Uses the matching release download (checksum checked) when there is one,
# otherwise builds from this folder with cargo. Run ./install.sh --help for options.
# ==============================================================================

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO="TheSleepyLabs/sleepy-mail-sorter"
NAME="sleepy-mail-sorter"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
BIN_DIR="$HOME/.local/bin"
ICON_DIR="$DATA_HOME/icons/hicolor/scalable/apps"
APP_DIR="$DATA_HOME/applications"
DESKTOP_FILE="$APP_DIR/thesleepylabs-mail-sorter.desktop"

CLR_RESET="\033[0m"; CLR_BOLD="\033[1m"; CLR_LILAC="\033[38;2;183;148;255m"
CLR_DEEP="\033[38;2;139;92;246m"; CLR_MIST="\033[38;2;183;168;214m"
CLR_GREEN="\033[38;2;16;185;129m"; CLR_EMBER="\033[38;2;245;182;90m"
if [[ ! -t 1 || -n "${NO_COLOR:-}" ]]; then
    CLR_RESET="" CLR_BOLD="" CLR_LILAC="" CLR_DEEP="" CLR_MIST="" CLR_GREEN="" CLR_EMBER=""
fi

ASSUME_YES=false
DESKTOP_SHORTCUT=false
FROM_SOURCE=false
for arg in "$@"; do
    case "$arg" in
        -y|--yes) ASSUME_YES=true ;;
        --desktop-shortcut) DESKTOP_SHORTCUT=true ;;
        --from-source) FROM_SOURCE=true ;;
        -h|--help)
            cat <<EOF
Sleepy Mail Sorter installer (installs for your user only, no root needed)

Usage: ./install.sh [OPTIONS]

  -y, --yes             Don't ask (install Rust with rustup if it's needed to build)
      --desktop-shortcut  Also put a launcher on your Desktop (Linux)
      --from-source     Always build from this folder, don't download a release
  -h, --help            Show this help
EOF
            exit 0 ;;
        *) echo "Unknown option: $arg (see --help)" >&2; exit 2 ;;
    esac
done

say()  { echo -e "$*"; }
step() { say "\n${CLR_LILAC}>>> $*${CLR_RESET}"; }
warn() { say "${CLR_EMBER}! $*${CLR_RESET}"; }

say "${CLR_LILAC}${CLR_BOLD}The Sleepy Labs // Sleepy Mail Sorter${CLR_RESET}  ${CLR_MIST}installer${CLR_RESET}"
say "${CLR_DEEP}------------------------------------------------------------------${CLR_RESET}"

OS="$(uname -s)"
ARCH="$(uname -m)"
case "$OS/$ARCH" in
    Linux/x86_64)            TARGET="x86_64-unknown-linux-gnu" ;;
    Linux/aarch64|Linux/arm64) TARGET="aarch64-unknown-linux-gnu" ;;
    Darwin/arm64)            TARGET="aarch64-apple-darwin" ;;
    Darwin/x86_64)           TARGET="x86_64-apple-darwin" ;;
    *)                       TARGET="" ;;
esac
VERSION="$(sed -n 's/^version = "\(.*\)"/\1/p' "$SCRIPT_DIR/Cargo.toml" | head -n1)"

WORK="$(mktemp -d)"
trap 'rm -rf "$WORK"' EXIT
BUILT=""

sha256_of() {
    if command -v sha256sum &>/dev/null; then sha256sum "$1" | cut -d' ' -f1
    else shasum -a 256 "$1" | cut -d' ' -f1; fi
}

# Note: these functions are called as `f || ...`, where bash ignores `set -e`, so every
# step that can fail checks its result explicitly.

# 1. A release download (only if it exists for this exact version and computer)
try_download() {
    [[ -n "$TARGET" && -n "$VERSION" ]] || return 1
    command -v curl &>/dev/null || return 1
    local base="https://github.com/$REPO/releases/download/v$VERSION"
    local file="$NAME-v$VERSION-$TARGET.tar.gz"
    step "Looking for a ready-made download (v$VERSION, $TARGET)"
    if ! curl -fsSL --retry 2 -o "$WORK/$file" "$base/$file" 2>/dev/null ||
       ! curl -fsSL --retry 2 -o "$WORK/SHA256SUMS" "$base/SHA256SUMS" 2>/dev/null; then
        say "${CLR_MIST}    None found; I'll build it on this computer instead.${CLR_RESET}"
        return 1
    fi
    local want got
    want="$(awk -v f="$file" '$2 == f || $2 == "*"f {print $1}' "$WORK/SHA256SUMS" | head -n1)"
    got="$(sha256_of "$WORK/$file")"
    if [[ -z "$want" || "$want" != "$got" ]]; then
        warn "The download doesn't match its published checksum, so I won't use it."
        return 1
    fi
    tar -xzf "$WORK/$file" -C "$WORK" || { warn "Couldn't unpack the download."; return 1; }
    [[ -x "$WORK/$NAME" ]] || { warn "The download didn't contain $NAME."; return 1; }
    say "    ${CLR_GREEN}Downloaded and checked.${CLR_RESET}"
    BUILT="$WORK/$NAME"
}

# 2. Build from this folder with cargo (offer rustup if Rust is missing)
build_from_source() {
    [[ -f "$SCRIPT_DIR/Cargo.toml" ]] || { warn "No source code here to build from."; return 1; }
    local cargo_bin="${CARGO_HOME:-$HOME/.cargo}/bin"
    if ! command -v cargo &>/dev/null && [[ -x "$cargo_bin/cargo" ]]; then
        export PATH="$cargo_bin:$PATH"
    fi
    if ! command -v cargo &>/dev/null; then
        warn "Rust (cargo) is needed to build Sleepy Mail Sorter and isn't installed."
        local ans="n"
        if [[ "$ASSUME_YES" == "true" ]]; then
            ans="y"
        elif [[ -t 0 ]]; then
            read -rp "Install Rust now with rustup, for your user only (from https://rustup.rs)? [Y/n]: " ans || ans="n"
            ans="${ans:-Y}"
        fi
        if [[ ! "$ans" =~ ^[Yy] ]]; then
            say "Install Rust from https://rustup.rs and run ./install.sh again."
            return 1
        fi
        curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs -o "$WORK/rustup-init.sh" ||
            { warn "Couldn't download rustup."; return 1; }
        sh "$WORK/rustup-init.sh" -y --profile minimal || { warn "Installing Rust failed."; return 1; }
        export PATH="$cargo_bin:$PATH"
        command -v cargo &>/dev/null || { warn "Rust was installed but cargo isn't in $cargo_bin."; return 1; }
    fi
    step "Building (the first build takes a few minutes)"
    (cd "$SCRIPT_DIR" && cargo build --release --locked) || { warn "The build failed (see above)."; return 1; }
    BUILT="$SCRIPT_DIR/target/release/$NAME"
    [[ -x "$BUILT" ]] || { warn "The build didn't produce $BUILT."; return 1; }
}

if [[ "$FROM_SOURCE" == "true" ]] || ! try_download; then
    build_from_source || exit 1
fi

# 3. Install the program
step "Installing to $BIN_DIR"
mkdir -p "$BIN_DIR"
install -m 755 "$BUILT" "$BIN_DIR/$NAME"
"$BIN_DIR/$NAME" --version

# 4. App menu entry + icon (Linux)
if [[ "$OS" == "Linux" ]]; then
    step "Adding the app menu entry"
    mkdir -p "$ICON_DIR" "$APP_DIR"
    install -m 644 "$SCRIPT_DIR/assets/$NAME.svg" "$ICON_DIR/$NAME.svg"
    sed -e "s|^Exec=$NAME|Exec=\"$BIN_DIR/$NAME\"|" \
        -e "s|^Icon=$NAME|Icon=$ICON_DIR/$NAME.svg|" \
        "$SCRIPT_DIR/assets/$NAME.desktop" > "$DESKTOP_FILE"
    chmod 644 "$DESKTOP_FILE"
    command -v update-desktop-database &>/dev/null && update-desktop-database "$APP_DIR" &>/dev/null || true
    command -v gtk-update-icon-cache &>/dev/null && gtk-update-icon-cache -q -t "$DATA_HOME/icons/hicolor" &>/dev/null || true

    DESKTOP_DIR="$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")"
    if [[ "$DESKTOP_SHORTCUT" == "true" && -d "$DESKTOP_DIR" ]]; then
        install -m 755 "$DESKTOP_FILE" "$DESKTOP_DIR/Sleepy-Mail-Sorter.desktop"
        command -v gio &>/dev/null && gio set "$DESKTOP_DIR/Sleepy-Mail-Sorter.desktop" metadata::trusted true &>/dev/null || true
        say "    Desktop shortcut added."
    fi
fi

say "\n${CLR_DEEP}------------------------------------------------------------------${CLR_RESET}"
say "${CLR_GREEN}${CLR_BOLD}Installed.${CLR_RESET}"
if [[ ":$PATH:" != *":$BIN_DIR:"* ]]; then
    warn "$BIN_DIR is not in your PATH. Add this line to ~/.bashrc (or ~/.zshrc), then open a new terminal:"
    say "    export PATH=\"\$HOME/.local/bin:\$PATH\""
fi
say "Next: open ${CLR_BOLD}Sleepy Mail Sorter${CLR_RESET} from your app menu, or run:"
say "  ${CLR_LILAC}sleepy-mail-sorter${CLR_RESET}           the setup wizard (first time), then the status"
say "  ${CLR_LILAC}sleepy-mail-sorter --help${CLR_RESET}    every command"
