use adw::prelude::*;
use gtk::{gio, glib};
mod app;
mod bridge;
mod capture;
mod commands;
mod content;
mod elements;
mod pins;
mod preferences;
mod settings;

fn main() -> glib::ExitCode {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.first().is_some_and(|a| a == "--help" || a == "-h") {
        print!("{}", commands::HELP);
        return glib::ExitCode::SUCCESS;
    }
    if raw.first().is_some_and(|a| a == "--version") {
        println!("Snapwell {}", env!("CARGO_PKG_VERSION"));
        return glib::ExitCode::SUCCESS;
    }
    let parsed = match commands::parse(&raw) {
        Ok(parsed) => parsed,
        Err(error) => {
            eprintln!("Snapwell: {error:#}");
            return glib::ExitCode::FAILURE;
        }
    };
    let service = raw.iter().any(|a| a == "--gapplication-service");
    let app = adw::Application::builder()
        .application_id("org.snapwell.Snapwell")
        .flags(
            gio::ApplicationFlags::HANDLES_OPEN
                | if service {
                    gio::ApplicationFlags::IS_SERVICE
                } else {
                    gio::ApplicationFlags::FLAGS_NONE
                },
        )
        .build();
    if let Err(error) = app.register(None::<&gio::Cancellable>) {
        eprintln!("Snapwell: {error}");
        return glib::ExitCode::FAILURE;
    }
    if app.is_remote() {
        if let Ok(json) = serde_json::to_string(&raw) {
            app.activate_action("command", Some(&json.to_variant()));
        }
        if let Some(connection) = app.dbus_connection() {
            if let Err(error) = connection.flush_sync(None::<&gio::Cancellable>) {
                eprintln!("Snapwell: {error}");
                return glib::ExitCode::FAILURE;
            }
        }
        return glib::ExitCode::SUCCESS;
    }
    let result = settings::load(parsed.config.as_deref())
        .and_then(|settings| app::Controller::new(&app, settings));
    let controller = match result {
        Ok(controller) => controller,
        Err(error) => {
            eprintln!("Snapwell: {error:#}");
            return glib::ExitCode::FAILURE;
        }
    };
    let initial = std::cell::RefCell::new((!service).then_some(parsed.command));
    controller.restore_session();
    let c = controller.clone();
    app.connect_open(move |_, files, _| {
        let paths = files
            .iter()
            .map(gio::File::path)
            .collect::<Option<Vec<_>>>();
        match paths {
            Some(paths) => c.dispatch(commands::Command::Paste(
                commands::PasteSource::Files(paths),
                None,
            )),
            None => {
                let notification = gio::Notification::new("无法打开远程文件");
                notification.set_body(Some("请先将图片下载到本机。"));
                c.app.send_notification(Some("open-error"), &notification);
            }
        }
    });
    let c = controller.clone();
    app.connect_activate(move |_| {
        if let Some(command) = initial.borrow_mut().take() {
            c.dispatch(command);
        } else {
            c.dashboard();
        }
    });
    let executable = std::env::args().next().unwrap_or_else(|| "snapwell".into());
    app.run_with_args(&[executable])
}
