#!/usr/bin/env bash
# Backs up the database and the receipts, and proves each backup by restoring it.
#
#   backup daily            what the container does: one a day, the first at once
#   backup now              one right away
#   backup list             what there is
#   backup restore FILE     put the database and receipts back as they were (stop the app first)
#
# Settings: PGHOST PGUSER PGPASSWORD PGDATABASE (the owner of the database), BACKUP_HOUR (UTC, default 2),
# BACKUP_KEEP_DAYS (default 14), S3_* as for the API (receipts; left out when blank), and BACKUP_REMOTE, a second place
# to copy everything to, as rclone names it.
set -Eeuo pipefail
umask 077

DIR=/backups
KEEP=${BACKUP_KEEP_DAYS:-14}
HOUR=${BACKUP_HOUR:-2}
REMOTE=${BACKUP_REMOTE:-}
REMOTE=${REMOTE%/}
# Never fewer than this, however old: a backup that keeps failing mustn't age the good ones away.
AT_LEAST=3
[[ $KEEP =~ ^[1-9][0-9]*$ ]] || { echo "BACKUP_KEEP_DAYS must be a number of days, not '$KEEP'" >&2; exit 2; }
[[ $HOUR =~ ^([01]?[0-9]|2[0-3])$ ]] || { echo "BACKUP_HOUR must be 0 to 23, not '$HOUR'" >&2; exit 2; }

mkdir -p "$DIR/db"

