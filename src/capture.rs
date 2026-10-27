use crate::{
    bridge::{Bridge, CaptureInfo, Monitor},
    commands::{SnipMode, SnipOptions},
};
use adw::prelude::*;
use anyhow::{Context as _, Result};
use gtk::{cairo, gdk, gio, glib, pango};
use snapwell::{
    document::{Annotation, Document, Tool, paint_preview, surface_image},
    geometry::{Point, Rect},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
};

type Completion = Box<dyn Fn(Rc<CaptureSession>, Document, Point, String)>;
type ReplayHandler = Box<dyn Fn(i32) -> Option<ReplayFrame>>;

#[derive(Clone)]
pub struct ReplayFrame {
    pub document: Document,
    pub rect: Option<Rect>,
    pub scale: f64,
    pub origin: Point,
}

impl ReplayFrame {
    pub fn stage_rect(&self) -> Option<Rect> {
        self.rect.map(|rect| Rect {
            x: self.origin.x + rect.x / self.scale,
            y: self.origin.y + rect.y / self.scale,
            width: rect.width / self.scale,
            height: rect.height / self.scale,
        })
    }
}

#[derive(Clone, Copy)]
enum Drag {
    Select(Point),
    Move(Rect),
    Resize(Rect, i32, i32),
    Draw,
    Edit,
    EditResize(Rect, i32, i32),
}

pub struct CaptureSession {
    app: adw::Application,
    bridge: Bridge,
    settings: gio::Settings,
    pub info: CaptureInfo,
    document: RefCell<Document>,
    live_image: Arc<image::RgbaImage>,
    surface: RefCell<cairo::ImageSurface>,
    pixels: RefCell<image::RgbaImage>,
    pub windows: RefCell<Vec<gtk::Window>>,
    areas: RefCell<Vec<gtk::DrawingArea>>,
    toolbars: RefCell<Vec<gtk::Box>>,
    toolbar_visible: Cell<bool>,
    tool_buttons: RefCell<Vec<(Tool, gtk::ToggleButton)>>,
    spins: RefCell<Vec<(i32, gtk::SpinButton)>>,
    fill_buttons: RefCell<Vec<gtk::CheckButton>>,
    frame_scale: Cell<f64>,
    frame_origin: Cell<Point>,
    replay: RefCell<Option<ReplayHandler>>,
    replaying: Cell<bool>,
    selection: Cell<Option<Rect>>,
    hover: Cell<Option<Rect>>,
    pointer: Cell<Point>,
    drag: Cell<Option<Drag>>,
    start: Cell<Point>,
    tool: Cell<Tool>,
    color: Cell<[f64; 4]>,
    pen_width: Cell<f64>,
    font_size: Cell<f64>,
    text_rotation: Cell<f64>,
    font: RefCell<String>,
    fill: Cell<bool>,
    strength: Cell<f32>,
    pending: RefCell<Option<Annotation>>,
    editing: Cell<Option<usize>>,
    edit_start: RefCell<Option<Annotation>>,
    brush: Cell<bool>,
    hover_busy: Cell<bool>,
    building: Cell<bool>,
    warp_busy: Cell<bool>,
    warp_delta: Cell<Point>,
    polyline: Cell<bool>,
    magnifier: Cell<bool>,
    cross_lines: Cell<bool>,
    hex: Cell<bool>,
    options: SnipOptions,
    edit_position: Option<Point>,
    edit_scale: Cell<f64>,
    on_complete: Completion,
    done: Cell<bool>,
    pub suspended: Cell<bool>,
    error_reported: Cell<bool>,
}

impl CaptureSession {
    #[allow(clippy::too_many_arguments)]
    pub async fn show(
        app: &adw::Application,
        bridge: Bridge,
        settings: &gio::Settings,
        info: CaptureInfo,
        document: Document,
        options: SnipOptions,
        initial: Option<Rect>,
        on_complete: Completion,
    ) -> Result<Rc<Self>> {
        let session = Self::new(
            app,
            bridge,
            settings,
            info,
            document,
            options,
            initial,
            None,
            on_complete,
        )?;
        for monitor in session.info.monitors.clone() {
            if session.done.get() {
                break;
            }
            if let Err(error) = session.build_window(&monitor, true).await {
                let cancelled = session.done.get();
                session.close();
                if cancelled {
                    return Ok(session);
                }
                return Err(error);
            }
            if session.done.get() {
                session.close();
                break;
            }
        }
        session.building.set(false);
        Ok(session)
    }

    pub async fn edit(
        app: &adw::Application,
        bridge: Bridge,
        settings: &gio::Settings,
        document: Document,
        position: Point,
        scale: f64,
        on_complete: Completion,
    ) -> Result<Rc<Self>> {
        anyhow::ensure!(scale.is_finite() && scale > 0.0, "编辑图像比例无效");
        let w = document.image.width();
        let h = document.image.height();
        let monitor = Monitor {
            x: 0.0,
            y: 0.0,
            width: w as f64,
            height: h as f64,
        };
        let info = CaptureInfo {
            id: String::new(),
            path: Default::default(),
            scale: 1.0,
            width: w,
            height: h,
            origin: Point::default(),
            monitors: vec![monitor.clone()],
            windows: vec![],
            cursor: Point::default(),
        };
        let rect = monitor.rect();
        let session = Self::new(
            app,
            bridge,
            settings,
            info,
            document,
            SnipOptions::default(),
            Some(rect),
            Some(position),
            on_complete,
        )?;
        session.edit_scale.set(scale);
        if let Err(error) = session.build_window(&monitor, false).await {
            session.close();
            return Err(error);
        }
        session.building.set(false);
        Ok(session)
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        app: &adw::Application,
        bridge: Bridge,
        settings: &gio::Settings,
        info: CaptureInfo,
        document: Document,
        options: SnipOptions,
        initial: Option<Rect>,
        edit_position: Option<Point>,
        on_complete: Completion,
    ) -> Result<Rc<Self>> {
        let surface = document.render_surface()?;
        let pixels = surface_image(&surface)?;
        let pointer = info.cursor;
        let scale = info.scale;
        let origin = info.origin;
        Ok(Rc::new(Self {
            app: app.clone(),
            bridge,
            settings: settings.clone(),
            info,
            live_image: document.image.clone(),
            document: RefCell::new(document),
            surface: RefCell::new(surface),
            pixels: RefCell::new(pixels),
            windows: RefCell::new(vec![]),
            areas: RefCell::new(vec![]),
            toolbars: RefCell::new(vec![]),
            toolbar_visible: Cell::new(true),
            tool_buttons: RefCell::new(vec![]),
            spins: RefCell::new(vec![]),
            fill_buttons: RefCell::new(vec![]),
            frame_scale: Cell::new(scale),
            frame_origin: Cell::new(origin),
            replay: RefCell::new(None),
            replaying: Cell::new(false),
            selection: Cell::new(initial),
            hover: Cell::new(None),
            pointer: Cell::new(pointer),
            drag: Cell::new(None),
            start: Cell::new(pointer),
            tool: Cell::new(Tool::Select),
            color: Cell::new([0.95, 0.15, 0.2, 1.0]),
            pen_width: Cell::new(3.0),
            font_size: Cell::new(24.0),
            text_rotation: Cell::new(0.0),
            font: RefCell::new(settings.string("text-font").to_string()),
            fill: Cell::new(false),
            strength: Cell::new(10.0),
            pending: RefCell::new(None),
            editing: Cell::new(None),
            edit_start: RefCell::new(None),
            brush: Cell::new(false),
            hover_busy: Cell::new(false),
            building: Cell::new(true),
            warp_busy: Cell::new(false),
            warp_delta: Cell::new(Point::default()),
            polyline: Cell::new(false),
            magnifier: Cell::new(true),
            cross_lines: Cell::new(false),
            hex: Cell::new(true),
            options,
            edit_position,
            edit_scale: Cell::new(1.0),
            on_complete,
            done: Cell::new(false),
            suspended: Cell::new(false),
            error_reported: Cell::new(false),
        }))
    }

