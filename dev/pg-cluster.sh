#!/usr/bin/env bash
# Local PostgreSQL primary + streaming replica (+ optional Redis) for developing and testing Reefwatch.
# Not for production. Usage: dev/pg-cluster.sh up|down|status   (env: PGBIN, CLUSTER_DIR, RUN_AS)
set -euo pipefail
PGBIN="${PGBIN:-/usr/lib/postgresql/16/bin}"
DIR="${CLUSTER_DIR:-/tmp/reef-pg}"
PRIMARY_PORT="${PRIMARY_PORT:-54321}"
REPLICA_PORT="${REPLICA_PORT:-54322}"
REDIS_PORT="${REDIS_PORT:-56379}"
# Postgres refuses to run as root: use RUN_AS (default: nobody) when invoked as root.
RUN_AS="${RUN_AS:-nobody}"
as_pg() { if [ "$(id -u)" = 0 ]; then runuser -u "$RUN_AS" -- "$@"; else "$@"; fi; }

up() {
  mkdir -p "$DIR"; [ "$(id -u)" = 0 ] && chown "$RUN_AS" "$DIR"
  if [ ! -d "$DIR/primary" ]; then
    as_pg "$PGBIN/initdb" -D "$DIR/primary" -U reef --auth=trust >/dev/null
    cat >> "$DIR/primary/postgresql.conf" <<CONF
port = $PRIMARY_PORT
listen_addresses = '127.0.0.1'
unix_socket_directories = '$DIR'
wal_level = replica
max_wal_senders = 5
hot_standby = on
CONF
    echo "host replication reef 127.0.0.1/32 trust" >> "$DIR/primary/pg_hba.conf"
  fi
  as_pg "$PGBIN/pg_ctl" -D "$DIR/primary" -l "$DIR/primary.log" -w start >/dev/null
  as_pg "$PGBIN/psql" -h 127.0.0.1 -p "$PRIMARY_PORT" -U reef -d postgres -tc "select 1 from pg_database where datname='reefwatch'" | grep -q 1 \
    || as_pg "$PGBIN/createdb" -h 127.0.0.1 -p "$PRIMARY_PORT" -U reef reefwatch
  if [ ! -d "$DIR/replica" ]; then
    as_pg "$PGBIN/pg_basebackup" -h 127.0.0.1 -p "$PRIMARY_PORT" -U reef -D "$DIR/replica" -R -X stream >/dev/null
    echo "port = $REPLICA_PORT" >> "$DIR/replica/postgresql.conf"
  fi
  as_pg "$PGBIN/pg_ctl" -D "$DIR/replica" -l "$DIR/replica.log" -w start >/dev/null
  if command -v redis-server >/dev/null; then
    redis-server --port "$REDIS_PORT" --bind 127.0.0.1 --save "" --appendonly no --daemonize yes --dir "$DIR" --logfile "$DIR/redis.log" >/dev/null
  fi
  echo "primary : postgres://reef@127.0.0.1:$PRIMARY_PORT/reefwatch"
  echo "replica : postgres://reef@127.0.0.1:$REPLICA_PORT/reefwatch"
  echo "redis   : redis://127.0.0.1:$REDIS_PORT"
}
down() {
  command -v redis-cli >/dev/null && redis-cli -p "$REDIS_PORT" shutdown nosave 2>/dev/null || true
  for n in replica primary; do [ -d "$DIR/$n" ] && as_pg "$PGBIN/pg_ctl" -D "$DIR/$n" -m fast stop >/dev/null 2>&1 || true; done
}
status() {
  "$PGBIN/pg_isready" -h 127.0.0.1 -p "$PRIMARY_PORT" || true
  "$PGBIN/pg_isready" -h 127.0.0.1 -p "$REPLICA_PORT" || true
  redis-cli -p "$REDIS_PORT" ping 2>/dev/null || echo "redis: down"
}
case "${1:-}" in up) up;; down) down;; status) status;; *) echo "usage: $0 up|down|status"; exit 2;; esac