say() { # level message
  local m=${2//\\/\\\\}; m=${m//\"/\\\"}; m=${m//$'\n'/ }; m=${m//$'\t'/ }
  printf '{"timestamp":"%s","level":"%s","service":"backup","message":"%s"}\n' "$(date -u +%FT%TZ)" "$1" "$m" >&2
}

sql() { psql -XAtq -v ON_ERROR_STOP=1 "$@"; }
# Runs elsewhere than in the app's database, which can't be renamed or dropped from inside.
server() { sql -d postgres "$@"; }

COUNTS="SELECT table_name || ' ' || (xpath('/row/c/text()', query_to_xml(format('SELECT count(*) AS c FROM public.%I', table_name), false, true, '')))[1]
  FROM information_schema.tables WHERE table_schema = 'public' AND table_type = 'BASE TABLE' ORDER BY 1"

if [[ ${RECEIPTS_STORAGE:-s3} == s3 && -n ${S3_ENDPOINT:-} && -n ${S3_BUCKET:-} ]]; then
  export RCLONE_CONFIG_RECEIPTS_TYPE=s3 RCLONE_CONFIG_RECEIPTS_PROVIDER=Other RCLONE_CONFIG_RECEIPTS_FORCE_PATH_STYLE=true
  export RCLONE_CONFIG_RECEIPTS_ENDPOINT=$S3_ENDPOINT RCLONE_CONFIG_RECEIPTS_REGION=${S3_REGION:-us-east-1}
  export RCLONE_CONFIG_RECEIPTS_ACCESS_KEY_ID=$S3_ACCESS_KEY RCLONE_CONFIG_RECEIPTS_SECRET_ACCESS_KEY=$S3_SECRET_KEY
  RECEIPTS=receipts:$S3_BUCKET
else
  RECEIPTS=
fi
copy() { rclone --config /dev/null --retries 3 --contimeout 10s --timeout 60s --stats 0 "$@"; }

WORK=
CHECK=
tidy() {
  [[ -n $CHECK ]] && server -c "DROP DATABASE IF EXISTS $CHECK WITH (FORCE)" >/dev/null 2>&1
  [[ -n $WORK ]] && rm -rf "$WORK"
  WORK= CHECK=
  return 0
}

stamps_before() { date -u -d "$1 days ago" +%Y%m%dT%H%M%SZ; }

# Old dumps, and receipts removed long ago. The name says when.
prune() {
  local limit f n=0; limit=$(stamps_before "$KEEP")
  while read -r f; do
    n=$((n + 1))
    [[ $n -gt $AT_LEAST && $(basename "$f" .dump) < "$limit" ]] && rm -f "$f"
  done < <(find "$DIR/db" -name '*.dump' | sort -r)
  [[ -d $DIR/receipts/removed ]] || return 0
  while read -r f; do
    [[ $(basename "$f") < "$limit" ]] && rm -rf "$f"
  done < <(find "$DIR/receipts/removed" -mindepth 1 -maxdepth 1 -type d)
  return 0
}

# Makes one backup. Whatever is in $DIR/db has been restored and compared; anything less never gets there.
make() {
  local stamp file snapshot; stamp=$(date -u +%Y%m%dT%H%M%SZ)
  WORK=$(mktemp -d "$DIR/.unfinished.XXXXXX")
  file=$WORK/$stamp.dump

  # The rows are counted in the same instant as the dump is of, while the app carries on.
  coproc HOLD { psql -XAtq -v ON_ERROR_STOP=1; }
  local in=${HOLD[1]} out=${HOLD[0]} pid=$HOLD_PID
  echo "BEGIN ISOLATION LEVEL REPEATABLE READ READ ONLY; SELECT pg_export_snapshot();" >&"$in"
  read -r -t 60 snapshot <&"$out"
  pg_dump -Fc --no-owner --no-privileges --snapshot="$snapshot" -f "$file"
  { echo "$COUNTS;"; echo '\echo done'; } >&"$in"
  # Written in one go: a folder shared from a Mac can lose a line when each is added by itself.
  local line
  while read -r -t 600 line <&"$out" && [[ $line != done ]]; do echo "$line"; done >"$WORK/before"
  echo '\q' >&"$in"; wait "$pid"
  [[ -s $WORK/before ]] || { echo "the database has no tables, or stopped answering" >&2; return 1; }

  CHECK=backup_check_${stamp,,}
  server -c "CREATE DATABASE $CHECK TEMPLATE template0" >/dev/null
  pg_restore --exit-on-error --no-owner -j 2 -d "$CHECK" "$file"
  sql -d "$CHECK" -c "$COUNTS" >"$WORK/after"
  diff "$WORK/before" "$WORK/after" >&2 || { echo "the restored copy has different rows" >&2; return 1; }

  if [[ -n $RECEIPTS ]]; then
    mkdir -p "$DIR/receipts/current"
    copy sync "$RECEIPTS" "$DIR/receipts/current" --backup-dir "$DIR/receipts/removed/$stamp"
  fi
  SIZE=$(stat -c %s "$file")
  mv "$file" "$DIR/db/$stamp.dump"
  FILE=$stamp.dump
  tidy
  prune

  if [[ -n $REMOTE ]]; then
    copy copy "$DIR/db" "$REMOTE/db"
    [[ -n $RECEIPTS ]] && copy sync "$DIR/receipts/current" "$REMOTE/receipts/current" --backup-dir "$REMOTE/receipts/removed/$stamp"
    # Only what is gone here as well, so the last few stay there too.
    copy delete "$REMOTE/db" --min-age "${KEEP}d" --exclude-from <(ls "$DIR/db")
    copy delete "$REMOTE/receipts/removed" --min-age "${KEEP}d" --rmdirs 2>/dev/null || true
  fi
}

# Tells the app, for its admin page and alerts. Versions without the table can do without.
record() { # started ok size detail
  sql -v started="$1" -v ok="$2" -v size="$3" -v detail="$4" >/dev/null 2>&1 <<<"INSERT INTO backup_runs (started_at, finished_at, ok, size_bytes, detail)
    VALUES (:'started', now(), :'ok', NULLIF(:'size', '')::bigint, NULLIF(left(:'detail', 300), ''))" ||
    say WARN "couldn't note the result in the database"
}

now() {
  local started log code=0; started=$(date -u +%FT%TZ); log=$(mktemp)
  exec 8>"$DIR/.lock"
  flock -w 1800 8 || { say ERROR "another backup is still running"; return 1; }
  # What an interrupted one left.
  find "$DIR" -maxdepth 1 -name '.unfinished.*' -exec rm -rf {} +
  server -c "SELECT format('DROP DATABASE %I WITH (FORCE)', datname) FROM pg_database WHERE datname LIKE 'backup\_check\_%'" 2>/dev/null | server >/dev/null 2>&1 || true
  # In a process of its own: "set -e" is off inside anything whose failure is being handled.
  SIZE= FILE=
  bash "$0" make >"$log.out" 2>"$log" || code=$?
  if [[ $code -eq 0 ]]; then
    read -r FILE SIZE <"$log.out"
    say INFO "backup $FILE made, restored and checked ($SIZE bytes)"
    record "$started" true "$SIZE" ""
  else
    local why; why=$({ grep -v '^\s*$' "$log" || true; } | tail -3 | tr '\n' ' ')
    say ERROR "backup failed: ${why:-no reason given}"
    record "$started" false "" "${why:-no reason given}"
  fi
  rm -f "$log" "$log.out"
  exec 8>&-
  return "$code"
}

newest() { find "$DIR/db" -name '*.dump' 2>/dev/null | sort | tail -1; }

daily() {
  trap 'exit 0' TERM INT
  local due last failed=0
  while :; do
    # The last time it should have happened.
    due=$(date -u -d "today $HOUR:00" +%s)
    [[ $due -gt $(date +%s) ]] && due=$((due - 86400))
    last=$(newest)
    if [[ -n $last && $(stat -c %Y "$last") -ge $due ]]; then
      sleep 300 & wait $!
    elif ! pg_isready -q || [[ $(sql -c "SELECT to_regclass('public.users') IS NOT NULL" 2>/dev/null) != t ]]; then
      # A new installation, or the database is starting.
      sleep 15 & wait $!
    elif now; then
      failed=0
    else
      # Soon at first: an upgrade may have been changing the tables just then.
      failed=$((failed + 1))
      sleep $((failed < 4 ? 120 : 3600)) & wait $!
    fi
  done
}

restore() {
  local file=${1:-} new old dir; [[ -n $file ]] || { echo "which one? see: backup list" >&2; exit 2; }
  file=$DIR/db/$(basename "$file")
  [[ -f $file ]] || { echo "there is no $file" >&2; exit 2; }
  new=${PGDATABASE}_new_$$
  old=${PGDATABASE}_before_$(date -u +%Y%m%dt%H%M%S)
  CHECK=$new
  trap tidy EXIT
  echo "Restoring $(basename "$file") next to the current database..."
  server -c "CREATE DATABASE \"$new\" TEMPLATE template0"
  pg_restore --exit-on-error --no-owner -j 2 -d "$new" "$file"
  if [[ -n $RECEIPTS ]]; then
    echo "Putting receipts back..."
    copy copy "$DIR/receipts/current" "$RECEIPTS" --ignore-existing
    # Those removed since then.
    for dir in "$DIR"/receipts/removed/*/; do
      if [[ -d $dir && ! $(basename "$dir") < $(basename "$file" .dump) ]]; then
        copy copy "$dir" "$RECEIPTS" --ignore-existing
      fi
    done
  fi
  echo "Swapping..."
  CHECK=
  server <<SQL
ALTER DATABASE "$PGDATABASE" WITH ALLOW_CONNECTIONS false;
SELECT count(pg_terminate_backend(pid)) FROM pg_stat_activity WHERE datname = '$PGDATABASE';
BEGIN;
ALTER DATABASE "$PGDATABASE" RENAME TO "$old";
ALTER DATABASE "$new" RENAME TO "$PGDATABASE";
COMMIT;
ALTER DATABASE "$old" WITH ALLOW_CONNECTIONS true;
SQL
  cat <<TEXT
Done. The database is as it was at $(basename "$file" .dump).
What it replaced is kept as "$old". Once all is well, remove it from this container with:
  psql -d postgres -c 'DROP DATABASE "$old"'
TEXT
}

case ${1:-daily} in
  daily) daily ;;
  now) now ;;
  make) trap tidy EXIT; make; echo "$FILE $SIZE" ;;
  list) find "$DIR/db" -name '*.dump' -printf '%f  %s bytes\n' 2>/dev/null | sort ;;
  restore) restore "${2:-}" ;;
  *) sed -n '2,8p' "$0" | cut -c3- ; exit 2 ;;
esac
