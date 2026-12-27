#!/usr/bin/env bash
# Recreate the test Immich server from scratch, then create an admin user and an API key and write them to
# dev/.env.test. With `second`, do the same for a second server, which has its own data and writes to
# dev/.env.second.
set -euo pipefail

dev=$(cd "$(dirname "$0")" && pwd)
case "${1-}" in
  '')
    url=http://localhost:2283 data=data env=.env.test files=(-f docker-compose.yml) ;;
  second)
    url=http://localhost:2284 data=data-second env=.env.second files=(-f docker-compose.yml -f second.yml) ;;
  *)
    echo "usage: $0 [second]" >&2
    exit 2 ;;
esac
email=admin@picha.test
password=picha-admin
permissions='["asset.read","asset.upload","album.read","album.create","albumAsset.create","server.about","user.read"]'

cd "$dev/immich"
podman compose "${files[@]}" down
# Postgres files belong to a sub-UID; inside the user namespace they are ours to delete.
podman unshare rm -rf "$data"
mkdir -p "$data"/{library,postgres,cache}
podman compose "${files[@]}" up -d

until curl -sf "$url/api/server/ping" >/dev/null; do sleep 2; done

curl -sf -H 'Content-Type: application/json' "$url/api/auth/admin-sign-up" \
  -d "{\"email\":\"$email\",\"password\":\"$password\",\"name\":\"Admin\"}" >/dev/null
token=$(curl -sf -H 'Content-Type: application/json' "$url/api/auth/login" \
  -d "{\"email\":\"$email\",\"password\":\"$password\"}" | jq -r .accessToken)
key=$(curl -sf -H 'Content-Type: application/json' -H "Authorization: Bearer $token" "$url/api/api-keys" \
  -d "{\"name\":\"picha-tests\",\"permissions\":$permissions}" | jq -r .secret)

printf 'PICHA_IMMICH_URL=%s\nPICHA_IMMICH_API_KEY=%s\n' "$url" "$key" >"$dev/$env"
echo "Test server ready at $url (web login: $email / $password)"
