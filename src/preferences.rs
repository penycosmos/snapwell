//! Native settings and local history/group management.
use adw::prelude::*;
use anyhow::{Context as _, Result, anyhow, ensure};
use gtk::{gio, glib};
use snapwell::store::{HistoryRecord, Store};
use std::{
    cell::{Cell, RefCell},
    fs,
    path::Path,
    rc::Rc,
};

pub fn show(app: &adw::Application, settings: &gio::Settings) {
    let dialog = adw::PreferencesDialog::builder()
        .title("Snapwell 设置")
        .content_width(620)
        .content_height(740)
        .search_enabled(true)
        .build();
    let page = adw::PreferencesPage::builder()
        .title("设置")
        .icon_name("preferences-system-symbolic")
        .build();
    dialog.add(&page);

    let desktop = adw::PreferencesGroup::builder().title("桌面集成").build();
    let extension = adw::ActionRow::builder()
        .title("GNOME Shell 扩展")
        .subtitle("截图、全局快捷键和贴图置顶需要启用 Snapwell 扩展。")
        .build();
    let extensions_button = gtk::Button::with_label("打开扩展");
    extensions_button.set_valign(gtk::Align::Center);
    extension.add_suffix(&extensions_button);
    extension.set_activatable_widget(Some(&extensions_button));
    let parent = dialog.downgrade();
    extensions_button.connect_clicked(move |_| {
        let result = gio::AppInfo::all().into_iter()
            .find(|app| app.id().is_some_and(|id| matches!(id.as_str(), "org.gnome.Extensions.desktop" | "com.mattjakeman.ExtensionManager.desktop")))
            .ok_or_else(|| anyhow!("未找到扩展管理器。可运行 gnome-extensions enable snapwell@snapwell.local；首次安装可能需要重新登录。"))
            .and_then(|app| app.launch(&[], None::<&gio::AppLaunchContext>).map_err(Into::into));
        if let (Err(error), Some(parent)) = (result, parent.upgrade()) {
            show_error(&parent, &error);
        }
    });
    desktop.add(&extension);
    let startup = adw::SwitchRow::builder()
        .title("登录后自动启动")
        .subtitle("只管理 Snapwell 自己的自动启动项。")
        .active(autostart_path().is_file())
        .build();
    let parent = dialog.downgrade();
    let updating = Cell::new(false);
    startup.connect_active_notify(move |row| {
        if updating.replace(true) {
            return;
        }
        if let Err(error) = set_autostart(row.is_active()) {
            row.set_active(!row.is_active());
            if let Some(parent) = parent.upgrade() {
                show_error(&parent, &error);
            }
        }
        updating.set(false);
    });
    desktop.add(&startup);
    page.add(&desktop);

    let snip = adw::PreferencesGroup::builder().title("截图").build();
    for (key, title) in [
        ("include-cursor", "捕获鼠标指针"),
        ("detect-windows", "自动吸附窗口"),
        ("detect-elements", "自动吸附可读取的界面控件"),
        ("close-on-focus-loss", "切换到其他应用时取消截图"),
    ] {
        let row = adw::SwitchRow::builder().title(title).build();
        settings.bind(key, &row, "active").build();
        snip.add(&row);
    }
    let limit = adw::SpinRow::with_range(0.0, 10000.0, 1.0);
    limit.set_title("截图历史数量");
    bind_integer(settings, "history-limit", &limit);
    snip.add(&limit);
    page.add(&snip);

    let pins = adw::PreferencesGroup::builder().title("贴图").build();
    for (key, title) in [
        ("pin-all-workspaces", "在所有工作区显示贴图"),
        ("auto-backup", "自动备份并恢复贴图"),
        (
            "paste-file-paths",
            "将非图片或重复粘贴的文件路径转为文字贴图",
        ),
    ] {
        let row = adw::SwitchRow::builder().title(title).build();
        settings.bind(key, &row, "active").build();
        pins.add(&row);
    }
    let closed = adw::SpinRow::with_range(0.0, 10000.0, 1.0);
    closed.set_title("关闭后可恢复的贴图数量");
    bind_integer(settings, "recoverable-closed", &closed);
    pins.add(&closed);
    let font = gtk::FontDialogButton::new(Some(gtk::FontDialog::new()));
    font.set_valign(gtk::Align::Center);
    settings
        .bind("text-font", &font, "font-desc")
        .mapping(|value, _| Some(gtk::pango::FontDescription::from_string(value.str()?).to_value()))
        .set_mapping(|value, _| {
            value
                .get::<gtk::pango::FontDescription>()
                .ok()
                .map(|font| font.to_string().as_str().to_variant())
        })
        .build();
    let font_row = adw::ActionRow::builder().title("文字贴图字体").build();
    font_row.add_suffix(&font);
    font_row.set_activatable_widget(Some(&font));
    pins.add(&font_row);
    page.add(&pins);

    let output = adw::PreferencesGroup::builder().title("输出").build();
    let autosave = adw::SwitchRow::builder().title("自动保存成功截图").build();
    settings.bind("auto-save", &autosave, "active").build();
    output.add(&autosave);
    let directory = adw::EntryRow::builder()
        .title("保存目录（留空使用图片目录）")
        .build();
    settings.bind("save-directory", &directory, "text").build();
    let browse = icon_button("folder-open-symbolic", "选择保存目录");
    directory.add_suffix(&browse);
    let parent = dialog.downgrade();
    let saved_settings = settings.clone();
    browse.connect_clicked(move |_| {
        let Some(parent) = parent.upgrade() else {
            return;
        };
        let settings = saved_settings.clone();
        glib::spawn_future_local(async move {
            let window = parent.root().and_downcast::<gtk::Window>();
            match gtk::FileDialog::builder()
                .title("选择截图保存目录")
                .build()
                .select_folder_future(window.as_ref())
                .await
            {
                Ok(file) => {
                    let result = file
                        .path()
                        .and_then(|path| path.to_str().map(str::to_owned))
                        .ok_or_else(|| anyhow!("请选择路径可表示为 UTF-8 的本机文件夹"))
                        .and_then(|path| {
                            settings
                                .set_string("save-directory", &path)
                                .map_err(Into::into)
                        });
                    if let Err(error) = result {
                        show_error(&parent, &error);
                    }
                }
                Err(error) if dismissed(&error) => {}
                Err(error) => show_error(&parent, &error.into()),
            }
        });
    });
    output.add(&directory);
    let pattern = adw::EntryRow::builder()
        .title("文件名格式，如 Snapwell-%Y%m%d-%H%M%S")
        .build();
    settings.bind("file-pattern", &pattern, "text").build();
    output.add(&pattern);
    let format = adw::ComboRow::builder()
        .title("默认图像格式")
        .model(&gtk::StringList::new(&["PNG", "JPEG", "WebP", "BMP"]))
        .build();
    bind_choice(
        settings,
        "image-format",
        &format,
        &["png", "jpeg", "webp", "bmp"],
    );
    output.add(&format);
    let quality = adw::SpinRow::with_range(1.0, 100.0, 1.0);
    quality.set_title("JPEG 图像质量");
    bind_integer(settings, "image-quality", &quality);
    output.add(&quality);
    page.add(&output);

    let hotkeys = adw::PreferencesGroup::builder()
        .title("全局快捷键")
        .description("例如 F1 或 <Control><Alt>s；多个按键用逗号分隔，留空禁用。若已被系统或其他应用占用，请换一组按键。")
        .build();
    for (key, title) in [
        ("snip-hotkey", "开始截图"),
        ("paste-hotkey", "贴出剪贴板"),
        ("toggle-hotkey", "隐藏或显示全部贴图"),
        ("click-through-hotkey", "切换鼠标穿透"),
    ] {
        let row = adw::EntryRow::builder()
            .title(title)
            .show_apply_button(true)
            .text(settings.strv(key).join(Some(", ")))
            .build();
        let saved_settings = settings.clone();
        let parent = dialog.downgrade();
        row.connect_apply(move |row| {
            let result = parse_shortcuts(row.text().as_str()).and_then(|keys| {
                saved_settings
                    .set_strv(key, keys.as_slice())
                    .map_err(Into::into)
            });
            if let Err(error) = result {
                row.add_css_class("error");
                if let Some(parent) = parent.upgrade() {
                    show_error(&parent, &error);
                }
            } else {
                row.remove_css_class("error");
            }
        });
        hotkeys.add(&row);
    }
    page.add(&hotkeys);

    let appearance = adw::PreferencesGroup::builder().title("外观与关于").build();
    let theme = adw::ComboRow::builder()
        .title("配色方案")
        .model(&gtk::StringList::new(&["跟随系统", "浅色", "深色"]))
        .build();
    bind_choice(settings, "theme", &theme, &["system", "light", "dark"]);
    appearance.add(&theme);
    let about = adw::ActionRow::builder()
        .title("关于 Snapwell")
        .activatable(true)
        .build();
    let parent = dialog.downgrade();
    about.connect_activated(move |_| {
        if let Some(parent) = parent.upgrade() {
            let about = adw::AboutDialog::builder()
                .application_name("Snapwell")
                .application_icon("org.snapwell.Snapwell")
                .developer_name("Snapwell")
                .version(env!("CARGO_PKG_VERSION"))
                .license_type(gtk::License::Gpl30)
                .comments("GNOME Wayland 原生截图、标注与贴图工具。使用 Rust、GTK4/libadwaita 和 GNOME Shell 扩展。")
                .build();
            about.add_legal_section("GTK4 / libadwaita", None, gtk::License::Lgpl21, None);
            about.present(Some(&parent));
        }
    });
    appearance.add(&about);
    page.add(&appearance);
    dialog.present(app.active_window().as_ref());
}

