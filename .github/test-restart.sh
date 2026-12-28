set -euo pipefail
umask 077
diagnostics() {
  local status=$? line=$1 command=$2
  trap - ERR
  printf 'Restart test failed at line %s (exit %s): %s\n' "$line" "$status" "$command" >&2
  if [[ -f "$RUNNER_TEMP/ord.log" ]]; then
    tail -n 80 "$RUNNER_TEMP/ord.log" >&2 || true
  fi
  exit "$status"
}
trap 'diagnostics "$LINENO" "$BASH_COMMAND"' ERR
sudo systemctl start mysql
export MYSQL_PWD=root
mysql -h127.0.0.1 -uroot -e 'CREATE DATABASE ord_trial; CREATE DATABASE ord_restored;'
export DATABASE_URL=mysql://root:root@127.0.0.1:3306/ord_trial
export BIND_ADDRESS=127.0.0.1:18766 ORD_PUBLIC_HOST=example.org ORD_REQUIRE_CONFIG=true
export ORD_UPDATES_DIR="$RUNNER_TEMP/updates" ORD_PID_FILE="$RUNNER_TEMP/ord.pid"
export ORD_UPDATE_DEDICATED_DATABASE=true
binary="$PWD/target/x86_64-unknown-linux-musl/release/ord-hosting-test"
launch() (
  exec 9>"$RUNNER_TEMP/start.lock"
  flock -n 9 || exit 0
  nohup "$binary" </dev/null >>"$RUNNER_TEMP/ord.log" 2>&1 &
  echo "$!" > "$RUNNER_TEMP/started"
)
health() {
  for i in {1..50}; do
    if curl -fs "http://$BIND_ADDRESS/health" | grep -qx OK; then return; fi
    sleep .2
  done
  tail "$RUNNER_TEMP/ord.log"
  exit 1
}
shutdown() {
  kill -TERM "$(cat "$ORD_PID_FILE")"
  flock -w 10 "$RUNNER_TEMP/start.lock" true
}
launch
health
first=$(cat "$ORD_PID_FILE")
launch
test "$first" = "$(cat "$RUNNER_TEMP/started")"
shutdown
mysqldump -h127.0.0.1 -uroot --single-transaction --quick --triggers --hex-blob --no-tablespaces --set-gtid-purged=OFF ord_trial > "$RUNNER_TEMP/backup.sql"
mysql -h127.0.0.1 -uroot ord_restored < "$RUNNER_TEMP/backup.sql"
for db in ord_trial ord_restored; do
  mysql -h127.0.0.1 -uroot -NB "$db" -e 'SHOW TABLES' > "$RUNNER_TEMP/$db.tables"
  mysqldump -h127.0.0.1 -uroot --skip-comments --no-tablespaces --set-gtid-purged=OFF "$db" > "$RUNNER_TEMP/$db.sql"
done
python3 - "$RUNNER_TEMP" <<'PY'
from pathlib import Path
import re
import sys

source = Path("src/db.rs").read_text()
registry = re.search(r"(?ms)^const TABLES:.*?=\s*&\[(.*?)^\];", source)
if registry is None:
    sys.exit("Could not read Ord's table registry from src/db.rs")
names = re.findall(r'"([a-z][a-z0-9_]*)"', registry[1])
if not names or len(names) != len(set(names)):
    sys.exit("Ord's table registry is empty or contains duplicates")
expected = set(names)
for database in ("ord_trial", "ord_restored"):
    actual = set((Path(sys.argv[1]) / f"{database}.tables").read_text().splitlines())
    if actual != expected:
        sys.exit(
            f"{database} schema mismatch: "
            f"missing={sorted(expected - actual)}, unexpected={sorted(actual - expected)}"
        )
print(f"Verified all {len(expected)} Ord tables in both databases")
PY
cmp "$RUNNER_TEMP/ord_trial.sql" "$RUNNER_TEMP/ord_restored.sql"
export DATABASE_URL=mysql://root:root@127.0.0.1:3306/ord_restored
launch
health
test "$first" != "$(cat "$ORD_PID_FILE")"
shutdown
