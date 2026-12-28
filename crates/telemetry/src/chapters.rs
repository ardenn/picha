//! Finding all files of a long recording, which a GoPro splits into chapters of a few gigabytes.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Lists the chapters of the recording this file is part of, in order, going by their names. It is only the file itself
/// if there are no others, or if it has another kind of name.
///
/// # Errors
///
/// Returns an error if the folder can't be read.
pub fn find_chapters(file: &Path) -> io::Result<Vec<PathBuf>> {
    let Some((_, recording)) = parse(file) else {
        return Ok(vec![file.to_owned()]);
    };
    // The parent of a bare file name is empty, which isn't a folder that can be read.
    let folder = match file.parent() {
        Some(parent) if parent != Path::new("") => parent,
        _ => Path::new("."),
    };
    let mut chapters = Vec::new();
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if let Some((chapter, other)) = parse(&path)
            && other == recording
        {
            chapters.push((chapter, path));
        }
    }
    chapters.sort();
    Ok(chapters.into_iter().map(|(_, path)| path).collect())
}

/// Splits a name such as `GX020123.MP4` into its chapter, `02`, and what all chapters share, `GX`, `0123` and `MP4`.
fn parse(file: &Path) -> Option<(String, [String; 3])> {
    let name = file.file_stem()?.to_str()?.to_uppercase();
    let extension = file.extension()?.to_str()?.to_uppercase();
    // `GH` is for H.264, `GX` for H.265, and `GL` for the small copies.
    let numbers = ["GH", "GX", "GL"]
        .iter()
        .find_map(|prefix| name.strip_prefix(prefix))?;
    if numbers.len() != 6 || !numbers.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let (chapter, number) = numbers.split_at(2);
    let shared = [name[..2].to_owned(), number.to_owned(), extension];
    Some((chapter.to_owned(), shared))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_chapters_of_one_recording() {
        let folder = tempfile::tempdir().unwrap();
        let names = [
            "GX020123.MP4",
            "GX010123.MP4",
            "GX030123.mp4",
            // Another recording, a small copy, a thumbnail, and other names.
            "GX010124.MP4",
            "GL010123.LRV",
            "GX010123.THM",
            "GX010123-1.MP4",
            "ride.mp4",
        ];
        for name in names {
            fs::write(folder.path().join(name), "").unwrap();
        }
        let find = |name: &str| -> Vec<String> {
            let chapters = find_chapters(&folder.path().join(name)).unwrap();
            let names = chapters.iter().map(|path| path.file_name().unwrap());
            names.map(|name| name.to_str().unwrap().into()).collect()
        };
        let all = ["GX010123.MP4", "GX020123.MP4", "GX030123.mp4"];
        assert_eq!(find("GX010123.MP4"), all);
        assert_eq!(find("GX020123.MP4"), all);
        assert_eq!(find("GX010124.MP4"), ["GX010124.MP4"]);
        assert_eq!(find("ride.mp4"), ["ride.mp4"]);
    }
}
