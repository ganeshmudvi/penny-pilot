#!/usr/bin/env bash
# Tries the published way of running Penny Pilot from end to end, in a compose project of its own that is removed
# afterwards: installs it, uses it, upgrades it, tries two broken versions, and restores a backup.
# Needs the images ghcr.io/ganeshmudvi/penny-pilot-{api,web,backup}:0.0.1-test. CI builds them; by hand:
#   for i in api web; do docker build -t ghcr.io/ganeshmudvi/penny-pilot-$i:0.0.1-test $i; done
#   docker build -t ghcr.io/ganeshmudvi/penny-pilot-backup:0.0.1-test ops/backup
set -euo pipefail

ROOT=$(cd "$(dirname "$0")/.." && pwd)
PORT=${PORT:-3390}
AT=http://127.0.0.1:$PORT
IMAGE=ghcr.io/ganeshmudvi/penny-pilot
DIR=$(mktemp -d)
export COMPOSE_PROJECT_NAME=pptest$$ COMPOSE_FILE=docker-compose.yml:test.yml WATCH=${WATCH:-10}
cd "$DIR"

finish() {
  local code=$?
  [[ $code -eq 0 ]] || { echo; echo "FAILED. The last of the logs:"; docker compose logs --tail 40 api backup 2>&1 | cut -c1-400; }
  docker compose down -v --remove-orphans >/dev/null 2>&1 || true
  # Written by the container's own user.
  docker run --rm -v "$DIR:/d" --entrypoint rm "$IMAGE-backup:0.0.1-test" -rf /d/backups || true
  rm -rf "$DIR"
  for v in 2 3 4; do docker rmi "$IMAGE-api:0.0.$v-test" "$IMAGE-web:0.0.$v-test" "$IMAGE-backup:0.0.$v-test" >/dev/null 2>&1 || true; done
  exit "$code"
}
trap finish EXIT

step() { printf '\n######## %s (%s s)\n' "$*" "$SECONDS"; }
same() { [[ $1 == "$2" ]] || { echo "$3: expected '$2', got '$1'"; exit 1; }; echo "ok: $3"; }

secret() { openssl rand -hex 16; }
DB=$(secret) KEY=$(secret) SECRET=$(secret)
sed -e "s/CHANGE_ME_DB_PASSWORD/$DB/; s/CHANGE_ME_S3_ACCESS_KEY/$KEY/; s/CHANGE_ME_S3_SECRET_KEY/$SECRET/" \
  -e "s#https://pennypilot.example.com#$AT#; s/COOKIE_SECURE: \"true\"/COOKIE_SECURE: \"false\"/" \
  "$ROOT/docker-compose.example.yml" >docker-compose.yml
if grep -n CHANGE_ME_ docker-compose.yml; then echo "a CHANGE_ME was missed"; exit 1; fi
printf 'services:\n  lb:\n    ports: !override ["127.0.0.1:%s:3000"]\n' "$PORT" >test.yml

# One version that is fine, one that doesn't start, and one that starts but serves nothing but errors.
for i in api web backup; do for v in 2 3 4; do docker tag "$IMAGE-$i:0.0.1-test" "$IMAGE-$i:0.0.$v-test"; done; done
printf 'FROM %s-api:0.0.1-test\nCMD ["sh", "-c", "echo broken; exit 1"]\n' "$IMAGE" | docker build -q -t "$IMAGE-api:0.0.3-test" - >/dev/null
printf 'FROM %s-web:0.0.1-test\nCMD ["node", "-e", "require(\\"http\\").createServer((q, r) => { r.statusCode = q.url === \\"/health\\" ? 200 : 500; r.end() }).listen(3000)"]\n' "$IMAGE" |
  docker build -q -t "$IMAGE-web:0.0.4-test" - >/dev/null

