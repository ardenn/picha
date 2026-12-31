//! The menu that narrows down what the library shows: to a kind of file, or to a part of the filter in the header bar.

use std::cell::RefCell;

use picha_core::database::Withheld;
use relm4::{
    ComponentSender,
    gtk::{gio, glib, prelude::*},
};

use crate::{
    file_set::{FileSet, Filter},
    kinds::Kinds,
    library::{Input, Library},
};

/// The name of the group of actions, which starts the names that the menu's items give.
pub const GROUP: &str = "filter";

const REASONS: [Withheld; 5] = [
    Withheld::ByUser,
    Withheld::Made,
    Withheld::PassedOver,
    Withheld::Deleted,
    Withheld::Changed,
];

#[derive(Debug)]
pub struct FilterMenu {
    pub menu: gio::Menu,
    pub actions: gio::SimpleActionGroup,
    /// These hold which item is chosen.
    kinds: gio::SimpleAction,
    part: gio::SimpleAction,
    reason: gio::SimpleAction,
    /// The parts that are in the menu now.
    parts: RefCell<Vec<(Filter, usize)>>,
}

impl FilterMenu {
    pub fn new(sender: &ComponentSender<Library>) -> Self {
        // Items of an action that holds text are drawn as radio buttons, and those of one with a `bool` as check boxes.
        let text = Some(glib::VariantTy::STRING);
        let kinds = gio::SimpleAction::new_stateful("kinds", text, &Kinds::All.name().to_variant());
        kinds.connect_activate({
            let sender = sender.clone();
            move |_, name| {
                let name = name.and_then(glib::Variant::str);
                if let Some(kinds) = name.and_then(Kinds::from_name) {
                    sender.input(Input::Kinds(kinds));
                }
            }
        });
        let reason =
            gio::SimpleAction::new_stateful("reason", text, &Filter::LeftOut.name().to_variant());
        reason.connect_activate({
            let sender = sender.clone();
            move |_, name| {
                let name = name.and_then(glib::Variant::str);
                if let Some(filter) = name.and_then(Filter::from_name) {
                    sender.input(Input::Filter(filter));
                }
            }
        });
        let part = gio::SimpleAction::new_stateful("part", None, &false.to_variant());
        part.connect_activate({
            let sender = sender.clone();
            move |_, _| sender.input(Input::TogglePart)
        });
        let actions = gio::SimpleActionGroup::new();
        for action in [&kinds, &reason, &part] {
            actions.add_action(action);
        }
        let menu = Self {
            menu: gio::Menu::new(),
            actions,
            kinds,
            part,
            reason,
            parts: RefCell::default(),
        };
        menu.fill(&[]);
        menu
    }

    /// Makes the menu fit the filter and the files.
    pub fn update(&self, files: &FileSet, kinds: Kinds) {
        let filter = files.filter();
        self.kinds.set_state(&kinds.name().to_variant());
        self.part
            .set_state(&(filter != filter.group()).to_variant());
        self.reason.set_state(&filter.name().to_variant());
        let parts = parts(files);
        // Filling it again would disturb it while it is open.
        if *self.parts.borrow() != parts {
            self.fill(&parts);
            self.parts.replace(parts);
        }
    }

    fn fill(&self, parts: &[(Filter, usize)]) {
        self.menu.remove_all();
        let kinds = gio::Menu::new();
        for kind in Kinds::EVERY {
            let action = format!("{GROUP}.kinds::{}", kind.name());
            kinds.append(Some(kind.title()), Some(&action));
        }
        self.menu.append_section(None, &kinds);

        let section = gio::Menu::new();
        for (part, count) in parts {
            let label = format!("{} ({count})", part_title(*part));
            match part {
                Filter::Withheld(_) => {
                    if section.n_items() == 0 {
                        let action = format!("{GROUP}.reason::{}", Filter::LeftOut.name());
                        section.append(Some("Any Reason"), Some(&action));
                    }
                    let action = format!("{GROUP}.reason::{}", part.name());
                    section.append(Some(&label), Some(&action));
                }
                _ => section.append(Some(&label), Some(&format!("{GROUP}.part"))),
            }
        }
        if section.n_items() > 0 {
            self.menu.append_section(None, &section);
        }
    }
}

