//! Native floating image windows and their persisted lifecycle.
use crate::{
    bridge::{Bridge, runtime_file},
    commands::PasteSource,
    content,
};
use adw::prelude::*;
use anyhow::{Context as _, Result, ensure};
use gtk::{cairo, gdk, gio, glib};
use image::RgbaImage;
use snapwell::{
    document::{Animation, Document, load_animation, save_image, surface_image},
    geometry::{Point, Rect},
    store::{PinRecord, PinStatus, Store},
};
use std::{
    cell::{Cell, RefCell},
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

type Editor = Box<dyn Fn(Document, Point, String)>;

pub struct PinManager {
    app: adw::Application,
    bridge: Bridge,
    settings: gio::Settings,
    store: Rc<RefCell<Store>>,
    windows: RefCell<HashMap<String, Rc<PinWindow>>>,
    selected: RefCell<HashSet<String>>,
    editor: RefCell<Option<Editor>>,
    save_timer: RefCell<Option<glib::SourceId>>,
    closing: Cell<bool>,
    clipboard_epoch: Cell<u64>,
    last_file_clipboard: RefCell<Option<(u64, Vec<u8>)>>,
}

struct PinWindow {
    window: gtk::ApplicationWindow,
    area: gtk::DrawingArea,
    document: RefCell<Document>,
    edit_image: RefCell<Option<std::sync::Arc<RgbaImage>>>,
    surface: RefCell<cairo::ImageSurface>,
    record: RefCell<PinRecord>,
    animation: RefCell<Option<Animation>>,
    frame: Cell<usize>,
    paused: Cell<bool>,
    speed: Cell<f64>,
    last_frame: Cell<Instant>,
    last_focused: Cell<Instant>,
    timer: RefCell<Option<glib::SourceId>>,
    pointer: Cell<Point>,
    magnifier: Cell<bool>,
    hex: Cell<bool>,
    drag: RefCell<Option<Drag>>,
    moving: Cell<bool>,
    base_scale: Cell<f64>,
    ready: Cell<bool>,
}

#[derive(Clone)]
struct Drag {
    start: PinRecord,
    anchor: Point,
    edges: [bool; 4],
}

impl Drop for PinWindow {
    fn drop(&mut self) {
        if let Some(timer) = self.timer.borrow_mut().take() {
            timer.remove();
        }
    }
}

impl PinManager {
    pub fn new(
        app: &adw::Application,
        bridge: Bridge,
        settings: &gio::Settings,
        store: Rc<RefCell<Store>>,
    ) -> Rc<Self> {
        if let Some(display) = gdk::Display::default() {
            let provider = gtk::CssProvider::new();
            provider.load_from_string("window.snapwell-pin { background: transparent; box-shadow: none; border: none; } window.snapwell-pin drawingarea { background: transparent; }");
            gtk::style_context_add_provider_for_display(
                &display,
                &provider,
                gtk::STYLE_PROVIDER_PRIORITY_APPLICATION,
            );
        }
        let manager = Rc::new(Self {
            app: app.clone(),
            bridge,
            settings: settings.clone(),
            store,
            windows: RefCell::new(HashMap::new()),
            selected: RefCell::new(HashSet::new()),
            editor: RefCell::new(None),
            save_timer: RefCell::new(None),
            closing: Cell::new(false),
            clipboard_epoch: Cell::new(0),
            last_file_clipboard: RefCell::new(None),
        });
        let weak = Rc::downgrade(&manager);
        manager
            .bridge
            .proxy
            .connect_local("g-signal", false, move |values| {
                if values
                    .get(2)
                    .and_then(|value| value.get::<String>().ok())
                    .as_deref()
                    == Some("ClipboardChanged")
                    && let Some(manager) = weak.upgrade()
                {
                    manager
                        .clipboard_epoch
                        .set(manager.clipboard_epoch.get().wrapping_add(1));
                    manager.last_file_clipboard.borrow_mut().take();
                }
                None
            });
        let weak = Rc::downgrade(&manager);
        settings.connect_changed(Some("pin-all-workspaces"), move |_, _| {
            if let Some(manager) = weak.upgrade() {
                let pins = manager
                    .windows
                    .borrow()
                    .values()
                    .filter(|p| p.window.is_visible())
                    .cloned()
                    .collect::<Vec<_>>();
                for pin in pins {
                    manager.resize(&pin);
                }
            }
        });
        manager
    }

    pub fn set_editor(&self, callback: impl Fn(Document, Point, String) + 'static) {
        *self.editor.borrow_mut() = Some(Box::new(callback));
    }

    pub async fn restore(self: &Rc<Self>) -> Result<()> {
        if !self.settings.boolean("auto-backup") {
            self.store.borrow_mut().state.pins.clear();
            self.store.borrow().save()?;
            return Ok(());
        }
        let records = {
            let store = self.store.borrow();
            store
                .state
                .pins
                .iter()
                .filter(|p| p.group == store.state.active_group && p.status == PinStatus::Visible)
                .cloned()
                .collect::<Vec<_>>()
        };
        let mut errors = Vec::new();
        for record in records {
            if let Err(error) = self.open_record(record, false, false).await {
                errors.push(format!("{error:#}"));
            }
        }
        ensure!(
            errors.is_empty(),
            "部分贴图恢复失败，原始数据仍保留：\n{}",
            errors.join("\n")
        );
        Ok(())
    }

    pub async fn add_document_scaled(
        self: &Rc<Self>,
        document: Document,
        pos: Point,
        scale: f64,
    ) -> Result<String> {
        ensure!(scale.is_finite() && scale > 0.0, "无效的截图缩放比例");
        self.add(document, pos, Some(scale), None, false).await
    }

    async fn add(
        self: &Rc<Self>,
        document: Document,
        pos: Point,
        scale: Option<f64>,
        original: Option<&Path>,
        centered: bool,
    ) -> Result<String> {
        ensure!(pos.x.is_finite() && pos.y.is_finite(), "贴图位置无效");
        let record = {
            let mut store = self.store.borrow_mut();
            let asset = if let Some(path) = original {
                store.add_file_asset(path)?
            } else {
                store.add_asset(&document)?
            };
            let record = PinRecord {
                asset,
                group: store.state.active_group.clone(),
                x: pos.x,
                y: pos.y,
                zoom: 1.0 / scale.unwrap_or(1.0),
                annotations: document.annotations.clone(),
                ..Default::default()
            };
            store.state.pins.push(record.clone());
            store.save()?;
            record
        };
        let id = record.id.clone();
        self.open_with_document(
            record,
            document,
            scale.is_none(),
            true,
            centered.then_some(pos),
        )
        .await?;
        Ok(id)
    }

    pub async fn paste(self: &Rc<Self>, source: PasteSource, pos: Option<Point>) -> Result<()> {
        if matches!(source, PasteSource::Clipboard) {
            let restored = { self.store.borrow_mut().restore_closed() };
            if let Some(id) = restored {
                let record = {
                    let mut store = self.store.borrow_mut();
                    let record = store
                        .state
                        .pins
                        .iter_mut()
                        .find(|p| p.id == id)
                        .context("恢复的贴图不存在")?;
                    if let Some(pos) = pos {
                        record.x = pos.x;
                        record.y = pos.y;
                    }
                    let record = record.clone();
                    store.save()?;
                    record
                };
                self.open_record(record, false, true).await?;
                return Ok(());
            }
        }
        let pointer = match pos {
            Some(pos) => pos,
            None => self.bridge.pointer().await?,
        };
        let font = self.settings.string("text-font").to_string();
        match source {
            PasteSource::Files(files) => self.paste_files(files, pointer, pos.is_some()).await,
            PasteSource::Text(text) => {
                let document = content::from_text(&text, &font).await?;
                self.add(document, pointer, None, None, pos.is_none())
                    .await?;
                Ok(())
            }
            PasteSource::Html(html) => {
                let document = content::from_html(&html, &font).await?;
                self.add(document, pointer, None, None, pos.is_none())
                    .await?;
                Ok(())
            }
            PasteSource::Clipboard => {
                let types = self.bridge.clipboard_types().await?;
                if types.iter().any(|t| t == "text/uri-list") {
                    let epoch = self.clipboard_epoch.get();
                    let bytes = self.bridge.read_clipboard("text/uri-list").await?;
                    let text = std::str::from_utf8(&bytes).context("剪贴板文件列表不是 UTF-8")?;
                    let files = parse_file_list(text);
                    if !files.is_empty() {
                        let repeated = self
                            .last_file_clipboard
                            .borrow()
                            .as_ref()
                            .is_some_and(|last| last.0 == epoch && last.1 == bytes);
                        if repeated {
                            ensure!(
                                self.settings.boolean("paste-file-paths"),
                                "已关闭文件路径转为文字贴图"
                            );
                            let paths = files
                                .iter()
                                .map(|path| path.to_string_lossy())
                                .collect::<Vec<_>>()
                                .join("\n");
                            let document = content::from_text(&paths, &font).await?;
                            self.add(document, pointer, None, None, pos.is_none())
                                .await?;
                        } else {
                            self.paste_files(files, pointer, pos.is_some()).await?;
                            *self.last_file_clipboard.borrow_mut() = Some((epoch, bytes));
                        }
                        return Ok(());
                    }
                }
                for mime in [
                    "image/gif",
                    "image/apng",
                    "image/png",
                    "image/jpeg",
                    "image/webp",
                    "image/bmp",
                    "image/tiff",
                ] {
                    if types.iter().any(|t| t == mime) {
                        let bytes = self.bridge.read_clipboard(mime).await?;
                        let document = Document::new(
                            image::ImageReader::new(std::io::Cursor::new(&bytes))
                                .with_guessed_format()?
                                .decode()?
                                .to_rgba8(),
                        );
                        let extension = if mime == "image/apng" {
                            "png"
                        } else {
                            mime.strip_prefix("image/").unwrap_or("png")
                        };
                        let path = runtime_file(extension)?;
                        std::fs::write(&path, bytes)?;
                        let result = self
                            .add(document, pointer, None, Some(&path), pos.is_none())
                            .await;
                        let _ = std::fs::remove_file(path);
                        result?;
                        return Ok(());
                    }
                }
                if types.iter().any(|t| t == "text/html") {
                    let bytes = self.bridge.read_clipboard("text/html").await?;
                    let html = String::from_utf8(bytes).context("剪贴板 HTML 不是 UTF-8")?;
                    let document = content::from_html(&html, &font).await?;
                    self.add(document, pointer, None, None, pos.is_none())
                        .await?;
                    return Ok(());
                }
                let mime = ["text/plain;charset=utf-8", "text/plain"]
                    .into_iter()
                    .find(|mime| types.iter().any(|t| t == mime))
                    .context("剪贴板中没有可贴出的图片、文本或文件")?;
                let bytes = self.bridge.read_clipboard(mime).await?;
                let text = String::from_utf8(bytes).context("剪贴板文本不是 UTF-8")?;
                let document = content::from_text(&text, &font).await?;
                self.add(document, pointer, None, None, pos.is_none())
                    .await?;
                Ok(())
            }
        }
    }

    async fn paste_files(
        self: &Rc<Self>,
        files: Vec<PathBuf>,
        pos: Point,
        explicit: bool,
    ) -> Result<()> {
        let font = self.settings.string("text-font").to_string();
        let mut errors = Vec::new();
        for (index, path) in files.iter().enumerate() {
            let result = async {
                let (document, original) = match Document::open(path) {
                    Ok(document) => (document, Some(path.as_path())),
                    Err(_) => {
                        ensure!(
                            self.settings.boolean("paste-file-paths"),
                            "已关闭文件路径转为文字贴图"
                        );
                        (
                            content::from_text(&path.to_string_lossy(), &font).await?,
                            None,
                        )
                    }
                };
                let at = Point {
                    x: pos.x + 24.0 * index as f64,
                    y: pos.y + 24.0 * index as f64,
                };
                self.add(document, at, None, original, !explicit).await?;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(error) = result {
                errors.push(format!("{}: {error:#}", path.display()));
            }
        }
        ensure!(
            errors.is_empty(),
            "部分文件无法贴图：\n{}",
            errors.join("\n")
        );
        Ok(())
    }

    async fn open_record(
        self: &Rc<Self>,
        record: PinRecord,
        autoscale: bool,
        focus: bool,
    ) -> Result<()> {
        let Some(record) = self.visible_record(&record.id) else {
            return Ok(());
        };
        let document = {
            let store = self.store.borrow();
            let mut document = store.document(&record.asset)?;
            document.annotations = record.annotations.clone();
            document
        };
        self.open_with_document(record, document, autoscale, focus, None)
            .await
    }

    async fn open_with_document(
        self: &Rc<Self>,
        mut record: PinRecord,
        document: Document,
        autoscale: bool,
        focus: bool,
        center: Option<Point>,
    ) -> Result<()> {
        let Some(current) = self.visible_record(&record.id) else {
            return Ok(());
        };
        record = current;
        let existing = self.windows.borrow().get(&record.id).cloned();
        if let Some(pin) = existing {
            *pin.record.borrow_mut() = record;
            pin.window.set_visible(true);
            let result = self.configure_pin(&pin, focus).await;
            if self.sync_window(&pin) == Some(true) {
                result?;
            }
            return Ok(());
        }
        record.rotation = record.rotation.rem_euclid(360.0);
        record.zoom = record.zoom.clamp(0.02, 32.0);
        let surface = document.render_surface()?;
        let asset_path = self.store.borrow().asset_path(&record.asset)?;
        let animation = load_animation(&asset_path)?;
        let area = gtk::DrawingArea::builder()
            .focusable(true)
            .hexpand(true)
            .vexpand(true)
            .build();
        let window = gtk::ApplicationWindow::builder()
            .application(&self.app)
            .title(format!("Snapwell:{}", record.id))
            .decorated(false)
            .resizable(true)
            .child(&area)
            .build();
        window.add_css_class("snapwell-pin");
        // GTK quantizes opacity to 8 bits; zero skips the first buffer and prevents Shell registration.
        window.set_opacity(1.0 / 255.0);
        let pin = Rc::new(PinWindow {
            window,
            area,
            document: RefCell::new(document),
            edit_image: RefCell::new(None),
            surface: RefCell::new(surface),
            record: RefCell::new(record.clone()),
            animation: RefCell::new(animation),
            frame: Cell::new(0),
            paused: Cell::new(false),
            speed: Cell::new(1.0),
            last_frame: Cell::new(Instant::now()),
            last_focused: Cell::new(Instant::now()),
            timer: RefCell::new(None),
            pointer: Cell::new(Point::default()),
            magnifier: Cell::new(false),
            hex: Cell::new(true),
            drag: RefCell::new(None),
            moving: Cell::new(false),
            base_scale: Cell::new(1.0),
            ready: Cell::new(false),
        });
        self.connect_window(&pin);
        let (width, height) = pin.dimensions();
        pin.window.set_default_size(width, height);
        self.windows
            .borrow_mut()
            .insert(record.id.clone(), pin.clone());
        pin.window.set_visible(true);
        if let Err(error) = self.configure_pin(&pin, false).await {
            if self.sync_window(&pin) != Some(true) {
                self.windows.borrow_mut().remove(&record.id);
                pin.window.destroy();
                return Ok(());
            }
            self.windows.borrow_mut().remove(&record.id);
            pin.window.destroy();
            return Err(error);
        }
        let Some(visible) = self.sync_window(&pin) else {
            return Ok(());
        };
        let scale = pin
            .window
            .surface()
            .map(|s| s.scale())
            .unwrap_or(1.0)
            .max(1.0);
        pin.base_scale.set(scale);
        if autoscale {
            self.change(&pin, |record| record.zoom = 1.0 / scale);
        }
        if let Some(center) = center {
            let (width, height) = pin.dimensions();
            self.change(&pin, |record| {
                record.x = center.x - width as f64 / 2.0;
                record.y = center.y - height as f64 / 2.0;
            });
        }
        if visible && let Err(error) = self.configure_pin(&pin, focus).await {
            if self.sync_window(&pin) != Some(true) {
                self.windows.borrow_mut().remove(&record.id);
                pin.window.destroy();
                return Ok(());
            }
            self.windows.borrow_mut().remove(&record.id);
            pin.window.destroy();
            return Err(error);
        }
        let Some(visible) = self.sync_window(&pin) else {
            return Ok(());
        };
        pin.ready.set(true);
        pin.window.set_opacity(pin.record.borrow().opacity);
        if visible {
            pin.area.grab_focus();
        }
        self.start_animation(&pin);
        self.schedule_save();
        Ok(())
    }

    fn visible_record(&self, id: &str) -> Option<PinRecord> {
        if self.closing.get() {
            return None;
        }
        let store = self.store.borrow();
        store
            .state
            .pins
            .iter()
            .find(|record| {
                record.id == id
                    && record.group == store.state.active_group
                    && record.status == PinStatus::Visible
            })
            .cloned()
    }

    fn sync_window(&self, pin: &Rc<PinWindow>) -> Option<bool> {
        let id = pin.record.borrow().id.clone();
        let state = {
            let store = self.store.borrow();
            store
                .state
                .pins
                .iter()
                .find(|record| {
                    !self.closing.get() && record.id == id && record.status != PinStatus::Closed
                })
                .map(|record| {
                    (
                        record.clone(),
                        !self.closing.get()
                            && record.group == store.state.active_group
                            && record.status == PinStatus::Visible,
                    )
                })
        };
        let Some((record, visible)) = state else {
            self.windows.borrow_mut().remove(&id);
            pin.window.destroy();
            return None;
        };
        *pin.record.borrow_mut() = record;
        pin.window.set_visible(visible);
        Some(visible)
    }

    async fn configure_pin(&self, pin: &Rc<PinWindow>, focus: bool) -> Result<()> {
        let record = pin.record.borrow().clone();
        let (width, height) = pin.dimensions();
        pin.window.set_default_size(width, height);
        self.bridge.configure(&format!("Snapwell:{}",record.id),serde_json::json!({"x":record.x,"y":record.y,"width":width,"height":height,"above":true,"sticky":self.settings.boolean("pin-all-workspaces"),"focus":focus,"kind":"pin"})).await?;
        if pin.ready.get() {
            pin.window.set_opacity(record.opacity);
        }
        set_input_region(pin, record.click_through);
        Ok(())
    }

    fn connect_window(self: &Rc<Self>, pin: &Rc<PinWindow>) {
        let view = Rc::downgrade(pin);
        pin.window.connect_is_active_notify(move |window| {
            if window.is_active()
                && let Some(pin) = view.upgrade()
            {
                pin.last_focused.set(Instant::now());
            }
        });
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        pin.area.set_draw_func(move |_, context, width, height| {
            let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) else {
                return;
            };
            if let Err(error) = pin.paint(
                context,
                width,
                height,
                manager.selected.borrow().contains(&pin.record.borrow().id),
            ) {
                eprintln!("Snapwell: {error:#}");
            }
        });
        let weak = Rc::downgrade(self);
        let id = pin.record.borrow().id.clone();
        pin.window.connect_close_request(move |_| {
            if let Some(manager) = weak.upgrade()
                && !manager.closing.get()
            {
                manager.close_one(&id);
            }
            glib::Propagation::Stop
        });
        let motion = gtk::EventControllerMotion::new();
        let view = Rc::downgrade(pin);
        motion.connect_motion(move |_, x, y| {
            if let Some(pin) = view.upgrade() {
                pin.pointer.set(Point { x, y });
                if pin.magnifier.get() {
                    pin.area.queue_draw();
                }
            }
        });
        pin.area.add_controller(motion);
        let click = gtk::GestureClick::new();
        click.set_button(0);
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        click.connect_pressed(move |gesture, count, x, y| {
            let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) else {
                return;
            };
            let id = pin.record.borrow().id.clone();
            match gesture.current_button() {
                1 => {
                    if gesture
                        .current_event_state()
                        .contains(gdk::ModifierType::CONTROL_MASK)
                    {
                        let mut selected = manager.selected.borrow_mut();
                        if !selected.remove(&id) {
                            selected.insert(id.clone());
                        }
                    } else {
                        manager.selected.borrow_mut().clear();
                        manager.selected.borrow_mut().insert(id.clone());
                    }
                    for pin in manager.windows.borrow().values() {
                        pin.area.queue_draw();
                    }
                    if count == 2 {
                        if gesture
                            .current_event_state()
                            .contains(gdk::ModifierType::SHIFT_MASK)
                        {
                            manager.change(&pin, |r| r.thumbnail = !r.thumbnail);
                            manager.resize(&pin);
                        } else {
                            manager.close_selected(&id);
                        }
                        gesture.set_state(gtk::EventSequenceState::Claimed);
                    }
                }
                2 => {
                    manager.change(&pin, |r| {
                        r.zoom = 1.0 / pin.base_scale.get();
                        r.opacity = 1.0;
                        r.rotation = 0.0;
                        r.flip_x = false;
                        r.flip_y = false;
                    });
                    manager.resize(&pin);
                }
                3 => manager.context_menu(&pin, x, y),
                _ => {}
            }
        });
        pin.area.add_controller(click);
        let scroll = gtk::EventControllerScroll::new(
            gtk::EventControllerScrollFlags::VERTICAL | gtk::EventControllerScrollFlags::DISCRETE,
        );
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        scroll.connect_scroll(move |controller, _, dy| {
            let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            if controller
                .current_event_state()
                .contains(gdk::ModifierType::CONTROL_MASK)
            {
                manager.change(&pin, |r| {
                    r.opacity = (r.opacity - dy * 0.05).clamp(0.05, 1.0)
                });
                pin.window.set_opacity(pin.record.borrow().opacity);
            } else if pin.animation.borrow().is_some()
                && !controller
                    .current_event_state()
                    .contains(gdk::ModifierType::SHIFT_MASK)
            {
                pin.speed
                    .set((pin.speed.get() * (-dy * 0.15).exp()).clamp(0.1, 10.0));
            } else {
                manager.change(&pin, |r| {
                    r.zoom = (r.zoom * (-dy * 0.12).exp()).clamp(0.02, 32.0)
                });
                manager.resize(&pin);
            }
            glib::Propagation::Stop
        });
        pin.area.add_controller(scroll);
        let drag = gtk::GestureDrag::new();
        drag.set_button(1);
        let view = Rc::downgrade(pin);
        drag.connect_drag_begin(move |_, x, y| {
            if let Some(pin) = view.upgrade() {
                let w = pin.area.width() as f64;
                let h = pin.area.height() as f64;
                *pin.drag.borrow_mut() = Some(Drag {
                    start: pin.record.borrow().clone(),
                    anchor: Point { x, y },
                    edges: [x < 6.0, x > w - 6.0, y < 6.0, y > h - 6.0],
                });
            }
        });
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        drag.connect_drag_update(move |_, _, _| {
            if let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) {
                manager.drag_update(&pin);
            }
        });
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        drag.connect_drag_end(move |_, _, _| {
            if let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) {
                manager.drag_update(&pin);
            }
        });
        pin.area.add_controller(drag);
        self.connect_keys(pin);
        let drop = gtk::DropTarget::new(gdk::FileList::static_type(), gdk::DragAction::COPY);
        let weak = Rc::downgrade(self);
        drop.connect_drop(move |_, value, _, _| {
            let Some(manager) = weak.upgrade() else {
                return false;
            };
            let Ok(list) = value.get::<gdk::FileList>() else {
                return false;
            };
            let files = list
                .files()
                .iter()
                .filter_map(gio::File::path)
                .collect::<Vec<_>>();
            glib::spawn_future_local(async move {
                if let Err(error) = manager.paste(PasteSource::Files(files), None).await {
                    manager.report(error);
                }
            });
            true
        });
        pin.area.add_controller(drop);
    }

    fn connect_keys(self: &Rc<Self>, pin: &Rc<PinWindow>) {
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        keys.connect_key_pressed(move |_, key, _, modifiers| {
            let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) else {
                return glib::Propagation::Proceed;
            };
            let control = modifiers.contains(gdk::ModifierType::CONTROL_MASK);
            let shift = modifiers.contains(gdk::ModifierType::SHIFT_MASK);
            let id = pin.record.borrow().id.clone();
            match key {
                gdk::Key::Alt_L | gdk::Key::Alt_R => {
                    pin.magnifier.set(true);
                    pin.area.queue_draw();
                }
                gdk::Key::Shift_L | gdk::Key::Shift_R if pin.magnifier.get() => {
                    pin.hex.set(!pin.hex.get());
                    pin.area.queue_draw();
                }
                gdk::Key::Escape if shift => manager.destroy_selected(&id),
                gdk::Key::Escape => manager.close_selected(&id),
                gdk::Key::w | gdk::Key::W if control => manager.close_selected(&id),
                gdk::Key::space => manager.edit(&pin),
                gdk::Key::c | gdk::Key::C if control => {
                    let manager = manager.clone();
                    let pin = pin.clone();
                    glib::spawn_future_local(async move {
                        if let Err(error) = manager.copy(&pin).await {
                            manager.report(error);
                        }
                    });
                }
                gdk::Key::c | gdk::Key::C if pin.magnifier.get() => {
                    if let Some(color) = pin.color_at_pointer() {
                        pin.area
                            .clipboard()
                            .set_text(&format_color(color, pin.hex.get()));
                    }
                }
                gdk::Key::s | gdk::Key::S if control && shift => {
                    if let Err(error) = manager.quick_save(&pin) {
                        manager.report(error);
                    }
                }
                gdk::Key::s | gdk::Key::S if control => manager.save_dialog(&pin),
                gdk::Key::p | gdk::Key::P if control => {
                    if let Err(error) = manager.print(&pin) {
                        manager.report(error);
                    }
                }
                gdk::Key::_1 if pin.animation.borrow().is_some() => manager.step_frame(&pin, -1),
                gdk::Key::_2 if pin.animation.borrow().is_some() => manager.step_frame(&pin, 1),
                gdk::Key::_1 => {
                    manager.change(&pin, |r| r.rotation = (r.rotation - 90.0).rem_euclid(360.0));
                    manager.resize(&pin);
                }
                gdk::Key::_2 => {
                    manager.change(&pin, |r| r.rotation = (r.rotation + 90.0).rem_euclid(360.0));
                    manager.resize(&pin);
                }
                gdk::Key::_3 => {
                    manager.change(&pin, |r| r.flip_x = !r.flip_x);
                    pin.area.queue_draw();
                }
                gdk::Key::_4 => {
                    manager.change(&pin, |r| r.flip_y = !r.flip_y);
                    pin.area.queue_draw();
                }
                gdk::Key::p | gdk::Key::P if !control && pin.animation.borrow().is_some() => {
                    pin.paused.set(!pin.paused.get())
                }
                gdk::Key::plus | gdk::Key::equal | gdk::Key::KP_Add => {
                    if control {
                        manager.change(&pin, |r| r.opacity = (r.opacity + 0.05).min(1.0));
                        pin.window.set_opacity(pin.record.borrow().opacity);
                    } else {
                        manager.change(&pin, |r| r.zoom = (r.zoom * 1.1).min(32.0));
                        manager.resize(&pin);
                    }
                }
                gdk::Key::minus | gdk::Key::KP_Subtract => {
                    if control {
                        manager.change(&pin, |r| r.opacity = (r.opacity - 0.05).max(0.05));
                        pin.window.set_opacity(pin.record.borrow().opacity);
                    } else {
                        manager.change(&pin, |r| r.zoom = (r.zoom / 1.1).max(0.02));
                        manager.resize(&pin);
                    }
                }
                _ => return glib::Propagation::Proceed,
            }
            glib::Propagation::Stop
        });
        let view = Rc::downgrade(pin);
        keys.connect_key_released(move |_, key, _, _| {
            if matches!(key, gdk::Key::Alt_L | gdk::Key::Alt_R)
                && let Some(pin) = view.upgrade()
            {
                pin.magnifier.set(false);
                pin.area.queue_draw();
            }
        });
        pin.area.add_controller(keys);
    }

    fn change(self: &Rc<Self>, pin: &Rc<PinWindow>, callback: impl FnOnce(&mut PinRecord)) {
        callback(&mut pin.record.borrow_mut());
        let record = pin.record.borrow().clone();
        if let Some(stored) = self
            .store
            .borrow_mut()
            .state
            .pins
            .iter_mut()
            .find(|p| p.id == record.id)
        {
            *stored = record;
        }
        pin.area.queue_draw();
        self.schedule_save();
    }

    fn resize(self: &Rc<Self>, pin: &Rc<PinWindow>) {
        let manager = self.clone();
        let pin = pin.clone();
        glib::spawn_future_local(async move {
            if let Err(error) = manager.configure_pin(&pin, false).await {
                manager.report(error);
            }
        });
    }

    fn drag_update(self: &Rc<Self>, pin: &Rc<PinWindow>) {
        if pin.moving.replace(true) {
            return;
        }
        let manager = self.clone();
        let pin = pin.clone();
        let drag = pin.drag.borrow().clone();
        glib::spawn_future_local(async move {
            let result = async {
                let Some(drag) = drag else {
                    return Ok(());
                };
                let pointer = manager.bridge.pointer().await?;
                if drag.edges.iter().any(|v| *v) {
                    let (base_w, base_h) = pin.rotated_size();
                    let old_w = base_w * drag.start.zoom;
                    let old_h = base_h * drag.start.zoom;
                    let left = drag.edges[0];
                    let right = drag.edges[1];
                    let top = drag.edges[2];
                    let bottom = drag.edges[3];
                    let mut zoom = drag.start.zoom;
                    if left {
                        zoom = (drag.start.x + old_w - pointer.x) / base_w;
                    } else if right {
                        zoom = (pointer.x - drag.start.x) / base_w;
                    }
                    if top {
                        zoom = (drag.start.y + old_h - pointer.y) / base_h;
                    } else if bottom {
                        zoom = (pointer.y - drag.start.y) / base_h;
                    }
                    zoom = zoom.clamp(0.02, 32.0);
                    manager.change(&pin, |r| {
                        r.zoom = zoom;
                        if left {
                            r.x = drag.start.x + old_w - base_w * zoom;
                        }
                        if top {
                            r.y = drag.start.y + old_h - base_h * zoom;
                        }
                    });
                } else {
                    let position = manager.snap_position(
                        &pin,
                        Point {
                            x: pointer.x - drag.anchor.x,
                            y: pointer.y - drag.anchor.y,
                        },
                    );
                    manager.change(&pin, |r| {
                        r.x = position.x;
                        r.y = position.y;
                    });
                }
                manager.configure_pin(&pin, false).await
            }
            .await;
            pin.moving.set(false);
            if let Err(error) = result {
                manager.report(error);
            }
        });
    }

    fn snap_position(&self, pin: &PinWindow, mut point: Point) -> Point {
        let (width, height) = pin.dimensions();
        let (width, height) = (width as f64, height as f64);
        let mut vertical = Vec::new();
        let mut horizontal = Vec::new();
        if let Some(display) = gdk::Display::default() {
            let monitors = display.monitors();
            for index in 0..monitors.n_items() {
                if let Some(monitor) = monitors
                    .item(index)
                    .and_then(|m| m.downcast::<gdk::Monitor>().ok())
                {
                    let rect = monitor.geometry();
                    vertical.extend([rect.x() as f64, rect.x() as f64 + rect.width() as f64]);
                    horizontal.extend([rect.y() as f64, rect.y() as f64 + rect.height() as f64]);
                }
            }
        }
        for other in self.windows.borrow().values() {
            if other.record.borrow().id == pin.record.borrow().id || !other.window.is_visible() {
                continue;
            }
            let record = other.record.borrow();
            let (w, h) = other.dimensions();
            vertical.extend([record.x, record.x + w as f64]);
            horizontal.extend([record.y, record.y + h as f64]);
        }
        point.x = snap_axis(point.x, width, &vertical, 12.0);
        point.y = snap_axis(point.y, height, &horizontal, 12.0);
        point
    }

    fn start_animation(self: &Rc<Self>, pin: &Rc<PinWindow>) {
        if pin.animation.borrow().is_none() {
            return;
        }
        let weak = Rc::downgrade(self);
        let view = Rc::downgrade(pin);
        let timer = glib::timeout_add_local(Duration::from_millis(16), move || {
            let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) else {
                return glib::ControlFlow::Break;
            };
            if pin.paused.get() || !pin.window.is_visible() {
                pin.last_frame.set(Instant::now());
                return glib::ControlFlow::Continue;
            }
            let duration = pin
                .animation
                .borrow()
                .as_ref()
                .and_then(|a| a.frames.get(pin.frame.get()))
                .map(|f| f.1 as f64 / pin.speed.get())
                .unwrap_or(100.0);
            if pin.last_frame.get().elapsed().as_secs_f64() * 1000.0 >= duration {
                manager.step_frame_internal(&pin, 1);
                pin.last_frame.set(Instant::now());
            }
            glib::ControlFlow::Continue
        });
        *pin.timer.borrow_mut() = Some(timer);
    }

    fn step_frame(&self, pin: &PinWindow, direction: i32) {
        pin.paused.set(true);
        self.step_frame_internal(pin, direction);
    }
    fn step_frame_internal(&self, pin: &PinWindow, direction: i32) {
        let animation = pin.animation.borrow();
        let Some(animation) = animation.as_ref() else {
            return;
        };
        if animation.frames.is_empty() {
            return;
        }
        let index = (pin.frame.get() as i64 + i64::from(direction))
            .rem_euclid(animation.frames.len() as i64) as usize;
        pin.frame.set(index);
        pin.document.borrow_mut().image = std::sync::Arc::new(animation.frames[index].0.clone());
        match pin.document.borrow().render_surface() {
            Ok(surface) => {
                *pin.surface.borrow_mut() = surface;
                pin.area.queue_draw();
            }
            Err(error) => self.report(error),
        }
    }

    fn edit(&self, pin: &PinWindow) {
        if let Some(editor) = self.editor.borrow().as_ref() {
            *pin.edit_image.borrow_mut() = Some(pin.document.borrow().image.clone());
            let record = pin.record.borrow();
            editor(
                pin.document.borrow().clone(),
                Point {
                    x: record.x,
                    y: record.y,
                },
                record.id.clone(),
            );
        }
    }

    pub fn update_document(self: &Rc<Self>, id: &str, document: Document) -> Result<()> {
        let pin = self
            .windows
            .borrow()
            .get(id)
            .cloned()
            .context("待编辑的贴图已经关闭")?;
        let edit_image = pin.edit_image.borrow().clone();
        let same_pixels = std::sync::Arc::ptr_eq(&pin.document.borrow().image, &document.image)
            || edit_image.is_some_and(|source| std::sync::Arc::ptr_eq(&source, &document.image));
        let asset = if same_pixels {
            pin.record.borrow().asset.clone()
        } else {
            self.store.borrow_mut().add_asset(&document)?
        };
        let surface = document.render_surface()?;
        let mut record = pin.record.borrow().clone();
        record.asset = asset;
        record.annotations = document.annotations.clone();
        crate::preferences::save_change(&self.store, |store| {
            *store
                .state
                .pins
                .iter_mut()
                .find(|stored| stored.id == id)
                .context("待编辑的贴图记录已经删除")? = record.clone();
            Ok(())
        })?;
        if !same_pixels {
            *pin.animation.borrow_mut() = None;
        }
        *pin.record.borrow_mut() = record;
        *pin.document.borrow_mut() = document;
        *pin.surface.borrow_mut() = surface;
        self.resize(&pin);
        Ok(())
    }

    async fn copy(&self, pin: &PinWindow) -> Result<()> {
        let image = pin.export_image()?;
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::DynamicImage::ImageRgba8(image).write_to(&mut bytes, image::ImageFormat::Png)?;
        let png = gdk::ContentProvider::for_bytes(
            "image/png",
            &glib::Bytes::from_owned(bytes.into_inner()),
        );
        let asset_path = self.store.borrow().asset_path(&pin.record.borrow().asset)?;
        let mut providers = vec![png];
        let record = pin.record.borrow();
        if pin.animation.borrow().is_some()
            && pin.document.borrow().annotations.is_empty()
            && record.rotation.rem_euclid(360.0) == 0.0
            && !record.flip_x
            && !record.flip_y
        {
            let mime = if asset_path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("gif"))
            {
                "image/gif"
            } else {
                "image/apng"
            };
            providers.insert(
                0,
                gdk::ContentProvider::for_bytes(
                    mime,
                    &glib::Bytes::from_owned(std::fs::read(&asset_path)?),
                ),
            );
        }
        pin.area
            .clipboard()
            .set_content(Some(&gdk::ContentProvider::new_union(&providers)))?;
        Ok(())
    }

    fn save_dialog(self: &Rc<Self>, pin: &Rc<PinWindow>) {
        let manager = self.clone();
        let pin = pin.clone();
        glib::spawn_future_local(async move {
            let result = async {
                let dialog = gtk::FileDialog::builder()
                    .title("保存贴图")
                    .initial_name(manager.filename()?)
                    .build();
                dialog.set_initial_folder(Some(&gio::File::for_path(
                    crate::settings::save_directory(&manager.settings),
                )));
                let filter = gtk::FileFilter::new();
                filter.set_name(Some("图片（PNG、JPEG、WebP、BMP、TIFF）"));
                for suffix in ["png", "jpg", "jpeg", "webp", "bmp", "tif", "tiff"] {
                    filter.add_suffix(suffix);
                }
                let filters = gio::ListStore::new::<gtk::FileFilter>();
                filters.append(&filter);
                dialog.set_filters(Some(&filters));
                let file = match dialog.save_future(Some(&pin.window)).await {
                    Ok(file) => file,
                    Err(error) if error.matches(gtk::DialogError::Dismissed) => return Ok(()),
                    Err(error) => return Err(error.into()),
                };
                let path = file.path().context("只能保存到本地文件")?;
                save_image(
                    &pin.export_image()?,
                    &path,
                    manager.settings.int("image-quality").clamp(1, 100) as u8,
                )?;
                Ok::<(), anyhow::Error>(())
            }
            .await;
            if let Err(error) = result {
                manager.report(error);
            }
        });
    }

    fn filename(&self) -> Result<String> {
        let name = glib::DateTime::now_local()?.format(&self.settings.string("file-pattern"))?;
        let name = if name.is_empty() {
            "Snapwell"
        } else {
            name.as_str()
        };
        ensure!(
            Path::new(name).file_name().is_some_and(|part| part == name),
            "文件名模板不能包含目录"
        );
        Ok(format!("{name}.{}", self.settings.string("image-format")))
    }

    fn quick_save(&self, pin: &PinWindow) -> Result<()> {
        let directory = crate::settings::save_directory(&self.settings);
        std::fs::create_dir_all(&directory)?;
        let filename = self.filename()?;
        let mut path = directory.join(&filename);
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("Snapwell")
            .to_owned();
        let extension = path
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("png")
            .to_owned();
        let mut index = 1u32;
        while path.exists() {
            path = directory.join(format!("{stem}-{index}.{extension}"));
            index = index.checked_add(1).context("同名文件过多")?;
        }
        save_image(
            &pin.export_image()?,
            &path,
            self.settings.int("image-quality").clamp(1, 100) as u8,
        )?;
        let notification = gio::Notification::new("贴图已保存");
        notification.set_body(Some(&path.to_string_lossy()));
        self.app
            .send_notification(Some("image-saved"), &notification);
        Ok(())
    }

    fn print(&self, pin: &PinWindow) -> Result<()> {
        content::print_image(&pin.export_image()?, Some(&pin.window))?;
        Ok(())
    }

    fn context_menu(self: &Rc<Self>, pin: &Rc<PinWindow>, x: f64, y: f64) {
        let menu = gtk::Popover::new();
        menu.set_has_arrow(false);
        menu.set_parent(&pin.area);
        menu.set_pointing_to(Some(&gdk::Rectangle::new(x as i32, y as i32, 1, 1)));
        let list = gtk::Box::new(gtk::Orientation::Vertical, 2);
        list.set_margin_top(6);
        list.set_margin_bottom(6);
        list.set_margin_start(6);
        list.set_margin_end(6);
        let actions = [
            ("复制图像  Ctrl+C", "copy"),
            ("保存图像  Ctrl+S", "save"),
            ("快速保存  Ctrl+Shift+S", "quick-save"),
            ("打印  Ctrl+P", "print"),
            ("编辑标注  Space", "edit"),
            ("缩略图", "thumbnail"),
            ("鼠标穿透", "through"),
            ("隐藏全部贴图", "hide"),
            ("关闭（可恢复）", "close"),
            ("销毁贴图", "destroy"),
        ];
        for (label, action) in actions {
            let button = gtk::Button::with_label(label);
            button.add_css_class("flat");
            let weak = Rc::downgrade(self);
            let view = Rc::downgrade(pin);
            let popover = menu.downgrade();
            button.connect_clicked(move |_| {
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
                let (Some(manager), Some(pin)) = (weak.upgrade(), view.upgrade()) else {
                    return;
                };
                let id = pin.record.borrow().id.clone();
                match action {
                    "copy" => {
                        let manager = manager.clone();
                        glib::spawn_future_local(async move {
                            if let Err(error) = manager.copy(&pin).await {
                                manager.report(error);
                            }
                        });
                    }
                    "save" => manager.save_dialog(&pin),
                    "quick-save" => {
                        if let Err(error) = manager.quick_save(&pin) {
                            manager.report(error);
                        }
                    }
                    "print" => {
                        if let Err(error) = manager.print(&pin) {
                            manager.report(error);
                        }
                    }
                    "edit" => manager.edit(&pin),
                    "thumbnail" => {
                        manager.change(&pin, |r| r.thumbnail = !r.thumbnail);
                        manager.resize(&pin);
                    }
                    "through" => {
                        manager.change(&pin, |r| r.click_through = !r.click_through);
                        set_input_region(&pin, pin.record.borrow().click_through);
                    }
                    "hide" => manager.hide_all(),
                    "close" => manager.close_selected(&id),
                    "destroy" => manager.destroy_selected(&id),
                    _ => {}
                }
            });
            list.append(&button);
        }
        if pin.animation.borrow().is_some() {
            let button = gtk::Button::with_label(if pin.paused.get() {
                "播放动画（P）"
            } else {
                "暂停动画（P）"
            });
            let view = Rc::downgrade(pin);
            let popover = menu.downgrade();
            button.connect_clicked(move |_| {
                if let Some(pin) = view.upgrade() {
                    pin.paused.set(!pin.paused.get());
                }
                if let Some(popover) = popover.upgrade() {
                    popover.popdown();
                }
            });
            list.append(&button);
        }
        menu.set_child(Some(&list));
        menu.connect_closed(|menu| menu.unparent());
        menu.popup();
    }

    fn selected_ids(&self, fallback: &str) -> Vec<String> {
        let selected = self.selected.borrow();
        if selected.contains(fallback) {
            selected.iter().cloned().collect()
        } else {
            vec![fallback.into()]
        }
    }
    fn close_selected(self: &Rc<Self>, fallback: &str) {
        let ids = self.selected_ids(fallback);
        if ids.len() > 1 {
            self.confirm_many(ids, false);
        } else {
            self.close_one(fallback);
        }
    }
    fn destroy_selected(self: &Rc<Self>, fallback: &str) {
        let ids = self.selected_ids(fallback);
        if ids.len() > 1 {
            self.confirm_many(ids, true);
        } else {
            self.destroy_one(fallback);
        }
    }
    fn confirm_many(self: &Rc<Self>, ids: Vec<String>, destroy: bool) {
        let manager = self.clone();
        let parent = ids
            .first()
            .and_then(|id| self.windows.borrow().get(id).map(|p| p.window.clone()));
        glib::spawn_future_local(async move {
            let heading = if destroy {
                "销毁所选贴图？"
            } else {
                "关闭所选贴图？"
            };
            let body = format!(
                "将处理 {} 张贴图。{}",
                ids.len(),
                if destroy {
                    "销毁后无法通过贴图快捷键恢复。"
                } else {
                    "可恢复的数量由设置决定。"
                }
            );
            let dialog = adw::AlertDialog::new(Some(heading), Some(&body));
            dialog.add_responses(&[
                ("cancel", "取消"),
                ("confirm", if destroy { "销毁" } else { "关闭" }),
            ]);
            dialog.set_default_response(Some("cancel"));
            dialog.set_close_response("cancel");
            dialog.set_response_appearance("confirm", adw::ResponseAppearance::Destructive);
            if dialog.choose_future(parent.as_ref()).await == "confirm" {
                for id in ids {
                    if destroy {
                        manager.destroy_one(&id);
                    } else {
                        manager.close_one(&id);
                    }
                }
            }
        });
    }

    fn close_one(self: &Rc<Self>, id: &str) {
        if let Err(error) = self
            .store
            .borrow_mut()
            .close_pin(id, self.settings.int("recoverable-closed").max(0) as usize)
        {
            self.report(error);
            return;
        }
        if let Some(pin) = self.windows.borrow_mut().remove(id) {
            pin.window.destroy();
        }
        self.selected.borrow_mut().remove(id);
        self.schedule_save();
    }
    fn destroy_one(self: &Rc<Self>, id: &str) {
        self.store.borrow_mut().destroy_pin(id);
        if let Some(pin) = self.windows.borrow_mut().remove(id) {
            pin.window.destroy();
        }
        self.selected.borrow_mut().remove(id);
        self.schedule_save();
    }

    pub fn toggle(self: &Rc<Self>) {
        self.store.borrow_mut().toggle_images();
        if let Err(error) = self.refresh_groups() {
            self.report(error);
        }
    }
    pub fn show_all(self: &Rc<Self>) {
        self.store.borrow_mut().set_images_visible(true);
        if let Err(error) = self.refresh_groups() {
            self.report(error);
        }
    }
    pub fn hide_all(self: &Rc<Self>) {
        self.store.borrow_mut().set_images_visible(false);
        if let Err(error) = self.refresh_groups() {
            self.report(error);
        }
    }

    pub async fn toggle_click_through(self: &Rc<Self>) -> Result<()> {
        let point = self.bridge.pointer().await?;
        let candidate = self
            .windows
            .borrow()
            .values()
            .filter(|p| p.window.is_visible())
            .filter(|p| {
                let r = p.record.borrow();
                let (w, h) = p.dimensions();
                Rect {
                    x: r.x,
                    y: r.y,
                    width: w as f64,
                    height: h as f64,
                }
                .contains(point)
            })
            .max_by_key(|p| p.last_focused.get())
            .cloned();
        if let Some(pin) = candidate {
            self.change(&pin, |record| record.click_through = !record.click_through);
            set_input_region(&pin, pin.record.borrow().click_through);
        } else {
            self.clear_click_through();
        }
        Ok(())
    }

    pub fn clear_click_through(&self) {
        for pin in self.windows.borrow().values() {
            pin.record.borrow_mut().click_through = false;
            set_input_region(pin, false);
        }
        let mut store = self.store.borrow_mut();
        for pin in &mut store.state.pins {
            pin.click_through = false;
        }
        if let Err(error) = store.save() {
            self.report(error);
        }
    }

    pub fn refresh_groups(self: &Rc<Self>) -> Result<()> {
        let (records, group) = {
            let store = self.store.borrow();
            (store.state.pins.clone(), store.state.active_group.clone())
        };
        let ids: HashSet<_> = records
            .iter()
            .filter(|r| r.status != PinStatus::Closed)
            .map(|r| r.id.as_str())
            .collect();
        self.selected.borrow_mut().retain(|id| {
            records.iter().any(|record| {
                record.id == *id && record.group == group && record.status == PinStatus::Visible
            })
        });
        let obsolete = self
            .windows
            .borrow()
            .keys()
            .filter(|id| !ids.contains(id.as_str()))
            .cloned()
            .collect::<Vec<_>>();
        for id in obsolete {
            if let Some(pin) = self.windows.borrow_mut().remove(&id) {
                pin.window.destroy();
            }
        }
        for record in records {
            let visible = record.group == group && record.status == PinStatus::Visible;
            if let Some(pin) = self.windows.borrow().get(&record.id).cloned() {
                *pin.record.borrow_mut() = record;
                pin.window.set_visible(visible);
                pin.area.queue_draw();
                if visible {
                    self.resize(&pin);
                }
            } else if visible {
                let manager = self.clone();
                glib::spawn_future_local(async move {
                    if let Err(error) = manager.open_record(record, false, false).await {
                        manager.report(error);
                    }
                });
            }
        }
        self.store.borrow().save()?;
        Ok(())
    }

    pub fn close_all(self: &Rc<Self>) {
        self.closing.set(true);
        if let Some(timer) = self.save_timer.borrow_mut().take() {
            timer.remove();
        }
        for (_, pin) in self.windows.borrow_mut().drain() {
            pin.window.destroy();
        }
        let mut store = self.store.borrow_mut();
        store.purge_closed();
        if !self.settings.boolean("auto-backup") {
            store.state.pins.clear();
        }
        if let Err(error) = store.collect_unused_assets() {
            self.report(error);
        }
    }

    fn schedule_save(self: &Rc<Self>) {
        if self.save_timer.borrow().is_some() {
            return;
        }
        let weak = Rc::downgrade(self);
        let timer = glib::timeout_add_local_once(Duration::from_millis(150), move || {
            if let Some(manager) = weak.upgrade() {
                manager.save_timer.borrow_mut().take();
                if let Err(error) = manager.store.borrow().save() {
                    manager.report(error);
                }
            }
        });
        *self.save_timer.borrow_mut() = Some(timer);
    }

    fn report(&self, error: anyhow::Error) {
        eprintln!("Snapwell: {error:#}");
        let notification = gio::Notification::new("Snapwell 无法完成操作");
        notification.set_body(Some(&format!("{error:#}")));
        self.app
            .send_notification(Some("operation-error"), &notification);
    }
}

