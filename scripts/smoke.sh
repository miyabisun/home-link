#!/usr/bin/env bash
# Smoke-tests the built binary (`cargo build --locked`) from an isolated directory.
set -euo pipefail
root=$(cd "$(dirname "$0")/.." && pwd)
port=${PORT:-3100}
binary_dir=$(mktemp -d)
server_pid=
trap 'if [[ -n "$server_pid" ]]; then kill -TERM "$server_pid" 2>/dev/null || true; wait "$server_pid" 2>/dev/null || true; fi; rm -rf "$binary_dir"' EXIT
cp "$root/target/debug/home-link" "$binary_dir/"
cd "$binary_dir"

version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml")
test "$(./home-link --version)" = "home-link $version"

cat <<'EOF' > smoke.yaml
aircon:
  default:
    cool_above: 25
    cool_to: 25
scenes:
  ping:
    - door: lock
EOF
./home-link --check smoke.yaml

printf 'unknown_key: 1\n' > bad.yaml
if ./home-link --check bad.yaml 2>/dev/null; then
  echo "smoke: invalid config unexpectedly passed --check" >&2
  exit 1
fi

PORT=$port DATABASE_PATH=smoke.db ./home-link smoke.yaml &
server_pid=$!

base=http://127.0.0.1:$port
for attempt in {1..20}; do
  if curl --fail --silent --show-error "$base/healthz" >/dev/null; then
    break
  fi
  if [[ "$attempt" == 20 ]]; then
    exit 1
  fi
  sleep 0.25
done

test "$(curl --fail --silent "$base/healthz")" = "ok"
test "$(curl --fail --silent "$base/api/health")" = "{\"status\":\"ok\",\"version\":\"$version\"}"
curl --fail --silent "$base/api/config" | grep --quiet '"configured":true'
test "$(curl --silent --output /dev/null --write-out '%{http_code}' "$base/api/status")" = "503"
test "$(curl --fail --silent -X POST -H 'content-type: application/json' -d '{"name":"smoke"}' "$base/api/labels")" = '{"id":1,"name":"smoke","auto":false,"override_level":null,"override_kelvin":null,"on":null,"schedule":[],"device_count":0,"boosted":false}'
test "$(curl --silent --output /dev/null --write-out '%{http_code}' "$base/api/missing")" = "404"
curl --fail --silent "$base/" > index.html
grep --quiet --ignore-case '<!doctype html' index.html
asset=$(sed -n 's/.*src="\([^" ]*\.js\)".*/\1/p' index.html)
test -n "$asset"
curl --fail --silent "$base$asset" > app.js
test -s app.js
test "$(curl --silent --output /dev/null --write-out '%{http_code}' "$base/labels/1")" = "200"

kill -TERM "$server_pid"
wait "$server_pid"
echo "smoke: ok"
