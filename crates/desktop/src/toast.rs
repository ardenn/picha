//! Short messages that appear at the bottom of the window. Any component can show one, on any thread.

use relm4::{MessageBroker, adw};

use crate::app::Input;

/// Sends messages to the main window from anywhere. Connected to it in `main`.
pub static WINDOW: MessageBroker<Input> = MessageBroker::new();

#[derive(Debug)]
pub struct Message {
    text: String,
    /// Whether it stays until it is closed, instead of going away by itself.
    is_persistent: bool,
}

/// Shows a message that goes away by itself.
pub fn show(text: impl Into<String>) {
    send(Message {
        text: text.into(),
        is_persistent: false,
    });
}

/// Shows an error, which stays until it is closed.
pub fn show_error(error: impl Into<anyhow::Error>) {
    send(Message::from_error(error));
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
        toast
    }
}
