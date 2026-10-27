use crate::{
    bridge::{self, Bridge},
    capture::{CaptureSession, ReplayFrame},
    commands::{Command, SnipMode, SnipOptions},
    pins::PinManager,
    preferences, settings,
};
use adw::prelude::*;
use anyhow::{Context as _, Result, bail, ensure};
use gtk::{gio, glib};
use snapwell::{
    document::Document,
    geometry::{Point, Rect},
    store::Store,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    time::Duration,
};

pub struct Controller {
    pub app: adw::Application,
    pub settings: gio::Settings,
    pub store: Rc<RefCell<Store>>,
    native: RefCell<Option<(Bridge, Rc<PinManager>)>>,
    capture: RefCell<Option<Rc<CaptureSession>>>,
    loading: Cell<bool>,
    native_loading: Cell<bool>,
    generation: Cell<u64>,
    _hold: gio::ApplicationHoldGuard,
}

impl Controller {
    pub fn new(app: &adw::Application, settings: gio::Settings) -> Result<Rc<Self>> {
        let store = Store::open(glib::user_data_dir().join("snapwell"))?;
        let controller = Rc::new(Self {
            app: app.clone(),
            settings,
            store: Rc::new(RefCell::new(store)),
            native: RefCell::new(None),
            capture: RefCell::new(None),
            loading: Cell::new(false),
            native_loading: Cell::new(false),
            generation: Cell::new(0),
            _hold: app.hold(),
        });
        controller.register_actions();
        let weak = Rc::downgrade(&controller);
        app.connect_shutdown(move |_| {
            if let Some(c) = weak.upgrade() {
                c.shutdown();
            }
        });
        Ok(controller)
    }