fn bind_integer(settings: &gio::Settings, key: &str, row: &adw::SpinRow) {
    settings
        .bind(key, row, "value")
        .mapping(|value, _| value.get::<i32>().map(|value| f64::from(value).to_value()))
        .set_mapping(|value, _| {
            value
                .get::<f64>()
                .ok()
                .map(|value| (value.round() as i32).to_variant())
        })
        .build();
}

fn bind_choice(
    settings: &gio::Settings,
    key: &str,
    row: &adw::ComboRow,
    values: &'static [&'static str],
) {
    settings
        .bind(key, row, "selected")
        .mapping(move |value, _| {
            values
                .iter()
                .position(|candidate| Some(*candidate) == value.str())
                .map(|index| (index as u32).to_value())
        })
        .set_mapping(move |value, _| {
            values
                .get(value.get::<u32>().ok()? as usize)
                .map(|value| value.to_variant())
        })
        .build();
}

fn parse_shortcuts(text: &str) -> Result<Vec<String>> {
    text.split(',')
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(|value| {
            let (key, modifiers) = gtk::accelerator_parse(value)
                .with_context(|| format!("无法识别快捷键：{value}"))?;
            ensure!(
                gtk::accelerator_valid(key, modifiers),
                "不能用作快捷键：{value}"
            );
            Ok(gtk::accelerator_name(key, modifiers).to_string())
        })
        .collect()
}

