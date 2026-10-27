use adw::prelude::*;
fn main() -> gtk::glib::ExitCode {
    let app = adw::Application::builder()
        .application_id("org.snapwell.Snapwell")
        .build();
    app.connect_activate(|app| {
        let window = adw::ApplicationWindow::builder()
            .application(app)
            .title("Snapwell")
            .default_width(480)
            .default_height(320)
            .build();
        window.set_content(Some(&gtk::Label::new(Some("Snapwell"))));
        window.present();
    });
    app.run()
}