    async fn build_window(self: &Rc<Self>, monitor: &Monitor, fullscreen: bool) -> Result<()> {
        if self.done.get() {
            return Ok(());
        }
        let width = if fullscreen {
            monitor.width
        } else {
            monitor.width.clamp(640.0, 1200.0)
        };
        let height = if fullscreen {
            monitor.height
        } else {
            monitor.height.clamp(400.0, 800.0)
        };
        let token = format!("Snapwell:{}", glib::uuid_string_random());
        let window = gtk::Window::builder()
            .application(&self.app)
            .title(&token)
            .decorated(!fullscreen)
            .default_width(width as i32)
            .default_height(height as i32)
            .build();
        let area = gtk::DrawingArea::builder()
            .hexpand(true)
            .vexpand(true)
            .focusable(true)
            .build();
        area.set_cursor_from_name(Some("crosshair"));
        let weak = Rc::downgrade(self);
        let m = monitor.clone();
        area.set_draw_func(move |_, cr, _, _| {
            if let Some(s) = weak.upgrade()
                && let Err(e) = s.draw(cr, &m)
                && !s.error_reported.replace(true)
            {
                eprintln!("Snapwell: {e:#}");
            }
        });
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&area));
        let toolbar = self.toolbar();
        self.toolbars.borrow_mut().push(toolbar.clone());
        toolbar.set_halign(gtk::Align::Center);
        toolbar.set_valign(gtk::Align::End);
        toolbar.set_margin_bottom(16);
        toolbar.set_margin_start(12);
        toolbar.set_margin_end(12);
        if fullscreen {
            overlay.add_overlay(&toolbar);
            window.set_child(Some(&overlay));
        } else {
            area.set_content_width(monitor.width as i32);
            area.set_content_height(monitor.height as i32);
            let scroll = gtk::ScrolledWindow::builder()
                .hexpand(true)
                .vexpand(true)
                .min_content_height(120)
                .child(&overlay)
                .build();
            let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
            layout.append(&scroll);
            layout.append(&toolbar);
            window.set_child(Some(&layout));
        }
        self.attach_input(&area, monitor);
        let toolbar_keys = gtk::EventControllerKey::new();
        toolbar_keys.set_propagation_phase(gtk::PropagationPhase::Capture);
        let weak = Rc::downgrade(self);
        toolbar_keys.connect_key_pressed(move |_, key, _, mods| {
            if key == gdk::Key::space
                && let Some(session) = weak.upgrade()
                && !session.suspended.get()
            {
                return session.key(key, mods);
            }
            glib::Propagation::Proceed
        });
        window.add_controller(toolbar_keys);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            weak.upgrade()
                .map_or(glib::Propagation::Proceed, |s| s.key(key, mods))
        });
        let weak = Rc::downgrade(self);
        keys.connect_key_released(move |_, key, _, _| {
            if (key == gdk::Key::Alt_L || key == gdk::Key::Alt_R)
                && let Some(s) = weak.upgrade()
            {
                s.magnifier.set(s.selection.get().is_none());
                s.redraw();
            }
        });
        window.add_controller(keys);
        let weak = Rc::downgrade(self);
        window.connect_is_active_notify(move |window| {
            if !window.is_active()
                && let Some(session) = weak.upgrade()
            {
                session.schedule_focus_check();
            }
        });
        let weak = Rc::downgrade(self);
        window.connect_close_request(move |_| {
            if let Some(s) = weak.upgrade() {
                s.close();
            }
            glib::Propagation::Proceed
        });
        self.windows.borrow_mut().push(window.clone());
        self.areas.borrow_mut().push(area.clone());
        if fullscreen {
            let display = gdk::Display::default().context("没有可用的 Wayland 显示")?;
            let monitors = display.monitors();
            for i in 0..monitors.n_items() {
                if let Some(m) = monitors
                    .item(i)
                    .and_then(|v| v.downcast::<gdk::Monitor>().ok())
                {
                    let g = m.geometry();
                    if (g.x() as f64 - monitor.x).abs() < 2.0
                        && (g.y() as f64 - monitor.y).abs() < 2.0
                    {
                        window.fullscreen_on_monitor(&m);
                        break;
                    }
                }
            }
        }
        if self.done.get() {
            window.destroy();
            return Ok(());
        }
        window.present();
        area.grab_focus();
        let position = self.edit_position.unwrap_or(Point {
            x: monitor.x,
            y: monitor.y,
        });
        let focus = self.edit_position.is_some() || monitor.rect().contains(self.info.cursor);
        let configured=self.bridge.configure(&token,serde_json::json!({"x":position.x,"y":position.y,"width":width,"height":height,"above":true,"focus":focus,"sticky":false,"kind":if fullscreen{"capture"}else{"editor"}})).await;
        if self.done.get() {
            window.destroy();
            return Ok(());
        }
        configured?;
        if focus {
            area.grab_focus();
        }
        Ok(())
    }

    fn set_tool(&self, tool: Tool) {
        if self.tool.get() == tool {
            return;
        }
        self.commit_pending();
        self.tool.set(tool);
        for (kind, button) in self.tool_buttons.borrow().iter() {
            button.set_active(*kind == tool);
        }
        self.redraw();
    }

    fn update_pending_style(&self) {
        if let Some(annotation) = self.pending.borrow_mut().as_mut() {
            annotation.color = self.color.get();
            annotation.width = self.pen_width.get();
            annotation.font_size = self.font_size.get();
            annotation.font = self.font.borrow().clone();
            annotation.rotation = self.text_rotation.get();
            annotation.fill = self.fill.get();
            annotation.strength = self.strength.get();
        }
        self.redraw();
    }

    fn undo(&self, redo: bool) {
        self.commit_pending();
        if redo {
            self.document.borrow_mut().redo();
        } else {
            self.document.borrow_mut().undo();
        }
        self.refresh();
    }

    fn choose_color(self: &Rc<Self>) {
        if self.suspended.replace(true) {
            return;
        }
        let session = self.clone();
        glib::spawn_future_local(async move {
            let color = session.color.get();
            let initial = gdk::RGBA::new(
                color[0] as f32,
                color[1] as f32,
                color[2] as f32,
                color[3] as f32,
            );
            let result = gtk::ColorDialog::new()
                .choose_rgba_future(session.parent().as_ref(), Some(&initial))
                .await;
            if !session.done.get()
                && let Ok(color) = result
            {
                session.color.set([
                    color.red() as f64,
                    color.green() as f64,
                    color.blue() as f64,
                    color.alpha() as f64,
                ]);
                session.update_pending_style();
            }
            session.resume();
        });
    }

    fn choose_font(self: &Rc<Self>) {
        if self.suspended.replace(true) {
            return;
        }
        let session = self.clone();
        glib::spawn_future_local(async move {
            let mut initial = pango::FontDescription::from_string(&session.font.borrow());
            initial.set_absolute_size(session.font_size.get() * pango::SCALE as f64);
            let result = gtk::FontDialog::new()
                .choose_font_future(session.parent().as_ref(), Some(&initial))
                .await;
            if !session.done.get()
                && let Ok(font) = result
            {
                *session.font.borrow_mut() = font.to_string();
                let size = font.size() as f64 / pango::SCALE as f64
                    * if font.is_size_absolute() {
                        1.0
                    } else {
                        96.0 / 72.0
                    };
                session.font_size.set(size.clamp(6.0, 256.0));
                for (kind, spin) in session.spins.borrow().iter() {
                    if *kind == 1 {
                        spin.set_value(session.font_size.get());
                    }
                }
                session.update_pending_style();
            }
            session.resume();
        });
    }

    fn schedule_focus_check(self: &Rc<Self>) {
        if self.building.get() || self.done.get() || !self.settings.boolean("close-on-focus-loss") {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::idle_add_local_once(move || {
            let Some(session) = weak.upgrade() else {
                return;
            };
            if session.building.get()
                || session.done.get()
                || session.suspended.get()
                || !session.settings.boolean("close-on-focus-loss")
            {
                return;
            }
            if session.windows.borrow().iter().any(gtk::Window::is_active) {
                return;
            }
            let mut active = session.app.active_window().filter(gtk::Window::is_active);
            while let Some(window) = active {
                if session.windows.borrow().iter().any(|own| own == &window) {
                    return;
                }
                active = window.transient_for();
            }
            session.close();
        });
    }

    fn update_hover(self: &Rc<Self>) {
        if self.selection.get().is_some() || self.replaying.get() || self.done.get() {
            self.hover.set(None);
            return;
        }
        let point = self.pointer.get();
        let candidate = self
            .info
            .windows
            .iter()
            .find(|w| w.rect().contains(point))
            .cloned();
        self.hover.set(if self.settings.boolean("detect-windows") {
            candidate.as_ref().map(|w| w.rect())
        } else {
            None
        });
        if !self.settings.boolean("detect-elements")
            || candidate.is_none()
            || self.hover_busy.replace(true)
        {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            loop {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.done.get()
                    || session.suspended.get()
                    || session.replaying.get()
                    || session.selection.get().is_some()
                    || !session.settings.boolean("detect-elements")
                {
                    session.hover_busy.set(false);
                    return;
                }
                let point = session.pointer.get();
                let Some(window) = session
                    .info
                    .windows
                    .iter()
                    .find(|w| w.rect().contains(point))
                    .cloned()
                else {
                    session.hover_busy.set(false);
                    return;
                };
                let control = crate::elements::detect(&window, point).await;
                if session.pointer.get() != point {
                    continue;
                }
                session.hover_busy.set(false);
                if !session.done.get()
                    && !session.suspended.get()
                    && !session.replaying.get()
                    && session.selection.get().is_none()
                {
                    session.hover.set(control.or_else(|| {
                        session
                            .settings
                            .boolean("detect-windows")
                            .then_some(window.rect())
                    }));
                    session.redraw();
                }
                return;
            }
        });
    }

    fn nudge_pointer(self: &Rc<Self>, dx: f64, dy: f64) {
        let before = self.pointer.get();
        let bounds = if self.edit_position.is_some() {
            self.frame_bounds()
        } else {
            Rect {
                x: self.info.origin.x,
                y: self.info.origin.y,
                width: self.info.width as f64 / self.info.scale,
                height: self.info.height as f64 / self.info.scale,
            }
        };
        let step = 1.0 / self.frame_scale.get();
        let point = Point {
            x: (before.x + dx).clamp(bounds.x, (bounds.x + bounds.width - step).max(bounds.x)),
            y: (before.y + dy).clamp(bounds.y, (bounds.y + bounds.height - step).max(bounds.y)),
        };
        self.pointer.set(point);
        if self.drag.get().is_some() {
            let start = self.start.get();
            self.drag_update(point.x - start.x, point.y - start.y);
        }
        self.magnifier.set(true);
        self.update_hover();
        self.redraw();
        let delta = self.warp_delta.get();
        self.warp_delta.set(Point {
            x: delta.x + point.x - before.x,
            y: delta.y + point.y - before.y,
        });
        if self.warp_busy.replace(true) {
            return;
        }
        let weak = Rc::downgrade(self);
        glib::spawn_future_local(async move {
            loop {
                let Some(session) = weak.upgrade() else {
                    return;
                };
                if session.done.get() {
                    session.warp_busy.set(false);
                    return;
                }
                let delta = session.warp_delta.replace(Point::default());
                if delta == Point::default() {
                    session.warp_busy.set(false);
                    return;
                }
                let result = async {
                    let target = if session.edit_position.is_some() {
                        let pointer = session.bridge.pointer().await?;
                        Point {
                            x: pointer.x + delta.x,
                            y: pointer.y + delta.y,
                        }
                    } else {
                        session.pointer.get()
                    };
                    session
                        .bridge
                        .call("WarpPointer", Some(&(target.x, target.y).to_variant()))
                        .await?;
                    Ok::<(), anyhow::Error>(())
                }
                .await;
                if let Err(error) = result {
                    eprintln!("Snapwell: 移动光标失败：{error:#}");
                    session.warp_busy.set(false);
                    return;
                }
            }
        });
    }

    pub fn set_replay_handler(&self, callback: impl Fn(i32) -> Option<ReplayFrame> + 'static) {
        *self.replay.borrow_mut() = Some(Box::new(callback));
    }
    pub fn frame_scale(&self) -> f64 {
        self.frame_scale.get()
    }
    pub fn frame_origin(&self) -> Point {
        self.frame_origin.get()
    }
    pub fn output_scale(&self) -> f64 {
        if self.edit_position.is_some() {
            self.edit_scale.get()
        } else {
            self.frame_scale.get()
        }
    }
    pub fn output_frame(&self) -> ReplayFrame {
        ReplayFrame {
            document: self.full_document(),
            rect: self.pixel_rect(),
            scale: self.output_scale(),
            origin: self.edit_position.unwrap_or(self.frame_origin.get()),
        }
    }
    pub fn output_rect(&self) -> Option<Rect> {
        if self.edit_position.is_some() {
            self.output_frame().stage_rect()
        } else {
            self.rect()
        }
    }

    fn replay_frame(self: &Rc<Self>, direction: i32) {
        self.commit_pending();
        let frame = self
            .replay
            .borrow()
            .as_ref()
            .and_then(|callback| callback(direction));
        if let Some(frame) = frame {
            if let Err(error) = self.apply_frame(frame) {
                eprintln!("Snapwell: 回放失败：{error:#}");
            } else if self.selection.get().is_none() {
                self.update_hover();
            }
        }
    }

    fn apply_frame(&self, frame: ReplayFrame) -> Result<()> {
        anyhow::ensure!(
            frame.scale.is_finite()
                && frame.scale > 0.0
                && frame.origin.x.is_finite()
                && frame.origin.y.is_finite(),
            "历史图像坐标无效"
        );
        let surface = frame.document.render_surface()?;
        let pixels = surface_image(&surface)?;
        let selection = frame
            .rect
            .and_then(|rect| rect.to_pixels(Point::default(), 1.0, pixels.width(), pixels.height()))
            .map(|(x, y, w, h)| Rect {
                x: frame.origin.x + x as f64 / frame.scale,
                y: frame.origin.y + y as f64 / frame.scale,
                width: w as f64 / frame.scale,
                height: h as f64 / frame.scale,
            });
        self.replaying
            .set(!Arc::ptr_eq(&self.live_image, &frame.document.image));
        self.frame_scale.set(frame.scale);
        self.frame_origin.set(frame.origin);
        *self.document.borrow_mut() = frame.document;
        *self.surface.borrow_mut() = surface;
        *self.pixels.borrow_mut() = pixels;
        self.selection.set(selection);
        self.hover.set(None);
        self.drag.set(None);
        self.pending.borrow_mut().take();
        self.editing.set(None);
        self.edit_start.borrow_mut().take();
        self.polyline.set(false);
        self.redraw();
        Ok(())
    }

    fn frame_bounds(&self) -> Rect {
        let document = self.document.borrow();
        Rect {
            x: self.frame_origin.get().x,
            y: self.frame_origin.get().y,
            width: document.image.width() as f64 / self.frame_scale.get(),
            height: document.image.height() as f64 / self.frame_scale.get(),
        }
    }

    fn toolbar(self: &Rc<Self>) -> gtk::Box {
        let bar = gtk::Box::new(gtk::Orientation::Vertical, 5);
        bar.add_css_class("toolbar");
        bar.add_css_class("background");
        bar.add_css_class("card");
        let tools = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(12)
            .min_children_per_line(2)
            .row_spacing(3)
            .column_spacing(3)
            .build();
        let mut first: Option<gtk::ToggleButton> = None;
        for (label, tool) in [
            ("选区", Tool::Select),
            ("矩形", Tool::Rectangle),
            ("椭圆", Tool::Ellipse),
            ("直线", Tool::Line),
            ("箭头", Tool::Arrow),
            ("画笔", Tool::Pencil),
            ("马克笔", Tool::Highlight),
            ("文字", Tool::Text),
            ("马赛克", Tool::Mosaic),
            ("模糊", Tool::Blur),
            ("橡皮", Tool::Eraser),
        ] {
            let button = gtk::ToggleButton::with_label(label);
            button.set_tooltip_text(Some(label));
            if let Some(first) = &first {
                button.set_group(Some(first));
            } else {
                first = Some(button.clone());
                button.set_active(true);
            }
            let weak = Rc::downgrade(self);
            button.connect_toggled(move |button| {
                if button.is_active()
                    && let Some(s) = weak.upgrade()
                {
                    s.set_tool(tool);
                }
            });
            tools.insert(&button, -1);
            self.tool_buttons.borrow_mut().push((tool, button));
        }
        bar.append(&tools);
        let properties = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(8)
            .row_spacing(3)
            .column_spacing(5)
            .build();
        let color = gtk::Button::with_label("颜色…");
        color.set_tooltip_text(Some("画笔颜色"));
        let weak = Rc::downgrade(self);
        color.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.choose_color();
            }
        });
        properties.insert(&color, -1);
        let font = gtk::Button::with_label("字体…");
        let weak = Rc::downgrade(self);
        font.connect_clicked(move |_| {
            if let Some(s) = weak.upgrade() {
                s.choose_font();
            }
        });
        properties.insert(&font, -1);
        for (label, default, min, max, kind) in [
            ("粗细", 3.0, 1.0, 100.0, 0),
            ("字号", 24.0, 6.0, 256.0, 1),
            ("角度", 0.0, -180.0, 180.0, 2),
            ("强度", 10.0, 1.0, 100.0, 3),
        ] {
            let group = gtk::Box::new(gtk::Orientation::Horizontal, 5);
            group.append(&gtk::Label::new(Some(label)));
            let spin = gtk::SpinButton::with_range(min, max, 1.0);
            spin.set_value(default);
            spin.set_tooltip_text(Some(label));
            let weak = Rc::downgrade(self);
            spin.connect_value_changed(move |spin| {
                if let Some(s) = weak.upgrade() {
                    match kind {
                        0 => s.pen_width.set(spin.value()),
                        1 => s.font_size.set(spin.value()),
                        2 => s.text_rotation.set(spin.value()),
                        _ => s.strength.set(spin.value() as f32),
                    }
                    s.update_pending_style();
                }
            });
            group.append(&spin);
            properties.insert(&group, -1);
            self.spins.borrow_mut().push((kind, spin));
        }
        let fill = gtk::CheckButton::with_label("填充 / 区域橡皮");
        let weak = Rc::downgrade(self);
        fill.connect_toggled(move |b| {
            if let Some(s) = weak.upgrade() {
                s.fill.set(b.is_active());
                s.update_pending_style();
            }
        });
        properties.insert(&fill, -1);
        self.fill_buttons.borrow_mut().push(fill);
        let brush = gtk::CheckButton::with_label("自由涂抹模糊 / 马赛克");
        let weak = Rc::downgrade(self);
        brush.connect_toggled(move |button| {
            if let Some(s) = weak.upgrade() {
                s.brush.set(button.is_active());
            }
        });
        properties.insert(&brush, -1);
        bar.append(&properties);
        let row = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .min_children_per_line(1)
            .max_children_per_line(8)
            .row_spacing(3)
            .column_spacing(5)
            .build();
        for (label, redo) in [("撤销", false), ("重做", true)] {
            let button = gtk::Button::with_label(label);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade() {
                    s.undo(redo);
                }
            });
            row.insert(&button, -1);
        }
        for (label, target) in [
            ("复制", "clipboard"),
            ("保存", "file-dialog"),
            ("快速保存", "quick-save"),
            ("贴图", "pin"),
            ("打印", "printer"),
            ("取消", ""),
        ] {
            let button = gtk::Button::with_label(label);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade() {
                    if target.is_empty() {
                        s.close();
                    } else {
                        s.complete(target);
                    }
                }
            });
            row.insert(&button, -1);
        }
        bar.append(&row);
        bar
    }

    fn try_edit_at(&self, point: Point) -> bool {
        let Some(selection) = self.selection.get() else {
            return false;
        };
        if !selection.contains(point)
            || selection_edges(selection, point, 8.0) != (0, 0)
            || (self.tool.get() != Tool::Select && self.editing.get().is_none())
        {
            return false;
        }
        let pixel = self.pixel_point(point);
        let tolerance = 6.0 * self.frame_scale.get();
        let current = self.editing.get().and_then(|index| {
            self.pending
                .borrow()
                .as_ref()
                .filter(|a| annotation_hit(a, pixel, tolerance))
                .map(|a| (index, a.clone()))
        });
        let found = current.or_else(|| {
            self.document
                .borrow()
                .annotations
                .iter()
                .enumerate()
                .rev()
                .find(|(index, a)| {
                    Some(*index) != self.editing.get() && annotation_hit(a, pixel, tolerance)
                })
                .map(|(index, a)| (index, a.clone()))
        });
        let Some((index, annotation)) = found else {
            return false;
        };
        if self.editing.get() != Some(index) {
            self.commit_pending();
            self.set_tool(annotation.tool);
            self.editing.set(Some(index));
            *self.pending.borrow_mut() = Some(annotation.clone());
            self.refresh();
        }
        self.color.set(annotation.color);
        self.pen_width.set(annotation.width);
        self.font_size.set(annotation.font_size);
        self.text_rotation.set(annotation.rotation);
        self.fill.set(annotation.fill);
        self.strength.set(annotation.strength);
        *self.font.borrow_mut() = annotation.font.clone();
        for (kind, spin) in self.spins.borrow().iter() {
            spin.set_value(match kind {
                0 => annotation.width,
                1 => annotation.font_size,
                2 => annotation.rotation,
                _ => annotation.strength as f64,
            });
        }
        for button in self.fill_buttons.borrow().iter() {
            button.set_active(annotation.fill);
        }
        *self.edit_start.borrow_mut() = Some(annotation.clone());
        let bounds = annotation_local_bounds(&annotation);
        let local = rotate_point(pixel, annotation_pivot(&annotation), -annotation.rotation);
        let (h, v) = selection_edges(bounds, local, tolerance);
        self.drag.set(Some(if h != 0 || v != 0 {
            Drag::EditResize(bounds, h, v)
        } else {
            Drag::Edit
        }));
        self.redraw();
        true
    }

    fn attach_input(self: &Rc<Self>, area: &gtk::DrawingArea, monitor: &Monitor) {
        let motion = gtk::EventControllerMotion::new();
        let weak = Rc::downgrade(self);
        let m = monitor.clone();
        motion.connect_motion(move |_, x, y| {
            if let Some(s) = weak.upgrade() {
                let p = Point {
                    x: x + m.x,
                    y: y + m.y,
                };
                if s.done.get() || s.suspended.get() {
                    return;
                }
                s.pointer.set(p);
                if s.polyline.get()
                    && let Some(a) = s.pending.borrow_mut().as_mut()
                    && let Some(last) = a.points.last_mut()
                {
                    *last = s.pixel_point(p);
                }
                s.update_hover();
                s.redraw();
            }
        });
        area.add_controller(motion);
        let gesture = gtk::GestureDrag::new();
        gesture.set_button(1);
        let weak = Rc::downgrade(self);
        let m = monitor.clone();
        gesture.connect_drag_begin(move |_, x, y| {
            if let Some(s) = weak.upgrade() {
                if s.done.get() || s.suspended.get() {
                    return;
                }
                let p = Point {
                    x: x + m.x,
                    y: y + m.y,
                };
                s.start.set(p);
                s.pointer.set(p);
                if s.selection.get().is_none() {
                    s.update_hover();
                }
                if s.try_edit_at(p) {
                    return;
                }
                if s.editing.get().is_some() {
                    s.commit_pending();
                }
                if s.tool.get() != Tool::Select && s.selection.get().is_some_and(|r| r.contains(p))
                {
                    if s.tool.get() == Tool::Text {
                        s.drag.set(None);
                        s.text_dialog(p);
                        return;
                    }
                    let pixel = s.pixel_point(p);
                    if s.polyline.get() {
                        if let Some(a) = s.pending.borrow_mut().as_mut() {
                            a.points.push(pixel);
                        }
                    } else {
                        *s.pending.borrow_mut() = Some(Annotation {
                            tool: s.tool.get(),
                            points: if s.brush.get()
                                && matches!(s.tool.get(), Tool::Mosaic | Tool::Blur)
                            {
                                vec![pixel, pixel, pixel]
                            } else {
                                vec![pixel, pixel]
                            },
                            color: s.color.get(),
                            width: s.pen_width.get(),
                            font_size: s.font_size.get(),
                            font: s.font.borrow().clone(),
                            rotation: s.text_rotation.get(),
                            fill: s.fill.get(),
                            strength: s.strength.get(),
                            ..Default::default()
                        });
                    }
                    s.drag.set(Some(Drag::Draw));
                    return;
                }
                let drag = if let Some(r) = s.selection.get() {
                    let horizontal = if (p.x - r.x).abs() < 8.0 {
                        -1
                    } else if (p.x - r.x - r.width).abs() < 8.0 {
                        1
                    } else {
                        0
                    };
                    let vertical = if (p.y - r.y).abs() < 8.0 {
                        -1
                    } else if (p.y - r.y - r.height).abs() < 8.0 {
                        1
                    } else {
                        0
                    };
                    if (horizontal != 0 || vertical != 0)
                        && p.x >= r.x - 8.0
                        && p.x <= r.x + r.width + 8.0
                        && p.y >= r.y - 8.0
                        && p.y <= r.y + r.height + 8.0
                    {
                        Drag::Resize(r, horizontal, vertical)
                    } else if r.contains(p) {
                        Drag::Move(r)
                    } else {
                        Drag::Select(p)
                    }
                } else {
                    Drag::Select(p)
                };
                if matches!(drag, Drag::Select(_)) {
                    s.selection.set(None);
                    s.update_hover();
                }
                s.drag.set(Some(drag));
            }
        });
        let weak = Rc::downgrade(self);
        gesture.connect_drag_update(move |_, x, y| {
            if let Some(s) = weak.upgrade() {
                s.drag_update(x, y);
            }
        });
        let weak = Rc::downgrade(self);
        gesture.connect_drag_end(move |_, x, y| {
            if let Some(s) = weak.upgrade() {
                s.drag_update(x, y);
                if matches!(s.drag.get(), Some(Drag::Draw)) {
                    if matches!(s.tool.get(), Tool::Line | Tool::Arrow) && x.abs() + y.abs() < 2.0 {
                        s.polyline.set(true);
                    } else if !s.polyline.get() {
                        s.commit_pending();
                    }
                } else if s.editing.get().is_none()
                    && s.tool.get() == Tool::Select
                    && x.abs() + y.abs() < 2.0
                    && let Some(r) = s.hover.get()
                {
                    s.selection.set(Some(r));
                }
                s.drag.set(None);
                s.magnifier.set(false);
                s.redraw();
                if s.tool.get() == Tool::Select
                    && let Some(out) = s.options.output.clone()
                {
                    s.complete(&out);
                }
            }
        });
        area.add_controller(gesture);
        let right = gtk::GestureClick::new();
        right.set_button(3);
        let weak = Rc::downgrade(self);
        right.connect_pressed(move |_, _, _, _| {
            if let Some(s) = weak.upgrade() {
                if s.done.get() || s.suspended.get() {
                    return;
                }
                if s.pending.borrow().is_some() {
                    s.commit_pending();
                } else if s.selection.get().is_some() {
                    s.selection.set(None);
                    s.set_tool(Tool::Select);
                    s.redraw();
                } else {
                    s.close();
                }
            }
        });
        area.add_controller(right);
        let click = gtk::GestureClick::new();
        click.set_button(2);
        let weak = Rc::downgrade(self);
        click.connect_pressed(move |_, _, _, _| {
            if let Some(s) = weak.upgrade() {
                s.complete("pin");
            }
        });
        area.add_controller(click);
        let double = gtk::GestureClick::new();
        double.set_button(1);
        let weak = Rc::downgrade(self);
        double.connect_pressed(move |_, n, _, _| {
            if n == 2
                && let Some(s) = weak.upgrade()
            {
                if s.editing.get().is_some() {
                    if s.pending
                        .borrow()
                        .as_ref()
                        .is_some_and(|a| a.tool == Tool::Text)
                    {
                        s.text_dialog(s.pointer.get());
                    }
                } else if s.tool.get() == Tool::Select {
                    s.complete("clipboard");
                }
            }
        });
        area.add_controller(double);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_, _, dy| {
            if let Some(s) = weak.upgrade() {
                s.pen_width.set((s.pen_width.get() - dy).clamp(1.0, 100.0));
                s.update_pending_style();
            }
            glib::Propagation::Stop
        });
        area.add_controller(scroll);
    }

    fn drag_update(&self, dx: f64, dy: f64) {
        if self.done.get() || self.suspended.get() {
            return;
        }
        let start = self.start.get();
        let p = Point {
            x: start.x + dx,
            y: start.y + dy,
        };
        self.pointer.set(p);
        match self.drag.get() {
            Some(Drag::Select(a)) => self.selection.set(Some(Rect::from_points(a, p))),
            Some(Drag::Move(mut r)) => {
                r.x += dx;
                r.y += dy;
                self.selection.set(Some(r));
            }
            Some(Drag::Resize(mut r, h, v)) => {
                if h < 0 {
                    r.x += dx;
                    r.width -= dx;
                } else if h > 0 {
                    r.width += dx;
                }
                if v < 0 {
                    r.y += dy;
                    r.height -= dy;
                } else if v > 0 {
                    r.height += dy;
                }
                if r.width > 0.0 && r.height > 0.0 {
                    self.selection.set(Some(r));
                }
            }
            Some(Drag::Draw) => {
                let point = self.pixel_point(p);
                if let Some(a) = self.pending.borrow_mut().as_mut() {
                    if matches!(a.tool, Tool::Pencil | Tool::Highlight)
                        || a.tool == Tool::Eraser && !a.fill
                        || matches!(a.tool, Tool::Mosaic | Tool::Blur) && a.points.len() > 2
                    {
                        a.points.push(point);
                    } else if let Some(last) = a.points.last_mut() {
                        *last = point;
                    }
                }
            }
            Some(Drag::Edit) => {
                if let (Some(original), Some(pending)) = (
                    self.edit_start.borrow().as_ref(),
                    self.pending.borrow_mut().as_mut(),
                ) {
                    pending.points = original
                        .points
                        .iter()
                        .map(|p| Point {
                            x: p.x + dx * self.frame_scale.get(),
                            y: p.y + dy * self.frame_scale.get(),
                        })
                        .collect();
                }
            }
            Some(Drag::EditResize(original, h, v)) => {
                if let (Some(before), Some(pending)) = (
                    self.edit_start.borrow().as_ref(),
                    self.pending.borrow_mut().as_mut(),
                ) {
                    *pending = resize_annotation(
                        before,
                        original,
                        h,
                        v,
                        Point {
                            x: dx * self.frame_scale.get(),
                            y: dy * self.frame_scale.get(),
                        },
                    );
                }
            }
            None => {}
        }
        self.redraw();
    }

    fn draw(&self, cr: &cairo::Context, monitor: &Monitor) -> Result<()> {
        cr.save()?;
        cr.set_source_rgb(0.14, 0.14, 0.14);
        cr.paint()?;
        cr.translate(
            self.frame_origin.get().x - monitor.x,
            self.frame_origin.get().y - monitor.y,
        );
        cr.scale(1.0 / self.frame_scale.get(), 1.0 / self.frame_scale.get());
        cr.set_source_surface(&*self.surface.borrow(), 0.0, 0.0)?;
        cr.paint()?;
        if let Some(pending) = self.pending.borrow().as_ref() {
            paint_preview(cr, &self.surface.borrow(), pending)?;
            if self.editing.get().is_some() {
                let bounds = annotation_local_bounds(pending);
                let pivot = annotation_pivot(pending);
                let handle = 4.0 * self.frame_scale.get();
                cr.save()?;
                cr.translate(pivot.x, pivot.y);
                cr.rotate(pending.rotation.to_radians());
                cr.translate(-pivot.x, -pivot.y);
                cr.set_source_rgba(0.2, 0.7, 1.0, 1.0);
                cr.set_line_width(self.frame_scale.get());
                cr.rectangle(bounds.x, bounds.y, bounds.width, bounds.height);
                cr.stroke()?;
                for x in [bounds.x, bounds.x + bounds.width] {
                    for y in [bounds.y, bounds.y + bounds.height] {
                        cr.rectangle(x - handle, y - handle, handle * 2.0, handle * 2.0);
                        cr.fill()?;
                    }
                }
                cr.restore()?;
            }
        }
        cr.restore()?;
        cr.save()?;
        cr.translate(-monitor.x, -monitor.y);
        let selected = self.selection.get().or(self.hover.get());
        cr.rectangle(monitor.x, monitor.y, monitor.width, monitor.height);
        if let Some(r) = selected {
            cr.rectangle(r.x, r.y, r.width, r.height);
            cr.set_fill_rule(cairo::FillRule::EvenOdd);
        }
        cr.set_source_rgba(0.0, 0.0, 0.0, 0.42);
        cr.fill()?;
        if let Some(r) = selected {
            cr.set_source_rgb(0.35, 0.75, 1.0);
            cr.set_line_width(1.0);
            cr.rectangle(r.x + 0.5, r.y + 0.5, r.width, r.height);
            cr.stroke()?;
            for x in [r.x, r.x + r.width / 2.0, r.x + r.width] {
                for y in [r.y, r.y + r.height / 2.0, r.y + r.height] {
                    if x == r.x + r.width / 2.0 && y == r.y + r.height / 2.0 {
                        continue;
                    }
                    cr.rectangle(x - 3.0, y - 3.0, 6.0, 6.0);
                    cr.set_source_rgb(1.0, 1.0, 1.0);
                    cr.fill()?;
                }
            }
            let text = format!(
                "{} × {}",
                (r.width * self.frame_scale.get()).round() as i64,
                (r.height * self.frame_scale.get()).round() as i64
            );
            cr.set_source_rgba(0.08, 0.08, 0.08, 0.9);
            cr.rectangle(r.x, r.y.max(monitor.y + 24.0) - 24.0, 170.0, 23.0);
            cr.fill()?;
            cr.set_source_rgb(1.0, 1.0, 1.0);
            cr.set_font_size(13.0);
            cr.move_to(r.x + 8.0, r.y.max(monitor.y + 24.0) - 8.0);
            cr.show_text(&text)?;
        }
        if self.cross_lines.get() {
            let p = self.pointer.get();
            cr.set_source_rgba(0.7, 0.85, 1.0, 0.6);
            cr.set_line_width(1.0);
            cr.move_to(p.x, monitor.y);
            cr.line_to(p.x, monitor.y + monitor.height);
            cr.move_to(monitor.x, p.y);
            cr.line_to(monitor.x + monitor.width, p.y);
            cr.stroke()?;
        }
        if self.magnifier.get() {
            self.draw_magnifier(cr, monitor)?;
        }
        cr.restore()?;
        Ok(())
    }

    fn draw_magnifier(&self, cr: &cairo::Context, monitor: &Monitor) -> Result<()> {
        let p = self.pointer.get();
        if !monitor.rect().contains(p) {
            return Ok(());
        }
        let x = (p.x + 24.0)
            .min(monitor.x + monitor.width - 152.0)
            .max(monitor.x);
        let y = (p.y + 24.0)
            .min(monitor.y + monitor.height - 170.0)
            .max(monitor.y);
        let pixel = self.pixel_point(p);
        cr.save()?;
        cr.rectangle(x, y, 144.0, 144.0);
        cr.clip();
        cr.translate(x + 72.0, y + 72.0);
        cr.scale(8.0, 8.0);
        cr.set_source_surface(&*self.surface.borrow(), -pixel.x, -pixel.y)?;
        cr.source().set_filter(cairo::Filter::Nearest);
        cr.paint()?;
        cr.restore()?;
        cr.set_line_width(1.0);
        cr.set_source_rgb(0.3, 0.8, 1.0);
        cr.rectangle(x, y, 144.0, 144.0);
        cr.move_to(x + 72.0, y);
        cr.line_to(x + 72.0, y + 144.0);
        cr.move_to(x, y + 72.0);
        cr.line_to(x + 144.0, y + 72.0);
        cr.stroke()?;
        cr.set_source_rgba(0.08, 0.08, 0.08, 0.95);
        cr.rectangle(x, y + 144.0, 144.0, 25.0);
        cr.fill()?;
        cr.set_source_rgb(1.0, 1.0, 1.0);
        cr.set_font_size(12.0);
        cr.move_to(x + 6.0, y + 161.0);
        cr.show_text(&self.color_text())?;
        Ok(())
    }

    fn pixel_point(&self, p: Point) -> Point {
        Point {
            x: (p.x - self.frame_origin.get().x) * self.frame_scale.get(),
            y: (p.y - self.frame_origin.get().y) * self.frame_scale.get(),
        }
    }

    fn text_dialog(self: &Rc<Self>, position: Point) {
        self.suspended.set(true);
        let text = gtk::TextView::builder()
            .wrap_mode(gtk::WrapMode::WordChar)
            .top_margin(8)
            .bottom_margin(8)
            .left_margin(8)
            .right_margin(8)
            .build();
        if let Some(annotation) = self
            .pending
            .borrow()
            .as_ref()
            .filter(|a| a.tool == Tool::Text)
        {
            text.buffer().set_text(&annotation.text);
        }
        let scroll = gtk::ScrolledWindow::builder()
            .min_content_width(360)
            .min_content_height(140)
            .child(&text)
            .build();
        let dialog = adw::AlertDialog::builder()
            .heading("文字标注")
            .body("输入文字；字号、颜色和旋转角度使用工具栏设置。")
            .extra_child(&scroll)
            .build();
        dialog.add_response("cancel", "取消");
        dialog.add_response("add", "添加");
        dialog.set_default_response(Some("add"));
        dialog.set_response_appearance("add", adw::ResponseAppearance::Suggested);
        let weak = Rc::downgrade(self);
        dialog.connect_response(None, move |_, response| {
            if let Some(s) = weak.upgrade() {
                if response == "add" && !s.done.get() {
                    let buffer = text.buffer();
                    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
                    if !text.trim().is_empty() {
                        let mut annotation = Annotation {
                            tool: Tool::Text,
                            points: vec![s.pixel_point(position)],
                            text: text.into(),
                            color: s.color.get(),
                            font_size: s.font_size.get(),
                            font: s.font.borrow().clone(),
                            rotation: s.text_rotation.get(),
                            ..Default::default()
                        };
                        if let Some(previous) =
                            s.pending.borrow().as_ref().filter(|a| a.tool == Tool::Text)
                        {
                            annotation.points = previous.points.clone();
                            annotation.text_scale = previous.text_scale;
                        }
                        if s.editing.get().is_some() {
                            *s.pending.borrow_mut() = Some(annotation);
                            s.commit_pending();
                        } else {
                            s.document.borrow_mut().push(annotation);
                        }
                        s.refresh();
                    }
                }
                s.resume();
            }
        });
        dialog.present(self.parent().as_ref());
    }
    fn color_text(&self) -> String {
        let p = self.pixel_point(self.pointer.get());
        let pixels = self.pixels.borrow();
        if p.x >= 0.0
            && p.y >= 0.0
            && p.x < (pixels.width() as f64)
            && p.y < (pixels.height() as f64)
        {
            let c = pixels.get_pixel(p.x as u32, p.y as u32);
            if self.hex.get() {
                format!("#{:02X}{:02X}{:02X}", c[0], c[1], c[2])
            } else {
                format!("{}, {}, {}", c[0], c[1], c[2])
            }
        } else {
            String::new()
        }
    }

    fn key(self: &Rc<Self>, key: gdk::Key, mods: gdk::ModifierType) -> glib::Propagation {
        if self.suspended.get() {
            return glib::Propagation::Proceed;
        }
        let ctrl = mods.contains(gdk::ModifierType::CONTROL_MASK);
        let shift = mods.contains(gdk::ModifierType::SHIFT_MASK);
        match key {
            gdk::Key::Escape => {
                if self.options.mode != SnipMode::Whiteboard {
                    self.close();
                }
            }
            gdk::Key::Return | gdk::Key::KP_Enter => self.complete("clipboard"),
            gdk::Key::space => {
                let visible = !self.toolbar_visible.get();
                self.toolbar_visible.set(visible);
                for toolbar in self.toolbars.borrow().iter() {
                    toolbar.set_visible(visible);
                }
            }
            gdk::Key::comma => self.replay_frame(-1),
            gdk::Key::period => self.replay_frame(1),
            gdk::Key::c | gdk::Key::C if ctrl => self.complete("clipboard"),
            gdk::Key::s | gdk::Key::S if ctrl => {
                self.complete(if shift { "quick-save" } else { "file-dialog" })
            }
            gdk::Key::t | gdk::Key::T if ctrl => self.complete("pin"),
            gdk::Key::p | gdk::Key::P if ctrl => self.complete("printer"),
            gdk::Key::z | gdk::Key::Z if ctrl => {
                self.undo(shift);
            }
            gdk::Key::y | gdk::Key::Y if ctrl => {
                self.undo(true);
            }
            gdk::Key::a | gdk::Key::A if ctrl => {
                let p = self.pointer.get();
                let current = self
                    .info
                    .monitors
                    .iter()
                    .find(|m| m.rect().contains(p))
                    .map(Monitor::rect);
                let full = self.frame_bounds();
                self.selection.set(if self.selection.get() == current {
                    Some(full)
                } else {
                    current
                });
                self.redraw();
            }
            gdk::Key::Alt_L | gdk::Key::Alt_R => {
                self.magnifier.set(true);
                self.cross_lines.set(!self.cross_lines.get());
                self.redraw();
            }
            gdk::Key::Shift_L | gdk::Key::Shift_R => {
                self.hex.set(!self.hex.get());
                self.redraw();
            }
            gdk::Key::c | gdk::Key::C => {
                let text = self.color_text();
                let bridge = self.bridge.clone();
                glib::spawn_future_local(async move {
                    if let Err(e) = bridge.write_text(&text).await {
                        eprintln!("Snapwell: {e:#}");
                    }
                });
            }
            gdk::Key::b | gdk::Key::B => {
                self.set_tool(Tool::Pencil);
            }
            gdk::Key::t | gdk::Key::T => {
                self.set_tool(Tool::Text);
            }
            gdk::Key::r | gdk::Key::R => {
                self.set_tool(if shift {
                    Tool::Ellipse
                } else {
                    Tool::Rectangle
                });
            }
            gdk::Key::e | gdk::Key::E => {
                self.set_tool(Tool::Eraser);
            }
            gdk::Key::Tab => {
                self.set_tool(match self.tool.get() {
                    Tool::Rectangle => Tool::Ellipse,
                    Tool::Ellipse => Tool::Rectangle,
                    Tool::Line => Tool::Arrow,
                    Tool::Arrow => Tool::Line,
                    other => other,
                });
            }
            gdk::Key::_1 => {
                self.pen_width.set((self.pen_width.get() - 1.0).max(1.0));
                self.update_pending_style();
            }
            gdk::Key::_2 => {
                self.pen_width.set((self.pen_width.get() + 1.0).min(100.0));
                self.update_pending_style();
            }
            gdk::Key::w
            | gdk::Key::W
            | gdk::Key::a
            | gdk::Key::A
            | gdk::Key::s
            | gdk::Key::S
            | gdk::Key::d
            | gdk::Key::D => {
                let step = 1.0 / self.frame_scale.get();
                let (dx, dy) = match key {
                    gdk::Key::w | gdk::Key::W => (0.0, -step),
                    gdk::Key::s | gdk::Key::S => (0.0, step),
                    gdk::Key::a | gdk::Key::A => (-step, 0.0),
                    _ => (step, 0.0),
                };
                self.nudge_pointer(dx, dy);
            }
            gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down => {
                if let Some(r) = self.selection.get() {
                    let s = 1.0 / self.frame_scale.get();
                    let (dx, dy) = match key {
                        gdk::Key::Left => (-s, 0.0),
                        gdk::Key::Right => (s, 0.0),
                        gdk::Key::Up => (0.0, -s),
                        _ => (0.0, s),
                    };
                    self.selection.set(Some(nudge_rect(
                        r,
                        dx,
                        dy,
                        ctrl,
                        shift,
                        s,
                        self.frame_bounds(),
                    )));
                    self.redraw();
                }
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn commit_pending(&self) {
        let annotation = self.pending.borrow_mut().take();
        if let Some(annotation) = annotation {
            if let Some(index) = self.editing.replace(None) {
                if let Err(error) = self
                    .document
                    .borrow_mut()
                    .replace_annotation(index, annotation)
                {
                    eprintln!("Snapwell: {error:#}");
                }
            } else {
                self.document.borrow_mut().push(annotation);
            }
            self.edit_start.borrow_mut().take();
            self.polyline.set(false);
            self.refresh();
        }
    }
    fn refresh(&self) {
        match self
            .document
            .borrow()
            .render_surface_skipping(self.editing.get())
        {
            Ok(surface) => {
                if let Ok(pixels) = surface_image(&surface) {
                    *self.pixels.borrow_mut() = pixels;
                }
                *self.surface.borrow_mut() = surface;
                self.redraw();
            }
            Err(e) => eprintln!("Snapwell: {e:#}"),
        }
    }
    fn redraw(&self) {
        for area in self.areas.borrow().iter() {
            area.queue_draw();
        }
    }

    pub fn selected_document(&self) -> Result<(Document, Point)> {
        let rect = self
            .selection
            .get()
            .or(self.hover.get())
            .context("请先选择截图区域")?;
        let (x, y, w, h) = rect
            .to_pixels(
                self.frame_origin.get(),
                self.frame_scale.get(),
                self.document.borrow().image.width(),
                self.document.borrow().image.height(),
            )
            .context("截图区域为空")?;
        let origin = self.edit_position.unwrap_or(self.frame_origin.get());
        let scale = self.output_scale();
        let position = Point {
            x: origin.x + x as f64 / scale,
            y: origin.y + y as f64 / scale,
        };
        let original = self.document.borrow();
        if x == 0 && y == 0 && w == original.image.width() && h == original.image.height() {
            return Ok((original.clone(), position));
        }
        let image = image::imageops::crop_imm(original.image.as_ref(), x, y, w, h).to_image();
        let mut doc = Document::new(image);
        doc.annotations = original.annotations.clone();
        for annotation in &mut doc.annotations {
            for p in &mut annotation.points {
                p.x -= x as f64;
                p.y -= y as f64;
            }
        }
        Ok((doc, position))
    }

    pub fn complete(self: &Rc<Self>, output: &str) {
        if self.done.get() || self.suspended.replace(true) {
            return;
        }
        self.commit_pending();
        match self.selected_document() {
            Ok((doc, position)) => (self.on_complete)(self.clone(), doc, position, output.into()),
            Err(e) => {
                self.suspended.set(false);
                eprintln!("Snapwell: {e:#}");
            }
        }
    }
    pub fn close(&self) {
        self.done.set(true);
        for window in self.windows.borrow_mut().drain(..) {
            window.destroy();
        }
        self.areas.borrow_mut().clear();
        self.toolbars.borrow_mut().clear();
        self.tool_buttons.borrow_mut().clear();
        self.spins.borrow_mut().clear();
        self.fill_buttons.borrow_mut().clear();
    }
    pub fn is_done(&self) -> bool {
        self.done.get()
    }
    pub fn rect(&self) -> Option<Rect> {
        self.selection.get().or(self.hover.get())
    }
    pub fn pixel_rect(&self) -> Option<Rect> {
        let document = self.document.borrow();
        self.rect()?
            .to_pixels(
                self.frame_origin.get(),
                self.frame_scale.get(),
                document.image.width(),
                document.image.height(),
            )
            .map(|(x, y, w, h)| Rect {
                x: x as f64,
                y: y as f64,
                width: w as f64,
                height: h as f64,
            })
    }
    pub fn full_document(&self) -> Document {
        self.document.borrow().clone()
    }
    pub fn resume(self: &Rc<Self>) {
        if self.done.get() {
            return;
        }
        self.suspended.set(false);
        if let Some(parent) = self.parent() {
            parent.present();
        }
        self.schedule_focus_check();
    }
    pub fn parent(&self) -> Option<gtk::Window> {
        self.windows
            .borrow()
            .iter()
            .find(|w| w.is_active())
            .cloned()
            .or_else(|| self.windows.borrow().first().cloned())
    }
}

fn selection_edges(rect: Rect, point: Point, tolerance: f64) -> (i32, i32) {
    if point.x < rect.x - tolerance
        || point.y < rect.y - tolerance
        || point.x > rect.x + rect.width + tolerance
        || point.y > rect.y + rect.height + tolerance
    {
        return (0, 0);
    }
    let horizontal = if (point.x - rect.x).abs() < tolerance {
        -1
    } else if (point.x - rect.x - rect.width).abs() < tolerance {
        1
    } else {
        0
    };
    let vertical = if (point.y - rect.y).abs() < tolerance {
        -1
    } else if (point.y - rect.y - rect.height).abs() < tolerance {
        1
    } else {
        0
    };
    (horizontal, vertical)
}

fn resize_rect(mut rect: Rect, h: i32, v: i32, dx: f64, dy: f64, minimum: f64) -> Rect {
    if h < 0 {
        let change = dx.min(rect.width - minimum);
        rect.x += change;
        rect.width -= change;
    } else if h > 0 {
        rect.width = (rect.width + dx).max(minimum);
    }
    if v < 0 {
        let change = dy.min(rect.height - minimum);
        rect.y += change;
        rect.height -= change;
    } else if v > 0 {
        rect.height = (rect.height + dy).max(minimum);
    }
    rect
}

fn nudge_rect(
    mut rect: Rect,
    dx: f64,
    dy: f64,
    expand: bool,
    shrink: bool,
    step: f64,
    bounds: Rect,
) -> Rect {
    if expand || shrink {
        let sign = if shrink { -1.0 } else { 1.0 };
        let h = if dx < 0.0 {
            -1
        } else if dx > 0.0 {
            1
        } else {
            0
        };
        let v = if dy < 0.0 {
            -1
        } else if dy > 0.0 {
            1
        } else {
            0
        };
        rect = resize_rect(rect, h, v, dx * sign, dy * sign, step);
        rect = rect.intersect(bounds).unwrap_or(rect);
    } else {
        rect.x = (rect.x + dx).clamp(
            bounds.x,
            (bounds.x + bounds.width - rect.width).max(bounds.x),
        );
        rect.y = (rect.y + dy).clamp(
            bounds.y,
            (bounds.y + bounds.height - rect.height).max(bounds.y),
        );
    }
    rect
}

fn annotation_pivot(annotation: &Annotation) -> Point {
    let first = annotation.points.first().copied().unwrap_or_default();
    if annotation.tool == Tool::Text {
        first
    } else {
        let last = annotation.points.last().copied().unwrap_or(first);
        Point {
            x: (first.x + last.x) / 2.0,
            y: (first.y + last.y) / 2.0,
        }
    }
}

fn rotate_point(point: Point, pivot: Point, degrees: f64) -> Point {
    let (sin, cos) = degrees.to_radians().sin_cos();
    let dx = point.x - pivot.x;
    let dy = point.y - pivot.y;
    Point {
        x: pivot.x + dx * cos - dy * sin,
        y: pivot.y + dx * sin + dy * cos,
    }
}

fn annotation_local_bounds(annotation: &Annotation) -> Rect {
    let first = annotation.points.first().copied().unwrap_or_default();
    if annotation.tool == Tool::Text {
        let dimensions = (|| {
            let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1).ok()?;
            let context = cairo::Context::new(&surface).ok()?;
            let layout = pangocairo::functions::create_layout(&context);
            let mut font = pango::FontDescription::from_string(&annotation.font);
            font.set_absolute_size(annotation.font_size * pango::SCALE as f64);
            layout.set_font_description(Some(&font));
            layout.set_text(&annotation.text);
            Some(layout.pixel_size())
        })()
        .unwrap_or((annotation.font_size as i32, annotation.font_size as i32));
        Rect {
            x: first.x,
            y: first.y,
            width: (dimensions.0.max(1) as f64 * annotation.text_scale[0]).max(1.0),
            height: (dimensions.1.max(1) as f64 * annotation.text_scale[1]).max(1.0),
        }
    } else {
        let mut left = first.x;
        let mut top = first.y;
        let mut right = first.x;
        let mut bottom = first.y;
        for point in &annotation.points {
            left = left.min(point.x);
            top = top.min(point.y);
            right = right.max(point.x);
            bottom = bottom.max(point.y);
        }
        Rect {
            x: left,
            y: top,
            width: (right - left).max(1.0),
            height: (bottom - top).max(1.0),
        }
    }
}

fn annotation_bounds(annotation: &Annotation) -> Rect {
    let mut bounds = annotation_local_bounds(annotation);
    if annotation.tool != Tool::Text {
        let padding = annotation.width / 2.0;
        bounds.x -= padding;
        bounds.y -= padding;
        bounds.width += padding * 2.0;
        bounds.height += padding * 2.0;
    }
    let pivot = annotation_pivot(annotation);
    let mut left = f64::INFINITY;
    let mut top = f64::INFINITY;
    let mut right = f64::NEG_INFINITY;
    let mut bottom = f64::NEG_INFINITY;
    for x in [bounds.x, bounds.x + bounds.width] {
        for y in [bounds.y, bounds.y + bounds.height] {
            let point = rotate_point(Point { x, y }, pivot, annotation.rotation);
            left = left.min(point.x);
            top = top.min(point.y);
            right = right.max(point.x);
            bottom = bottom.max(point.y);
        }
    }
    Rect {
        x: left,
        y: top,
        width: right - left,
        height: bottom - top,
    }
}

fn resize_annotation(
    before: &Annotation,
    original: Rect,
    h: i32,
    v: i32,
    delta: Point,
) -> Annotation {
    let delta = rotate_point(delta, Point::default(), -before.rotation);
    let resized = resize_rect(original, h, v, delta.x, delta.y, 1.0);
    let sx = resized.width / original.width;
    let sy = resized.height / original.height;
    let mut pending = before.clone();
    for point in &mut pending.points {
        point.x = resized.x + (point.x - original.x) * sx;
        point.y = resized.y + (point.y - original.y) * sy;
    }
    if before.tool == Tool::Text {
        pending.text_scale = [before.text_scale[0] * sx, before.text_scale[1] * sy];
    }
    // Resizing moves the renderer's rotation pivot; compensate so the opposite handle stays fixed.
    let pivot = annotation_pivot(before);
    let next_pivot = annotation_pivot(&pending);
    let world_pivot = rotate_point(next_pivot, pivot, before.rotation);
    for point in &mut pending.points {
        point.x += world_pivot.x - next_pivot.x;
        point.y += world_pivot.y - next_pivot.y;
    }
    pending
}

fn annotation_hit(annotation: &Annotation, point: Point, tolerance: f64) -> bool {
    if !annotation.is_valid() {
        return false;
    }
    let bounds = annotation_bounds(annotation);
    let expanded = Rect {
        x: bounds.x - tolerance,
        y: bounds.y - tolerance,
        width: bounds.width + tolerance * 2.0,
        height: bounds.height + tolerance * 2.0,
    };
    if !expanded.contains(point) {
        return false;
    }
    let point = rotate_point(point, annotation_pivot(annotation), -annotation.rotation);
    if annotation.tool == Tool::Text
        || annotation.fill
        || matches!(annotation.tool, Tool::Mosaic | Tool::Blur) && annotation.points.len() <= 2
    {
        let local = annotation_local_bounds(annotation);
        return (Rect {
            x: local.x - tolerance,
            y: local.y - tolerance,
            width: local.width + tolerance * 2.0,
            height: local.height + tolerance * 2.0,
        })
        .contains(point);
    }
    if matches!(annotation.tool, Tool::Rectangle | Tool::Ellipse) {
        let first = annotation.points[0];
        let last = annotation.points.last().copied().unwrap_or(first);
        let rect = Rect::from_points(first, last);
        if annotation.tool == Tool::Rectangle {
            return selection_edges(rect, point, tolerance + annotation.width / 2.0) != (0, 0);
        }
        if rect.width <= 0.0 || rect.height <= 0.0 {
            return false;
        }
        let radius = (((point.x - rect.x - rect.width / 2.0) / (rect.width / 2.0)).powi(2)
            + ((point.y - rect.y - rect.height / 2.0) / (rect.height / 2.0)).powi(2))
        .sqrt();
        return (radius - 1.0).abs() * rect.width.min(rect.height) / 2.0
            <= tolerance + annotation.width / 2.0;
    }
    annotation.points.windows(2).any(|points| {
        segment_distance(point, points[0], points[1]) <= tolerance + annotation.width / 2.0
    })
}

fn segment_distance(point: Point, a: Point, b: Point) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let length = dx * dx + dy * dy;
    let amount = if length == 0.0 {
        0.0
    } else {
        (((point.x - a.x) * dx + (point.y - a.y) * dy) / length).clamp(0.0, 1.0)
    };
    (point.x - a.x - amount * dx).hypot(point.y - a.y - amount * dy)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn ink_bounds(image: &image::RgbaImage) -> Rect {
        let mut left = image.width();
        let mut top = image.height();
        let mut right = 0;
        let mut bottom = 0;
        for (x, y, _) in image.enumerate_pixels().filter(|(_, _, p)| p[3] > 32) {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
        assert!(right > left && bottom > top, "annotation did not render");
        Rect {
            x: left as f64,
            y: top as f64,
            width: (right - left) as f64,
            height: (bottom - top) as f64,
        }
    }

    fn assert_rotated_resize_raster(tool: Tool, rotation: f64) -> Result<()> {
        let annotation = Annotation {
            tool,
            points: if tool == Tool::Text {
                vec![Point { x: 260.0, y: 220.0 }]
            } else {
                vec![Point { x: 220.0, y: 200.0 }, Point { x: 300.0, y: 240.0 }]
            },
            text: "Snapwell".into(),
            font_size: 30.0,
            color: [1.0, 0.0, 0.0, 1.0],
            rotation,
            fill: true,
            ..Default::default()
        };
        let local = annotation_local_bounds(&annotation);
        let pivot = annotation_pivot(&annotation);
        let (h, v, local_delta) = if rotation == 90.0 {
            (0, -1, Point { x: 0.0, y: -24.0 })
        } else {
            (1, 0, Point { x: 24.0, y: 0.0 })
        };
        let delta = rotate_point(local_delta, Point::default(), rotation);
        let after = resize_annotation(&annotation, local, h, v, delta);
        let resized = resize_rect(local, h, v, local_delta.x, local_delta.y, 1.0);
        let sx = resized.width / local.width;
        let sy = resized.height / local.height;
        let mut document = Document::new(image::RgbaImage::new(640, 640));
        document.push(annotation.clone());
        let before_image = document.render(None)?;
        let mut expected = image::RgbaImage::new(640, 640);
        for (x, y, pixel) in before_image
            .enumerate_pixels()
            .filter(|(_, _, p)| p[3] > 32)
        {
            let point = rotate_point(
                Point {
                    x: x as f64 + 0.5,
                    y: y as f64 + 0.5,
                },
                pivot,
                -rotation,
            );
            let point = Point {
                x: resized.x + (point.x - local.x) * sx,
                y: resized.y + (point.y - local.y) * sy,
            };
            let world = rotate_point(point, pivot, rotation);
            expected.put_pixel(world.x.floor() as u32, world.y.floor() as u32, *pixel);
        }
        document.replace_annotation(0, after.clone())?;
        let actual = ink_bounds(&document.render(None)?);
        let expected = ink_bounds(&expected);
        for (actual, expected) in [
            (actual.x, expected.x),
            (actual.y, expected.y),
            (actual.width, expected.width),
            (actual.height, expected.height),
        ] {
            assert!(
                (actual - expected).abs() <= 3.0,
                "{tool:?} at {rotation} degrees: rendered={actual}, expected={expected}"
            );
        }
        let anchor = Point {
            x: if h > 0 {
                local.x
            } else {
                local.x + local.width
            },
            y: if v < 0 {
                local.y + local.height
            } else {
                local.y
            },
        };
        let after_local = annotation_local_bounds(&after);
        let after_anchor = Point {
            x: if h > 0 {
                after_local.x
            } else {
                after_local.x + after_local.width
            },
            y: if v < 0 {
                after_local.y + after_local.height
            } else {
                after_local.y
            },
        };
        let anchor = rotate_point(anchor, pivot, rotation);
        let after_anchor = rotate_point(after_anchor, annotation_pivot(&after), rotation);
        assert!(
            (anchor.x - after_anchor.x).hypot(anchor.y - after_anchor.y) < 1e-8,
            "opposite handle moved: before={anchor:?}, after={after_anchor:?}"
        );
        Ok(())
    }

    #[test]
    fn rotated_rectangle_resize_matches_rendered_bounds() -> Result<()> {
        for rotation in [90.0, 45.0] {
            assert_rotated_resize_raster(Tool::Rectangle, rotation)?;
        }
        Ok(())
    }

    #[test]
    fn rotated_text_resize_matches_rendered_bounds() -> Result<()> {
        for rotation in [90.0, 45.0] {
            assert_rotated_resize_raster(Tool::Text, rotation)?;
        }
        Ok(())
    }

    #[test]
    fn arrows_resize_the_requested_edge_by_one_capture_pixel() {
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            width: 100.0,
            height: 100.0,
        };
        let rect = Rect {
            x: 10.0,
            y: 20.0,
            width: 30.0,
            height: 40.0,
        };
        let step = 0.6;
        let left = nudge_rect(rect, -step, 0.0, true, false, step, bounds);
        assert!((left.x - 9.4).abs() < 1e-8 && (left.width - 30.6).abs() < 1e-8);
        let shrink_left = nudge_rect(rect, -step, 0.0, false, true, step, bounds);
        assert!((shrink_left.x - 10.6).abs() < 1e-8 && (shrink_left.width - 29.4).abs() < 1e-8);
        let right = nudge_rect(rect, step, 0.0, true, false, step, bounds);
        assert_eq!(right.x, 10.0);
        assert!((right.width - 30.6).abs() < 1e-8);
        let up = nudge_rect(rect, 0.0, -step, true, false, step, bounds);
        assert!((up.y - 19.4).abs() < 1e-8 && (up.height - 40.6).abs() < 1e-8);
    }

    #[test]
    fn shape_hit_testing_distinguishes_outline_from_empty_rectangle_interior() {
        let annotation = Annotation {
            tool: Tool::Rectangle,
            points: vec![Point { x: 10.0, y: 10.0 }, Point { x: 80.0, y: 60.0 }],
            ..Default::default()
        };
        assert!(annotation_hit(&annotation, Point { x: 12.0, y: 30.0 }, 3.0));
        assert!(!annotation_hit(
            &annotation,
            Point { x: 40.0, y: 30.0 },
            3.0
        ));
        let filled = Annotation {
            fill: true,
            ..annotation
        };
        assert!(annotation_hit(&filled, Point { x: 40.0, y: 30.0 }, 3.0));
    }

    #[test]
    fn a_one_pixel_selection_cannot_be_shrunk_away() {
        let rect = Rect {
            x: 5.0,
            y: 5.0,
            width: 0.6,
            height: 0.6,
        };
        let bounds = Rect {
            x: 0.0,
            y: 0.0,
            width: 10.0,
            height: 10.0,
        };
        let shrunk = nudge_rect(rect, -0.6, 0.0, false, true, 0.6, bounds);
        for (actual, expected) in [
            (shrunk.x, rect.x),
            (shrunk.y, rect.y),
            (shrunk.width, rect.width),
            (shrunk.height, rect.height),
        ] {
            assert!((actual - expected).abs() < 1e-12);
        }
    }

    #[test]
    #[ignore = "requires the isolated GNOME Shell session and Snapwell extension"]
    fn native_capture_replay_pointer_and_cancel() -> Result<()> {
        anyhow::ensure!(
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
            let settings = crate::settings::load(None)?;
            let bridge = Bridge::connect().await?;
            let info = bridge.capture(false).await?;
            let document = Document::open(&info.path)?;
            bridge.release(&info.id).await;
            let source = document.image.clone();
            let scale = info.scale;
            let origin = info.origin;
            let full = Rect {
                x: origin.x,
                y: origin.y,
                width: info.width as f64 / scale,
                height: info.height as f64 / scale,
            };
            let session = CaptureSession::new(
                &app,
                bridge.clone(),
                &settings,
                info.clone(),
                document,
                SnipOptions::default(),
                Some(full),
                None,
                Box::new(|_, _, _, _| {}),
            )?;
            assert!(Arc::ptr_eq(&session.selected_document()?.0.image, &source));
            let before = bridge.pointer().await?;
            session.pointer.set(before);
            session.frame_scale.set(5.0 / 3.0);
            session.key(gdk::Key::d, gdk::ModifierType::empty());
            glib::timeout_future(Duration::from_millis(80)).await;
            let after = bridge.pointer().await?;
            assert!(
                (after.x - before.x - 0.6).abs() < 0.03,
                "fractional pointer movement: before={before:?},after={after:?}"
            );
            session.frame_scale.set(scale);
            let live = ReplayFrame {
                document: session.full_document(),
                rect: session.pixel_rect(),
                scale,
                origin,
            };
            let historical = ReplayFrame {
                document: Document::new(image::RgbaImage::from_pixel(
                    64,
                    40,
                    image::Rgba([30, 40, 50, 255]),
                )),
                rect: Some(Rect {
                    x: 8.0,
                    y: 6.0,
                    width: 20.0,
                    height: 12.0,
                }),
                scale: 2.0,
                origin: Point { x: 10.0, y: 20.0 },
            };
            session.set_replay_handler(move |direction| {
                if direction < 0 {
                    Some(historical.clone())
                } else {
                    Some(live.clone())
                }
            });
            session.key(gdk::Key::comma, gdk::ModifierType::empty());
            assert!(session.replaying.get());
            assert_eq!(session.frame_scale(), 2.0);
            assert_eq!(session.selected_document()?.0.image.dimensions(), (20, 12));
            assert_eq!(
                session.pixel_rect(),
                Some(Rect {
                    x: 8.0,
                    y: 6.0,
                    width: 20.0,
                    height: 12.0
                })
            );
            session.key(gdk::Key::period, gdk::ModifierType::empty());
            assert!(!session.replaying.get());
            assert!(Arc::ptr_eq(&session.full_document().image, &source));
            let weak = Rc::downgrade(&session);
            glib::timeout_add_local_full(Duration::ZERO, glib::Priority::HIGH, move || {
                if let Some(session) = weak.upgrade() {
                    session.close();
                }
                glib::ControlFlow::Break
            });
            session.build_window(&info.monitors[0], true).await?;
            session.close();
            if let Some(second) = info.monitors.get(1) {
                session.build_window(second, true).await?;
            }
            assert!(session.is_done());
            assert!(session.windows.borrow().is_empty());
            assert!(app.windows().is_empty());
            let edit_origin = Point { x: -300.0, y: 80.0 };
            let editor = CaptureSession::edit(
                &app,
                bridge.clone(),
                &settings,
                Document::new(image::RgbaImage::new(400, 200)),
                edit_origin,
                2.0,
                Box::new(|_, _, _, _| {}),
            )
            .await?;
            assert_eq!(editor.frame_scale(), 1.0);
            assert_eq!(editor.output_scale(), 2.0);
            editor.selection.set(Some(Rect {
                x: 20.0,
                y: 10.0,
                width: 200.0,
                height: 100.0,
            }));
            let (cropped, position) = editor.selected_document()?;
            assert_eq!(cropped.image.dimensions(), (200, 100));
            assert_eq!(position, Point { x: -290.0, y: 85.0 });
            let output = editor.output_frame();
            assert_eq!(output.origin, edit_origin);
            assert_eq!(output.scale, 2.0);
            assert_eq!(output.rect, editor.selection.get());
            editor.close();
            assert!(app.windows().is_empty());
            let small = CaptureSession::edit(
                &app,
                bridge,
                &settings,
                Document::new(image::RgbaImage::new(64, 40)),
                Point::default(),
                1.0,
                Box::new(|_, _, _, _| {}),
            )
            .await?;
            glib::timeout_future(Duration::from_millis(150)).await;
            let area = small.areas.borrow()[0].clone();
            let scroll = area
                .ancestor(gtk::ScrolledWindow::static_type())
                .and_then(|widget| widget.downcast::<gtk::ScrolledWindow>().ok())
                .context("editor canvas must have a scrolled viewport")?;
            let viewport = scroll.child().context("editor viewport missing")?;
            let window = small.windows.borrow()[0].clone();
            eprintln!(
                "small editor: window={}x{}, scroll={}x{}, viewport={}x{}, canvas={}x{}",
                window.width(),
                window.height(),
                scroll.width(),
                scroll.height(),
                viewport.width(),
                viewport.height(),
                area.width(),
                area.height()
            );
            assert!(
                scroll.height() >= 120 && viewport.height() >= 120,
                "toolbar squeezed the small editor canvas: scroll={}, viewport={}",
                scroll.height(),
                viewport.height()
            );
            assert!(
                window.width() <= 700,
                "toolbar forced an oversized editor: {}",
                window.width()
            );
            let token = window.title().context("editor title missing")?;
            // GTK refreshes its height-for-width Wayland hints after the taller configure.
            small
                .bridge
                .configure(
                    &token,
                    serde_json::json!({
                        "x":0,"y":0,"width":640,"height":800,"kind":"editor","focus":true
                    }),
                )
                .await?;
            glib::timeout_future(Duration::from_millis(150)).await;
            small
                .bridge
                .configure(
                    &token,
                    serde_json::json!({
                        "x":0,"y":0,"width":360,"height":800,"kind":"editor","focus":true
                    }),
                )
                .await?;
            glib::timeout_future(Duration::from_millis(150)).await;
            eprintln!(
                "narrow editor: window={}x{}, viewport={}x{}",
                window.width(),
                window.height(),
                viewport.width(),
                viewport.height()
            );
            assert!(
                window.width() <= 400,
                "toolbar cannot wrap to a narrow window"
            );
            assert!(
                viewport.height() >= 120,
                "narrow toolbar squeezed the canvas"
            );
            small.suspended.set(true);
            small.close();
            small.resume();
            assert!(small.is_done() && small.suspended.get());
            assert!(app.windows().is_empty());
            Ok(())
        })
    }
}
