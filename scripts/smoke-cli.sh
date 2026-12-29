#!/bin/sh
# smoke-cli.sh runs each coding CLI that mairc is installed for once, headless, against this machine's mairc daemon:
# the model takes a smoke name, sends one private message to a peer the test holds, and reads its chat.
#
# It spends your tokens: one short prompt per CLI. It uses the CLIs' own logins and mairc entries as they are and
# changes no file of theirs. Limit it with MAIRC_SMOKE_ONLY=claude,codex. Each result is a line "RESULT | cli |
# version | delivery | pass/fail | seconds |"; a CLI that cannot run is SKIPPED with the reason.
set -eu
cd "$(dirname "$0")/.."
case "${1:-}" in
'' | --rust) ;;
*) echo 'usage: scripts/smoke-cli.sh [--rust]' >&2; exit 2 ;;
esac
printf 'This runs each installed CLI once and spends your tokens. Go on? [y/N] '
read -r answer
case "$answer" in
y | Y | yes | YES) ;;
*) exit 1 ;;
esac
if [ "${1:-}" = --rust ]; then
    MAIRC_SMOKE=1 exec cargo test --locked --lib doctor::smoke::installed_clients -- --ignored --exact --nocapture
fi
CGO_ENABLED=0 exec go test -tags smoke -run TestSmokeEachInstalledCLI -count=1 -timeout 40m -v ./e2e
