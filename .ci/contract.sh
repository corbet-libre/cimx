#!/usr/bin/env bash
# The contract tests of cimx against a disposable Gallery on the runner's host: the first request to its socket
# (127.0.0.1:2283) starts it and is answered once the server is up; it goes away by itself after ten idle minutes,
# with everything the run made. A run signs up the server's administrator (or signs in, when a run moments before
# already did), makes an API key, and runs the tests with it. The credentials are throwaway ones of a server that only
# this host reaches; the key is never printed.
set -euo pipefail
url=${CIMXTEST_URL:-http://127.0.0.1:2283}
call() { curl --silent --show-error --fail --max-time 1800 "$@"; }
json=(--header 'Content-Type: application/json')
account='{"email":"contract@example.org","password":"cimxtest","name":"Contract"}'

call --output /dev/null "$url/api/server/ping"
call --output /dev/null "${json[@]}" --data "$account" "$url/api/auth/admin-sign-up" || echo "contract: the administrator exists already; signing in"
token=$(call "${json[@]}" --data "$account" "$url/api/auth/login" | jq -r .accessToken)
key=$(call "${json[@]}" --header "Authorization: Bearer $token" --data '{"name":"contract","permissions":["all"]}' "$url/api/api-keys" | jq -r .secret)
[ -n "$key" ] && [ "$key" != null ] || { echo "contract: no API key was made" >&2; exit 1; }

# Hard limits, so a test that hangs ends the run with its output instead of holding the runner.
IMMICH_URL=$url IMMICH_API_KEY_FULL=$key CIMX_DISPOSABLE=1 timeout --kill-after=30 900 \
  cargo test --locked -p cimx --test contract -- --ignored --test-threads=1

# The daemon binary with a cimx layout, mounted for real (offline: it needs no Gallery), where the runner has FUSE.
if [ -e /dev/fuse ] && command -v fusermount3 >/dev/null; then
  timeout --kill-after=15 300 cargo test --locked -p immich-mount --test daemon -- --ignored --nocapture
else
  echo "contract: no /dev/fuse or fusermount3 on this runner; the daemon test runs where FUSE is"
fi
