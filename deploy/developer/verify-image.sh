#!/usr/bin/env bash
# Verify the exact candidate image without mounting any application data.
set -euo pipefail
image=${1:?Pass the candidate digest}
previous=${2:-$image}
fixture=$(mktemp -d /tmp/lvk-candidate.XXXXXX)
name="lvk-candidate-$(basename "$fixture" | tr '[:upper:]' '[:lower:]')"
cleanup() {
  docker rm -f "$name" >/dev/null 2>&1 || true
  docker volume rm "$name-instance" "$name-home" "$name-repos" "$name-work" >/dev/null 2>&1 || true
  rm -rf "$fixture"
}
trap cleanup EXIT
chmod 755 "$fixture"
mkdir "$fixture/tls"
chmod 755 "$fixture/tls"
openssl req -x509 -newkey rsa:2048 -nodes -days 1 -subj /CN=127.0.0.1 \
  -addext 'subjectAltName=IP:127.0.0.1' \
  -keyout "$fixture/tls/privkey.pem" -out "$fixture/tls/fullchain.pem" 2>/dev/null
# The host service deliberately uses UMask=0077. These disposable fixture
# TLS files must still be readable by the image's unprivileged app user.
# No htpasswd: exercise the new public locked setup, not the legacy proxy layer.
chmod 644 "$fixture/tls/fullchain.pem" "$fixture/tls/privkey.pem"
for suffix in instance home repos work; do docker volume create "$name-$suffix" >/dev/null; done
launch() {
  docker run -d --name "$name" --shm-size=256m -e LVK_INSTANCE_DIR=/lvk \
    -e NODE_EXTRA_CA_CERTS=/run/lvk-secrets/tls/fullchain.pem -e LVK_HOST=127.0.0.1 \
    --mount "type=bind,src=$fixture,dst=/run/lvk-secrets,readonly" \
    -v "$name-instance:/lvk" -v "$name-home:/home/appuser" \
    -v "$name-repos:/repos" -v "$name-work:/var/tmp" \
    "$1" >/dev/null
}
await_healthy() {
  for _ in $(seq 1 90); do
    if [[ "$(docker inspect -f '{{.State.Health.Status}}' "$name")" == healthy ]]; then
      return 0
    fi
    sleep 2
  done
  return 1
}
launch "$previous"
await_healthy
docker cp "$(dirname -- "$0")/verify-access.mjs" "$name:/tmp/smoke-access.mjs"
docker exec "$name" node /tmp/smoke-access.mjs candidate-only
docker exec "$name" curl -fsS --cacert /run/lvk-secrets/tls/fullchain.pem \
  --user test:candidate-only https://127.0.0.1:8443/api/info -H "Host: 127.0.0.1" >/dev/null
docker exec -e LVK_TEST_INTERNAL_TOKEN_FILE=/lvk/data/access-internal.token -e LVK_E2E_BASE_URL=http://127.0.0.1:3000 "$name" node /opt/lvk-browser/smoke.mjs
# Exercise persistence under the image's default non-root UID, across a
# restart and across container replacement using the original named volumes.
docker exec "$name" node -e '
const fs = require("node:fs"), assert = require("node:assert/strict");
assert.equal(process.getuid(), 10001);
for (const path of ["/lvk/data/db.v2.sqlite", "/lvk/ports/vibe-kanban.port"])
  assert(fs.statSync(path).isFile());
const dir = "/lvk/runtime/project-shared/00000000-0000-0000-0000-000000000001/persistent";
fs.mkdirSync(dir, {recursive:true});
fs.writeFileSync(dir+"/fixture", "retained");
'
verify_retained() {
  docker exec "$name" node -e '
const fs = require("node:fs"), assert = require("node:assert/strict");
assert.equal(process.getuid(), 10001);
assert.equal(fs.readFileSync("/lvk/runtime/project-shared/00000000-0000-0000-0000-000000000001/persistent/fixture", "utf8"), "retained");
'
  docker exec "$name" curl -fsS --cacert /run/lvk-secrets/tls/fullchain.pem \
    --user test:candidate-only https://127.0.0.1:8443/api/info -H "Host: 127.0.0.1" >/dev/null
}
docker restart -t 150 "$name" >/dev/null
await_healthy
verify_retained
docker stop -t 150 "$name" >/dev/null
docker rm "$name" >/dev/null
launch "$image"
await_healthy
verify_retained