impl PinWindow {
    fn rotated_size(&self) -> (f64, f64) {
        let doc = self.document.borrow();
        let r = self.record.borrow().rotation.to_radians();
        rotated_size(doc.image.width() as f64, doc.image.height() as f64, r)
    }
    fn effective_zoom(&self) -> f64 {
        let record = self.record.borrow();
        let zoom = record.zoom.clamp(0.02, 32.0);
        if record.thumbnail {
            let (w, h) = self.rotated_size();
            zoom.min(160.0 / w).min(120.0 / h)
        } else {
            zoom
        }
    }
    fn dimensions(&self) -> (i32, i32) {
        let (w, h) = self.rotated_size();
        let zoom = self.effective_zoom();
        (
            (w * zoom).ceil().clamp(16.0, 16_384.0) as i32,
            (h * zoom).ceil().clamp(16.0, 16_384.0) as i32,
        )
    }
    fn paint(
        &self,
        context: &cairo::Context,
        width: i32,
        height: i32,
        selected: bool,
    ) -> Result<()> {
        let record = self.record.borrow();
        let document = self.document.borrow();
        context.save()?;
        context.translate(width as f64 / 2.0, height as f64 / 2.0);
        context.scale(self.effective_zoom(), self.effective_zoom());
        context.rotate(record.rotation.to_radians());
        context.scale(
            if record.flip_x { -1.0 } else { 1.0 },
            if record.flip_y { -1.0 } else { 1.0 },
        );
        context.set_source_surface(
            &*self.surface.borrow(),
            -(document.image.width() as f64) / 2.0,
            -(document.image.height() as f64) / 2.0,
        )?;
        context.paint()?;
        context.restore()?;
        if selected {
            context.set_source_rgba(0.2, 0.55, 1.0, 0.9);
            context.set_line_width(2.0);
            context.rectangle(
                1.0,
                1.0,
                (width - 2).max(0) as f64,
                (height - 2).max(0) as f64,
            );
            context.stroke()?;
        }
        drop(record);
        drop(document);
        if self.magnifier.get() {
            self.paint_magnifier(context, width, height)?;
        }
        Ok(())
    }

