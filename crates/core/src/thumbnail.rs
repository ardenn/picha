//! Small versions of photos, saved so that each is only made once.

use std::{
    fs,
    io::{self, BufWriter, Write},
    path::{Path, PathBuf},
};

use directories::ProjectDirs;
use image::{DynamicImage, ImageDecoder, ImageError, ImageReader, codecs::jpeg::JpegEncoder};
use tempfile::NamedTempFile;

use crate::{
    database::{Database, DatabaseError},
    hash::{Checksum, hash_file},
    scan::MediaFile,
};

/// The longest side of a thumbnail, in pixels. Enough to show a whole photo up to 256 pixels wide or high on a screen
/// that doubles everything, but not to fill a square of that size.
const MAX_SIDE: u32 = 512;
/// Out of 100.
const JPEG_QUALITY: u8 = 80;

/// Why a photo has no thumbnail.
#[derive(Debug, thiserror::Error)]
pub enum ThumbnailError {
    #[error("could not open {}", path.display())]
    Open { path: PathBuf, source: io::Error },
    /// The file is damaged, or of a type that isn't supported, such as HEIC.
    #[error("could not read {} as an image", path.display())]
    Decode { path: PathBuf, source: ImageError },
    #[error("could not save a thumbnail in {}", folder.display())]
    Save { folder: PathBuf, source: io::Error },
    #[error(transparent)]
    Database(#[from] DatabaseError),
}

/// Where thumbnails are kept, usually `~/.cache/picha/thumbs`. `None` if the user has no home folder.
#[must_use]
pub fn default_folder() -> Option<PathBuf> {
    let folders = ProjectDirs::from("dev", "makalila", "picha")?;
    Some(folders.cache_dir().join("thumbs"))
}

/// Returns the path of a thumbnail of `photo`, a JPEG in `folder`. It is made first if it isn't there.
///
/// It is named after `checksum`, which has to be that of the photo, so a photo that is moved or copied keeps its
/// thumbnail.
///
/// Making one takes a fraction of a second and about 100 MB of memory for a large photo, so this must not run on a
/// thread that has to stay responsive, nor on too many at once.
///
/// # Errors
///
/// Returns an error if the photo can't be read, or if the thumbnail can't be saved.
pub fn thumbnail(
    photo: &Path,
    checksum: &Checksum,
    folder: &Path,
) -> Result<PathBuf, ThumbnailError> {
    let saved = folder.join(format!("{checksum}.jpg"));
    if saved.is_file() {
        return Ok(saved);
    }
    let small = shrink(photo)?;
    save(&small, folder, &saved).map_err(|source| ThumbnailError::Save {
        folder: folder.to_owned(),
        source,
    })?;
    Ok(saved)
}

/// Returns the path of a thumbnail of a photo in `import_folder`, as [`thumbnail`] does.
///
/// The photo's checksum is saved, so that a photo that still looks the same isn't read again to find its thumbnail.
///
/// # Errors
///
/// Returns an error if the photo can't be read, if the thumbnail can't be saved, or if the database can't be used.
pub fn for_file(
    database: &Database,
    import_folder: &Path,
    file: &MediaFile,
    folder: &Path,
) -> Result<PathBuf, ThumbnailError> {
    let checksum = if let Some(checksum) = database.saved_checksum(import_folder, file)? {
        checksum
    } else {
        let checksum = hash_file(&file.path).map_err(|source| ThumbnailError::Open {
            path: file.path.clone(),
            source,
        })?;
        database.save_checksum(import_folder, file, &checksum)?;
        checksum
    };
    thumbnail(&file.path, &checksum, folder)
}

fn shrink(photo: &Path) -> Result<DynamicImage, ThumbnailError> {
    let open_error = |source| ThumbnailError::Open {
        path: photo.to_owned(),
        source,
    };
    let decode_error = |source| ThumbnailError::Decode {
        path: photo.to_owned(),
        source,
    };
    let mut decoder = ImageReader::open(photo)
        .map_err(open_error)?
        // Goes by the contents, as files sometimes have the wrong extension.
        .with_guessed_format()
        .map_err(open_error)?
        .into_decoder()
        .map_err(decode_error)?;
    // Cameras store photos the way the sensor was held, with a note of how to turn them.
    let orientation = decoder.orientation().map_err(decode_error)?;
    let mut image = DynamicImage::from_decoder(decoder).map_err(decode_error)?;
    // Would also enlarge a smaller one.
    if image.width().max(image.height()) > MAX_SIDE {
        image = image.thumbnail(MAX_SIDE, MAX_SIDE);
    }
    image.apply_orientation(orientation);
    Ok(image)
}

/// Writes under a temporary name first, so that an unfinished thumbnail is never taken for a finished one.
fn save(image: &DynamicImage, folder: &Path, path: &Path) -> io::Result<()> {
    fs::create_dir_all(folder)?;
    let file = NamedTempFile::new_in(folder)?;
    let mut writer = BufWriter::new(&file);
    // JPEG has no transparency.
    image
        .to_rgb8()
        .write_with_encoder(JpegEncoder::new_with_quality(&mut writer, JPEG_QUALITY))
        .map_err(io::Error::other)?;
    writer.flush()?;
    drop(writer);
    file.persist(path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use image::{ImageEncoder, Rgb, RgbImage};
    use tempfile::TempDir;

    use super::*;
    use crate::scan::scan;

    const RED: Rgb<u8> = Rgb([255, 0, 0]);
    const BLUE: Rgb<u8> = Rgb([0, 0, 255]);

    /// An EXIF block that only says the image has to be turned a quarter clockwise.
    const TURN_CLOCKWISE: [u8; 26] = [
        b'M', b'M', 0, 42, 0, 0, 0, 8, // Header: big-endian, with the list of tags at byte 8.
        0, 1, // One tag:
        0x01, 0x12, 0, 3, 0, 0, 0, 1, 0, 6, 0,
        0, // Orientation, a single short, with the value 6.
        0, 0, 0, 0, // No more lists.
    ];

    struct Setup {
        root: TempDir,
    }

    impl Setup {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().unwrap(),
            }
        }

        fn thumbs(&self) -> PathBuf {
            self.root.path().join("cache/thumbs")
        }

        /// Saves a photo whose left half is red and right half is blue.
        fn photo(&self, width: u32, height: u32, exif: Option<&[u8]>) -> PathBuf {
            let path = self.root.path().join("photo.jpg");
            let image =
                RgbImage::from_fn(width, height, |x, _| if x < width / 2 { RED } else { BLUE });
            let mut encoder = JpegEncoder::new(fs::File::create(&path).unwrap());
            if let Some(exif) = exif {
                encoder.set_exif_metadata(exif.to_vec()).unwrap();
            }
            image.write_with_encoder(encoder).unwrap();
            path
        }

        fn thumbnail(&self, photo: &Path) -> Result<PathBuf, ThumbnailError> {
            thumbnail(photo, &hash_file(photo).unwrap(), &self.thumbs())
        }
    }