fn autostart_path() -> std::path::PathBuf {
    glib::user_config_dir().join("autostart/org.snapwell.Snapwell.desktop")
}

fn autostart_entry(executable: &Path) -> Result<String> {
    let executable = executable
        .to_str()
        .context("自动启动程序路径需要有效的 UTF-8")?;
    ensure!(
        !executable.chars().any(char::is_control),
        "程序路径含有控制字符，无法创建自动启动项"
    );
    let mut quoted = String::new();
    for character in executable.chars() {
        if matches!(character, '\\' | '`' | '"' | '$') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    let quoted = quoted.replace('\\', "\\\\").replace('%', "%%");
    let launcher = if executable.contains('%') {
        "/usr/bin/env "
    } else {
        ""
    };
    Ok(format!(
        "[Desktop Entry]\nType=Application\nName=Snapwell\nExec={launcher}\"{quoted}\" --gapplication-service\nIcon=org.snapwell.Snapwell\nTerminal=false\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n"
    ))
}

fn set_autostart(enabled: bool) -> Result<()> {
    let path = autostart_path();
    if enabled {
        fs::create_dir_all(path.parent().context("自动启动目录无效")?)?;
        let content = autostart_entry(&std::env::current_exe()?)?;
        gio::File::for_path(path).replace_contents(
            content.as_bytes(),
            None,
            false,
            gio::FileCreateFlags::PRIVATE,
            gio::Cancellable::NONE,
        )?;
    } else if let Err(error) = fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error.into());
    }
    Ok(())
}