    fn image_point(&self, local: Point) -> Point {
        let record = self.record.borrow();
        let zoom = self.effective_zoom();
        let dx = (local.x - self.area.width() as f64 / 2.0) / zoom;
        let dy = (local.y - self.area.height() as f64 / 2.0) / zoom;
        let angle = -record.rotation.to_radians();
        let mut x = dx * angle.cos() - dy * angle.sin();
        let mut y = dx * angle.sin() + dy * angle.cos();
        if record.flip_x {
            x = -x;
        }
        if record.flip_y {
            y = -y;
        }
        let doc = self.document.borrow();
        Point {
            x: x + doc.image.width() as f64 / 2.0,
            y: y + doc.image.height() as f64 / 2.0,
        }
    }

    fn color_at_pointer(&self) -> Option<[u8; 4]> {
        surface_pixel(&self.surface.borrow(), self.image_point(self.pointer.get()))
    }
    fn paint_magnifier(&self, context: &cairo::Context, width: i32, height: i32) -> Result<()> {
        let point = self.image_point(self.pointer.get());
        let Some(color) = self.color_at_pointer() else {
            return Ok(());
        };
        let x = if self.pointer.get().x > width as f64 / 2.0 {
            8.0
        } else {
            (width as f64 - 150.0).max(8.0)
        };
        let y = (height as f64 - 170.0).max(8.0);
        context.save()?;
        context.rectangle(x, y, 140.0, 140.0);
        context.clip();
        context.translate(x + 70.0, y + 70.0);
        context.scale(8.0, 8.0);
        context.set_source_surface(&*self.surface.borrow(), -point.x, -point.y)?;
        context.source().set_filter(cairo::Filter::Nearest);
        context.paint()?;
        context.restore()?;
        context.set_source_rgb(0.0, 0.0, 0.0);
        context.rectangle(x, y + 140.0, 140.0, 25.0);
        context.fill()?;
        context.set_source_rgb(1.0, 1.0, 1.0);
        context.set_font_size(12.0);
        context.move_to(x + 6.0, y + 157.0);
        context.show_text(&format_color(color, self.hex.get()))?;
        context.set_source_rgb(1.0, 0.1, 0.1);
        context.set_line_width(1.0);
        context.rectangle(x + 66.0, y + 66.0, 8.0, 8.0);
        context.stroke()?;
        Ok(())
    }

