//! The files that a page shows, which of them are done, and which of them the filter lets through.
//!
//! What counts as done is up to the page: imported for a source, and uploaded for the library.

use std::{
    cell::Cell,
    cmp::Ordering,
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
};

use jiff::civil::DateTime;
use picha_core::{database::Withheld, local_time, scan::MediaFile};
use relm4::binding::{BoolBinding, StringBinding};

/// Which files a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    New,
    /// New photos without a location. Only the library has this one.
    NoLocation,
    Done,
    /// Files that aren't uploaded with the rest. Only the library has this one.
    LeftOut,
}

impl Filter {
    /// The name of its button.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::New => "new",
            Self::NoLocation => "no-location",
            Self::Done => "done",
            Self::LeftOut => "left-out",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [
            Self::All,
            Self::New,
            Self::NoLocation,
            Self::Done,
            Self::LeftOut,
        ]
        .into_iter()
        .find(|filter| filter.name() == name)
    }

    fn shows(self, is_done: bool, is_unlocated: bool, is_withheld: bool) -> bool {
        match self {
            Self::All => true,
            Self::New => !is_done && !is_withheld,
            Self::NoLocation => is_unlocated,
            Self::Done => is_done,
            Self::LeftOut => is_withheld,
        }
    }
}

/// What is known about a file. Changing a value also changes its row or tile, as clones share the same ones.
#[derive(Debug, Default, Clone)]
pub struct Marks {
    pub is_done: BoolBinding,
    /// Whether it is a new photo without a location.
    pub is_unlocated: BoolBinding,
    /// Why it isn't uploaded with the rest, in words, or nothing.
    pub withheld: StringBinding,
    /// What stands out about a video, or nothing.
    pub label: StringBinding,
    /// When it was taken, in local time. `None` if it isn't known, or not yet.
    pub taken: Rc<Cell<Option<DateTime>>>,
}

impl Marks {
    pub fn is_withheld(&self) -> bool {
        !self.withheld.value().is_empty()
    }
}

/// A file to show.
#[derive(Debug)]
pub struct Listed {
    pub file: MediaFile,
    pub is_done: bool,
    /// Whether it is a photo without a location. That no longer matters once it is done.
    pub is_unlocated: bool,
    /// Why it isn't uploaded with the rest, if there is a reason. Such a file is neither new nor done.
    pub withheld: Option<Withheld>,
    /// When it was taken, in local time, if that is known.
    pub taken: Option<DateTime>,
}

pub struct FileSet {
    files: Vec<MediaFile>,
    marks: HashMap<PathBuf, Marks>,
    /// How many files are new.
    new: usize,
    /// How many of those are photos without a location.
    unlocated: usize,
    /// How many files are withheld.
    withheld: usize,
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
            withheld: 0,
            filter: Rc::new(Cell::new(Filter::All)),
        }
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// How many files are neither done nor withheld.
    pub fn new_files(&self) -> usize {
        self.new
    }

    /// How many new photos have no location.
    pub fn unlocated_files(&self) -> usize {
        self.unlocated
    }

    /// How many files aren't uploaded with the rest.
    pub fn withheld_files(&self) -> usize {
        self.withheld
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
            filter.get().shows(
                marks.is_done.value(),
                marks.is_unlocated.value(),
                marks.is_withheld(),
            )
        }
    }

    /// Takes in new files. Returns `false` if they are the same files as before, as the rows or tiles can then stay.
    pub fn replace(&mut self, listed: impl IntoIterator<Item = Listed>) -> bool {
        let mut files = Vec::new();
        let mut marks = HashMap::new();
        self.new = 0;
        self.unlocated = 0;
        self.withheld = 0;
        for listed in listed {
            let is_new = !listed.is_done && listed.withheld.is_none();
            let is_unlocated = listed.is_unlocated && is_new;
            // What is on screen follows the marks it already has, so those are kept.
            let kept: Marks = self.marks.remove(&listed.file.path).unwrap_or_default();
            kept.is_done.set_value(listed.is_done);
            kept.is_unlocated.set_value(is_unlocated);
            kept.withheld
                .set_value(listed.withheld.map_or("", withheld_label));
            kept.taken.set(listed.taken);
            marks.insert(listed.file.path.clone(), kept);
            self.new += usize::from(is_new);
            self.withheld += usize::from(listed.withheld.is_some());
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

    /// Says when a file was taken. It keeps its place until [`sort`](Self::sort) is called.
    pub fn set_taken(&self, path: &Path, taken: DateTime) {
        if let Some(marks) = self.marks.get(path) {
            marks.taken.set(Some(taken));
        }
    }

    /// Puts the files in order again, newest first. Returns whether that moved any.
    pub fn sort(&mut self) -> bool {
        let marks = &self.marks;
        let order = |a: &MediaFile, b: &MediaFile| {
            let taken = |file: &MediaFile| marks[&file.path].taken.get();
            newest_first((a, taken(a)), (b, taken(b)))
        };
        let is_sorted = self.files.is_sorted_by(|a, b| order(a, b).is_le());
        if !is_sorted {
            self.files.sort_by(order);
        }
        !is_sorted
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
            if marks.is_withheld() {
                marks.withheld.set_value("");
                self.withheld -= 1;
            } else {
                self.new -= 1;
            }
            if marks.is_unlocated.value() {
                marks.is_unlocated.set_value(false);
                self.unlocated -= 1;
            }
        }
    }

    /// Labels a photo as having no location, unless it is done or withheld.
    pub fn mark_unlocated(&mut self, path: &Path) {
        if let Some(marks) = self.marks.get(path)
            && !marks.is_done.value()
            && !marks.is_withheld()
            && !marks.is_unlocated.value()
        {
            marks.is_unlocated.set_value(true);
            self.unlocated += 1;
        }
    }
}