fn icon_button(icon: &str, title: &str) -> gtk::Button {
    let button = gtk::Button::from_icon_name(icon);
    button.set_tooltip_text(Some(title));
    button.update_property(&[gtk::accessible::Property::Label(title)]);
    button.set_valign(gtk::Align::Center);
    button.add_css_class("flat");
    button
}

fn show_error(parent: &impl IsA<gtk::Widget>, error: &anyhow::Error) {
    let dialog = adw::AlertDialog::new(Some("操作未完成"), Some(&format!("{error:#}")));
    dialog.add_response("close", "关闭");
    dialog.set_close_response("close");
    dialog.present(Some(parent));
}

fn dismissed(error: &glib::Error) -> bool {
    error.matches(gtk::DialogError::Dismissed) || error.matches(gio::IOErrorEnum::Cancelled)
}

pub fn history(app: &adw::Application, store: Rc<RefCell<Store>>) {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("截图历史")
        .default_width(680)
        .default_height(560)
        .build();
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let refresh = icon_button("view-refresh-symbolic", "刷新历史");
    let clear = gtk::Button::with_label("清空");
    header.pack_start(&refresh);
    header.pack_end(&clear);
    toolbar.add_top_bar(&header);
    let model = gio::ListStore::new::<glib::BoxedAnyObject>();
    let factory = gtk::SignalListItemFactory::new();
    let saved_store = store.clone();
    factory.connect_bind(move |_, item| {
        let Some(item) = item.downcast_ref::<gtk::ListItem>() else {
            return;
        };
        let Some(object) = item.item().and_downcast::<glib::BoxedAnyObject>() else {
            return;
        };
        let record = object.borrow::<HistoryRecord>();
        let row = adw::ActionRow::builder().title(&record.label).build();
        row.set_use_markup(false);
        let timestamp = i64::try_from(record.created)
            .ok()
            .and_then(|value| glib::DateTime::from_unix_local(value).ok())
            .and_then(|value| value.format("%Y-%m-%d %H:%M:%S").ok())
            .map(|value| value.to_string())
            .unwrap_or_default();
        row.set_subtitle(&timestamp);
        let preview = gtk::Picture::new();
        preview.set_size_request(112, 72);
        preview.set_content_fit(gtk::ContentFit::Contain);
        preview.set_margin_top(8);
        preview.set_margin_bottom(8);
        if let Ok(path) = saved_store
            .borrow()
            .asset_path(record.preview.as_deref().unwrap_or(&record.asset))
            && let Ok(pixbuf) = gtk::gdk_pixbuf::Pixbuf::from_file_at_scale(path, 112, 72, true)
        {
            let format = if pixbuf.has_alpha() {
                gtk::gdk::MemoryFormat::R8g8b8a8
            } else {
                gtk::gdk::MemoryFormat::R8g8b8
            };
            let texture = gtk::gdk::MemoryTexture::new(
                pixbuf.width(),
                pixbuf.height(),
                format,
                &pixbuf.read_pixel_bytes(),
                pixbuf.rowstride() as usize,
            );
            preview.set_paintable(Some(&texture));
        }
        row.add_prefix(&preview);
        row.add_suffix(&gtk::Image::from_icon_name("go-next-symbolic"));
        item.set_child(Some(&row));
    });
    factory.connect_unbind(|_, item| {
        if let Some(item) = item.downcast_ref::<gtk::ListItem>() {
            item.set_child(gtk::Widget::NONE);
        }
    });
    let view = gtk::ListView::new(
        Some(gtk::NoSelection::new(Some(model.clone()))),
        Some(factory),
    );
    view.set_single_click_activate(true);
    view.add_css_class("boxed-list");
    let saved_app = app.downgrade();
    let saved_model = model.clone();
    view.connect_activate(move |_, position| {
        if let (Some(app), Some(record)) = (
            saved_app.upgrade(),
            saved_model
                .item(position)
                .and_downcast::<glib::BoxedAnyObject>(),
        ) {
            app.activate_action(
                "open-history",
                Some(&record.borrow::<HistoryRecord>().id.to_variant()),
            );
        }
    });
    let stack = gtk::Stack::new();
    stack.add_named(&view, Some("history"));
    stack.add_named(
        &adw::StatusPage::builder()
            .title("暂无截图历史")
            .description("成功复制、保存或贴出的截图会记录在这里。")
            .icon_name("document-open-recent-symbolic")
            .build(),
        Some("empty"),
    );
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&stack)
        .build();
    toolbar.set_content(Some(&scroll));
    window.set_content(Some(&toolbar));
    fill_history(&model, &stack, &clear, &store);
    let saved_model = model.clone();
    let saved_stack = stack.clone();
    let saved_clear = clear.downgrade();
    let saved_store = store.clone();
    refresh.connect_clicked(move |_| {
        if let Some(clear) = saved_clear.upgrade() {
            fill_history(&saved_model, &saved_stack, &clear, &saved_store);
        }
    });
    let parent = window.downgrade();
    let saved_clear = clear.downgrade();
    clear.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let store = store.clone();
        let model = model.clone();
        let stack = stack.clone();
        let clear = saved_clear.clone();
        glib::spawn_future_local(async move {
            if !confirm(
                &window,
                "清空截图历史？",
                "历史记录及不再被贴图使用的图片会被移除，现有贴图保持原样。",
                "清空",
                true,
            )
            .await
            {
                return;
            }
            if let Err(error) = save_change(&store, |store| {
                store.state.history.clear();
                Ok(())
            }) {
                show_error(&window, &error);
                return;
            }
            if let Some(clear) = clear.upgrade() {
                fill_history(&model, &stack, &clear, &store);
            }
            if let Err(error) = store.borrow().collect_unused_assets() {
                show_error(
                    &window,
                    &error.context("历史已清空，但未引用图片的清理未完成"),
                );
            }
        });
    });
    window.present();
}