    fn export_image(&self) -> Result<RgbaImage> {
        let record = self.record.borrow();
        let surface = self.document.borrow().render_surface()?;
        let (w, h) = rotated_size(
            surface.width() as f64,
            surface.height() as f64,
            record.rotation.to_radians(),
        );
        let output =
            cairo::ImageSurface::create(cairo::Format::ARgb32, w.ceil() as i32, h.ceil() as i32)?;
        let context = cairo::Context::new(&output)?;
        context.translate(w / 2.0, h / 2.0);
        context.rotate(record.rotation.to_radians());
        context.scale(
            if record.flip_x { -1.0 } else { 1.0 },
            if record.flip_y { -1.0 } else { 1.0 },
        );
        context.set_source_surface(
            &surface,
            -(surface.width() as f64) / 2.0,
            -(surface.height() as f64) / 2.0,
        )?;
        context.paint()?;
        surface_image(&output)
    }
}

fn set_input_region(pin: &PinWindow, through: bool) {
    if let Some(surface) = pin.window.surface() {
        if through {
            surface.set_input_region(Some(&cairo::Region::create()));
        } else {
            surface.set_input_region(None);
        }
        // Wayland applies the new input region with the next surface commit.
        pin.area.queue_draw();
    }
}
fn rotated_size(width: f64, height: f64, angle: f64) -> (f64, f64) {
    let c = if angle.cos().abs() < 1e-10 {
        0.0
    } else {
        angle.cos().abs()
    };
    let s = if angle.sin().abs() < 1e-10 {
        0.0
    } else {
        angle.sin().abs()
    };
    (width * c + height * s, width * s + height * c)
}
fn snap_axis(value: f64, size: f64, edges: &[f64], threshold: f64) -> f64 {
    edges
        .iter()
        .flat_map(|edge| [*edge, *edge - size])
        .min_by(|a, b| (a - value).abs().total_cmp(&(b - value).abs()))
        .filter(|edge| (*edge - value).abs() <= threshold)
        .unwrap_or(value)
}
fn format_color(color: [u8; 4], hex: bool) -> String {
    if hex {
        format!("#{:02X}{:02X}{:02X}", color[0], color[1], color[2])
    } else {
        format!("{}, {}, {}", color[0], color[1], color[2])
    }
}
fn surface_pixel(surface: &cairo::ImageSurface, point: Point) -> Option<[u8; 4]> {
    if point.x < 0.0
        || point.y < 0.0
        || point.x >= surface.width() as f64
        || point.y >= surface.height() as f64
    {
        return None;
    }
    let mut output = None;
    surface
        .with_data(|data| {
            let offset =
                point.y.floor() as usize * surface.stride() as usize + point.x.floor() as usize * 4;
            let word = u32::from_ne_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]);
            let a = word >> 24;
            let channel = |shift: u32| {
                (((word >> shift) & 255) * 255 + a / 2)
                    .checked_div(a)
                    .unwrap_or(0)
                    .min(255) as u8
            };
            output = Some([channel(16), channel(8), channel(0), a as u8]);
        })
        .ok()?;
    output
}
fn parse_file_list(text: &str) -> Vec<PathBuf> {
    text.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#'))
        .filter_map(|uri| gio::File::for_uri(uri).path())
        .collect()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    #[test]
    fn snapping_uses_nearest_either_edge_and_preserves_distant_positions() {
        assert_eq!(snap_axis(97.0, 80.0, &[100.0, 400.0], 12.0), 100.0);
        assert_eq!(snap_axis(315.0, 80.0, &[100.0, 400.0], 12.0), 320.0);
        assert_eq!(snap_axis(220.0, 80.0, &[100.0, 400.0], 12.0), 220.0);
    }
    #[test]
    fn rotation_swaps_image_bounds_and_color_reads_native_argb() -> Result<()> {
        let (w, h) = rotated_size(200.0, 100.0, std::f64::consts::FRAC_PI_2);
        assert_eq!((w, h), (100.0, 200.0));
        let image = RgbaImage::from_pixel(2, 2, image::Rgba([200, 100, 50, 128]));
        let surface = snapwell::document::image_surface(&image)?;
        assert_eq!(surface_pixel(&surface, Point { x: -1.0, y: 0.0 }), None);
        let color = surface_pixel(&surface, Point { x: 0.0, y: 0.0 }).context("missing pixel")?;
        assert_eq!(color[3], 128);
        assert!((i32::from(color[0]) - 200).abs() <= 1);
        Ok(())
    }

    #[test]
    #[ignore = "requires the isolated GNOME Shell test session and Snapwell extension"]
    fn native_pin_lifecycle() -> Result<()> {
        ensure!(
            std::env::var("SNAPWELL_TEST_SESSION").as_deref() == Ok("1"),
            "运行 scripts/test-session.sh 以隔离用户桌面"
        );
        gtk::init()?;
        adw::init()?;
        glib::MainContext::default().block_on(async {
            let app = adw::Application::builder()
                .application_id("org.snapwell.Snapwell")
                .build();
            app.register(None::<&gio::Cancellable>)?;
            ensure!(!app.is_remote(), "测试会话中已存在 Snapwell 主进程");
            let settings = crate::settings::load(None)?;
            let path =
                glib::user_data_dir().join(format!("pin-test-{}", glib::uuid_string_random()));
            let store = Rc::new(RefCell::new(Store::open(path.clone())?));
            let manager = PinManager::new(&app, Bridge::connect().await?, &settings, store.clone());
            let result = async {
                let document = Document::new(RgbaImage::from_pixel(
                    64,
                    40,
                    image::Rgba([30, 120, 200, 255]),
                ));
                let id = manager
                    .add_document_scaled(document, Point { x: 80.0, y: 90.0 }, 5.0 / 3.0)
                    .await?;
                let pin = manager
                    .windows
                    .borrow()
                    .get(&id)
                    .cloned()
                    .context("贴图窗口未创建")?;
                assert!(pin.window.is_mapped());
                assert!(pin.window.surface().is_some());
                assert_eq!(store.borrow().state.pins[0].zoom, 0.6);
                manager.hide_all();
                assert_eq!(store.borrow().state.pins[0].status, PinStatus::Hidden);
                assert!(!pin.window.is_visible());
                manager.show_all();
                glib::timeout_future(Duration::from_millis(120)).await;
                assert!(pin.window.is_visible());
                manager.change(&pin, |record| {
                    record.click_through = true;
                    record.opacity = 0.5;
                });
                set_input_region(&pin, true);
                manager.clear_click_through();
                assert!(!store.borrow().state.pins[0].click_through);
                manager.close_one(&id);
                assert_eq!(store.borrow().state.pins[0].status, PinStatus::Closed);
                manager.paste(PasteSource::Clipboard, None).await?;
                assert_eq!(store.borrow().state.pins[0].status, PinStatus::Visible);
                assert!(manager.windows.borrow().contains_key(&id));
                manager.destroy_one(&id);
                assert!(store.borrow().state.pins.is_empty());
                let asset = store
                    .borrow_mut()
                    .add_asset(&Document::new(RgbaImage::from_pixel(
                        32,
                        24,
                        image::Rgba([30, 200, 70, 255]),
                    )))?;
                let other = store.borrow_mut().create_group("during restore")?;
                store.borrow_mut().state.active_group = "default".into();
                let first = PinRecord {
                    asset: asset.clone(),
                    x: 80.0,
                    y: 90.0,
                    ..Default::default()
                };
                let second = PinRecord {
                    asset,
                    ..Default::default()
                };
                store.borrow_mut().state.pins = vec![first.clone(), second];
                let changed_store = store.clone();
                let changed_manager = manager.clone();
                let expected = Rc::new(RefCell::new(None));
                let changed_expected = expected.clone();
                glib::timeout_add_local_full(Duration::ZERO, glib::Priority::HIGH, move || {
                    {
                        let mut store = changed_store.borrow_mut();
                        store.state.active_group = other.clone();
                        store.state.pins.truncate(1);
                        store.state.pins[0].status = PinStatus::Hidden;
                        *changed_expected.borrow_mut() =
                            Some(serde_json::to_value(&store.state).unwrap());
                    }
                    changed_manager.refresh_groups().unwrap();
                    glib::ControlFlow::Break
                });
                manager.restore().await?;
                assert!(
                    manager
                        .windows
                        .borrow()
                        .values()
                        .all(|pin| !pin.window.is_visible())
                );
                assert_eq!(
                    Some(serde_json::to_value(&store.borrow().state)?),
                    *expected.borrow()
                );
                store.borrow_mut().state.active_group = "default".into();
                manager.show_all();
                let mut shown = None;
                for _ in 0..200 {
                    shown = manager
                        .windows
                        .borrow()
                        .get(&first.id)
                        .filter(|pin| pin.ready.get())
                        .cloned();
                    if shown.is_some() {
                        break;
                    }
                    glib::timeout_future(Duration::from_millis(10)).await;
                }
                let shown = shown.context("hidden restore did not rebuild a ready window")?;
                assert!(shown.window.is_visible());
                assert_eq!(shown.window.opacity(), 1.0);
                let mut color = [0; 4];
                for _ in 0..15 {
                    glib::timeout_future(Duration::from_millis(100)).await;
                    let captured = manager.bridge.capture(false).await?;
                    let screenshot = image::open(&captured.path)?.to_rgba8();
                    let pixel_x = ((96.0 - captured.origin.x) * captured.scale).round() as u32;
                    let pixel_y = ((102.0 - captured.origin.y) * captured.scale).round() as u32;
                    color = screenshot.get_pixel(pixel_x, pixel_y).0;
                    manager.bridge.release(&captured.id).await;
                    if color == [30, 200, 70, 255] {
                        break;
                    }
                }
                assert_eq!(
                    color,
                    [30, 200, 70, 255],
                    "rebuilt hidden pin must render opaque image pixels"
                );
                store.borrow_mut().state.pins.clear();
                manager.refresh_groups()?;

                let apng = path.join("animated.png");
                std::fs::write(&apng, include_bytes!("../tests/fixtures/two-frame.png"))?;
                manager
                    .paste(
                        PasteSource::Files(vec![apng]),
                        Some(Point { x: 160.0, y: 160.0 }),
                    )
                    .await?;
                let apng_id = store.borrow().state.pins[0].id.clone();
                let apng_pin = manager
                    .windows
                    .borrow()
                    .get(&apng_id)
                    .cloned()
                    .context("APNG pin missing")?;
                assert_eq!(
                    apng_pin.animation.borrow().as_ref().map(|a| a.frames.len()),
                    Some(2)
                );
                for _ in 0..50 {
                    if apng_pin.frame.get() == 1 {
                        break;
                    }
                    glib::timeout_future(Duration::from_millis(10)).await;
                }
                apng_pin.paused.set(true);
                assert_eq!(
                    apng_pin.frame.get(),
                    1,
                    "APNG timer must advance to the blue frame"
                );
                assert_eq!(
                    surface_pixel(&apng_pin.surface.borrow(), Point { x: 16.0, y: 12.0 }),
                    Some([10, 20, 220, 255])
                );
                manager.destroy_one(&apng_id);

                let gif = path.join("animated.gif");
                {
                    let mut encoder =
                        image::codecs::gif::GifEncoder::new(std::fs::File::create(&gif)?);
                    encoder.set_repeat(image::codecs::gif::Repeat::Infinite)?;
                    encoder.encode_frames([[220, 10, 20, 255], [10, 20, 220, 255]].map(
                        |color| {
                            image::Frame::from_parts(
                                RgbaImage::from_pixel(64, 40, image::Rgba(color)),
                                0,
                                0,
                                image::Delay::from_numer_denom_ms(100, 1),
                            )
                        },
                    ))?;
                }
                manager
                    .paste(
                        PasteSource::Files(vec![gif]),
                        Some(Point { x: 90.0, y: 100.0 }),
                    )
                    .await?;
                let record = store.borrow().state.pins[0].clone();
                let animated = manager
                    .windows
                    .borrow()
                    .get(&record.id)
                    .cloned()
                    .context("animated pin missing")?;
                let edit = Rc::new(RefCell::new(None));
                let saved_edit = edit.clone();
                manager.set_editor(move |document, _, _| *saved_edit.borrow_mut() = Some(document));
                manager.edit(&animated);
                manager.step_frame_internal(&animated, 1);
                let mut edited = edit
                    .borrow_mut()
                    .take()
                    .context("editor did not receive the source frame")?;
                edited.push(snapwell::document::Annotation {
                    tool: snapwell::document::Tool::Rectangle,
                    points: vec![Point { x: 4.0, y: 4.0 }, Point { x: 28.0, y: 24.0 }],
                    ..Default::default()
                });
                std::fs::rename(
                    path.join("state.json"),
                    path.join("state-before-failure.json"),
                )?;
                std::fs::create_dir(path.join("state.json"))?;
                assert!(manager.update_document(&record.id, edited.clone()).is_err());
                assert!(animated.document.borrow().annotations.is_empty());
                assert_eq!(animated.record.borrow().asset, record.asset);
                std::fs::remove_dir(path.join("state.json"))?;
                std::fs::rename(
                    path.join("state-before-failure.json"),
                    path.join("state.json"),
                )?;
                manager.step_frame_internal(&animated, 1);
                manager.update_document(&record.id, edited)?;
                assert_eq!(animated.record.borrow().asset, record.asset);
                assert_eq!(
                    animated.animation.borrow().as_ref().map(|a| a.frames.len()),
                    Some(2)
                );
                manager.copy(&animated).await?;
                assert!(
                    !manager
                        .bridge
                        .clipboard_types()
                        .await?
                        .iter()
                        .any(|mime| mime == "image/gif")
                );
                manager.close_one(&record.id);
                manager.paste(PasteSource::Clipboard, None).await?;
                assert!(
                    manager.windows.borrow()[&record.id]
                        .animation
                        .borrow()
                        .is_some()
                );
                manager.close_all();
                let restored = PinManager::new(
                    &app,
                    manager.bridge.clone(),
                    &settings,
                    Rc::new(RefCell::new(Store::open(path.clone())?)),
                );
                restored.restore().await?;
                let restored_pin = restored
                    .windows
                    .borrow()
                    .get(&record.id)
                    .cloned()
                    .context("restored animation missing")?;
                assert_eq!(
                    restored_pin
                        .animation
                        .borrow()
                        .as_ref()
                        .map(|a| a.frames.len()),
                    Some(2)
                );
                assert_eq!(restored_pin.document.borrow().annotations.len(), 1);
                restored.close_all();
                Ok::<(), anyhow::Error>(())
            }
            .await;
            manager.close_all();
            std::fs::remove_dir_all(path)?;
            result
        })
    }
}
