#!/bin/sh
set -eu

# deploy_m1n1_usb.py builds the boot image with Nix before booting it.
SCRIPT_DIR="$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)"
exec "$SCRIPT_DIR/deploy_m1n1_usb.py" "$@"
