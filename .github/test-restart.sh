set -euo pipefail
umask 077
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
test "$(wc -l < "$RUNNER_TEMP/ord_trial.tables")" -eq 12
cmp "$RUNNER_TEMP/ord_trial.sql" "$RUNNER_TEMP/ord_restored.sql"
export DATABASE_URL=mysql://root:root@127.0.0.1:3306/ord_restored
launch
health
test "$first" != "$(cat "$ORD_PID_FILE")"
shutdown
