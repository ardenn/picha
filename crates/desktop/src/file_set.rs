//! The files that a page shows, which of them are done, and which of them the filter lets through.
//!
//! What counts as done is up to the page: imported for a source, and uploaded for the library.

use std::{
    cell::Cell,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use picha_core::scan::MediaFile;
use relm4::binding::{BoolBinding, StringBinding};

/// Which files a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    New,
    /// New photos without a location. Only the library has this one.
    NoLocation,
    Done,
}

impl Filter {
    /// The name of its button.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::New => "new",
            Self::NoLocation => "no-location",
            Self::Done => "done",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::All, Self::New, Self::NoLocation, Self::Done]
            .into_iter()
            .find(|filter| filter.name() == name)
    }

    fn shows(self, is_done: bool, is_unlocated: bool) -> bool {
        match self {
            Self::All => true,
            Self::New => !is_done,
            Self::NoLocation => is_unlocated,
            Self::Done => is_done,
        }
    }
}

/// What is known about a file. Changing a value also changes its row or tile, as clones share the same ones.
#[derive(Debug, Default, Clone)]
pub struct Marks {
    pub is_done: BoolBinding,
    /// Whether it is a new photo without a location.
    pub is_unlocated: BoolBinding,
    /// What stands out about a video, or nothing.
    pub label: StringBinding,
}

/// A file to show.
#[derive(Debug)]
pub struct Listed {
    pub file: MediaFile,
    pub is_done: bool,
    /// Whether it is a photo without a location. That no longer matters once it is done.
    pub is_unlocated: bool,
}

pub struct FileSet {
    files: Vec<MediaFile>,
    marks: HashMap<PathBuf, Marks>,
    /// How many files aren't done.
    new: usize,
    /// How many of those are photos without a location.
    unlocated: usize,
    /// Shared with the function that GTK calls for each file, to ask whether to show it.
    filter: Rc<Cell<Filter>>,
}

impl FileSet {
    pub fn new() -> Self {
        Self {
            files: Vec::new(),
            marks: HashMap::new(),
            new: 0,
            unlocated: 0,
            filter: Rc::new(Cell::new(Filter::All)),
        }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// How many files aren't done.
    pub fn new_files(&self) -> usize {
        self.new
    }

    /// How many new photos have no location.
    pub fn unlocated_files(&self) -> usize {
        self.unlocated
    }

    pub fn filter(&self) -> Filter {
        self.filter.get()
    }

    /// GTK can't tell when this changes, so the list has to be told to ask about its items again.
    pub fn set_filter(&self, filter: Filter) {
        self.filter.set(filter);
    }

    /// A function that says whether the filter lets a file through, given what is known about it.
    pub fn predicate(&self) -> impl Fn(&Marks) -> bool + 'static {
        let filter = Rc::clone(&self.filter);
        move |marks| {
            filter
                .get()
                .shows(marks.is_done.value(), marks.is_unlocated.value())
        }
    }

    /// Takes in new files. Returns `false` if they are the same files as before, as the rows or tiles can then stay.
    pub fn replace(&mut self, listed: impl IntoIterator<Item = Listed>) -> bool {
        let mut files = Vec::new();
        let mut marks = HashMap::new();
        self.new = 0;
        self.unlocated = 0;
        for listed in listed {
            let is_unlocated = listed.is_unlocated && !listed.is_done;
            // What is on screen follows the marks it already has, so those are kept.
            let kept: Marks = self.marks.remove(&listed.file.path).unwrap_or_default();
            kept.is_done.set_value(listed.is_done);
            kept.is_unlocated.set_value(is_unlocated);
            marks.insert(listed.file.path.clone(), kept);
            self.new += usize::from(!listed.is_done);
            self.unlocated += usize::from(is_unlocated);
            files.push(listed.file);
        }
        self.marks = marks;
        let has_changed = self.files != files;
        self.files = files;
        has_changed
    }

