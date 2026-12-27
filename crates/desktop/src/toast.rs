//! Short messages that appear at the bottom of a window.

use relm4::adw;

/// A message that goes away by itself.
pub fn message(text: &str) -> adw::Toast {
    adw::Toast::builder()
        .title(text)
        // Otherwise an `&` in a name would be read as markup.
        .use_markup(false)
        // Shown straight away. An earlier one that is still there comes back afterwards.
        .priority(adw::ToastPriority::High)
        .build()
}

/// An error, which stays until it is closed.
pub fn error(error: impl Into<anyhow::Error>) -> adw::Toast {
    let toast = message(&format!("{:#}", error.into()));
    // Never.
    toast.set_timeout(0);
    toast
}