fn fill_history(
    model: &gio::ListStore,
    stack: &gtk::Stack,
    clear: &gtk::Button,
    store: &Rc<RefCell<Store>>,
) {
    model.remove_all();
    for record in store.borrow().state.history.iter().rev() {
        model.append(&glib::BoxedAnyObject::new(record.clone()));
    }
    let empty = model.n_items() == 0;
    stack.set_visible_child_name(if empty { "empty" } else { "history" });
    clear.set_sensitive(!empty);
}

pub fn groups(app: &adw::Application, store: Rc<RefCell<Store>>, on_changed: Rc<dyn Fn()>) {
    let window = adw::ApplicationWindow::builder()
        .application(app)
        .title("贴图分组")
        .default_width(600)
        .default_height(500)
        .build();
    let toolbar = adw::ToolbarView::new();
    let header = adw::HeaderBar::new();
    let create = icon_button("list-add-symbolic", "新建分组");
    let import = gtk::Button::with_label("导入");
    let export = gtk::Button::with_label("导出");
    header.pack_start(&create);
    header.pack_end(&export);
    header.pack_end(&import);
    toolbar.add_top_bar(&header);
    let list = gtk::ListBox::new();
    list.set_selection_mode(gtk::SelectionMode::None);
    list.add_css_class("boxed-list");
    list.set_margin_start(18);
    list.set_margin_end(18);
    list.set_margin_top(18);
    list.set_margin_bottom(18);
    let scroll = gtk::ScrolledWindow::builder()
        .hscrollbar_policy(gtk::PolicyType::Never)
        .child(&list)
        .build();
    toolbar.set_content(Some(&scroll));
    window.set_content(Some(&toolbar));
    fill_groups(&window, &list, &store, &on_changed);
    let parent = window.downgrade();
    let saved_list = list.downgrade();
    let saved_store = store.clone();
    let changed = on_changed.clone();
    create.connect_clicked(move |_| {
        if let Some(window) = parent.upgrade() {
            glib::spawn_future_local(edit_group(
                window,
                saved_list.clone(),
                saved_store.clone(),
                changed.clone(),
                None,
            ));
        }
    });
    let parent = window.downgrade();
    let saved_list = list.downgrade();
    let saved_store = store.clone();
    let changed = on_changed.clone();
    import.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let store = saved_store.clone();
        let list = saved_list.clone();
        let changed = changed.clone();
        glib::spawn_future_local(async move {
            let file = match group_file_dialog("导入贴图分组")
                .open_future(Some(&window))
                .await
            {
                Ok(file) => file,
                Err(error) if dismissed(&error) => return,
                Err(error) => {
                    show_error(&window, &error.into());
                    return;
                }
            };
            let Some(path) = file.path() else {
                show_error(&window, &anyhow!("请选择本机 ZIP 分组包"));
                return;
            };
            if !confirm(
                &window,
                "导入贴图分组？",
                "将新增一个独立分组，现有分组和贴图保持原样。",
                "导入",
                false,
            )
            .await
            {
                return;
            }
            let result = store.borrow_mut().import_group(&path);
            if let Err(error) = result {
                show_error(&window, &error);
                return;
            }
            changed();
            if let Some(list) = list.upgrade() {
                fill_groups(&window, &list, &store, &changed);
            }
        });
    });
    let parent = window.downgrade();
    export.connect_clicked(move |_| {
        let Some(window) = parent.upgrade() else {
            return;
        };
        let store = store.clone();
        glib::spawn_future_local(async move {
            let active = store.borrow().state.active_group.clone();
            let name = store
                .borrow()
                .state
                .groups
                .iter()
                .find(|group| group.id == active)
                .map(|group| group.name.clone())
                .unwrap_or_else(|| "Snapwell".into());
            let dialog = group_file_dialog("导出当前贴图分组");
            dialog.set_initial_name(Some(&archive_name(&name)));
            let file = match dialog.save_future(Some(&window)).await {
                Ok(file) => file,
                Err(error) if dismissed(&error) => return,
                Err(error) => {
                    show_error(&window, &error.into());
                    return;
                }
            };
            let Some(path) = file.path() else {
                show_error(&window, &anyhow!("请选择本机保存位置"));
                return;
            };
            if !confirm(
                &window,
                "导出当前分组？",
                "分组包包含该分组的图片、标注和贴图布局。",
                "导出",
                false,
            )
            .await
            {
                return;
            }
            if let Err(error) = store.borrow().export_named_group(&active, &path) {
                show_error(&window, &error);
            }
        });
    });
    window.present();
}