/// The parts of the filter that have files, or are chosen, and how many files.
fn parts(files: &FileSet) -> Vec<(Filter, usize)> {
    let filter = files.filter();
    let parts = match filter.group() {
        Filter::New => vec![(Filter::NoLocation, files.unlocated_files())],
        Filter::Done => vec![(Filter::Matched, files.matched_files())],
        Filter::LeftOut => REASONS
            .map(|reason| (Filter::Withheld(reason), files.withheld_for(reason)))
            .into(),
        _ => Vec::new(),
    };
    let is_needed = |(part, count): &(Filter, usize)| *count > 0 || *part == filter;
    parts.into_iter().filter(is_needed).collect()
}

/// What the menu calls a part of a filter.
fn part_title(part: Filter) -> &'static str {
    match part {
        Filter::NoLocation => "No Location",
        Filter::Matched => "Matched",
        Filter::Withheld(Withheld::ByUser) => "Left Out by You",
        Filter::Withheld(Withheld::Made) => "Made by Picha",
        Filter::Withheld(Withheld::PassedOver) => "Passed Over",
        Filter::Withheld(Withheld::Deleted) => "Deleted from Immich",
        Filter::Withheld(Withheld::Changed) => "Changed after Upload",
        Filter::All | Filter::New | Filter::Done | Filter::LeftOut => "",
    }
}

/// What the button of the menu says: what was chosen in it, if anything.
pub fn label(filter: Filter, kinds: Kinds) -> String {
    let kinds = (kinds != Kinds::All).then(|| kinds.title());
    let part = (filter != filter.group()).then(|| part_title(filter));
    let chosen: Vec<_> = kinds.into_iter().chain(part).collect();
    if chosen.is_empty() {
        "Filter".to_owned()
    } else {
        chosen.join(" · ")
    }
}

#[cfg(test)]
mod tests {
    use picha_core::{media::MediaKind, scan::MediaFile};

    use super::*;
    use crate::file_set::Listed;

    #[test]
    fn has_the_parts_of_the_filter_that_have_files() {
        let mut files = FileSet::new();
        let listed = |name: &str, withheld| Listed {
            file: MediaFile {
                path: name.into(),
                kind: MediaKind::Photo,
                size: 1,
                modified: std::time::UNIX_EPOCH,
            },
            is_done: false,
            is_matched: false,
            is_unlocated: true,
            withheld,
            taken: None,
        };
        files.replace([
            listed("a", None),
            listed("b", Some(Withheld::Deleted)),
            listed("c", Some(Withheld::Deleted)),
        ]);
        assert_eq!(parts(&files), []);
        files.set_filter(Filter::New);
        assert_eq!(parts(&files), [(Filter::NoLocation, 1)]);
        files.set_filter(Filter::Done);
        assert_eq!(parts(&files), []);
        let deleted = (Filter::Withheld(Withheld::Deleted), 2);
        files.set_filter(Filter::LeftOut);
        assert_eq!(parts(&files), [deleted]);
        // One that is chosen stays, so that it can be seen in the menu.
        let changed = Filter::Withheld(Withheld::Changed);
        files.set_filter(changed);
        assert_eq!(parts(&files), [deleted, (changed, 0)]);
    }

    #[test]
    fn says_what_is_chosen() {
        assert_eq!(label(Filter::New, Kinds::All), "Filter");
        assert_eq!(label(Filter::New, Kinds::Videos), "Videos");
        assert_eq!(label(Filter::NoLocation, Kinds::All), "No Location");
        assert_eq!(
            label(Filter::NoLocation, Kinds::Photos),
            "Photos · No Location"
        );
    }
}
