---
title: Import
description: Copy only what is new from cards and folders.
---

Everything goes through one **import folder**, which is `~/Pictures/Picha` unless you choose another in the
preferences. Only the files there are changed and uploaded.

1. Choose a source in the sidebar, or add one with **Add Source…**.
2. Look at what is new. You can open photos and videos there without importing them.
3. Press **Import**. When it is done, **Review** leads to the new files in your library.

## Where files go

Copies go in a folder with the date of the import, and keep the folders they had on the card. If a name is taken by
another file, a number is added. A RAW file, its JPEG and its sidecar stay together.

- **From a card or another disk**, files are copied, and each copy is checked against the original. The card is never
  changed.
- **From a folder on the same disk**, files are linked, so that they take no extra space.

:::caution
A linked file is one file with two names. If you correct its time or location in Picha, the original gets the change
too.
:::

## What counts as new

Picha recognises files by their contents. It remembers everything it has imported, even if you delete the file from the
import folder later.

## Photos that are in Immich already

If you uploaded photos some other way before, Picha looks for them by name and time before it copies anything. If it
finds any, it asks what to do:

- **Already in Immich:** they count as imported and aren't copied, unless you turn on **Import Them Too**.
- **Probably passed over:** they aren't in Immich, but later photos are. They are imported and **left out of uploads**,
  unless you turn that off.

**Compare with Immich…**, in the menu beside **Import**, always shows this. Photos that were renamed or whose time was
corrected look new, as Picha goes by the name and time.

## Kinds of files

| Kind | Extensions |
|---|---|
| Photos | `jpg`, `jpeg`, `png`, `heic`, `heif`, `webp` |
| RAW photos | `cr2`, `cr3`, `nef`, `arw`, `raf`, `orf`, `rw2`, `dng` |
| Videos | `mp4`, `mov` |
| Sidecars | `xmp`, together with their photo or video |

Picha has mostly been used with JPEG and MP4. Try corrections to RAW and HEIC files on a few copies first.
