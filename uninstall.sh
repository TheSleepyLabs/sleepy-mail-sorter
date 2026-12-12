#!/usr/bin/env bash
# ==============================================================================
# The Sleepy Labs // Sleepy Mail Sorter - Uninstaller (Linux and macOS)
# ==============================================================================
# Removes the program, the app menu entry and automatic sorting.
# Your email is never touched: everything stays where it is in Proton Mail.
# ==============================================================================

set -euo pipefail

NAME="sleepy-mail-sorter"
DATA_HOME="${XDG_DATA_HOME:-$HOME/.local/share}"
CONFIG_HOME="${XDG_CONFIG_HOME:-$HOME/.config}"
BIN_DIR="$HOME/.local/bin"
SYSTEMD_USER_DIR="$CONFIG_HOME/systemd/user"
PLIST="$HOME/Library/LaunchAgents/net.thesleepylabs.sleepy-mail-sorter.plist"

PURGE=false
for arg in "$@"; do
    case "$arg" in
        --purge) PURGE=true ;;
        -h|--help)
            cat <<EOF
Sleepy Mail Sorter uninstaller

Usage: ./uninstall.sh [--purge]

  --purge   Also delete the saved Bridge password, the settings, what it learned,
            the run history and its private copy of Ollama and the AI model.

Your email is never deleted or moved by uninstalling. Proton Mail Bridge stays
installed (remove it like any other app if you don't need it).
EOF
            exit 0 ;;
        *) echo "Unknown option: $arg (see --help)" >&2; exit 2 ;;
    esac
done

echo ">>> Uninstalling Sleepy Mail Sorter..."

# 1. Automatic sorting
if [[ -f "$SYSTEMD_USER_DIR/$NAME.timer" || -f "$SYSTEMD_USER_DIR/$NAME.service" ]]; then
    if command -v systemctl &>/dev/null; then
        systemctl --user disable --now "$NAME.timer" &>/dev/null || true
    fi
    rm -f "$SYSTEMD_USER_DIR/$NAME.timer" "$SYSTEMD_USER_DIR/$NAME.service"
    command -v systemctl &>/dev/null && systemctl --user daemon-reload &>/dev/null || true
    echo "  Automatic sorting turned off."
fi
if [[ -f "$PLIST" ]]; then
    launchctl unload -w "$PLIST" &>/dev/null || true
    rm -f "$PLIST"
    echo "  Automatic sorting turned off."
fi
if command -v crontab &>/dev/null && crontab -l 2>/dev/null | grep -q "$NAME sort --scheduled"; then
    echo "  Note: remove the $NAME line from your crontab with: crontab -e"
fi

# 2. Settings and data (only with --purge; uses the program itself, so it goes first)
if [[ "$PURGE" == "true" ]]; then
    if [[ -x "$BIN_DIR/$NAME" ]]; then
        "$BIN_DIR/$NAME" forget --all --yes </dev/null || echo "  (Couldn't remove everything; see above.)"
    elif command -v "$NAME" &>/dev/null; then
        "$NAME" forget --all --yes </dev/null || true
    else
        echo "  The program is already gone, so settings were not removed."
    fi
fi

# 3. The program, app menu entry, desktop shortcut and icon
DESKTOP_DIR="$(xdg-user-dir DESKTOP 2>/dev/null || echo "$HOME/Desktop")"
rm -f "$BIN_DIR/$NAME" \
      "$DATA_HOME/applications/thesleepylabs-mail-sorter.desktop" \
      "$DATA_HOME/icons/hicolor/scalable/apps/$NAME.svg" \
      "$DESKTOP_DIR/Sleepy-Mail-Sorter.desktop"
command -v update-desktop-database &>/dev/null && update-desktop-database "$DATA_HOME/applications" &>/dev/null || true

echo "✓ Sleepy Mail Sorter is uninstalled. Your email was not touched."
if [[ "$PURGE" == "false" ]]; then
    echo "  Your settings and saved Bridge password were kept. Use --purge to remove them too."
fi