    fn register_actions(self: &Rc<Self>) {
        for (name, command) in [
            ("snip", Command::Snip(SnipOptions::default())),
            (
                "paste",
                Command::Paste(crate::commands::PasteSource::Clipboard, None),
            ),
            ("toggle-images", Command::ToggleImages),
            ("show-images", Command::ShowImages),
            ("hide-images", Command::HideImages),
            ("toggle-click-through", Command::ToggleClickThrough),
            ("preferences", Command::Preferences),
            ("history", Command::History),
            ("groups", Command::Groups),
            ("quit", Command::Quit),
        ] {
            let action = gio::SimpleAction::new(name, None);
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, _| {
                if let Some(c) = weak.upgrade() {
                    c.dispatch(command.clone());
                }
            });
            self.app.add_action(&action);
        }
        for name in ["command", "open-history", "create-group", "switch-group"] {
            let action = gio::SimpleAction::new(name, Some(glib::VariantTy::STRING));
            let weak = Rc::downgrade(self);
            action.connect_activate(move |_, value| {
                if let Some(c) = weak.upgrade() {
                    let Some(value) = value.and_then(|v| v.get::<String>()) else {
                        return;
                    };
                    match name {
                        "command" => match serde_json::from_str::<Vec<String>>(&value)
                            .map_err(anyhow::Error::from)
                            .and_then(|args| crate::commands::parse(&args))
                        {
                            Ok(parsed) => c.dispatch(parsed.command),
                            Err(e) => c.error(e),
                        },
                        "open-history" => {
                            let c = c.clone();
                            glib::spawn_future_local(async move {
                                if let Err(e) = c.open_history(&value).await {
                                    c.error(e);
                                }
                            });
                        }
                        "create-group" => c.dispatch(Command::CreateGroup(Some(value))),
                        _ => c.dispatch(Command::SwitchGroup(Some(value))),
                    }
                }
            });
            self.app.add_action(&action);
        }
    }

    pub fn dispatch(self: &Rc<Self>, command: Command) {
        let c = self.clone();
        glib::spawn_future_local(async move {
            if let Err(error) = c.execute(command).await {
                c.error(error);
            }
        });
    }

    pub fn restore_session(self: &Rc<Self>) {
        let c = self.clone();
        glib::spawn_future_local(async move {
            if let Err(error) = c.native().await {
                eprintln!("Snapwell: {error:#}");
            }
        });
    }

    async fn native(self: &Rc<Self>) -> Result<(Bridge, Rc<PinManager>)> {
        while self.native_loading.get() {
            glib::timeout_future(Duration::from_millis(10)).await;
        }
        if let Some(native) = self.native.borrow().as_ref() {
            return Ok(native.clone());
        }
        self.native_loading.set(true);
        let result = self.initialize_native().await;
        self.native_loading.set(false);
        result
    }

    async fn initialize_native(self: &Rc<Self>) -> Result<(Bridge, Rc<PinManager>)> {
        if let Some(native) = self.native.borrow().as_ref() {
            return Ok(native.clone());
        }
        let bridge = Bridge::connect().await?;
        if let Some(native) = self.native.borrow().as_ref() {
            return Ok(native.clone());
        }
        let manager = PinManager::new(
            &self.app,
            bridge.clone(),
            &self.settings,
            self.store.clone(),
        );
        let weak = Rc::downgrade(self);
        manager.set_editor(move |doc, pos, id| {
            if let Some(c) = weak.upgrade() {
                glib::spawn_future_local(async move {
                    if let Err(e) = c.edit(doc, pos, 1.0, Some(id)).await {
                        c.error(e);
                    }
                });
            }
        });
        let weak = Rc::downgrade(self);
        bridge
            .proxy
            .connect_local("g-signal", false, move |values| {
                if values
                    .get(2)
                    .and_then(|v| v.get::<String>().ok())
                    .as_deref()
                    == Some("DesktopChanged")
                    && let Some(c) = weak.upgrade()
                {
                    c.cancel_capture();
                }
                None
            });
        *self.native.borrow_mut() = Some((bridge.clone(), manager.clone()));
        manager.restore().await?;
        Ok((bridge, manager))
    }

    async fn execute(self: &Rc<Self>, command: Command) -> Result<()> {
        match command {
            Command::Resident => {
                self.dashboard();
                if let Err(e) = self.native().await {
                    eprintln!("Snapwell: {e:#}");
                }
            }
            Command::Preferences => preferences::show(&self.app, &self.settings),
            Command::History => preferences::history(&self.app, self.store.clone()),
            Command::Groups => self.groups(),
            Command::Snip(options) => self.snip(options).await?,
            Command::Paste(source, position) => {
                let (_, manager) = self.native().await?;
                manager.paste(source, position).await?;
            }
            Command::ToggleImages => self.native().await?.1.toggle(),
            Command::ShowImages => self.native().await?.1.show_all(),
            Command::HideImages => self.native().await?.1.hide_all(),
            Command::ToggleClickThrough => self.native().await?.1.toggle_click_through().await?,
            Command::NoClickThrough => self.native().await?.1.clear_click_through(),
            Command::TrayMenu => {
                self.native().await?.0.call("ShowMenu", None).await?;
            }
            Command::CreateGroup(Some(name)) => {
                self.store.borrow_mut().create_group(&name)?;
                self.store.borrow().save()?;
                self.refresh_groups();
            }
            Command::CreateGroup(None) => self.groups(),
            Command::SwitchGroup(name) => {
                let mut store = self.store.borrow_mut();
                let next = if let Some(name) = name {
                    store
                        .state
                        .groups
                        .iter()
                        .find(|g| g.id == name || g.name == name)
                        .map(|g| g.id.clone())
                        .context("找不到指定分组")?
                } else {
                    let current = store
                        .state
                        .groups
                        .iter()
                        .position(|g| g.id == store.state.active_group)
                        .unwrap_or(0);
                    store.state.groups[(current + 1) % store.state.groups.len()]
                        .id
                        .clone()
                };
                store.state.active_group = next;
                store.save()?;
                drop(store);
                self.refresh_groups();
            }
            Command::EmptyGroup => self.confirm_empty_group(),
            Command::Quit => self.app.quit(),
        }
        Ok(())
    }

    pub fn dashboard(&self) {
        if let Some(window) = self
            .app
            .windows()
            .into_iter()
            .find(|w| w.title().as_deref() == Some("Snapwell"))
        {
            window.present();
            return;
        }
        let window = adw::ApplicationWindow::builder()
            .application(&self.app)
            .title("Snapwell")
            .default_width(620)
            .default_height(470)
            .build();
        let view = adw::ToolbarView::new();
        view.add_top_bar(&adw::HeaderBar::new());
        let page = adw::StatusPage::builder()
            .title("Snapwell")
            .description("截图、标注，再贴回屏幕。\nF1 截图 · F3 贴图 · Shift+F3 显示或隐藏")
            .icon_name("org.snapwell.Snapwell")
            .build();
        let buttons = gtk::Box::new(gtk::Orientation::Horizontal, 8);
        buttons.set_halign(gtk::Align::Center);
        for (label, action) in [
            ("截图", "snip"),
            ("贴图", "paste"),
            ("历史", "history"),
            ("分组", "groups"),
            ("设置", "preferences"),
        ] {
            let button = gtk::Button::with_label(label);
            button.set_action_name(Some(&format!("app.{action}")));
            if action == "snip" {
                button.add_css_class("suggested-action");
            }
            buttons.append(&button);
        }
        page.set_child(Some(&buttons));
        view.set_content(Some(&page));
        window.set_content(Some(&view));
        window.present();
    }

    fn groups(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        preferences::groups(
            &self.app,
            self.store.clone(),
            Rc::new(move || {
                if let Some(c) = weak.upgrade() {
                    c.refresh_groups();
                }
            }),
        );
    }
    fn refresh_groups(self: &Rc<Self>) {
        if let Some((_, manager)) = self.native.borrow().as_ref()
            && let Err(e) = manager.refresh_groups()
        {
            self.error(e);
        }
    }

    fn confirm_empty_group(self: &Rc<Self>) {
        let (group, name) = {
            let store = self.store.borrow();
            let group = store.state.active_group.clone();
            let name = store
                .state
                .groups
                .iter()
                .find(|g| g.id == group)
                .map(|g| g.name.clone())
                .unwrap_or_else(|| group.clone());
            (group, name)
        };
        let dialog = adw::AlertDialog::builder()
            .heading(format!("清空分组“{name}”？"))
            .body("这会销毁分组中的所有贴图，无法通过贴图快捷键恢复。")
            .build();
        dialog.add_response("cancel", "取消");
        dialog.add_response("empty", "清空");
        dialog.set_response_appearance("empty", adw::ResponseAppearance::Destructive);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response == "empty"
                && let Some(c) = weak.upgrade()
            {
                let result = empty_group(&c.store, &group);
                if let Err(e) = result {
                    c.error(e);
                } else {
                    c.refresh_groups();
                }
            }
        });
        dialog.present(self.app.active_window().as_ref());
    }

    pub fn cancel_capture(&self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        if let Some(session) = self.capture.borrow_mut().take() {
            session.close();
        }
    }

    async fn snip(self: &Rc<Self>, mut options: SnipOptions) -> Result<()> {
        if let Some(session) = self.capture.borrow().as_ref().filter(|s| !s.is_done()) {
            for window in session.windows.borrow().iter() {
                window.present();
            }
            return Ok(());
        }
        if self.loading.replace(true) {
            return Ok(());
        }
        let result = self.prepare_snip(&mut options).await;
        self.loading.set(false);
        result
    }

    async fn prepare_snip(self: &Rc<Self>, options: &mut SnipOptions) -> Result<()> {
        if options.mode == SnipMode::Custom {
            self.custom_snip();
            return Ok(());
        }
        self.generation.set(self.generation.get().wrapping_add(1));
        let generation = self.generation.get();
        if options.delay > 0.0 {
            glib::timeout_future(Duration::from_secs_f64(options.delay)).await;
        }
        if self.generation.get() != generation {
            return Ok(());
        }
        let (bridge, _) = self.native().await?;
        let info = bridge
            .capture(self.settings.boolean("include-cursor"))
            .await?;
        let path = info.path.clone();
        let read = gio::spawn_blocking(move || Document::open(&path))
            .await
            .map_err(|_| anyhow::anyhow!("读取截图的工作线程失败"))?;
        bridge.release(&info.id).await;
        let mut doc = read?;
        ensure!(
            doc.image.width() == info.width && doc.image.height() == info.height,
            "截图像素尺寸与桌面返回值不一致"
        );
        if options.mode == SnipMode::Whiteboard {
            doc = Document::new(image::RgbaImage::from_pixel(
                info.width,
                info.height,
                image::Rgba([255, 255, 255, 255]),
            ));
        }
        if self.generation.get() != generation {
            return Ok(());
        }
        let full = Rect {
            x: info.origin.x,
            y: info.origin.y,
            width: info.width as f64 / info.scale,
            height: info.height as f64 / info.scale,
        };
        let initial = options
            .area
            .or_else(|| {
                options.size.map(|(w, h)| Rect {
                    x: info.cursor.x - w / 2.0,
                    y: info.cursor.y - h / 2.0,
                    width: w,
                    height: h,
                })
            })
            .or_else(|| match options.mode {
                SnipMode::Full | SnipMode::Whiteboard => Some(full),
                SnipMode::Screen => info
                    .monitors
                    .iter()
                    .find(|m| m.rect().contains(info.cursor))
                    .or_else(|| info.monitors.first())
                    .map(|m| m.rect()),
                SnipMode::Window => info.windows.first().map(|w| w.rect()),
                SnipMode::Last => {
                    serde_json::from_str::<Rect>(&self.settings.string("last-region")).ok()
                }
                _ => None,
            })
            .and_then(|rect| rect.intersect(full));
        if options.mode == SnipMode::Last && initial.is_none() {
            bail!("尚无成功截图区域，请先完成一次截图");
        }
        if let (Some(output), Some(rect)) = (options.output.as_deref(), initial) {
            let pixel = rect
                .to_pixels(info.origin, info.scale, info.width, info.height)
                .context("截图区域为空")?;
            let mut cropped = cropped_document(&doc, pixel);
            let mut position = Point {
                x: rect.x,
                y: rect.y,
            };
            if options.shadow == Some(true) {
                let (shadowed, pad) = with_shadow(&cropped, info.scale)?;
                cropped = shadowed;
                position.x -= pad as f64 / info.scale;
                position.y -= pad as f64 / info.scale;
            }
            if self
                .output(&cropped, position, output, None, info.scale, None)
                .await?
            {
                self.record_success(
                    &ReplayFrame {
                        document: doc,
                        rect: Some(Rect {
                            x: pixel.0 as f64,
                            y: pixel.1 as f64,
                            width: pixel.2 as f64,
                            height: pixel.3 as f64,
                        }),
                        scale: info.scale,
                        origin: info.origin,
                    },
                    &cropped,
                    rect,
                )?;
            }
            return Ok(());
        }
        let weak = Rc::downgrade(self);
        let live = ReplayFrame {
            document: doc.clone(),
            rect: initial
                .and_then(|r| r.to_pixels(info.origin, info.scale, info.width, info.height))
                .map(|(x, y, w, h)| Rect {
                    x: x as f64,
                    y: y as f64,
                    width: w as f64,
                    height: h as f64,
                }),
            scale: info.scale,
            origin: info.origin,
        };
        let shadow = options.shadow == Some(true);
        let session = CaptureSession::show(
            &self.app,
            bridge,
            &self.settings,
            info,
            doc,
            options.clone(),
            initial,
            Box::new(move |session, doc, pos, output| {
                if let Some(c) = weak.upgrade() {
                    c.finish(session, doc, pos, output, None, shadow);
                }
            }),
        )
        .await?;
        if self.generation.get() != generation || session.is_done() {
            session.close();
            return Ok(());
        }
        self.replay_handler(&session, live);
        *self.capture.borrow_mut() = Some(session);
        Ok(())
    }

    fn custom_snip(self: &Rc<Self>) {
        let grid = gtk::Grid::builder()
            .row_spacing(8)
            .column_spacing(12)
            .build();
        let mut fields = Vec::new();
        for (i, (name, value, min, max)) in [
            ("X", 0.0, -65535.0, 65535.0),
            ("Y", 0.0, -65535.0, 65535.0),
            ("宽", 800.0, 1.0, 32768.0),
            ("高", 600.0, 1.0, 32768.0),
            ("延时（秒）", 0.0, 0.0, 3600.0),
        ]
        .into_iter()
        .enumerate()
        {
            grid.attach(&gtk::Label::new(Some(name)), 0, i as i32, 1, 1);
            let spin = gtk::SpinButton::with_range(min, max, 1.0);
            spin.set_value(value);
            grid.attach(&spin, 1, i as i32, 1, 1);
            fields.push(spin);
        }
        let dialog = adw::AlertDialog::builder()
            .heading("自定义截图")
            .extra_child(&grid)
            .build();
        dialog.add_response("cancel", "取消");
        dialog.add_response("snip", "截图");
        dialog.set_response_appearance("snip", adw::ResponseAppearance::Suggested);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if response == "snip"
                && let Some(c) = weak.upgrade()
            {
                c.dispatch(Command::Snip(SnipOptions {
                    area: Some(Rect {
                        x: fields[0].value(),
                        y: fields[1].value(),
                        width: fields[2].value(),
                        height: fields[3].value(),
                    }),
                    delay: fields[4].value(),
                    ..Default::default()
                }));
            }
        });
        dialog.present(self.app.active_window().as_ref());
    }

    async fn edit(
        self: &Rc<Self>,
        doc: Document,
        position: Point,
        scale: f64,
        pin: Option<String>,
    ) -> Result<()> {
        self.cancel_capture();
        let generation = self.generation.get();
        let (bridge, _) = self.native().await?;
        let weak = Rc::downgrade(self);
        let session = CaptureSession::edit(
            &self.app,
            bridge,
            &self.settings,
            doc,
            position,
            scale,
            Box::new(move |session, doc, pos, output| {
                if let Some(c) = weak.upgrade() {
                    c.finish(session, doc, pos, output, pin.clone(), false);
                }
            }),
        )
        .await?;
        if self.generation.get() != generation || session.is_done() {
            session.close();
            return Ok(());
        }
        *self.capture.borrow_mut() = Some(session);
        Ok(())
    }

    fn finish(
        self: &Rc<Self>,
        session: Rc<CaptureSession>,
        doc: Document,
        position: Point,
        output: String,
        pin: Option<String>,
        shadow: bool,
    ) {
        let c = self.clone();
        glib::spawn_future_local(async move {
            let frame = session.output_frame();
            let (doc, position) = if shadow {
                match with_shadow(&doc, frame.scale) {
                    Ok((doc, pad)) => (
                        doc,
                        Point {
                            x: position.x - pad as f64 / frame.scale,
                            y: position.y - pad as f64 / frame.scale,
                        },
                    ),
                    Err(error) => {
                        session.resume();
                        c.error(error);
                        return;
                    }
                }
            } else {
                (doc, position)
            };
            let result = c
                .output(
                    &doc,
                    position,
                    &output,
                    Some(&session),
                    frame.scale,
                    pin.as_deref(),
                )
                .await;
            match result {
                Ok(true) => {
                    if pin.is_none()
                        && let Some(rect) = session.output_rect()
                        && let Err(e) = c.record_success(&frame, &doc, rect)
                    {
                        session.resume();
                        c.error(e);
                        return;
                    }
                    session.close();
                    if c.capture
                        .borrow()
                        .as_ref()
                        .is_some_and(|active| Rc::ptr_eq(active, &session))
                    {
                        c.capture.borrow_mut().take();
                    }
                }
                Ok(false) => session.resume(),
                Err(e) => {
                    session.resume();
                    c.error(e);
                }
            }
        });
    }

    fn record_success(
        &self,
        frame: &ReplayFrame,
        cropped: &Document,
        stage_rect: Rect,
    ) -> Result<()> {
        let mut store = self.store.borrow_mut();
        let previous = store.state.clone();
        let result = (|| -> Result<()> {
            let limit = self.settings.int("history-limit").max(0) as usize;
            store.add_history(&frame.document, limit)?;
            if limit > 0 {
                let preview =
                    Document::new(image::imageops::thumbnail(&cropped.render(None)?, 224, 144));
                let preview = store.add_asset(&preview)?;
                if let Some(record) = store.state.history.last_mut() {
                    record.rect = frame.rect;
                    record.scale = frame.scale;
                    record.origin = frame.origin;
                    record.full_frame = true;
                    record.preview = Some(preview);
                    record.label =
                        format!("{} × {}", cropped.image.width(), cropped.image.height());
                }
            }
            store.save()
        })();
        if let Err(error) = result {
            store.state = previous;
            return Err(error);
        }
        drop(store);
        if let Err(error) = self
            .settings
            .set_string("last-region", &serde_json::to_string(&stage_rect)?)
        {
            self.notify("截图已完成", &format!("未能记住上次区域：{error}"));
        }
        Ok(())
    }

    fn replay_handler(self: &Rc<Self>, session: &Rc<CaptureSession>, live: ReplayFrame) {
        let records = self.store.borrow().state.history.clone();
        let index = Cell::new(records.len() as i32);
        let frames = RefCell::new(HashMap::from([(index.get(), live)]));
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(session);
        session.set_replay_handler(move |delta| {
            let next = (index.get() + delta).clamp(0, records.len() as i32);
            if next == index.get() {
                return None;
            }
            let frame = if let Some(frame) = frames.borrow().get(&next) {
                frame.clone()
            } else {
                let c = weak.upgrade()?;
                let record = records.get(next as usize)?;
                let document = match c.store.borrow().document(&record.asset) {
                    Ok(doc) => doc,
                    Err(error) => {
                        c.error(error);
                        return None;
                    }
                };
                history_frame(record, document)
            };
            if let Some(session) = view.upgrade() {
                frames.borrow_mut().insert(
                    index.get(),
                    ReplayFrame {
                        document: session.full_document(),
                        rect: session.pixel_rect(),
                        scale: session.frame_scale(),
                        origin: session.frame_origin(),
                    },
                );
            }
            index.set(next);
            Some(frame)
        });
    }

    async fn output(
        self: &Rc<Self>,
        doc: &Document,
        position: Point,
        output: &str,
        session: Option<&Rc<CaptureSession>>,
        scale: f64,
        pin: Option<&str>,
    ) -> Result<bool> {
        let quality = self.settings.int("image-quality").clamp(1, 100) as u8;
        match output {
            "clipboard" => {
                let path = bridge::runtime_file("png")?;
                doc.save(&path, None, quality)?;
                let result = self
                    .native()
                    .await?
                    .0
                    .write_clipboard_file("image/png", &path)
                    .await;
                let _ = std::fs::remove_file(path);
                result?;
            }
            "pin" => {
                let (_, manager) = self.native().await?;
                if let Some(id) = pin {
                    manager.update_document(id, doc.clone())?;
                } else {
                    manager
                        .add_document_scaled(doc.clone(), position, scale)
                        .await?;
                }
            }
            "file-dialog" => {
                let file = gtk::FileDialog::builder()
                    .title("保存截图")
                    .initial_name(self.file_name())
                    .build();
                file.set_initial_folder(Some(&gio::File::for_path(settings::save_directory(
                    &self.settings,
                ))));
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                for (name, patterns) in [
                    ("PNG 图片", vec!["*.png"]),
                    ("JPEG 图片", vec!["*.jpg", "*.jpeg"]),
                    ("WebP 图片", vec!["*.webp"]),
                    ("位图", vec!["*.bmp"]),
                    ("TIFF 图片", vec!["*.tiff", "*.tif"]),
                ] {
                    let filter = gtk::FileFilter::new();
                    filter.set_name(Some(name));
                    for p in patterns {
                        filter.add_pattern(p);
                    }
                    filters.append(&filter);
                }
                file.set_filters(Some(&filters));
                let parent = session
                    .and_then(|s| s.parent())
                    .or_else(|| self.app.active_window());
                match file.save_future(parent.as_ref()).await {
                    Ok(file) => {
                        if session.is_some_and(|s| s.is_done()) {
                            return Ok(false);
                        }
                        doc.save(&file.path().context("只能保存到本地文件")?, None, quality)?;
                    }
                    Err(e)
                        if e.matches(gtk::DialogError::Dismissed)
                            || e.matches(gio::IOErrorEnum::Cancelled) =>
                    {
                        return Ok(false);
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            "quick-save" => {
                let path = self.quick_path()?;
                doc.save(&path, None, quality)?;
                self.notify("截图已保存", &path.to_string_lossy());
            }
            "printer" => {
                if !self.print(doc, session.and_then(|s| s.parent())).await? {
                    return Ok(false);
                }
            }
            "success" => {}
            value if value.starts_with("exec(") && value.ends_with(')') => {
                let command = &value[5..value.len() - 1];
                ensure!(!command.trim().is_empty(), "输出命令不能为空");
                let process = gio::Subprocess::newv(
                    &["/bin/sh".as_ref(), "-c".as_ref(), command.as_ref()],
                    gio::SubprocessFlags::NONE,
                )?;
                ensure!(
                    process.wait_check_future().await.is_ok(),
                    "输出命令执行失败"
                );
            }
            path => {
                doc.save(&PathBuf::from(path), None, quality)?;
            }
        }
        if let Some(id) = pin
            && output != "pin"
        {
            self.native().await?.1.update_document(id, doc.clone())?;
        }
        if self.settings.boolean("auto-save") && output != "quick-save" {
            let path = self.quick_path()?;
            doc.save(&path, None, quality)?;
        }
        Ok(true)
    }

    fn file_name(&self) -> String {
        let pattern = self.settings.string("file-pattern");
        let base = glib::DateTime::now_local()
            .and_then(|time| time.format(&pattern))
            .map(|v| v.to_string())
            .unwrap_or_else(|_| "Snapwell".into());
        let base = base.replace(['/', '\\', '\0'], "_");
        format!("{base}.{}", self.settings.string("image-format"))
    }
    fn quick_path(&self) -> Result<PathBuf> {
        let directory = settings::save_directory(&self.settings);
        std::fs::create_dir_all(&directory)?;
        let name = self.file_name();
        let path = directory.join(&name);
        if !path.exists() {
            return Ok(path);
        }
        let stem = path
            .file_stem()
            .and_then(|v| v.to_str())
            .unwrap_or("Snapwell");
        let ext = path.extension().and_then(|v| v.to_str()).unwrap_or("png");
        for i in 2..10000 {
            let candidate = directory.join(format!("{stem}-{i}.{ext}"));
            if !candidate.exists() {
                return Ok(candidate);
            }
        }
        bail!("保存目录中同名文件过多，请更改文件名模板")
    }

    async fn print(&self, doc: &Document, parent: Option<gtk::Window>) -> Result<bool> {
        crate::content::print_image(&doc.render(None)?, parent.as_ref())
    }

    async fn open_history(self: &Rc<Self>, id: &str) -> Result<()> {
        let record = self
            .store
            .borrow()
            .state
            .history
            .iter()
            .find(|h| h.id == id)
            .cloned()
            .context("历史记录已不存在")?;
        let doc = self.store.borrow().document(&record.asset)?;
        let frame = history_frame(&record, doc);
        let scale = frame.scale;
        let (doc, position) = if let Some(rect) = frame.rect {
            let pixel = rect
                .to_pixels(
                    Point::default(),
                    1.0,
                    frame.document.image.width(),
                    frame.document.image.height(),
                )
                .context("历史截图区域无效")?;
            (
                cropped_document(&frame.document, pixel),
                Point {
                    x: frame.origin.x + rect.x / frame.scale,
                    y: frame.origin.y + rect.y / frame.scale,
                },
            )
        } else {
            (frame.document, frame.origin)
        };
        self.edit(doc, position, scale, None).await
    }
    pub fn notify(&self, title: &str, body: &str) {
        let notification = gio::Notification::new(title);
        notification.set_body(Some(body));
        self.app
            .send_notification(Some("snapwell-status"), &notification);
    }
    pub fn error(&self, error: anyhow::Error) {
        eprintln!("Snapwell: {error:#}");
        let dialog = adw::AlertDialog::builder()
            .heading("操作未完成")
            .body(format!("{error:#}"))
            .build();
        dialog.add_response("close", "关闭");
        dialog.present(self.app.active_window().as_ref());
    }
    fn shutdown(&self) {
        self.cancel_capture();
        if let Some((_, manager)) = self.native.borrow().as_ref() {
            manager.close_all();
        } else if let Err(e) = self.store.borrow().save() {
            eprintln!("Snapwell: {e:#}");
        }
    }
}

fn empty_group(store: &Rc<RefCell<Store>>, group: &str) -> Result<()> {
    preferences::save_change(store, |store| {
        store.state.pins.retain(|pin| pin.group != group);
        Ok(())
    })
}

fn cropped_document(doc: &Document, (x, y, w, h): (u32, u32, u32, u32)) -> Document {
    if x == 0 && y == 0 && w == doc.image.width() && h == doc.image.height() {
        return doc.clone();
    }
    let mut crop =
        Document::new(image::imageops::crop_imm(doc.image.as_ref(), x, y, w, h).to_image());
    crop.annotations = doc.annotations.clone();
    for a in &mut crop.annotations {
        for p in &mut a.points {
            p.x -= x as f64;
            p.y -= y as f64;
        }
    }
    crop
}

fn history_frame(record: &snapwell::store::HistoryRecord, document: Document) -> ReplayFrame {
    if record.full_frame {
        return ReplayFrame {
            document,
            rect: record.rect,
            scale: record.scale,
            origin: record.origin,
        };
    }
    let scale = record
        .rect
        .filter(|r| r.width > 0.0)
        .map(|r| document.image.width() as f64 / r.width)
        .filter(|v| v.is_finite() && *v > 0.0)
        .unwrap_or(1.0);
    let origin = record
        .rect
        .map(|r| Point { x: r.x, y: r.y })
        .unwrap_or(Point { x: 80.0, y: 80.0 });
    let rect = Some(Rect {
        x: 0.0,
        y: 0.0,
        width: document.image.width() as f64,
        height: document.image.height() as f64,
    });
    ReplayFrame {
        document,
        rect,
        scale,
        origin,
    }
}

fn with_shadow(document: &Document, scale: f64) -> Result<(Document, u32)> {
    ensure!(scale.is_finite() && scale > 0.0, "阴影缩放比例无效");
    let pad = (12.0 * scale).round().clamp(4.0, 256.0) as u32;
    let width = document
        .image
        .width()
        .checked_add(pad * 2)
        .context("阴影图片宽度溢出")?;
    let height = document
        .image
        .height()
        .checked_add(pad * 2)
        .context("阴影图片高度溢出")?;
    ensure!(
        u64::from(width) * u64::from(height) <= 128 * 1024 * 1024,
        "阴影图片超过像素限制"
    );
    let rendered = document.render(None)?;
    let mut mask = image::RgbaImage::new(width, height);
    for (x, y, pixel) in rendered.enumerate_pixels() {
        mask.put_pixel(
            x + pad,
            y + pad,
            image::Rgba([0, 0, 0, (u32::from(pixel.0[3]) * 72 / 255) as u8]),
        );
    }
    let mut background = image::imageops::blur(&mask, (pad as f32 / 3.0).max(1.0));
    image::imageops::overlay(
        &mut background,
        document.image.as_ref(),
        i64::from(pad),
        i64::from(pad),
    );
    let mut output = Document::new(background);
    output.annotations = document.annotations.clone();
    for annotation in &mut output.annotations {
        for point in &mut annotation.points {
            point.x += pad as f64;
            point.y += pad as f64;
        }
    }
    Ok((output, pad))
}

#[cfg(test)]
mod tests {
    use super::*;
    use snapwell::document::{Annotation, Tool};
    #[test]
    fn empty_group_keeps_the_confirmed_target_and_rolls_back_failed_saves() -> Result<()> {
        let root =
            std::env::temp_dir().join(format!("snapwell-empty-{}", glib::uuid_string_random()));
        let store = Rc::new(RefCell::new(Store::open(root.clone())?));
        let asset = store
            .borrow_mut()
            .add_asset(&Document::new(image::RgbaImage::new(2, 2)))?;
        let group = store.borrow_mut().create_group("other")?;
        for id in ["default", &group] {
            store
                .borrow_mut()
                .state
                .pins
                .push(snapwell::store::PinRecord {
                    group: id.into(),
                    asset: asset.clone(),
                    ..Default::default()
                });
        }
        store.borrow_mut().state.active_group = group.clone();
        empty_group(&store, "default")?;
        assert_eq!(store.borrow().state.pins.len(), 1);
        assert_eq!(store.borrow().state.pins[0].group, group);
        std::fs::remove_file(root.join("state.json"))?;
        std::fs::create_dir(root.join("state.json"))?;
        assert!(empty_group(&store, &group).is_err());
        assert_eq!(store.borrow().state.pins.len(), 1);
        assert_eq!(store.borrow().state.active_group, group);
        std::fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn history_output_maps_pixel_crop_to_original_stage_geometry() {
        let frame = ReplayFrame {
            document: Document::new(image::RgbaImage::new(400, 200)),
            rect: Some(Rect {
                x: 20.0,
                y: 10.0,
                width: 200.0,
                height: 100.0,
            }),
            scale: 2.0,
            origin: Point { x: -300.0, y: 80.0 },
        };
        assert_eq!(
            frame.stage_rect(),
            Some(Rect {
                x: -290.0,
                y: 85.0,
                width: 100.0,
                height: 50.0
            })
        );
    }
    #[test]
    fn shadow_adds_transparent_padding_and_preserves_editable_color() -> Result<()> {
        let source = Document::new(image::RgbaImage::from_pixel(
            20,
            10,
            image::Rgba([20, 80, 120, 255]),
        ));
        let (shadow, pad) = with_shadow(&source, 5.0 / 3.0)?;
        assert_eq!(shadow.image.width(), 20 + pad * 2);
        assert_eq!(
            shadow.render(None)?.get_pixel(pad + 5, pad + 5).0,
            [20, 80, 120, 255]
        );
        assert_eq!(shadow.image.get_pixel(0, 0).0[3], 0);
        assert!(shadow.image.pixels().any(|p| p.0[3] > 0 && p.0[3] < 255));
        assert_eq!((source.image.width(), source.image.height()), (20, 10));
        Ok(())
    }
    #[test]
    fn full_image_selection_keeps_source_identity_for_animated_pins() {
        let source = Document::new(image::RgbaImage::new(20, 10));
        let crop = cropped_document(&source, (0, 0, 20, 10));
        assert!(std::sync::Arc::ptr_eq(&source.image, &crop.image));
    }
    #[test]
    fn selection_rebases_editable_annotations_without_mutating_the_frozen_frame() -> Result<()> {
        let mut source = Document::new(image::RgbaImage::from_pixel(80, 60, image::Rgba([255; 4])));
        source.push(Annotation {
            tool: Tool::Rectangle,
            points: vec![Point { x: 30.0, y: 20.0 }, Point { x: 50.0, y: 40.0 }],
            color: [1.0, 0.0, 0.0, 1.0],
            fill: true,
            ..Default::default()
        });
        let crop = cropped_document(&source, (20, 10, 40, 40));
        assert_eq!((crop.image.width(), crop.image.height()), (40, 40));
        assert_eq!(crop.annotations[0].points[0], Point { x: 10.0, y: 10.0 });
        assert_eq!(crop.render(None)?.get_pixel(15, 15).0, [255, 0, 0, 255]);
        assert_eq!(source.annotations[0].points[0], Point { x: 30.0, y: 20.0 });
        Ok(())
    }
}
