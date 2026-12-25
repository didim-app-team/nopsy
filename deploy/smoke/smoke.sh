#!/usr/bin/env bash
# 컨테이너 E2E 스모크:
#   1) Mock 서빙 → gateway 응답(+캐시 적중·인증 거절)
#   2) admin 컨테이너 콘솔(/) 정적 서빙 + Valkey 사용량 조회 + 키 발급 → gateway 핫 리로드 인증 성공
set -euo pipefail
cd "$(dirname "$0")"
trap 'docker compose down -v >/dev/null 2>&1' EXIT
docker compose up -d --build --wait --wait-timeout 600 valkey mock
docker compose up -d --build gateway admin

URL=http://127.0.0.1:18080/v1/chat/completions
ADMIN_URL=http://127.0.0.1:18081
ADMIN_TOKEN=smoke-admin-secret
TOKEN=nopsy_vk_smoke_smoke-secret
BODY='{"model":"smoke-model","temperature":0,"messages":[{"role":"user","content":"ping"}]}'

for i in $(seq 1 60); do
  curl -s -o /dev/null "http://127.0.0.1:18080/v1/models" && break
  sleep 1
done

for i in $(seq 1 60); do
  curl -s -o /dev/null "$ADMIN_URL/healthz" && break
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

# 2) admin 콘솔 정적 파일 서빙 확인
html=$(curl -s "$ADMIN_URL/")
echo "$html" | grep -q "Nopsy Admin Console" || { echo "FAIL: admin SPA index missing: $html"; docker compose logs admin; exit 1; }

# 3) admin → Valkey 사용량 조회 확인
usage=$(curl -s -H "authorization: Bearer $ADMIN_TOKEN" "$ADMIN_URL/api/admin/v1/usage")
echo "$usage" | grep -q '"requests":2' || { echo "FAIL: unexpected usage: $usage"; docker compose logs admin; exit 1; }

# 4) admin → VirtualKey 발급 → gateway 핫 리로드 → 새 토큰으로 gateway 인증 성공
issued=$(curl -s -X POST "$ADMIN_URL/api/admin/v1/keys" \
  -H "authorization: Bearer $ADMIN_TOKEN" \
  -H 'content-type: application/json' \
  -d '{"key_id":"vk_issued","tenant_id":"smoke2","allowed_models":["smoke-model"],"rpm_limit":60,"tpm_limit":10000,"max_concurrent_streams":2}')
new_token=$(echo "$issued" | sed -n 's/.*"token":"\([^"]*\)".*/\1/p')
[ -n "$new_token" ] || { echo "FAIL: missing issued token: $issued"; docker compose logs admin; exit 1; }

auth_ok=0
for i in $(seq 1 20); do
  resp=$(curl -s -w '\n%{http_code}' -H "authorization: Bearer $new_token" -H 'content-type: application/json' -d "$BODY" "$URL")
  http_code=$(echo "$resp" | tail -n1)
  if [ "$http_code" = 200 ]; then
    auth_ok=1
    break
  fi
  sleep 0.5
done
[ "$auth_ok" = 1 ] || { echo "FAIL: newly issued key not accepted by gateway"; docker compose logs gateway admin mock; exit 1; }

echo "smoke OK"
