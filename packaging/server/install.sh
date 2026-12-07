#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
cd "$SCRIPT_DIR"

PUBLIC_URL="${WEFTLEAF_PUBLIC_URL:-http://127.0.0.1:8787}"
VAULT_NAME="${WEFTLEAF_DEFAULT_VAULT:-Notes}"

if ! command -v docker >/dev/null 2>&1; then
  echo "Error: docker is not installed." >&2
  exit 1
fi

mkdir -p ./data
if [ "$(id -u)" -eq 0 ]; then
  chown -R 10001:10001 ./data
fi

export WEFTLEAF_PUBLIC_URL="$PUBLIC_URL"
docker compose up -d --build

echo "Waiting for weftleaf-server /healthz ..."
for i in $(seq 1 30); do
  if curl -fsS "http://127.0.0.1:${WEFTLEAF_BIND_PORT:-8787}/healthz" >/dev/null 2>&1; then
    echo "weftleaf-server is healthy."
    break
  fi
  sleep 1
done

echo ""
echo "Generating initial one-time pairing code & QR for vault '${VAULT_NAME}':"
docker exec -it weftleaf-server weftleaf-server pair \
  --vault "${VAULT_NAME}" \
  --create-if-missing \
  --ttl 10m \
  --public-url "${PUBLIC_URL}" \
  --qr