    fn is_mostly(pixel: Rgb<u8>, expected: Rgb<u8>) -> bool {
        // JPEG changes colours slightly.
        pixel
            .0
            .iter()
            .zip(expected.0)
            .all(|(a, b)| a.abs_diff(b) < 30)
    }

    #[test]
    fn shrinks_a_large_photo() {
        let setup = Setup::new();
        let path = setup.thumbnail(&setup.photo(1500, 1000, None)).unwrap();
        let small = image::open(path).unwrap();
        assert_eq!((small.width(), small.height()), (512, 341));
    }

    #[test]
    fn does_not_enlarge_a_small_photo() {
        let setup = Setup::new();
        let path = setup.thumbnail(&setup.photo(60, 40, None)).unwrap();
        let small = image::open(path).unwrap();
        assert_eq!((small.width(), small.height()), (60, 40));
    }

    #[test]
    fn turns_a_photo_the_right_way_up() {
        let setup = Setup::new();
        let photo = setup.photo(1500, 1000, Some(&TURN_CLOCKWISE));
        let small = image::open(setup.thumbnail(&photo).unwrap())
            .unwrap()
            .to_rgb8();
        assert_eq!((small.width(), small.height()), (341, 512));
        // What was on the left is now at the top.
        assert!(is_mostly(*small.get_pixel(170, 20), RED));
        assert!(is_mostly(*small.get_pixel(170, 490), BLUE));
    }

    #[test]
    fn makes_each_thumbnail_once() {
        let setup = Setup::new();
        let photo = setup.photo(60, 40, None);
        let checksum = hash_file(&photo).unwrap();
        let first = thumbnail(&photo, &checksum, &setup.thumbs()).unwrap();
        // It can't be made again without the photo.
        fs::remove_file(&photo).unwrap();
        assert_eq!(
            thumbnail(&photo, &checksum, &setup.thumbs()).unwrap(),
            first
        );
    }

    #[test]
    fn finds_a_thumbnail_without_reading_the_photo_again() {
        let setup = Setup::new();
        let database = Database::open(&setup.root.path().join("state.db")).unwrap();
        let photo = setup.photo(60, 40, None);
        let file = scan(setup.root.path()).next().unwrap().unwrap();
        let find = || for_file(&database, setup.root.path(), &file, &setup.thumbs());
        let first = find().unwrap();
        fs::remove_file(photo).unwrap();
        assert_eq!(find().unwrap(), first);
    }

    #[test]
    fn a_file_that_is_not_an_image_leaves_nothing_behind() {
        let setup = Setup::new();
        let photo = setup.root.path().join("a.jpg");
        fs::write(&photo, "not a photo").unwrap();
        let error = setup.thumbnail(&photo).unwrap_err();
        assert!(matches!(error, ThumbnailError::Decode { .. }), "{error}");
        assert!(!setup.thumbs().exists());
    }
}