fn withheld_label(withheld: Withheld) -> &'static str {
    match withheld {
        Withheld::Deleted => "Deleted from Immich",
        Withheld::Changed => "Changed after its upload",
        Withheld::PassedOver => "Not uploaded before",
    }
}

/// Says which of two files comes first, given when they were taken.
pub fn newest_first(
    a: (&MediaFile, Option<DateTime>),
    b: (&MediaFile, Option<DateTime>),
) -> Ordering {
    let time = |(file, taken): (&MediaFile, Option<DateTime>)| {
        taken.or_else(|| local_time::modified(file))
    };
    // Those within the same second go by when they were modified, which can be more exact, and then by name, which
    // cameras number.
    time(b)
        .cmp(&time(a))
        .then_with(|| b.0.modified.cmp(&a.0.modified))
        .then_with(|| b.0.path.cmp(&a.0.path))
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
            withheld: None,
            taken: None,
        }
    }

    #[test]
    fn sorts_by_when_files_were_taken() {
        let mut set = FileSet::new();
        set.replace(["c", "b", "a"].map(|name| listed(name, false)));
        assert!(!set.sort());
        let new_year = jiff::civil::date(2026, 1, 1);
        set.set_taken(Path::new("a"), new_year.at(12, 0, 0, 0));
        set.set_taken(Path::new("b"), new_year.at(9, 0, 0, 0));
        assert!(set.sort());
        let names: Vec<_> = set.iter().map(|(file, _)| file.path.clone()).collect();
        assert_eq!(names, ["a", "b", "c"].map(PathBuf::from));
    }

    #[test]
    fn shows_the_files_that_match() {
        let shows = |filter: Filter| {
            (
                filter.shows(false, false, false),
                filter.shows(true, false, false),
            )
        };
        assert_eq!(shows(Filter::All), (true, true));
        assert_eq!(shows(Filter::New), (true, false));
        assert_eq!(shows(Filter::Done), (false, true));
        assert_eq!(shows(Filter::NoLocation), (false, false));
        assert!(Filter::NoLocation.shows(false, true, false));
    }

    #[test]
    fn withheld_files_are_neither_new_nor_done() {
        let mut set = FileSet::new();
        set.replace([
            listed("a", false),
            Listed {
                is_unlocated: true,
                withheld: Some(Withheld::Deleted),
                ..listed("b", false)
            },
        ]);
        let counts = |set: &FileSet| (set.new_files(), set.unlocated_files(), set.withheld_files());
        assert_eq!(counts(&set), (1, 0, 1));
        set.set_filter(Filter::New);
        let shows = set.predicate();
        let results: Vec<_> = set.iter().map(|(_, marks)| shows(marks)).collect();
        assert_eq!(results, [true, false]);
        set.set_filter(Filter::LeftOut);
        let results: Vec<_> = set.iter().map(|(_, marks)| shows(marks)).collect();
        assert_eq!(results, [false, true]);
        // It was uploaded after all.
        set.mark_done(Path::new("b"));
        assert_eq!(counts(&set), (1, 0, 0));
    }

    #[test]
    fn finds_a_filter_by_its_name() {
        for filter in [
            Filter::All,
            Filter::New,
            Filter::NoLocation,
            Filter::Done,
            Filter::LeftOut,
        ] {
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
