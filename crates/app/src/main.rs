use gtk::{Application, ApplicationWindow, glib, prelude::*};

fn main() -> glib::ExitCode {
    let app = Application::builder()
        .application_id("dev.makalila.Picha")
        .build();
    app.connect_activate(build_ui);
    app.run()
}

fn build_ui(app: &Application) {
    let window = ApplicationWindow::builder()
        .application(app)
        .title("Picha")
        .default_height(100)
        .default_width(100)
        .build();
    window.present();
}
