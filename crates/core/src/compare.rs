//! Finding out which files of a source are in Immich already, although Picha didn't upload them.
//!
//! Immich only recognises a file with exactly the same contents, so not one that was changed before its upload, such as
//! by adding a location. The name and the time that the camera gave it usually stay the same, so those are compared.

use std::{
    collections::HashMap,
    path::Path,
    time::{Duration, Instant},
};

use jiff::{Timestamp, ToSpan, civil::DateTime, tz::Offset};
use tokio::time::sleep;

use crate::{
    immich::{Asset, Client, ImmichError},
    local_time::Recorded,
    scan::MediaFile,
    sync::RETRY_DELAYS,
};

/// How many seconds two times can be apart. Some videos by a GoPro have two times that are a second apart, and Immich may
/// go by the other one.
const TOLERANCE: u64 = 2;

/// How long to keep asking a server that can't be reached.
const LONGEST_OUTAGE: Duration = Duration::from_secs(20);

/// A file that is in Immich, probably with other contents.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Match {
    pub file: MediaFile,
    /// What Immich calls it.
    pub asset_id: String,
}

/// Which files of a source are in Immich.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Comparison {
    pub in_immich: Vec<Match>,
    /// How many of those are in its bin.
    pub in_bin: usize,
    /// Not in Immich, although something taken at the same time or later is. The user probably chose not to keep them.
    pub passed_over: Vec<MediaFile>,
    /// The rest, including files that don't say when they were taken.
    pub new: Vec<MediaFile>,
}

/// Looks up `files` in Immich, given what each records about when it was taken. If the server can't be reached, tries
/// again for about 20 seconds.
///
/// # Errors
///
/// Returns an error if the server can't be reached, or if the API key may not read assets.
pub async fn compare(
    client: &Client,
    files: Vec<(MediaFile, Recorded)>,
) -> Result<Comparison, ImmichError> {
    compare_with_retries(client, files, &RETRY_DELAYS).await
}

async fn compare_with_retries(
    client: &Client,
    files: Vec<(MediaFile, Recorded)>,
    retry_delays: &[Duration],
) -> Result<Comparison, ImmichError> {
    let taken = || files.iter().filter_map(|(_, recorded)| recorded.taken);
    let (Some(first), Some(last)) = (taken().min(), taken().max()) else {
        return Ok(sort(files, &[]));
    };
    // The times are by the camera's clock, and the server goes by UTC.
    let utc = |time: DateTime| Offset::UTC.to_timestamp(time);
    let after = first.saturating_sub(1.day());
    let before = last.saturating_add(1.day());
    let (Ok(after), Ok(before)) = (utc(after), utc(before)) else {
        return Ok(sort(files, &[]));
    };
    let start = Instant::now();
    let mut retry_delays = retry_delays.iter();
    loop {
        let error = match client.find_taken_between(after, before).await {
            Ok(assets) => return Ok(sort(files, &assets)),
            Err(error) => error,
        };
        match retry_delays.next() {
            // Each attempt can take long as well, if nothing answers at all.
            Some(delay) if error.is_temporary() && start.elapsed() < LONGEST_OUTAGE => {
                sleep(*delay).await;
            }
            _ => return Err(error),
        }
    }
}

fn sort(files: Vec<(MediaFile, Recorded)>, assets: &[Asset]) -> Comparison {
    let mut by_name: HashMap<String, Vec<&Asset>> = HashMap::new();
    for asset in assets {
        let name = asset.name.to_lowercase();
        by_name.entry(name).or_default().push(asset);
    }
    let mut comparison = Comparison::default();
    let mut others = Vec::new();
    let mut last_match = None;
    for (file, recorded) in files {
        let matches: Vec<_> = by_name
            .get(&name(&file.path))
            .into_iter()
            .flatten()
            .filter(|asset| is_same_time(&recorded, asset))
            .collect();
        // One that isn't in the bin is better.
        let Some(asset) = matches.iter().min_by_key(|asset| asset.is_trashed) else {
            others.push((file, recorded.taken));
            continue;
        };
        last_match = last_match.max(recorded.taken);
        comparison.in_bin += usize::from(asset.is_trashed);
        let asset_id = asset.id.clone();
        comparison.in_immich.push(Match { file, asset_id });
    }
    for (file, taken) in others {
        if taken.is_some() && taken <= last_match {
            comparison.passed_over.push(file);
        } else {
            comparison.new.push(file);
        }
    }
    comparison
}

fn name(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().to_lowercase()
}

