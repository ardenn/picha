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
    /// Done, as Immich has another version of it. Only the library has this one and the ones below.
    Matched,
    /// Files that aren't uploaded with the rest.
    LeftOut,
    /// Those that aren't for this reason.
    Withheld(Withheld),
}

impl Filter {
    const NAMES: [(Self, &str); 10] = [
        (Self::All, "all"),
        (Self::New, "new"),
        (Self::NoLocation, "no-location"),
        (Self::Done, "done"),
        (Self::Matched, "matched"),
        (Self::LeftOut, "left-out"),
        (Self::Withheld(Withheld::ByUser), "by-user"),
        (Self::Withheld(Withheld::PassedOver), "passed-over"),
        (Self::Withheld(Withheld::Deleted), "deleted"),
        (Self::Withheld(Withheld::Changed), "changed"),
    ];

    /// The name of its button, or what the action of the menu calls it.
    pub fn name(self) -> &'static str {
        let named = Self::NAMES.into_iter().find(|(filter, _)| *filter == self);
        named.map_or("", |(_, name)| name)
    }

    /// The filter that this one narrows down further, or itself.
    pub fn group(self) -> Self {
        match self {
            Self::NoLocation => Self::New,
            Self::Matched => Self::Done,
            Self::Withheld(_) => Self::LeftOut,
            _ => self,
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        let mut names = Self::NAMES.into_iter();
        Some(names.find(|(_, other)| *other == name)?.0)
    }

    fn shows(self, marks: &Marks) -> bool {
        let reason = marks.reason.get();
        match self {
            Self::All => true,
            Self::New => !marks.is_done.value() && reason.is_none(),
            Self::NoLocation => marks.is_unlocated.value(),
            Self::Done => marks.is_done.value(),
            Self::Matched => marks.is_matched.value(),
            Self::LeftOut => reason.is_some(),
            Self::Withheld(wanted) => reason == Some(wanted),
        }
    }
}

/// What is known about a file. Changing a value also changes its row or tile, as clones share the same ones.
#[derive(Debug, Default, Clone)]
pub struct Marks {
    pub is_done: BoolBinding,
    /// Whether it is done because Immich has another version of it.
    pub is_matched: BoolBinding,
    /// Whether it is a new photo without a location.
    pub is_unlocated: BoolBinding,
    /// Why it isn't uploaded with the rest, in words, or nothing.
    pub withheld: StringBinding,
    /// The same as a value.
    pub reason: Rc<Cell<Option<Withheld>>>,
    /// What stands out about a video, or nothing.
    pub label: StringBinding,
    /// What it belongs to, such as the video it was made from, or nothing.
    pub relatives: StringBinding,
    /// When it was taken, in local time. `None` if it isn't known, or not yet.
    pub taken: Rc<Cell<Option<DateTime>>>,
}

impl Marks {
    pub fn is_withheld(&self) -> bool {
        self.reason.get().is_some()
    }
}

/// A file to show.
#[derive(Debug)]
pub struct Listed {
    pub file: MediaFile,
    pub is_done: bool,
    /// Whether that is because Immich has another version of it.
    pub is_matched: bool,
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
    /// How many files are matched with another version in Immich.
    matched: usize,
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
            matched: 0,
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

    /// How many files aren't for this reason.
    pub fn withheld_for(&self, reason: Withheld) -> usize {
        let marks = self.marks.values();
        marks
            .filter(|marks| marks.reason.get() == Some(reason))
            .count()
    }

    /// How many files are done because Immich has another version of them.
    pub fn matched_files(&self) -> usize {
        self.matched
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
        move |marks| filter.get().shows(marks)
    }

    /// Takes in new files. Returns `false` if they are the same files as before, as the rows or tiles can then stay.
    pub fn replace(&mut self, listed: impl IntoIterator<Item = Listed>) -> bool {
        let mut files = Vec::new();
        let mut marks = HashMap::new();
        self.new = 0;
        self.unlocated = 0;
        self.withheld = 0;
        self.matched = 0;
        for listed in listed {
            let is_new = !listed.is_done && listed.withheld.is_none();
            let is_unlocated = listed.is_unlocated && is_new;
            // What is on screen follows the marks it already has, so those are kept.
            let kept: Marks = self.marks.remove(&listed.file.path).unwrap_or_default();
            kept.is_done.set_value(listed.is_done);
            kept.is_unlocated.set_value(is_unlocated);
            kept.is_matched.set_value(listed.is_matched);
            kept.reason.set(listed.withheld);
            kept.withheld
                .set_value(listed.withheld.map_or("", withheld_label));
            kept.taken.set(listed.taken);
            marks.insert(listed.file.path.clone(), kept);
            self.new += usize::from(is_new);
            self.withheld += usize::from(listed.withheld.is_some());
            self.matched += usize::from(listed.is_matched);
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

    /// Says what a file belongs to, for each that `summary` knows, and nothing for the others.
    pub fn set_relatives(&self, summary: impl Fn(&Path) -> Option<String>) {
        for (path, marks) in &self.marks {
            marks.relatives.set_value(summary(path).unwrap_or_default());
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
                marks.reason.set(None);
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
        Withheld::Changed => "Changed after upload",
        Withheld::PassedOver => "Passed over",
        Withheld::ByUser => "Left out by you",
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
            is_matched: false,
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
        let marks = |is_done, is_matched, is_unlocated, reason| {
            let marks = Marks::default();
            marks.is_done.set_value(is_done);
            marks.is_matched.set_value(is_matched);
            marks.is_unlocated.set_value(is_unlocated);
            marks.reason.set(reason);
            marks
        };
        let all = [
            marks(false, false, false, None),
            marks(false, false, true, None),
            marks(true, false, false, None),
            marks(true, true, false, None),
            marks(false, false, false, Some(Withheld::PassedOver)),
        ];
        let shows = |filter: Filter| all.each_ref().map(|marks| filter.shows(marks));
        assert_eq!(shows(Filter::All), [true; 5]);
        assert_eq!(shows(Filter::New), [true, true, false, false, false]);
        assert_eq!(
            shows(Filter::NoLocation),
            [false, true, false, false, false]
        );
        assert_eq!(shows(Filter::Done), [false, false, true, true, false]);
        assert_eq!(shows(Filter::Matched), [false, false, false, true, false]);
        let left_out = [false, false, false, false, true];
        assert_eq!(shows(Filter::LeftOut), left_out);
        assert_eq!(shows(Filter::Withheld(Withheld::PassedOver)), left_out);
        assert_eq!(shows(Filter::Withheld(Withheld::Deleted)), [false; 5]);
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
        for (filter, name) in Filter::NAMES {
            assert_eq!(filter.name(), name);
            assert_eq!(Filter::from_name(name), Some(filter));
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