fn fill_groups(
    window: &adw::ApplicationWindow,
    list: &gtk::ListBox,
    store: &Rc<RefCell<Store>>,
    on_changed: &Rc<dyn Fn()>,
) {
    while let Some(child) = list.first_child() {
        list.remove(&child);
    }
    let state = store.borrow().state.clone();
    let mut first: Option<gtk::CheckButton> = None;
    for group in &state.groups {
        let row = adw::ActionRow::builder().title(&group.name).build();
        row.set_use_markup(false);
        let count = state
            .pins
            .iter()
            .filter(|pin| pin.group == group.id)
            .count();
        row.set_subtitle(&format!(
            "{count} 张贴图{}",
            if state.active_group == group.id {
                " · 当前分组"
            } else {
                ""
            }
        ));
        let selected = gtk::CheckButton::new();
        selected.set_valign(gtk::Align::Center);
        selected.set_group(first.as_ref());
        selected.set_active(state.active_group == group.id);
        selected.update_property(&[gtk::accessible::Property::Label(&format!(
            "切换到 {}",
            group.name
        ))]);
        first.get_or_insert_with(|| selected.clone());
        row.add_prefix(&selected);
        row.set_activatable_widget(Some(&selected));
        let parent = window.downgrade();
        let saved_list = list.downgrade();
        let saved_store = store.clone();
        let changed = on_changed.clone();
        let id = group.id.clone();
        selected.connect_toggled(move |button| {
            if !button.is_active() {
                return;
            }
            let result = save_change(&saved_store, |store| {
                ensure!(
                    store.state.groups.iter().any(|group| group.id == id),
                    "分组不存在"
                );
                store.state.active_group = id.clone();
                Ok(())
            });
            if let Some(window) = parent.upgrade() {
                if let Err(error) = result {
                    show_error(&window, &error);
                } else {
                    changed();
                }
                if let Some(list) = saved_list.upgrade() {
                    fill_groups(&window, &list, &saved_store, &changed);
                }
            }
        });
        let rename = icon_button("document-edit-symbolic", "重命名分组");
        let parent = window.downgrade();
        let saved_list = list.downgrade();
        let saved_store = store.clone();
        let changed = on_changed.clone();
        let id = group.id.clone();
        rename.connect_clicked(move |_| {
            if let Some(window) = parent.upgrade() {
                glib::spawn_future_local(edit_group(
                    window,
                    saved_list.clone(),
                    saved_store.clone(),
                    changed.clone(),
                    Some(id.clone()),
                ));
            }
        });
        row.add_suffix(&rename);
        let delete = icon_button("user-trash-symbolic", "删除分组及其中的贴图");
        delete.set_sensitive(group.id != "default" && state.groups.len() > 1);
        let parent = window.downgrade();
        let saved_list = list.downgrade();
        let saved_store = store.clone();
        let changed = on_changed.clone();
        let id = group.id.clone();
        delete.connect_clicked(move |_| {
            let Some(window) = parent.upgrade() else {
                return;
            };
            let list = saved_list.clone();
            let store = saved_store.clone();
            let changed = changed.clone();
            let id = id.clone();
            glib::spawn_future_local(async move {
                if !confirm(
                    &window,
                    "删除这个分组？",
                    "其中的贴图会被永久移除。截图历史和其他分组保持原样。",
                    "删除",
                    true,
                )
                .await
                {
                    return;
                }
                let result = save_change(&store, |store| {
                    ensure!(
                        id != "default" && store.state.groups.len() > 1,
                        "不能删除默认分组或最后一个分组"
                    );
                    store.remove_group(&id)
                });
                if let Err(error) = result {
                    show_error(&window, &error);
                    return;
                }
                changed();
                if let Some(list) = list.upgrade() {
                    fill_groups(&window, &list, &store, &changed);
                }
                if let Err(error) = store.borrow().collect_unused_assets() {
                    show_error(
                        &window,
                        &error.context("分组已删除，但未引用图片的清理未完成"),
                    );
                }
            });
        });
        row.add_suffix(&delete);
        list.append(&row);
    }
}

