#!/usr/bin/env bash
# Development-only brokers for the integration tests: a Kafka-protocol broker (Tansu) and an S3 server.
#   dev/brokers.sh up|down|status
# env: TANSU (path to the tansu binary), S3_SERVER=rustfs|moto, RUSTFS (path to the rustfs binary),
#      KAFKA_PORT (19092), S3_PORT (19000), S3_ACCESS_KEY / S3_SECRET_KEY, DIR (/tmp/reef-brokers)
set -euo pipefail
DIR=${DIR:-/tmp/reef-brokers}; KAFKA_PORT=${KAFKA_PORT:-19092}; S3_PORT=${S3_PORT:-19000}
TANSU=${TANSU:-tansu}; RUSTFS=${RUSTFS:-rustfs}; S3_SERVER=${S3_SERVER:-rustfs}
export S3_ACCESS_KEY=${S3_ACCESS_KEY:-reefadmin} S3_SECRET_KEY=${S3_SECRET_KEY:-reefadmin-secret}
mkdir -p "$DIR"
wait_port() { for _ in $(seq 1 100); do (echo > /dev/tcp/127.0.0.1/$1) 2>/dev/null && return 0; sleep 0.2; done; echo "port $1 never opened (see $DIR/*.log)"; return 1; }
case "${1:-}" in
  up)
    nohup "$TANSU" broker --listener-url tcp://127.0.0.1:$KAFKA_PORT --advertised-listener-url tcp://127.0.0.1:$KAFKA_PORT --storage-engine memory://tansu/ >"$DIR/kafka.log" 2>&1 &
    echo $! >"$DIR/kafka.pid"
    if [ "$S3_SERVER" = moto ]; then
      nohup moto_server -H 127.0.0.1 -p $S3_PORT >"$DIR/s3.log" 2>&1 & echo $! >"$DIR/s3.pid"
    else
      mkdir -p "$DIR/data"
      RUSTFS_ACCESS_KEY=$S3_ACCESS_KEY RUSTFS_SECRET_KEY=$S3_SECRET_KEY RUSTFS_ADDRESS=127.0.0.1:$S3_PORT RUSTFS_VOLUMES="$DIR/data" RUSTFS_CONSOLE_ENABLE=false \
        nohup "$RUSTFS" --address 127.0.0.1:$S3_PORT --access-key "$S3_ACCESS_KEY" --secret-key "$S3_SECRET_KEY" "$DIR/data" >"$DIR/s3.log" 2>&1 & echo $! >"$DIR/s3.pid"
    fi
    wait_port $KAFKA_PORT; wait_port $S3_PORT; echo "kafka 127.0.0.1:$KAFKA_PORT  s3($S3_SERVER) http://127.0.0.1:$S3_PORT" ;;
  down) for f in kafka s3; do [ -f "$DIR/$f.pid" ] && kill "$(cat "$DIR/$f.pid")" 2>/dev/null || true; rm -f "$DIR/$f.pid"; done; echo stopped ;;
  status) for p in $KAFKA_PORT $S3_PORT; do (echo > /dev/tcp/127.0.0.1/$p) 2>/dev/null && echo "127.0.0.1:$p up" || echo "127.0.0.1:$p no response"; done ;;
  *) echo "usage: $0 up|down|status"; exit 2 ;;
esac
