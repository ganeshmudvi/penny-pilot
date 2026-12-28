#!/usr/bin/env bash
# Moves an installation to another version, and back again by itself if that doesn't work.
#
#   ops/deploy.sh VERSION        in the folder with docker-compose.yml, e.g. ops/deploy.sh 0.1.0-alpha.6
#
# It fetches the images, makes a backup, starts the new version and watches it for a minute (WATCH=seconds). If the new
# version doesn't start, stops answering or fails requests, the version before is put back and this ends with code 1.
# The version in use is PENNY_PILOT_VERSION in .env. Expect some seconds without service while containers are replaced.
set -euo pipefail

NEW=${1:-}
WATCH=${WATCH:-60}
# Requests the new version may fail while it is watched. One can happen to anyone.
MAY_FAIL=${MAY_FAIL:-5}
[[ $NEW =~ ^[0-9A-Za-z][0-9A-Za-z._-]*$ ]] || { sed -n '2,8p' "$0" | cut -c3-; exit 2; }

say() { printf '\n==> %s\n' "$*"; }
compose() { PENNY_PILOT_VERSION=$VERSION docker compose "$@"; }

# What runs now, rather than what .env says should.
VERSION=$NEW
OLD=
running=$(compose ps -q api | head -1)
if [[ -n $running ]]; then
  OLD=$(docker inspect -f '{{.Config.Image}}' "$running")
  OLD=${OLD##*:}
fi

remember() { # the version, for the next "docker compose up"
  local tmp; tmp=$(mktemp ./.env.XXXXXX)
  # Keeps the file's owner and permissions.
  { [[ -f .env ]] && grep -v '^PENNY_PILOT_VERSION=' .env || true; echo "PENNY_PILOT_VERSION=$1"; } >"$tmp"
  [[ -f .env ]] || (umask 077; : >.env)
  cat "$tmp" >.env
  rm -f "$tmp"
}

start() { compose up -d --remove-orphans --wait --wait-timeout 300 "$@"; }

# A page, and an answer from the database, the way a visitor gets them.
answers() {
  compose exec -T web node -e '
    const get = async (path) => {
      const r = await fetch(`http://lb:3000${path}`, { signal: AbortSignal.timeout(10000) });
      if (!r.ok) throw new Error(`${path} answered ${r.status}`);
      await r.arrayBuffer();
    };
    Promise.all([get("/login"), get("/api/v1/auth/config")]).catch((e) => { console.error(String(e.message)); process.exit(1); });
  ' </dev/null
}

restarts() { compose ps -q api web | xargs docker inspect -f '{{.RestartCount}}' | awk '{ n += $1 } END { print n + 0 }'; }

# Whether the version that was just started keeps working.
works() {
  local since bad=0 failed end; since=$(date -u +%Y-%m-%dT%H:%M:%SZ); end=$((SECONDS + WATCH))
  while :; do
    # Five in a row: the load balancer may need a moment to notice the new copies.
    if answers; then bad=0; else bad=$((bad + 1)); fi
    [[ $bad -ge 5 ]] && { echo "it doesn't answer"; return 1; }
    [[ $(restarts) -gt 0 ]] && { echo "it keeps restarting"; return 1; }
    failed=$(compose logs --no-log-prefix --since "$since" api 2>/dev/null | grep -c '"message":"request failed"' || true)
    [[ $failed -gt $MAY_FAIL ]] && { echo "$failed requests failed"; return 1; }
    [[ $SECONDS -ge $end && $bad -eq 0 ]] && return 0
    sleep 3
  done
}

go_back() {
  trap '' INT TERM
  say "$NEW doesn't work: $1. Its last words:"
  compose logs --tail 15 api web 2>&1 | cut -c1-300 || true
  if [[ -z $OLD ]]; then
    say "There was no version before it to go back to."
    exit 1
  fi
  say "Going back to $OLD"
  VERSION=$OLD
  remember "$OLD"
  if start && WATCH=0 works; then
    say "$OLD is running again. Nothing was lost."
    exit 1
  fi
  cat <<TEXT

==> $OLD doesn't start on the database that $NEW left. The backup made before the upgrade has it as it was:
  docker compose stop web api
  docker compose run --rm --no-deps backup restore ${BACKUP:-FILE}
  docker compose up -d
  docker compose restart redis api
TEXT
  exit 1
}

say "Fetching $NEW"
compose pull --policy missing --quiet

if [[ -n $OLD ]]; then
  say "Backing up"
  # With the new version's tools: the old one may not have come with any.
  compose run --rm --no-deps -T backup now || { say "Couldn't back up, so nothing was changed ($OLD is still running)."; exit 1; }
  BACKUP=$(compose run --rm --no-deps -T backup list | tail -1 | cut -d' ' -f1)
fi

say "Starting $NEW${OLD:+ (now: $OLD)}"
trap 'go_back "it was interrupted"' INT TERM
remember "$NEW"
start || go_back "it didn't start"
say "Watching it for $WATCH seconds"
why=$(works) || go_back "$why"
trap - INT TERM
say "$NEW is running."
