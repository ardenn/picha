//! Short messages that appear at the bottom of the window. Any component can show one, on any thread.

use std::path::PathBuf;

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
    button: Option<Button>,
}

/// What a message offers to do.
#[derive(Debug)]
enum Button {
    /// Open the library at what is new.
    Review,
    /// Undo this batch of changes to metadata.
    Undo { batch: i64, description: String },
    /// Move this photo, which was saved from a video, to the trash.
    TrashFrame(PathBuf),
}

/// Shows a message that goes away by itself.
pub fn show(text: impl Into<String>) {
    send(Message {
        text: text.into(),
        is_persistent: false,
        button: None,
    });
}

/// Shows a message about new files in the library, with a button that goes there.
pub fn show_with_review(text: impl Into<String>) {
    send(Message {
        text: text.into(),
        is_persistent: false,
        button: Some(Button::Review),
    });
}

/// Shows a message about a change to metadata, with a button that undoes it.
pub fn show_with_undo(text: impl Into<String>, batch: i64, description: String) {
    send(Message {
        text: text.into(),
        is_persistent: false,
        button: Some(Button::Undo { batch, description }),
    });
}

/// Shows a message about a frame that was saved as this photo, with a button that undoes it.
pub fn show_saved_frame(text: impl Into<String>, photo: PathBuf) {
    send(Message {
        text: text.into(),
        is_persistent: false,
        button: Some(Button::TrashFrame(photo)),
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
            button: None,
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
        match self.button {
            None => {}
            Some(Button::Review) => {
                toast.set_button_label(Some("Review"));
                toast.connect_button_clicked(|_| WINDOW.sender().emit(Input::Review));
            }
            Some(Button::Undo { batch, description }) => {
                toast.set_button_label(Some("Undo"));
                toast.connect_button_clicked(move |_| {
                    let description = description.clone();
                    WINDOW.sender().emit(Input::Undo { batch, description });
                });
            }
            Some(Button::TrashFrame(photo)) => {
                toast.set_button_label(Some("Undo"));
                toast.connect_button_clicked(move |_| {
                    let photos = vec![photo.clone()];
                    WINDOW.sender().emit(Input::TrashFrames(photos));
                });
            }
        }
        toast
    }
}
