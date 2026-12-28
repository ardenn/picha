//! The list of time zones to choose from.

use jiff::tz::{self, TimeZone};
use relm4::{adw::prelude::*, gtk};

/// The first item, for the time zone that is set on this computer.
const HERE: &str = "This Computer’s";

/// The names of all time zones, such as `Africa/Nairobi`, after an item for the one of this computer.
pub fn names() -> gtk::StringList {
    let mut names: Vec<String> = tz::db()
        .available()
        .map(|name| name.to_string())
        // The rest are old names for the same time zones.
        .filter(|name| name.contains('/') || name == "UTC")
        .collect();
    names.sort_unstable();
    let list = gtk::StringList::new(&[HERE]);
    list.splice(1, 0, &names.iter().map(String::as_str).collect::<Vec<_>>());
    list
}

/// The position of a time zone in the list. The first one if it isn't there.
pub fn position(names: &gtk::StringList, name: Option<&str>) -> u32 {
    let is_it = |index: &u32| names.string(*index).as_deref() == name;
    (1..names.n_items()).find(is_it).unwrap_or(0)
}

/// The name of the time zone at this position, or `None` for the one of this computer.
pub fn name_at(names: &gtk::StringList, position: u32) -> Option<String> {
    let name = names.string(position).filter(|_| position > 0)?;
    Some(name.into())
}

/// The time zone at this position.
pub fn zone_at(names: &gtk::StringList, position: u32) -> TimeZone {
    name_at(names, position)
        .and_then(|name| TimeZone::get(&name).ok())
        .unwrap_or_else(TimeZone::system)
}

/// Lets the row be searched, as the list is long.
pub fn make_searchable(row: &relm4::adw::ComboRow) {
    let text = gtk::PropertyExpression::new(
        gtk::StringObject::static_type(),
        gtk::Expression::NONE,
        "string",
    );
    row.set_expression(Some(text));
    row.set_search_match_mode(gtk::StringFilterMatchMode::Substring);
    row.set_enable_search(true);
}
