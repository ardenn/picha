---
title: Upload
description: Send new photos and videos to Immich.
---

**Upload** in the library sends everything that Immich doesn't have yet. To send only some files, select them and use
the upload button in their details.

If photos have no location, Picha asks first, as it can't add one afterwards. You can add locations, upload only the
others, or upload everything anyway.

## While it uploads

A row at the bottom of the sidebar shows the progress. Click it for the details.

- **Pause** finishes the files that are being sent, and starts no new ones.
- A file that fails is tried again by itself a few times. **Retry** is there if it still doesn't work.
- If the server goes away, Picha waits for it and asks again every 15 seconds, for up to 10 minutes. **Try Now** asks
  at once.
- If you close the window, Picha asks whether to keep going. Files that were cut off are sent again next time.

Three files are sent at once. You can change that to between 1 and 10 in the preferences.

## Leave files out yourself

Select files in the library and press **Leave Out of Uploads**. They stay in the library, but aren't uploaded with the
rest. **Include in Uploads** undoes that.

## What Picha leaves out

These files are under **Left Out** in the library, with the reason for each:

| Reason | To upload it anyway |
|---|---|
| You left it out | **Include in Uploads** |
| It matches one that is in Immich | **Not the Same Photo** |
| You probably passed over it | **Include in Uploads** |
| You deleted it from Immich | **Upload … Again** |
| Another program changed it after its upload | **Upload … as a Second Copy** |

## What Picha never does

It never changes, downloads or deletes anything in Immich. If you delete a photo there, Picha doesn't upload it again
unless you ask for it.
