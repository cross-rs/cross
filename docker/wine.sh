#!/bin/bash

set -x
set -euo pipefail

# shellcheck disable=SC1091
. lib.sh

main() {
    dpkg --add-architecture i386

    apt-get update
    apt install --no-install-recommends --assume-yes \
        wine \
        wine64 \
        wine32:i386

    purge_packages
}

main "${@}"
