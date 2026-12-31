# Findings

How the tools, formats and libraries that Picha uses turned out to behave, as seen in 2026. Newer versions may differ.

## exiftool

- With `-stay_open`, `--` can't be used: every later line is then taken for a file name. Absolute paths do the same job.
- Arguments are one per line. Starting a line with `#[CSTR]` and escaping `\`, `\n` and `\r` allows any file name.
- **A value it doesn't understand is only a warning.** The status is 0 and the file is copied unchanged, so the values
  have to be read back from the new file before it replaces the old one.
- `-P` keeps the modified time, but only to the second.
- `-Tag#=value` stores a time as it is. Without the `#`, a video's time gets this computer's time zone added.
- The place of a video with its height is only understood as three numbers with `-Keys:GPSCoordinates#=`. Without the
  `#`, two numbers work but three don't.
- It can't write the separate N/S and E/W letters that Exiv2 adds to XMP. The coordinates have their own.
- `-TagsFromFile` replaces codes such as `%f` in the name of the file, and has no way to escape a `%`. With `%0f` after
  each, which stands for no letters, any name works.
- A plain `-TAG=VALUE` after `-TagsFromFile` wins over what was copied. Before it, it is what remains if there is nothing
  to copy.

## GoPro videos

Seen in videos of a HERO13 Black.

- `moov` comes last, so only a small part of a file has to be read. Large ones use `co64` for the positions of packets,
  and short ones `stco`.
- The GPS stream is `GPS9`, about 10 points a second. Older cameras have `GPS5`, `GPSU` and `GPSP` instead.
- In a TimeWarp, the time in the video and the time on the clock differ.
- `GoPro:CreationDate` in the telemetry can't be written. Immich and Picha prefer it to the ordinary times, so a shift
  also writes `Keys:CreationDate`, which comes before it.
- `GoPro:TimeZone` is in minutes. The camera's clock was up to two minutes off, by the same amount
  within a trip.
- `Rate` is `OFF`, `AUTO` or `15X` for TimeWarps, and `2_1SEC` for time lapses, which is 2 photos in 1 second.
- `GoPro_MTYP`, the mode, isn't documented: 36 for Burst Slo-Mo, 27 for TimeWarp, 1 for time lapse and 0 for the rest.
- The axes of the sensors are in the order of the file, which differs between cameras. `ORIN` and `MTRX` say how.
- Underwater, the GPS can be wrong for several seconds and still agree with itself.
- `telemetry-parser` 0.4.0 doesn't know `GPS9`. The points were checked against `exiftool` instead.

## Clapper and GStreamer

- Clapper stops one frame late, so a pause also seeks to the frame at the position it gives.
- A seek right after pausing can go to the start of the video, so it waits until the player has paused.
- A speed that is set just before a seek is lost, so wait for `seek-done`.
- It only steps forwards. One frame back is an exact seek to the middle of the frame before.
- At the end of a video it pauses, and playing again does nothing until there is a seek.
- White is a very light grey in an exported copy, as the graphics chip mixes the overlay in with a smaller range of
  brightness.
- GNOME's runtime 50 has the encoders that the export needs. The Flatpak uses 51, which wasn't checked.

## Other

- The Fujifilm X-T3 writes the local time with the time zone of home when its separate local time is on.
- The `gpx` crate refused files with `<course>`, which GPSLogger writes while moving, so `core/src/gpx.rs` reads the XML
  itself.
- KGeoTag gives the same places to within a millimetre, once both take the photos to be at the same moment.
