use anyhow::{Context as _, Result};
use gtk::{gio, prelude::*};
use std::path::{Path, PathBuf};

pub fn load(config: Option<&Path>) -> Result<gio::Settings> {
    let parent = gio::SettingsSchemaSource::default();
    let schema = parent
        .as_ref()
        .and_then(|s| s.lookup("org.snapwell.Snapwell", true))
        .or_else(|| {
            gio::SettingsSchemaSource::from_directory(
                env!("SNAPWELL_BUILT_SCHEMA_DIR"),
                parent.as_ref(),
                false,
            )
            .ok()?
            .lookup("org.snapwell.Snapwell", false)
        })
        .context("缺少 Snapwell 设置 schema，请重新安装应用")?;
    let backend = if let Some(path) = config {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent)?;
        }
        Some(gio::keyfile_settings_backend_new(
            path.to_str().context("配置文件路径需要有效的 UTF-8")?,
            "/",
            None,
        ))
    } else {
        None
    };
    let settings = gio::Settings::new_full(&schema, backend.as_ref(), None);
    apply_theme(&settings);
    settings.connect_changed(Some("theme"), |s, _| apply_theme(s));
    Ok(settings)
}

fn apply_theme(settings: &gio::Settings) {
    let theme = match settings.string("theme").as_str() {
        "dark" => adw::ColorScheme::ForceDark,
        "light" => adw::ColorScheme::ForceLight,
        _ => adw::ColorScheme::Default,
    };
    adw::StyleManager::default().set_color_scheme(theme);
}

pub fn save_directory(settings: &gio::Settings) -> PathBuf {
    let value = settings.string("save-directory");
    if value.is_empty() {
        gtk::glib::user_special_dir(gtk::glib::UserDirectory::Pictures)
            .unwrap_or_else(gtk::glib::user_data_dir)
            .join("Snapwell")
    } else {
        PathBuf::from(value.as_str())
    }
}