call() { # method path [json]
  curl -sS --fail-with-body --max-time 30 -b jar -c jar -X "$1" ${3:+-H 'content-type: application/json' -d "$3"} "$AT/api/v1$2"
}
field() { python3 -c 'import json, sys
v = json.load(sys.stdin)
for k in sys.argv[1].split("."): v = v[int(k)] if isinstance(v, list) else v[k]
print(v)' "$1"; }
balance() { call GET /accounts | field 0.balance_minor; }
version() { docker inspect -f '{{.Config.Image}}' $(docker compose ps -q api web) | sed 's/.*://' | sort -u | tr '\n' ' '; }

step "Install"
"$ROOT/ops/deploy.sh" 0.0.1-test
same "$(version)" "0.0.1-test " "both run the version asked for"

step "Use it"
call POST /auth/register '{"email":"stack@example.com","password":"a long enough password","display_name":"Stack"}' >/dev/null
ACCOUNT=$(call POST /accounts '{"name":"Bank","type":"bank","opening_balance_minor":100000}' | field id)
ENTRY=$(call POST /transactions "{\"kind\":\"expense\",\"amount_minor\":2500,\"account_id\":\"$ACCOUNT\",\"occurred_on\":\"2026-11-01\"}" | field id)
printf '%%PDF-1.4\n1 0 obj<<>>endobj\ntrailer<<>>\n%%%%EOF' >bill.pdf
RECEIPT=$(curl -sS --fail-with-body -b jar -H 'content-type: application/pdf' --data-binary @bill.pdf "$AT/api/v1/transactions/$ENTRY/receipts?name=bill.pdf" | field id)
same "$(balance)" 97500 "the entry counts"
ID=$(curl -sS -o /dev/null -D - -b jar -H 'x-request-id: made-up-outside' "$AT/api/v1/me" | tr -d '\r' | awk 'tolower($1) == "x-request-id:" { print $2 }')
[[ -n $ID && $ID != made-up-outside ]] || { echo "request id: '$ID'"; exit 1; }
LINE=$(docker compose logs --no-log-prefix api | grep "$ID" | head -1)
same "$(field span.http.route <<<"$LINE" 2>/dev/null || python3 -c 'import json,sys; print(json.loads(sys.argv[1])["span"]["http.route"])' "$LINE")" /api/v1/me "the request is in the log, as JSON, under the id the browser got"

step "Upgrade"
"$ROOT/ops/deploy.sh" 0.0.2-test
same "$(version)" "0.0.2-test " "the new version runs"
same "$(balance)" 97500 "the data is still there"
same "$(call GET /admin/overview | field last_backup.ok)" True "the app knows about the backup"

step "A version that doesn't start"
code=0; "$ROOT/ops/deploy.sh" 0.0.3-test || code=$?
same "$code" 1 "the deploy failed"
same "$(version)" "0.0.2-test " "the version before is back"
same "$(grep VERSION .env)" PENNY_PILOT_VERSION=0.0.2-test "and stays"
same "$(balance)" 97500 "the data is still there"

step "A version that starts and doesn't work"
code=0; "$ROOT/ops/deploy.sh" 0.0.4-test || code=$?
same "$code" 1 "the deploy failed"
same "$(version)" "0.0.2-test " "the version before is back"
same "$(balance)" 97500 "the data is still there"

step "Lose something and restore it"
FILE=$(docker compose exec -T backup backup list | tail -1 | cut -d' ' -f1)
call DELETE "/receipts/$RECEIPT" >/dev/null
call DELETE "/transactions/$ENTRY" >/dev/null
same "$(balance)" 100000 "the entry is gone"
# What the API leaves for its clean-up, done here at once: the receipt's file goes too.
docker compose run --rm --no-deps -T --entrypoint bash backup -c '
  RCLONE_CONFIG_R_TYPE=s3 RCLONE_CONFIG_R_PROVIDER=Other RCLONE_CONFIG_R_ENDPOINT=$S3_ENDPOINT RCLONE_CONFIG_R_ACCESS_KEY_ID=$S3_ACCESS_KEY RCLONE_CONFIG_R_SECRET_ACCESS_KEY=$S3_SECRET_KEY RCLONE_CONFIG_R_FORCE_PATH_STYLE=true rclone --config /dev/null delete R:$S3_BUCKET'
# A later backup must not lose what the earlier one needs.
docker compose exec -T backup backup now
docker compose stop web api
docker compose run --rm --no-deps -T backup restore "$FILE"
docker compose restart redis
docker compose up -d --wait
for _ in $(seq 20); do [[ $(balance 2>/dev/null || true) == 97500 ]] && break; sleep 1; done
same "$(balance)" 97500 "the entry is back"
curl -sS --fail-with-body -b jar "$AT/api/v1/receipts/$RECEIPT" | cmp - bill.pdf
echo "ok: so is its receipt, byte for byte"

step "A backup that fails is noticed"
docker compose exec -T -e BACKUP_REMOTE=nowhere:x backup backup now && { echo "it said it worked"; exit 1; }
same "$(call GET /admin/overview | field last_backup.ok)" False "the app knows"

step "All good"