async fn edit_group(
    window: adw::ApplicationWindow,
    list: glib::WeakRef<gtk::ListBox>,
    store: Rc<RefCell<Store>>,
    on_changed: Rc<dyn Fn()>,
    id: Option<String>,
) {
    let initial = id
        .as_ref()
        .and_then(|id| {
            store
                .borrow()
                .state
                .groups
                .iter()
                .find(|group| group.id == *id)
                .map(|group| group.name.clone())
        })
        .unwrap_or_default();
    let dialog = adw::AlertDialog::new(
        Some(if id.is_some() {
            "重命名分组"
        } else {
            "新建分组"
        }),
        None,
    );
    let entry = adw::EntryRow::builder()
        .title("分组名称")
        .text(&initial)
        .build();
    entry.set_activates_default(true);
    dialog.set_extra_child(Some(&entry));
    dialog.add_responses(&[("cancel", "取消"), ("save", "保存")]);
    dialog.set_response_appearance("save", adw::ResponseAppearance::Suggested);
    dialog.set_default_response(Some("save"));
    dialog.set_close_response("cancel");
    dialog.set_response_enabled("save", !initial.trim().is_empty());
    let saved_dialog = dialog.downgrade();
    entry.connect_changed(move |entry| {
        if let Some(dialog) = saved_dialog.upgrade() {
            dialog.set_response_enabled("save", !entry.text().trim().is_empty());
        }
    });
    if dialog.choose_future(Some(&window)).await != "save" {
        return;
    }
    let name = entry.text().trim().to_owned();
    let result = save_change(&store, |store| {
        if let Some(id) = id {
            store
                .state
                .groups
                .iter_mut()
                .find(|group| group.id == id)
                .context("分组不存在")?
                .name = name;
        } else {
            store.create_group(&name)?;
        }
        Ok(())
    });
    if let Err(error) = result {
        show_error(&window, &error);
        return;
    }
    on_changed();
    if let Some(list) = list.upgrade() {
        fill_groups(&window, &list, &store, &on_changed);
    }
}

