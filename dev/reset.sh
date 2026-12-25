#!/usr/bin/env bash
# Recreate the test Immich server from scratch, then create an admin user and an API key and write them to
# dev/.env.test.
set -euo pipefail

dev=$(cd "$(dirname "$0")" && pwd)
url=http://localhost:2283
email=admin@picha.test
password=picha-admin
permissions='["asset.read","asset.upload","album.read","album.create","albumAsset.create","server.about","user.read"]'

cd "$dev/immich"
podman compose down
# Postgres files belong to a sub-UID; inside the user namespace they are ours to delete.
podman unshare rm -rf data
mkdir -p data/library data/postgres data/cache
podman compose up -d

until curl -sf "$url/api/server/ping" >/dev/null; do sleep 2; done

curl -sf -H 'Content-Type: application/json' "$url/api/auth/admin-sign-up" \
  -d "{\"email\":\"$email\",\"password\":\"$password\",\"name\":\"Admin\"}" >/dev/null
token=$(curl -sf -H 'Content-Type: application/json' "$url/api/auth/login" \
  -d "{\"email\":\"$email\",\"password\":\"$password\"}" | jq -r .accessToken)
key=$(curl -sf -H 'Content-Type: application/json' -H "Authorization: Bearer $token" "$url/api/api-keys" \
  -d "{\"name\":\"picha-tests\",\"permissions\":$permissions}" | jq -r .secret)

printf 'PICHA_IMMICH_URL=%s\nPICHA_IMMICH_API_KEY=%s\n' "$url" "$key" >"$dev/.env.test"
echo "Test server ready at $url (web login: $email / $password)"
