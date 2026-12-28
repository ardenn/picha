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
use relm4::binding::BoolBinding;

/// Which files a page shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Filter {
    All,
    New,
    Done,
}

impl Filter {
    /// The name of its button.
    pub fn name(self) -> &'static str {
        match self {
            Self::All => "all",
            Self::New => "new",
            Self::Done => "done",
        }
    }

    pub fn from_name(name: &str) -> Option<Self> {
        [Self::All, Self::New, Self::Done]
            .into_iter()
            .find(|filter| filter.name() == name)
    }

    fn shows(self, is_done: bool) -> bool {
        match self {
            Self::All => true,
            Self::New => !is_done,
            Self::Done => is_done,
        }
    }
}

pub struct FileSet {
    files: Vec<MediaFile>,
    /// Whether each file is done. Changing one also changes its row or tile.
    is_done: HashMap<PathBuf, BoolBinding>,
    /// How many files aren't done.
    new: usize,
    /// Shared with the function that GTK calls for each file, to ask whether to show it.
    filter: Rc<Cell<Filter>>,
}

impl FileSet {
    pub fn new() -> Self {
        Self {
            files: Vec::new(),
            is_done: HashMap::new(),
            new: 0,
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

    pub fn filter(&self) -> Filter {
        self.filter.get()
    }

    /// GTK can't tell when this changes, so the list has to be told to ask about its items again.
    pub fn set_filter(&self, filter: Filter) {
        self.filter.set(filter);
    }

    /// A function that says whether the filter lets a file through, given whether it is done.
    pub fn predicate(&self) -> impl Fn(&BoolBinding) -> bool + 'static {
        let filter = Rc::clone(&self.filter);
        move |is_done| filter.get().shows(is_done.value())
    }

    /// Takes in new files, and whether each is done. Returns `false` if they are the same files as before, as the rows
    /// or tiles can then stay.
    pub fn replace(&mut self, listed: impl IntoIterator<Item = (MediaFile, bool)>) -> bool {
        let mut files = Vec::new();
        let mut is_done = HashMap::new();
        self.new = 0;
        for (file, done) in listed {
            // What is on screen follows the values it already has, so those are kept.
            let value = self.is_done.remove(&file.path).unwrap_or_default();
            value.set_value(done);
            is_done.insert(file.path.clone(), value);
            self.new += usize::from(!done);
            files.push(file);
        }
        self.is_done = is_done;
        let has_changed = self.files != files;
        self.files = files;
        has_changed
    }

    /// The files in order, each with the value to follow.
    pub fn iter(&self) -> impl Iterator<Item = (&MediaFile, &BoolBinding)> {
        self.files
            .iter()
            .map(|file| (file, &self.is_done[&file.path]))
    }

    /// Labels a file as done. It keeps its place until a filter is chosen.
    pub fn mark_done(&mut self, path: &Path) {
        if let Some(is_done) = self.is_done.get(path)
            && !is_done.value()
        {
            is_done.set_value(true);
            self.new -= 1;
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

    #[test]
    fn shows_the_files_that_match() {
        let shows = |filter: Filter| (filter.shows(false), filter.shows(true));
        assert_eq!(shows(Filter::All), (true, true));
        assert_eq!(shows(Filter::New), (true, false));
        assert_eq!(shows(Filter::Done), (false, true));
    }

    #[test]
    fn finds_a_filter_by_its_name() {
        for filter in [Filter::All, Filter::New, Filter::Done] {
            assert_eq!(Filter::from_name(filter.name()), Some(filter));
        }
        assert_eq!(Filter::from_name("other"), None);
    }

    #[test]
    fn counts_each_new_file_once() {
        let mut set = FileSet::new();
        assert!(set.replace([(file("a"), false), (file("b"), false), (file("c"), true)]));
        assert_eq!((set.len(), set.new_files()), (3, 2));
        for path in ["a", "a", "c", "unknown"] {
            set.mark_done(Path::new(path));
        }
        assert_eq!(set.new_files(), 1);
    }

    #[test]
    fn keeps_the_values_that_are_followed() {
        let mut set = FileSet::new();
        set.replace([(file("a"), false)]);
        let followed = set.iter().next().unwrap().1.clone();
        assert!(!set.replace([(file("a"), true)]));
        assert!(followed.value());
        assert!(set.replace([(file("a"), true), (file("b"), false)]));
        assert_eq!(set.new_files(), 1);
    }

    #[test]
    fn the_predicate_follows_the_filter() {
        let set = FileSet::new();
        let shows = set.predicate();
        let done = BoolBinding::new(true);
        assert!(shows(&done));
        set.set_filter(Filter::New);
        assert!(!shows(&done));
    }
}