/// Whether both were taken at the same time.
///
/// Immich's local time is what the camera's clock said, except for a video with a location. There it takes the camera's
/// time as UTC, unless the video says otherwise, and works out the local time from that.
fn is_same_time(recorded: &Recorded, asset: &Asset) -> bool {
    let Some(taken) = recorded.taken else {
        return false;
    };
    let utc = Offset::UTC.to_timestamp(taken).ok();
    let moment = recorded
        .offset
        .and_then(|offset| offset.to_timestamp(taken).ok());
    let is_close = |a: Option<Timestamp>, b: Timestamp| {
        a.is_some_and(|a| a.as_second().abs_diff(b.as_second()) <= TOLERANCE)
    };
    is_close(utc, asset.local) || is_close(utc, asset.created) || is_close(moment, asset.created)
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use serde_json::json;
    use wiremock::{Mock, MockServer, ResponseTemplate, matchers::any};

    use super::*;
    use crate::media::MediaKind;

    fn file(name: &str, taken: &str) -> (MediaFile, Recorded) {
        let file = MediaFile {
            path: Path::new("/card/DCIM").join(name),
            kind: MediaKind::Photo,
            size: 1,
            modified: UNIX_EPOCH,
        };
        let recorded = Recorded {
            taken: taken.parse().ok(),
            ..Recorded::default()
        };
        (file, recorded)
    }

    fn asset(name: &str, local: &str, created: &str) -> Asset {
        Asset {
            id: format!("asset {name}"),
            name: name.to_owned(),
            local: local.parse().unwrap(),
            created: created.parse().unwrap(),
            is_trashed: false,
        }
    }

    fn names(files: &[MediaFile]) -> Vec<String> {
        files.iter().map(|file| name(&file.path)).collect()
    }

    /// Compares one file, with two new attempts, against a server that fails this often at first.
    async fn compare_after(failures: u64, status: u16) -> Result<Comparison, ImmichError> {
        let server = MockServer::start().await;
        Mock::given(any())
            .respond_with(ResponseTemplate::new(status))
            .up_to_n_times(failures)
            .mount(&server)
            .await;
        let reply = json!({ "assets": { "items": [], "nextPage": null } });
        Mock::given(any())
            .respond_with(ResponseTemplate::new(200).set_body_json(reply))
            .mount(&server)
            .await;
        let client = Client::new(&server.uri().parse().unwrap(), "key").unwrap();
        let files = vec![file("a.jpg", "2026-10-11T09:00:00")];
        compare_with_retries(&client, files, &[Duration::from_millis(1); 2]).await
    }

    #[tokio::test]
    async fn asks_again_if_the_server_is_away_for_a_moment() {
        let comparison = compare_after(2, 503).await.unwrap();
        assert_eq!(comparison.new.len(), 1);
        let error = compare_after(3, 503).await.unwrap_err();
        assert!(matches!(error, ImmichError::NotReady));
        // A key that isn't accepted won't be a moment later either.
        let error = compare_after(1, 401).await.unwrap_err();
        assert!(matches!(error, ImmichError::Unauthorised));
    }

    #[test]
    fn sorts_files_by_whether_they_are_in_immich() {
        let files = vec![
            file("a.jpg", "2026-10-11T09:00:00"),
            file("b.jpg", "2026-10-11T09:01:00"),
            file("c.jpg", "2026-10-11T09:02:00"),
            // The raw half of a pair.
            file("c.raf", "2026-10-11T09:02:00"),
            file("d.jpg", "2026-10-11T09:03:00"),
            file("e.jpg", ""),
        ];
        let trashed = Asset {
            is_trashed: true,
            ..asset("a.jpg", "2026-10-11T09:00:00Z", "2026-10-11T06:00:00Z")
        };
        let assets = [
            trashed,
            asset(
                "C.JPG",
                "2026-10-11T09:02:00.87Z",
                "2026-10-11T06:02:00.87Z",
            ),
            // Another photo, from when the camera's numbers had come round to the same one.
            asset("d.jpg", "2026-10-10T12:00:00Z", "2026-10-10T09:00:00Z"),
        ];
        let comparison = sort(files, &assets);
        let ids: Vec<_> = comparison
            .in_immich
            .iter()
            .map(|one| &one.asset_id)
            .collect();
        assert_eq!(ids, ["asset a.jpg", "asset C.JPG"]);
        assert_eq!(comparison.in_bin, 1);
        assert_eq!(names(&comparison.passed_over), ["b.jpg", "c.raf"]);
        assert_eq!(names(&comparison.new), ["d.jpg", "e.jpg"]);
    }

    #[test]
    fn nothing_is_passed_over_without_a_match() {
        let comparison = sort(vec![file("a.jpg", "2026-10-11T09:00:00")], &[]);
        assert_eq!(names(&comparison.new), ["a.jpg"]);
        assert!(comparison.passed_over.is_empty());
    }

    /// The times are what Immich 4.0.1 made of such videos, with a location in Tokyo.
    #[test]
    fn recognises_a_video_that_was_given_a_location() {
        let (_, mut recorded) = file("a.mp4", "2026-10-11T23:42:17");
        let from_utc = asset("a.mp4", "2026-10-12T08:42:17Z", "2026-10-11T23:42:17Z");
        let from_offset = asset("a.mp4", "2026-10-12T05:42:17Z", "2026-10-11T20:42:17Z");
        assert!(is_same_time(&recorded, &from_utc));
        assert!(!is_same_time(&recorded, &from_offset));
        recorded.offset = Offset::from_seconds(3 * 3600).ok();
        assert!(is_same_time(&recorded, &from_offset));
        let (_, second_earlier) = file("a.mp4", "2026-10-11T23:42:16");
        assert!(is_same_time(&second_earlier, &from_utc));
    }
}
