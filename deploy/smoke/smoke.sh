#!/usr/bin/env bash
# Mock 서빙 → gateway 컨테이너 → 응답(+캐시 적중·인증 거절) 확인.
set -euo pipefail
cd "$(dirname "$0")"
trap 'docker compose down -v >/dev/null 2>&1' EXIT
docker compose up -d --build --wait --wait-timeout 600 valkey mock
docker compose up -d gateway

URL=http://127.0.0.1:18080/v1/chat/completions
TOKEN=nopsy_vk_smoke_smoke-secret
BODY='{"model":"smoke-model","temperature":0,"messages":[{"role":"user","content":"ping"}]}'

for i in $(seq 1 60); do
  curl -s -o /dev/null "http://127.0.0.1:18080/v1/models" && break
  sleep 1
done

call() { curl -s -D /tmp/smoke-h -H "authorization: Bearer $TOKEN" -H 'content-type: application/json' -d "$BODY" "$URL"; }

out=$(call)
echo "$out" | grep -q '"pong"' || { echo "FAIL: unexpected body: $out"; docker compose logs gateway; exit 1; }
grep -qi '^x-nopsy-cache-status: MISS' /tmp/smoke-h || { echo "FAIL: expected MISS"; cat /tmp/smoke-h; exit 1; }
call >/dev/null
grep -qi '^x-nopsy-cache-status: HIT' /tmp/smoke-h || { echo "FAIL: expected HIT"; cat /tmp/smoke-h; exit 1; }
code=$(curl -s -o /dev/null -w '%{http_code}' -H 'authorization: Bearer nopsy_vk_smoke_wrong' -H 'content-type: application/json' -d "$BODY" "$URL")
[ "$code" = 401 ] || { echo "FAIL: expected 401, got $code"; exit 1; }
echo "smoke OK"
