//! Short messages that appear at the bottom of the window. Any component can show one, on any thread.

use relm4::{MessageBroker, adw};
use tracing::error;

use crate::app::Input;

/// Sends messages to the main window from anywhere. Connected to it in `main`.
pub static WINDOW: MessageBroker<Input> = MessageBroker::new();

#[derive(Debug)]
pub struct Message {
    text: String,
    /// Whether it stays until it is closed, instead of going away by itself.
    is_persistent: bool,
    /// Whether it has a button that opens the library.
    offers_review: bool,
}

/// Shows a message that goes away by itself.
pub fn show(text: impl Into<String>) {
    send(Message {
        text: text.into(),
        is_persistent: false,
        offers_review: false,
    });
}

/// Shows a message about new files in the library, with a button that goes there.
pub fn show_with_review(text: impl Into<String>) {
    send(Message {
        text: text.into(),
        is_persistent: false,
        offers_review: true,
    });
}

/// Shows an error, which stays until it is closed.
pub fn show_error(error: impl Into<anyhow::Error>) {
    let message = Message::from_error(error);
    error!("{}", message.text);
    send(message);
}

fn send(message: Message) {
    // Unlike the broker's own `send`, this doesn't panic if the window has been closed.
    WINDOW.sender().emit(Input::Toast(message));
}

impl Message {
    pub fn from_error(error: impl Into<anyhow::Error>) -> Self {
        Self {
            text: format!("{:#}", error.into()),
            is_persistent: true,
            offers_review: false,
        }
    }

    pub fn into_toast(self) -> adw::Toast {
        let toast = adw::Toast::builder()
            .title(self.text)
            // Otherwise an `&` in a name would be read as markup.
            .use_markup(false)
            // Shown straight away. An earlier one that is still there comes back afterwards.
            .priority(adw::ToastPriority::High)
            .build();
        if self.is_persistent {
            // 0 means that it never times out.
            toast.set_timeout(0);
        }
        if self.offers_review {
            toast.set_button_label(Some("Review"));
            toast.connect_button_clicked(|_| WINDOW.sender().emit(Input::ShowLibrary));
        }
        toast
    }
}