    /// The files in order, each with its marks to follow.
    pub fn iter(&self) -> impl Iterator<Item = (&MediaFile, &Marks)> {
        self.files
            .iter()
            .map(|file| (file, &self.marks[&file.path]))
    }

    /// Says what stands out about a video.
    pub fn set_label(&self, path: &Path, label: String) {
        if let Some(marks) = self.marks.get(path) {
            marks.label.set_value(label);
        }
    }

    /// Labels a file as done. It keeps its place until a filter is chosen.
    pub fn mark_done(&mut self, path: &Path) {
        if let Some(marks) = self.marks.get(path)
            && !marks.is_done.value()
        {
            marks.is_done.set_value(true);
            self.new -= 1;
            if marks.is_unlocated.value() {
                marks.is_unlocated.set_value(false);
                self.unlocated -= 1;
            }
        }
    }

    /// Labels a photo as having no location, unless it is done.
    pub fn mark_unlocated(&mut self, path: &Path) {
        if let Some(marks) = self.marks.get(path)
            && !marks.is_done.value()
            && !marks.is_unlocated.value()
        {
            marks.is_unlocated.set_value(true);
            self.unlocated += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::UNIX_EPOCH;

    use picha_core::media::MediaKind;

    use super::*;

    fn file(name: &str) -> MediaFile {
        MediaFile {
            path: name.into(),
            kind: MediaKind::Photo,
            size: 1,
            modified: UNIX_EPOCH,
        }
    }

    fn listed(name: &str, is_done: bool) -> Listed {
        Listed {
            file: file(name),
            is_done,
            is_unlocated: false,
        }
    }

    #[test]
    fn shows_the_files_that_match() {
        let shows = |filter: Filter| (filter.shows(false, false), filter.shows(true, false));
        assert_eq!(shows(Filter::All), (true, true));
        assert_eq!(shows(Filter::New), (true, false));
        assert_eq!(shows(Filter::Done), (false, true));
        assert_eq!(shows(Filter::NoLocation), (false, false));
        assert!(Filter::NoLocation.shows(false, true));
    }

    #[test]
    fn finds_a_filter_by_its_name() {
        for filter in [Filter::All, Filter::New, Filter::NoLocation, Filter::Done] {
            assert_eq!(Filter::from_name(filter.name()), Some(filter));
        }
        assert_eq!(Filter::from_name("other"), None);
    }

    #[test]
    fn counts_each_new_file_once() {
        let mut set = FileSet::new();
        assert!(set.replace([listed("a", false), listed("b", false), listed("c", true)]));
        assert_eq!((set.len(), set.new_files()), (3, 2));
        for path in ["a", "a", "c", "unknown"] {
            set.mark_done(Path::new(path));
        }
        assert_eq!(set.new_files(), 1);
    }

    #[test]
    fn keeps_the_values_that_are_followed() {
        let mut set = FileSet::new();
        set.replace([listed("a", false)]);
        let followed = set.iter().next().unwrap().1.is_done.clone();
        assert!(!set.replace([listed("a", true)]));
        assert!(followed.value());
        assert!(set.replace([listed("a", true), listed("b", false)]));
        assert_eq!(set.new_files(), 1);
    }

    #[test]
    fn the_predicate_follows_the_filter() {
        let set = FileSet::new();
        let shows = set.predicate();
        let done = Marks::default();
        done.is_done.set_value(true);
        assert!(shows(&done));
        set.set_filter(Filter::New);
        assert!(!shows(&done));
    }

    #[test]
    fn counts_photos_without_a_location_until_they_are_done() {
        let mut set = FileSet::new();
        set.replace([
            listed("a", false),
            listed("done", true),
            Listed {
                is_unlocated: true,
                ..listed("b", false)
            },
        ]);
        assert_eq!(set.unlocated_files(), 1);
        for path in ["a", "a", "done"] {
            set.mark_unlocated(Path::new(path));
        }
        assert_eq!(set.unlocated_files(), 2);
        set.mark_done(Path::new("b"));
        assert_eq!(set.unlocated_files(), 1);
    }
}
