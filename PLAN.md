# Picha: design

**Picha** (Swahili for "photo" or "picture") is a desktop companion for Immich. See [Naming](#naming).

A GTK4 / libadwaita desktop app, written in Rust with Relm4. This file has what was decided and why.

## Contents

- [Decisions](#decisions)
- [Design](#design)
- [How it behaves](#how-it-behaves)
- [Architecture](#architecture)
- [Data](#data)
- [Immich API](#immich-api)
- [Testing](#testing)
- [Roadmap](#roadmap)
- [Reference material](#reference-material)

## Decisions

### D1 — Metadata is written into the original files (with safeguards)

GPS and date fixes are written into the files with exiftool. Files copied from a card are fixed in the import folder
only; linked files are fixed in both places (D7). Reasons:

- Embedded metadata travels with the file everywhere (backups, other tools, a future Immich re-import). Sidecars are
  easily separated from their files and only some tools honour them.
- exiftool handles JPEG, HEIC, most RAW formats and MP4/MOV safely; it is what Immich itself uses to read metadata,
  so what we write is exactly what Immich will see.

Safeguards that come with this choice:

1. **Fix, then upload — nothing after.** The only workflow is import → fix → upload. Once a file is uploaded it is
   read-only in the app: no further edits on disk and no metadata changes on the server. (This also sidesteps
   Immich's SHA-1 deduplication: editing after upload would change the hash and create a second asset.)
2. **Upload gate.** A file with unapplied or in-progress edits can't be queued for upload, so what reaches Immich is
   always the final version.
3. **Undo journal.** Every write records old and new tag values in the state DB, so any batch can be reverted.
   It replaces exiftool's `_original` backup files.
4. **Sidecar fallback.** If exiftool refuses to write a format (rare, some RAWs), write an XMP sidecar and upload it
   with the asset via `sidecarData`. This is a per-file fallback, not the default. Not built: such a file fails with a
   message for now.
5. **Never half-written.** The fixed file is written to a temporary name, checked, then renamed over the imported one.
   For a linked file, a new link then replaces the original in the same way. If the original has moved, Picha warns that
   it won't get the fix; the file's link count shows that it still exists somewhere.

### D2 — Sync is one-way: local → Immich

- Sources are scanned; new files are uploaded; nothing is ever downloaded, modified or deleted on the server.
- Deleting an asset in Immich does **not** cause a re-upload. Its file is marked in the library, and is only uploaded
  again if the user selects it. One in Immich's trash still counts as being in Immich.
- Adding a server forgets what an older one with the same ID had, as its files would otherwise seem deleted.
- The app never moves or deletes the user's files. It only copies or links them when importing (D7), and applies
  metadata fixes before upload. The exception is frames that it saved from videos itself, which the user can move to the
  trash.
- **Sync and upload:** a sync checks what Immich has and sends what is missing. Upload is the word for the
  sending, so it is on the button when files are new. A sync that only checks was considered, and dropped.
- Browsing and downloads may come later. Any form of two-way sync needs a decision first on what a deletion on either
  side means.

### D3 — Development against a throwaway test server

A local Immich in containers under `dev/immich/`, started afresh by `dev/reset.sh`. All automated and manual testing
happens there.

Debug builds keep everything apart from an installed Picha, so that test files don't get mixed up with real
photos: `picha-dev` folders, their own API keys and application ID, and `~/Pictures/Picha Dev/Picha` as the import
folder. See `core/src/folders.rs`.

### D5 — Nothing is uploaded without passing the fix step

- Uploading photos without a location is strongly discouraged, as Picha can't add one afterwards. While any photo to
  upload has none, "Add Locations" is the highlighted button. Pressing "Upload…" asks first: add locations, upload only
  the others, or upload everything anyway. The ones held back stay in the library as new.
- A video only counts if its own GPS knows where it was and the file doesn't say so yet, as with a GoPro that had no fix
  when the recording began. Few other cameras record where a video was filmed, so those are never held back.
- "Import and Upload" stops at the review if any photo has no location.

### D6 — Metadata changes are visible and undoable until upload

Every write is a batch on the History page, opened from the sidebar, with Undo. Undo is disabled for a batch once any of
its files has been uploaded to any server (it would change the file Immich already has). Undo gives a file its old
values and modified time back, but not the same bytes, as exiftool may arrange them differently.

Shifting the time moves the file's modified time as well, as the library goes by that. Other changes move it on by a
millisecond, so that Picha notices the change.

### D7 — Everything goes through the import folder

There is one import folder, whatever the source, and it is the only folder that is fixed and uploaded.

- **From a card or another disk**, files are copied and the source is never modified. Each copy is written to a
  temporary name, checked against the original's SHA-1, then renamed into place, so a card pulled out mid-copy never
  leaves a half-written photo that looks complete.
- **On the same filesystem**, files are hard-linked: a second name for the same file, so no extra space is used.
  Metadata fixes reach the original too. Either name can be deleted independently.
- What has been imported is remembered by its SHA-1. The original's is recorded on import, and the new one after every
  fix, because a fix also changes a linked original, which would otherwise look new.
- Importing only happens when asked.
- A copy goes in `<import folder>/<import date>/` and keeps its path within the source, apart from a leading `DCIM`. The
  import date is always known, whereas the date taken may be wrong, and Picha never moves files (D2).
- If a name is taken by a different file, a number is added. A RAW file, its JPEG and its sidecar get the same number.
- A sidecar goes with its photo or video, and is imported only when that is. Its own checksum isn't used, as two photos
  can have identical sidecars.
- The source and the import folder can't be inside one another.
- Import records are kept for good, so files can be deleted from either side without being imported again.

### D8 — Uploads are keyed by content, not by path

- `uploads` records what each server has, keyed by server and SHA-1.
- Each sync corrects the records of the files it checks, so one deleted from Immich loses its badge.
- A reused path (a formatted card, a replaced file) therefore can't inherit another photo's "uploaded" status.
- If another program changes a file in the import folder after its upload, it is marked and left out, because Immich
  would store it as a second asset. The user can still select and upload it. A file counts as changed if its path was
  uploaded with other contents, and its present ones weren't imported or written by Picha.
- Selecting both new files and ones that are left out uploads only the new ones.

### D9 — An import first looks for what is in Immich already

Photos that were uploaded without Picha, often after adding a location, have another checksum than the original on the
card. Cards are mixed: old photos stay on them, and not every photo was worth uploading.

- "Import" looks up the new files of the source. If none are in Immich, the import starts without a question. "Compare
  with Immich…" in the menu beside it always shows the result. `picha import` in a terminal doesn't compare.
- A match has the same file name and was taken at the same time, give or take two seconds. Immich's `localDateTime` is
  the camera's clock, except for a video with a location, where `fileCreatedAt` still has it. Files that were renamed,
  or whose time was corrected, count as new, and the dialog says so.
- `matches` records what each server calls its version of a file. Matches count as imported, including those in Immich's
  trash, but aren't copied unless a switch in the dialog is turned on, as that can take a lot of room. Each is read once
  for its checksum, after the rest is imported. "Compare with Immich…" can still copy them later.
- A copied match is shown as uploaded, with a filter of its own. It is never uploaded, and is read-only, as a change
  wouldn't reach Immich.
- A file that isn't in Immich, although one taken at the same time or later is, was probably passed over on purpose. It
  is imported, but left out of uploads (`passed_over`), unless the user chooses otherwise in the dialog. These files and
  the new ones can each be imported, imported but left out of uploads, or not imported.
- The user can leave out files too, which `passed_over` records with `by_user`, so that the library can say who did.
- Files in a source can also be left there for good. An import reads them once and records them in `declined`, and later
  imports skip them on any card, until the user asks for them.
- The library has a filter for all that is left out, which says why under each file. Each group has its own way out, for
  one file or all that are selected:

  | Group | Button |
  |---|---|
  | Matched | "Not the Same Photo" makes it new, and imports it if it wasn't. Later comparisons leave it alone. |
  | Passed over | "Include in Uploads" makes it new. |
  | Deleted from Immich | "Upload … Again" |
  | Changed after its upload | "Upload … as a Second Copy" |

- If Immich can't be asked, the dialog says why and offers to import anyway.

### D10 — A recipe makes a new file, and never changes the original

A recipe turns a video into a new photo or video, with a few choices and no timeline. It belongs in Picha only if it
serves getting a recording into Immich.

- "Save Frame" makes a photo. "Make Video…" makes a copy at 1×, 4×, 8× (the default), 15× or 30×, with or without
  telemetry on top. Telemetry is only offered for a video with GPS.
- The new file goes to the library, beside the original if that is there, and takes over its time and place, the
  camera, and what people wrote about it, such as a title. Serial numbers, IDs and settings of the camera stay behind.
- It is left out of uploads until the user includes it, as it has to be watched first to tell whether it is worth it.
- Trying another speed can replace the earlier video, which then goes to the trash once the new one is ready. One that
  the user included, left out or uploaded is never replaced.
- Speeding up drops frames and never mixes them, as that blurs everything that moves. A faster video has no sound.
- `made_files` records what each was made from, by contents, and how. Changing the metadata of either keeps the link.
- Each video is made from one file. The chapters of a long recording aren't joined, as smaller videos are easier to
  work with.
- Files that belong together keep a tile each, with a mark, and the details panel lists the others.

## Design

### Design language

- The icon is a flower of five petals, as a nod to Immich, around a P whose hole is a lens in the exact middle. The
  single-colour icon leaves the P open.
- The main menu has Preferences, Keyboard Shortcuts and About Picha. A new key also has to be added
  to the list in `desktop/src/menu.rs`.
- Current libadwaita patterns: `AdwNavigationSplitView` with a sidebar that has its own header bar and main menu;
  content header bars with a centred `AdwWindowTitle` (title + subtitle); `AdwToggleGroup` for filters and modes;
  boxed lists (`.boxed-list`) of `AdwActionRow`/`AdwEntryRow`/`AdwSpinRow`/`AdwSwitchRow` grouped under
  `AdwPreferencesGroup` headings; `AdwBanner` for prompts; `AdwToast` for transient events; one
  `.suggested-action` per view; dialogs as `AdwDialog`, shown inside and dimming the parent window.
- Window decorations follow GNOME defaults: close button only, rounded corners, no separate title bar.
- Font: Adwaita Sans (system default). Icons: symbolic icons from the icon theme.
- For now the app keeps the standard colours of libadwaita, which follow dark mode. A choice of colours in Preferences
  comes later: GNOME's by default, or the palette below, which then needs a dark version too.
- Warm, calm palette. GNOME lets users choose an accent colour; the app uses the system accent and falls back to
  terracotta. Status colours are used only for labels and badges.

| Token | Value | Use |
|---|---|---|
| window bg | `#faf7f2` | main content |
| sidebar bg | `#f1ece4` | sidebar, secondary panes `#f5f1ea` |
| card bg | `#fffdf9` | boxed lists, cards |
| border | `#e5ddd1` | separators, card outlines |
| text / dim text | `#2b2520` / `#6b6158` | |
| accent | `#b5541f` | suggested actions, selection, photo markers |
| accent subtle | `#f6e3d6` on `#8a3d12` | banners, counts |
| success | `#e4eedd` on `#355c31` | Exact, In Immich |
| info | `#dcebea` on `#265457` | Interpolated, Edited |
| warning | `#f8ecd0` on `#6b4700` | No Location, retrying |
| error | `#f8e0dc` on `#8f2a25` | Unmatched, failed |
| track | `#2f6f73` | GPS tracks on maps |

Implement these as a small app stylesheet over libadwaita's named colours, not hard-coded per widget, so dark mode
can be added by defining the same names for the dark variant.

### Screens

| # | Screen | Kind | What it does |
|---|---|---|---|
| 1 | Welcome | window | Server address and API key with connection test, then the first source. Shown until there are both, but not for a missing source once something was imported |
| 2 | Card connected | window state | Card appears in the sidebar with a spinner; header shows scan progress; files fill in; toast with "Import"; import disabled until the scan finishes |
| 3 | Library | window | Thumbnail grid with status labels and filters; details panel; banner when photos have no location |
| 4 | Shift time | dialog over Library | Shift by h/m/s or by typing one photo's correct time, or set time zone; first/last photo preview; remember offset per camera |
| 5 | Geotag | page over Library | Opened from the review or the details panel, with a back button. Tracks, camera clock settings, per-photo match result; map with track and draggable markers |
| 6 | Review changes | dialog over Geotag | Summary counts, paired-JPG option, before → after per file; the only path to writing files |
| 7, 13, 14 | Job details | dialog | Opened from a job's row in the sidebar: overall progress, active files, failures with retry; cancel, and pause for uploads |
| 8 | Preferences | dialog | Tabs: General (server, uploads), Geotagging, Cameras |
| 9 | Viewer: map and charts | page over Library or a source | Video, map, speed/altitude/g-force charts on one playhead; stats; export; use as geotag source |
| 10–12, 15, 16, 21–23 | Source | window | The files of one source as a list, with filters, details and "Import n"; while importing, when done, when nothing is new, and when it isn't connected |
| 17–20 | Library states | window | The review after an import, while uploading, before the first import, and a filter without matches |
| 24–26 | Viewer | page over Library or a source | Photos and videos, opened from the details panel; slow motion |
| 27, 28 | Locations | window, dialog | The review after geotagging, and the question before uploading photos without a location |

### Naming

**Picha**, from the Swahili for "photo" or "picture": about photos rather than uploading, so it still fits if it
grows into a fuller client. Tagline: "Picha — a desktop companion for Immich".

| Thing | Name |
|---|---|
| App ID | `dev.makalila.Picha` |
| Crates | `picha-desktop` (GUI), `picha-core`, `picha-cli`, `picha-telemetry` |
| Binaries | `picha` (command line; with no arguments it opens the GUI), `picha-desktop` (GUI; shown as "Picha" in menus) |
| XDG dirs | `~/.config/picha/`, `~/.local/share/picha/`, `~/.cache/picha/`, `~/.local/state/picha/` |

---

## How it behaves

What isn't obvious from the code, for each part.

### Servers and keys

- Servers are set up before use, like contexts in `kubectl`. Each has a name for people, which can change, and an ID for
  commands, which never does. There is always a default, so nobody with a single server has to think about it.
- **A key belongs to one server, and is never sent to another.** Keys are in the desktop's keyring, filed by ID, so a
  server can move to a new address and keep its key. `PICHA_IMMICH_API_KEY_<ID>` replaces the key of that server only,
  for machines without a keyring. A key is never saved as plain text, and redirects are not followed.

### Import

- A set of files that differ only in their extension is checked and copied before the next one is read. A file that was
  just checked is still in memory when it is copied, and cancelling keeps every set that is finished.
- Checksums are saved as they are worked out. A file with the same path, size and modified time isn't read again.
- `--dry-run` runs the same code as an import, so that it can't promise anything else.

### From a card to Immich

1. The next step is always the highlighted button at the top right: "Import n" on a source, "Review n" once that is
   done, "Add Locations" while any photo has none (D5), then "Upload n". With nothing to upload it is "Sync", as only a
   sync notices what was deleted from Immich.
2. A source opens at New, or at All when nothing is new. Files can be viewed there without importing them.
3. There is no page for jobs. A row at the foot of the sidebar shows each job, and opens a dialog with the details.
   A job that went well leaves only a toast. One with failures keeps its row until a retry works, a later job picks the
   files up, or it is dismissed. Rows don't outlive the app, but a failed file still counts as new.
4. Marks are only for what is done (Imported, In Immich), needs attention (No Location, or left out) or is special
   ("120 fps"). No mark means new. Files keep their place while a job marks them, until a filter is chosen again.
5. A page that is empty most of the time shouldn't exist.
6. Import and upload take everything new. Selected files can be uploaded alone from the details panel.
7. The library is one continuous grid with the newest first, by local time. One date above it follows the scrolling, as
   `GridView` has no headings.

### Filters in the library

- The buttons only say how far along a file is: All, New, Uploaded, and Left Out while there is any.
- Everything else is in one menu beside the date: the kind of file, and what the chosen button can be narrowed down to,
  such as New to those without a location. The menu's button says what is chosen, with a button to clear it.
- New ways to filter go in the menu, so that the page stays calm.

### Uploads

- 3 at once by default, and 1 to 10 in the preferences.
- There is no overall time limit. An upload fails if none of its file was read for a minute, or if there is no answer 5
  minutes after all of it was sent.
- It is tried again after 1, 4 and 15 seconds if the reason may pass. If it still fails and the server answers a small
  question, only that file has failed. Otherwise the whole sync stops.
- **Pause**: files already being sent finish, and no new ones start, as Immich can't resume half a file. The status says
  so ("Pausing after 3 files"). There is no button to cut them off, as the clear status is enough.
- **Closing the window while a job runs** asks whether to keep going, or to stop and quit. Uploads that are cut off are
  sent again next time. The other jobs finish the file they are at first.
- A notification comes only if Picha isn't the window in front.

### Viewer

- Clapper is the player, with controls of our own below it. "Open With…" covers whatever it can't do.
- A file has a list of what is special about it: slow motion, TimeWarp, time lapse, telemetry. These go by the file
  rather than the brand where possible.
- Slow motion starts at the speed that shows 30 frames a second, without sound. Other videos also have 2×, 4× and 8×.
- **"Save Frame"** makes a PNG in full resolution, with 16 bits for a video that has more than 8, as the aim is the best
  quality. It only works from a standstill, so that the frame is seen first. Saved frames stay in the library and are
  uploaded with the rest. They are the only files that Picha can move to the trash.
- **Times** are shown in the time of the place where a file was recorded. Without a location it is this computer's time
  zone, and without a time zone what the camera said. The dialogs that correct times show the camera's.

### Metadata

- Every change goes through "Review Changes", which is the only way to write to files. History is a page in the sidebar,
  as it isn't a setting.
- "Shift Time" takes a shift or the correct time of one photo. Correcting by a photo of a clock was dropped as too
  niche.
- A shift can be remembered by the camera's model, and is filled in the next time.
- A RAW file and its JPEG are changed together unless that is switched off.

### Geotagging

- Points match exactly within 10 seconds. Otherwise the place is worked out from the points before and after, if those
  are at most 2 minutes or 100 m apart. The distance rule is for loggers that hardly record while you stay in one place.
  It misplaces a trip away and back between two points, so the review shows how far the nearest point is.
- Photos that have a location keep it, unless they are placed by hand.
- The camera's clock can be corrected by seconds, or by clicking where a photo was taken on a track. A camera has a
  second offset for photos whose time Picha has already corrected, so that nothing is corrected twice.
- The time zone is found from the place, offline. "Check the Time Zone" is off at first, as the files don't tell two
  cases apart: a clock on local time with the wrong time zone, and a camera still set to another place.
- Tracks are read from their files each time, which is quick for daily ones.
- GoPro videos count as tracks too. Their own place and time come from their GPS, as the camera's clock can't be
  trusted. A video that had a fix at the start isn't offered, and its time can be corrected with "Location…".

### Telemetry

- The parser is our own, as GPMF is small and not compressed. Tests build their own files, as real clips would put real
  locations in the repository.
- A point is reliable with a 3D fix and a dilution of precision of at most 5. A track also leaves out points whose speed
  doesn't agree with the distance, and stretches under 10 s that are far faster, higher or lower than the longer ones.
- The player alone knows the position. The map and charts follow it, and can only ask it to seek.
- Chapters of a long recording open one by one in the viewer, as there is no real one to test a joined timeline with.

### Made videos

- The telemetry is only lines and text on top of the video, each with a thin dark edge. The speed is the key reading, at
  the bottom centre under an arc, with the distance to the left and the altitude to the right. The route is small, at
  the top left, and is left out if the camera stayed within 30 m.
- Without GPS, the arc fades and the readings show "–", other than the distance.
- The colours can differ between videos, to stand out from what is behind them.
- "Make Video…" is there for every video, and the dialog shows a frame of the result. The command line only adds the
  telemetry, at normal speed, and saves the copy where the user says, without recording it.

### Release

- The Flatpak can use the home folder and connected cards. Folders chosen through a portal were considered, but sources
  and the import folder are paths that Picha comes back to by itself.
- Importing when a card is inserted, watched folders and running in the background were left out, as they aren't needed.

---

## Architecture

```
crates/
├── core/         # everything but the window: import, sync, metadata, geotagging, thumbnails. No GTK widgets.
├── telemetry/    # reads GoPro telemetry. Stands alone.
├── cli/          # `picha`, the command line
└── desktop/      # `picha-desktop`, the Relm4 window
dev/              # the test server, and scripts to start afresh
packaging/        # Flatpak, icons, desktop file
```

- `telemetry` knows nothing about the others, and `core` uses it. `desktop` and `cli` use both.
- `desktop` knows nothing about HTTP or SQL. It calls `core`, and turns the events it gets back into Relm4 messages. The
  command line prints the same events, which is the main proof that the layering works.
- Each component in `desktop` has a file of its own, and its message types are enums called `Input`, `Output` and
  `CommandOutput`, even with a single variant. A type it doesn't use is `()`. `Init` can be any type.
- exiftool is the only **actor**: a task that owns the long-running process and serves requests from a channel, like a
  goroutine that owns state. Callers hold a handle that is cheap to clone.
- Sync and import are functions that report events and can be cancelled. Neither owns long-lived state.
- `rusqlite` blocks, and a database isn't `Sync`, so a job owns its own connection and never holds a transaction across
  an `.await`.
- `core` has typed errors with `thiserror`. The programs use `anyhow` to add context.

Settings are in `config.toml`, described in `core/src/config.rs`. It holds only what makes sense on any computer. The
folders to import from differ between computers, so they are in the database.

### Rules for the code

- `cargo fmt`, `cargo clippy --workspace --all-targets -- -D warnings` and the tests pass before a commit.
- No `unwrap()` or `expect()` in library code, except for genuine invariants, with a message saying why.
- An error that the user can see is never a panic or a frozen window.

---

## Data

The tables are in `core/src/migrations`, one file for each step, with a comment for each table. A released step never
changes. There is no table of what is in the import folder: the folder is read, and the other tables say what is known
about a file by its checksum, or by its path, size and modified time.

Times are stored in one of three ways:

- **A moment**, such as when a file was imported: text in ISO 8601, in UTC and whole seconds, as `2026-12-26T10:15:30Z`.
  Rust always supplies it, as `CURRENT_TIMESTAMP` has another format.
- **What a camera's clock said**: the same without the `Z`, as the time zone isn't known.
- **A file's modified time**: an integer, in nanoseconds. It is only compared, to notice changes.

---

## Immich API

The key goes in the `x-api-key` header. Endpoints change between releases, so check them against the test server's
`/api/spec.json`. Picha uses:

| Purpose | Endpoint |
|---|---|
| Check the key, and whose it is | `GET /api/users/me` |
| Ask which files Immich has | `POST /api/assets/bulk-upload-check` |
| List what was taken in a period | `POST /api/search/metadata`, 1,000 a page; needs `asset.read` |
| Upload | `POST /api/assets`, multipart |

The permissions a key needs are in the [`README`](README.md#connect-to-immich).

---

## Testing

- Logic is kept out of widgets, so that it can be tested without a window.
- `wiremock` stands in for Immich. Tests against the test server are ignored by default, and read their address and key
  from `dev/.env.test`. The command is in `crates/core/tests/immich_server.rs`.
- The telemetry reader has fuzzers in `crates/telemetry/fuzz`.
- Tests never touch real photos and videos, only copies.

---

## Roadmap

Roughly in this order, without dates or promises.

**Next**

- Speeding up a video before it is uploaded, and adding copies with telemetry to the library
- Showing which files belong together, such as the parts of a long GoPro recording

**Later**

- A Flatpak that updates by itself

**Further ahead**

- Browsing what is on the server: a timeline, albums and search
- Downloads, with a cache for when there is no connection
- Replacing a photo in Immich that was corrected after its upload

---

## Reference material

- *The Rust Programming Language*: doc.rust-lang.org/book
- *Asynchronous Programming in Rust* and the Tokio tutorial: tokio.rs/tokio/tutorial
- *GUI development with Rust and GTK 4*: gtk-rs.org/gtk4-rs/stable/latest/book
- Relm4 book: relm4.org/book/stable, and the `examples/` folder in the Relm4 repository
- GNOME HIG and libadwaita: developer.gnome.org/hig, gnome.pages.gitlab.gnome.org/libadwaita
- Immich API: immich.app/docs/api, and the official CLI (`cli/` in the Immich repository)
- ExifTool: exiftool.org, especially `-stay_open`, GPS tags and QuickTime tags
- KGeoTag: invent.kde.org/graphics/kgeotag, for matching and offsets
- GoPro GPMF: github.com/gopro/gpmf-parser, and github.com/AdrianEddy/telemetry-parser as a cross-check
