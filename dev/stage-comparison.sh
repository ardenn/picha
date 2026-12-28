#!/usr/bin/env bash
# Start testing from scratch, with something in Immich for each group that a comparison can find. Runs `reset-picha.sh`
# first, which says what it deletes and asks. The test server also reads metadata this time.
#
# It looks as if most of the older photos and some videos were given a location and uploaded without Picha. A third
# source, Earlier (test), has six photos that Picha uploaded. Two of those were then deleted from Immich, and two changed.
set -euo pipefail

dev=$(cd "$(dirname "$0")" && pwd)
picha=$dev/../target/debug/picha
tests="$HOME/Pictures/Picha Dev"
data=${XDG_DATA_HOME:-$HOME/.local/share}/picha-dev
imports=$tests/Picha
url=http://localhost:2283/api
# Immich replaces this once it has read a file's own time.
unread=2000-01-01T00:00:00Z

IMMICH_WORKERS_INCLUDE=api,microservices "$dev/reset-picha.sh"

key=$(sed -n 's/^PICHA_IMMICH_API_KEY=//p' "$dev/.env.test")
token=$(curl -sf -H 'Content-Type: application/json' "$url/auth/login" \
  -d '{"email":"admin@picha.test","password":"picha-admin"}' | jq -r .accessToken)
edited=$(mktemp -d "$dev/../target/stage.XXXX")
trap 'rm -rf "$edited"' EXIT

edit() {
  exiftool -q -overwrite_original "$@"
}

# Puts a file on the server, and prints what the server calls it.
upload() {
  curl -sf -H "x-api-key: $key" "$url/assets" -F "assetData=@$1" -F fileCreatedAt=$unread -F fileModifiedAt=$unread |
    jq -r .id
}

assets() {
  curl -sf -H "x-api-key: $key" -H 'Content-Type: application/json' "$url/search/metadata" \
    -d '{"size":1000,"withDeleted":true}' | jq -c '.assets.items[]'
}

# The second argument says whether to skip the trash.
delete() {
  curl -sf -X DELETE -H "Authorization: Bearer $token" -H 'Content-Type: application/json' "$url/assets" \
    -d "{\"ids\":[$1],\"force\":$2}"
}

echo 'Uploading changed copies…'
photos=(33660 33661 33662 33663 33664 33665 33666 33667 35877 35878 35880 35882 35884 35886)
for number in "${photos[@]}"; do
  cp "$tests/.originals/Fuji/_XT$number.JPG" "$edited/"
done
chmod -R u+w "$edited"
edit -GPSLatitude=51.5 -GPSLatitudeRef=N -GPSLongitude=0.12 -GPSLongitudeRef=W "$edited"/*.JPG
# Its time was corrected, so it can't be recognised.
edit '-AllDates+=1:00' "$edited/_XT33666.JPG"
# Another photo that happens to have the same name and time.
ffmpeg -v error -y -f lavfi -i testsrc=size=1600x1200 -frames:v 1 -update 1 "$edited/other.jpg"
edit -TagsFromFile "$tests/.originals/Fuji/_XT33667.JPG" -DateTimeOriginal -CreateDate -OffsetTimeOriginal \
  "$edited/other.jpg"
mv "$edited/other.jpg" "$edited/_XT33667.JPG"
for number in 146 149 154 181; do
  cp "$tests/.originals/GoPro/GX010$number.MP4" "$edited/"
  chmod u+w "$edited/GX010$number.MP4"
  edit '-Keys:GPSCoordinates=13.0969, -59.6, 0' "$edited/GX010$number.MP4"
done
for file in "$edited"/*; do
  id=$(upload "$file")
  [[ $file == */_XT33662.JPG ]] && trashed=$id
done

echo 'Uploading six photos with Picha…'
mkdir -p "$tests/Earlier"
for number in 1 2 3 4 5 6; do
  photo=$tests/Earlier/EARLY$number.JPG
  cp --remove-destination "$tests/.originals/Fuji/_XT3367$number.JPG" "$photo"
  chmod u+w "$photo"
  edit "-AllDates=2025:11:0$number 12:00:00" "$photo"
done
"$picha" import "$tests/Earlier"
"$picha" sync
sqlite3 "$data/state.db" "INSERT INTO sources (path, name) VALUES ('${tests//\'/\'\'}/Earlier', 'Earlier (test)')"

echo 'Waiting for Immich to read them…'
for _ in {1..90}; do
  [[ $(assets | grep -c '"fileCreatedAt":"2000-01-01') == 0 ]] && break
  sleep 1
done
delete "\"$trashed\"" false
delete "$(assets | jq -r 'select(.originalFileName | test("EARLY[12]")) | "\"\(.id)\""' | paste -sd,)" true
find "$imports" -name 'EARLY[34].JPG' -print0 | xargs -0 exiftool -q -overwrite_original '-UserComment=Changed elsewhere'
sleep 3
"$picha" sync

echo "Ready. Press Import on Fuji (test) and GoPro (test)."
