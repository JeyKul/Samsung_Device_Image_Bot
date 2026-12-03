#!/usr/bin/env bash
# Build the bot and run it as a systemd service from this folder.
#   ./install.sh            build, install and start the service
#   ./install.sh update     git pull, rebuild, restart
#   ./install.sh uninstall  stop and remove the service (keeps .env and the database)
set -euo pipefail

NAME=samsung-device-image-bot
DIR="$(cd "$(dirname "$0")" && pwd)"
UNIT="/etc/systemd/system/$NAME.service"
cd "$DIR"

build() {
    command -v cargo >/dev/null || { echo "cargo not found. On Arch: sudo pacman -S --needed rust base-devel"; exit 1; }
    cargo build --release
}

case "${1:-install}" in
install)
    [ -f .env ] || { cp .env.example .env; echo "Created .env: fill in TELEGRAM_BOT_TOKEN and ADMIN_USER_IDS, then run ./install.sh again."; exit 1; }
    build
    sed -e "s|@USER@|$(id -un)|g" -e "s|@DIR@|$DIR|g" systemd/$NAME.service | sudo tee "$UNIT" >/dev/null
    sudo systemctl daemon-reload
    sudo systemctl enable --now "$NAME"
    echo "Installed. Logs: journalctl -u $NAME -f"
    ;;
update)
    git pull --ff-only
    build
    sudo systemctl restart "$NAME"
    echo "Updated. Logs: journalctl -u $NAME -f"
    ;;
uninstall)
    sudo systemctl disable --now "$NAME" || true
    sudo rm -f "$UNIT"
    sudo systemctl daemon-reload
    echo "Removed the service. .env and the database are still in $DIR."
    ;;
*)
    echo "usage: $0 [install|update|uninstall]"; exit 1 ;;
esac