pub(crate) fn save_change(
    store: &Rc<RefCell<Store>>,
    change: impl FnOnce(&mut Store) -> Result<()>,
) -> Result<()> {
    let mut store = store.borrow_mut();
    let previous = store.state.clone();
    if let Err(error) = change(&mut store).and_then(|()| store.save()) {
        store.state = previous;
        return Err(error);
    }
    Ok(())
}

async fn confirm(
    parent: &impl IsA<gtk::Widget>,
    title: &str,
    body: &str,
    action: &str,
    destructive: bool,
) -> bool {
    let dialog = adw::AlertDialog::new(Some(title), Some(body));
    dialog.add_responses(&[("cancel", "取消"), ("confirm", action)]);
    dialog.set_response_appearance(
        "confirm",
        if destructive {
            adw::ResponseAppearance::Destructive
        } else {
            adw::ResponseAppearance::Suggested
        },
    );
    dialog.set_close_response("cancel");
    dialog.set_default_response(Some("cancel"));
    dialog.choose_future(Some(parent)).await == "confirm"
}

fn group_file_dialog(title: &str) -> gtk::FileDialog {
    let filter = gtk::FileFilter::new();
    filter.set_name(Some("Snapwell 分组包 (*.zip)"));
    filter.add_pattern("*.zip");
    let filters = gio::ListStore::new::<gtk::FileFilter>();
    filters.append(&filter);
    gtk::FileDialog::builder()
        .title(title)
        .filters(&filters)
        .default_filter(&filter)
        .modal(true)
        .build()
}

fn archive_name(name: &str) -> String {
    let name: String = name
        .trim()
        .chars()
        .take(60)
        .map(|character| {
            if matches!(character, '/' | '\\') || character.is_control() {
                '_'
            } else {
                character
            }
        })
        .collect();
    format!("{}.zip", if name.is_empty() { "Snapwell" } else { &name })
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn autostart_quotes_desktop_exec_without_interpreting_shell_characters() {
        let entry = autostart_entry(Path::new("/tmp/Snapwell $user%/bin/snapwell")).unwrap();
        assert!(entry.contains(
            "Exec=/usr/bin/env \"/tmp/Snapwell \\\\$user%%/bin/snapwell\" --gapplication-service"
        ));
        assert!(autostart_entry(Path::new("/tmp/bad\npath")).is_err());
    }

    #[test]
    fn archive_names_cannot_introduce_subdirectories() {
        assert_eq!(archive_name("../work\\notes"), ".._work_notes.zip");
        assert_eq!(archive_name(" "), "Snapwell.zip");
        assert!(archive_name(&"😀".repeat(100)).len() < 255);
    }

    #[test]
    fn failed_state_save_restores_the_visible_group_selection() {
        let root = std::env::temp_dir().join(format!(
            "snapwell-preferences-{}",
            glib::uuid_string_random()
        ));
        let store = Rc::new(RefCell::new(Store::open(root.clone()).unwrap()));
        fs::create_dir(root.join("state.json")).unwrap();
        let result = save_change(&store, |store| {
            store.create_group("new")?;
            Ok(())
        });
        assert!(result.is_err());
        assert_eq!(store.borrow().state.active_group, "default");
        assert_eq!(store.borrow().state.groups.len(), 1);
        fs::remove_dir_all(root).unwrap();
    }
}
