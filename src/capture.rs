use crate::{
    bridge::{Bridge, CaptureInfo, Monitor},
    commands::{SnipMode, SnipOptions},
};
use adw::prelude::*;
use anyhow::{Context as _, Result};
use gtk::{cairo, gdk, glib};
use snapwell::{
    document::{Annotation, Document, Tool, paint_preview, surface_image},
    geometry::{Point, Rect},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

type Completion = Box<dyn Fn(Rc<CaptureSession>, Document, Point, String)>;

#[derive(Clone, Copy)]
enum Drag {
    Select(Point),
    Move(Rect),
    Resize(Rect, i32, i32),
    Draw,
}

pub struct CaptureSession {
    app: adw::Application,
    bridge: Bridge,
    pub info: CaptureInfo,
    document: RefCell<Document>,
    surface: RefCell<cairo::ImageSurface>,
    pixels: RefCell<image::RgbaImage>,
    pub windows: RefCell<Vec<gtk::Window>>,
    areas: RefCell<Vec<gtk::DrawingArea>>,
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
    fill: Cell<bool>,
    strength: Cell<f32>,
    pending: RefCell<Option<Annotation>>,
    polyline: Cell<bool>,
    magnifier: Cell<bool>,
    cross_lines: Cell<bool>,
    hex: Cell<bool>,
    options: SnipOptions,
    edit_position: Option<Point>,
    on_complete: Completion,
    done: Cell<bool>,
    pub suspended: Cell<bool>,
    error_reported: Cell<bool>,
}

impl CaptureSession {
    pub async fn show(
        app: &adw::Application,
        bridge: Bridge,
        info: CaptureInfo,
        document: Document,
        options: SnipOptions,
        initial: Option<Rect>,
        on_complete: Completion,
    ) -> Result<Rc<Self>> {
        let session = Self::new(
            app,
            bridge,
            info,
            document,
            options,
            initial,
            None,
            on_complete,
        )?;
        for monitor in session.info.monitors.clone() {
            if let Err(error) = session.build_window(&monitor, true).await {
                session.close();
                return Err(error);
            }
        }
        Ok(session)
    }

    pub async fn edit(
        app: &adw::Application,
        bridge: Bridge,
        document: Document,
        position: Point,
        on_complete: Completion,
    ) -> Result<Rc<Self>> {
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
            info,
            document,
            SnipOptions::default(),
            Some(rect),
            Some(position),
            on_complete,
        )?;
        if let Err(error) = session.build_window(&monitor, false).await {
            session.close();
            return Err(error);
        }
        Ok(session)
    }

    fn new(
        app: &adw::Application,
        bridge: Bridge,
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
        Ok(Rc::new(Self {
            app: app.clone(),
            bridge,
            info,
            document: RefCell::new(document),
            surface: RefCell::new(surface),
            pixels: RefCell::new(pixels),
            windows: RefCell::new(vec![]),
            areas: RefCell::new(vec![]),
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
            fill: Cell::new(false),
            strength: Cell::new(10.0),
            pending: RefCell::new(None),
            polyline: Cell::new(false),
            magnifier: Cell::new(true),
            cross_lines: Cell::new(false),
            hex: Cell::new(true),
            options,
            edit_position,
            on_complete,
            done: Cell::new(false),
            suspended: Cell::new(false),
            error_reported: Cell::new(false),
        }))
    }

    async fn build_window(self: &Rc<Self>, monitor: &Monitor, fullscreen: bool) -> Result<()> {
        let token = format!("Snapwell:{}", glib::uuid_string_random());
        let window = gtk::Window::builder()
            .application(&self.app)
            .title(&token)
            .decorated(!fullscreen)
            .default_width(monitor.width.min(1200.0) as i32)
            .default_height(monitor.height.min(800.0) as i32)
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
            if let Some(s) = weak.upgrade() {
                if let Err(e) = s.draw(cr, &m) {
                    if !s.error_reported.replace(true) {
                        eprintln!("Snapwell: {e:#}");
                    }
                }
            }
        });
        let overlay = gtk::Overlay::new();
        overlay.set_child(Some(&area));
        let toolbar = self.toolbar();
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
                .child(&overlay)
                .build();
            let layout = gtk::Box::new(gtk::Orientation::Vertical, 0);
            layout.append(&scroll);
            layout.append(&toolbar);
            window.set_child(Some(&layout));
        }
        self.attach_input(&area, monitor);
        let keys = gtk::EventControllerKey::new();
        let weak = Rc::downgrade(self);
        keys.connect_key_pressed(move |_, key, _, mods| {
            weak.upgrade()
                .map_or(glib::Propagation::Proceed, |s| s.key(key, mods))
        });
        let weak = Rc::downgrade(self);
        keys.connect_key_released(move |_, key, _, _| {
            if key == gdk::Key::Alt_L || key == gdk::Key::Alt_R {
                if let Some(s) = weak.upgrade() {
                    s.magnifier.set(s.selection.get().is_none());
                    s.redraw();
                }
            }
        });
        window.add_controller(keys);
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
        window.present();
        area.grab_focus();
        let position = self.edit_position.unwrap_or(Point {
            x: monitor.x,
            y: monitor.y,
        });
        let focus = self.edit_position.is_some() || monitor.rect().contains(self.info.cursor);
        self.bridge.configure(&token,serde_json::json!({"x":position.x,"y":position.y,"width":monitor.width.min(if fullscreen{f64::MAX}else{1200.0}),"height":monitor.height.min(if fullscreen{f64::MAX}else{800.0}),"above":true,"focus":focus,"sticky":false,"kind":if fullscreen{"capture"}else{"editor"}})).await?;
        if focus {
            area.grab_focus();
        }
        Ok(())
    }

    fn toolbar(self: &Rc<Self>) -> gtk::Box {
        let bar = gtk::Box::new(gtk::Orientation::Vertical, 5);
        bar.add_css_class("toolbar");
        bar.add_css_class("background");
        bar.add_css_class("card");
        let tools = gtk::FlowBox::builder()
            .selection_mode(gtk::SelectionMode::None)
            .max_children_per_line(12)
            .min_children_per_line(4)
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
                if button.is_active() {
                    if let Some(s) = weak.upgrade() {
                        s.commit_pending();
                        s.tool.set(tool);
                        s.redraw();
                    }
                }
            });
            tools.insert(&button, -1);
        }
        bar.append(&tools);
        let properties = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        let color = gtk::ColorDialogButton::new(Some(gtk::ColorDialog::new()));
        color.set_rgba(&gdk::RGBA::new(0.95, 0.15, 0.2, 1.0));
        color.set_tooltip_text(Some("画笔颜色"));
        let weak = Rc::downgrade(self);
        color.connect_rgba_notify(move |button| {
            if let Some(s) = weak.upgrade() {
                let c = button.rgba();
                s.color.set([
                    c.red() as f64,
                    c.green() as f64,
                    c.blue() as f64,
                    c.alpha() as f64,
                ]);
            }
        });
        properties.append(&color);
        for (label, default, min, max, kind) in [
            ("粗细", 3.0, 1.0, 100.0, 0),
            ("字号", 24.0, 6.0, 256.0, 1),
            ("角度", 0.0, -180.0, 180.0, 2),
            ("强度", 10.0, 1.0, 100.0, 3),
        ] {
            properties.append(&gtk::Label::new(Some(label)));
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
                }
            });
            properties.append(&spin);
        }
        let fill = gtk::CheckButton::with_label("填充 / 区域橡皮");
        let weak = Rc::downgrade(self);
        fill.connect_toggled(move |b| {
            if let Some(s) = weak.upgrade() {
                s.fill.set(b.is_active());
            }
        });
        properties.append(&fill);
        bar.append(&properties);
        let row = gtk::Box::new(gtk::Orientation::Horizontal, 5);
        for (label, redo) in [("撤销", false), ("重做", true)] {
            let button = gtk::Button::with_label(label);
            let weak = Rc::downgrade(self);
            button.connect_clicked(move |_| {
                if let Some(s) = weak.upgrade() {
                    if redo {
                        s.document.borrow_mut().redo();
                    } else {
                        s.document.borrow_mut().undo();
                    }
                    s.refresh();
                }
            });
            row.append(&button);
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
            row.append(&button);
        }
        bar.append(&row);
        bar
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
                s.pointer.set(p);
                if s.polyline.get() {
                    if let Some(a) = s.pending.borrow_mut().as_mut() {
                        if let Some(last) = a.points.last_mut() {
                            *last = s.pixel_point(p);
                        }
                    }
                }
                if s.selection.get().is_none() {
                    s.hover.set(
                        s.info
                            .windows
                            .iter()
                            .find(|w| w.rect().contains(p))
                            .map(|w| w.rect()),
                    );
                }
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
                let p = Point {
                    x: x + m.x,
                    y: y + m.y,
                };
                s.start.set(p);
                s.pointer.set(p);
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
                            points: vec![pixel, pixel],
                            color: s.color.get(),
                            width: s.pen_width.get(),
                            font_size: s.font_size.get(),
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
                } else if s.tool.get() == Tool::Select && x.abs() + y.abs() < 2.0 {
                    if let Some(r) = s.hover.get() {
                        s.selection.set(Some(r));
                    }
                }
                s.drag.set(None);
                s.magnifier.set(false);
                s.redraw();
                if s.tool.get() == Tool::Select {
                    if let Some(out) = s.options.output.clone() {
                        s.complete(&out);
                    }
                }
            }
        });
        area.add_controller(gesture);
        let right = gtk::GestureClick::new();
        right.set_button(3);
        let weak = Rc::downgrade(self);
        right.connect_pressed(move |_, _, _, _| {
            if let Some(s) = weak.upgrade() {
                if s.pending.borrow().is_some() {
                    s.commit_pending();
                } else if s.selection.get().is_some() {
                    s.selection.set(None);
                    s.tool.set(Tool::Select);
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
            if n == 2 {
                if let Some(s) = weak.upgrade() {
                    if s.tool.get() == Tool::Select {
                        s.complete("clipboard");
                    }
                }
            }
        });
        area.add_controller(double);
        let scroll = gtk::EventControllerScroll::new(gtk::EventControllerScrollFlags::VERTICAL);
        let weak = Rc::downgrade(self);
        scroll.connect_scroll(move |_, _, dy| {
            if let Some(s) = weak.upgrade() {
                s.pen_width.set((s.pen_width.get() - dy).clamp(1.0, 100.0));
            }
            glib::Propagation::Stop
        });
        area.add_controller(scroll);
    }

    fn drag_update(&self, dx: f64, dy: f64) {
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
                    {
                        a.points.push(point);
                    } else if let Some(last) = a.points.last_mut() {
                        *last = point;
                    }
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
            self.info.origin.x - monitor.x,
            self.info.origin.y - monitor.y,
        );
        cr.scale(1.0 / self.info.scale, 1.0 / self.info.scale);
        cr.set_source_surface(&*self.surface.borrow(), 0.0, 0.0)?;
        cr.paint()?;
        if let Some(pending) = self.pending.borrow().as_ref() {
            paint_preview(cr, &self.surface.borrow(), pending)?;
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
                (r.width * self.info.scale).round() as i64,
                (r.height * self.info.scale).round() as i64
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
            x: (p.x - self.info.origin.x) * self.info.scale,
            y: (p.y - self.info.origin.y) * self.info.scale,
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
                s.suspended.set(false);
                if response == "add" && !s.done.get() {
                    let buffer = text.buffer();
                    let text = buffer.text(&buffer.start_iter(), &buffer.end_iter(), false);
                    if !text.trim().is_empty() {
                        s.document.borrow_mut().push(Annotation {
                            tool: Tool::Text,
                            points: vec![s.pixel_point(position)],
                            text: text.into(),
                            color: s.color.get(),
                            font_size: s.font_size.get(),
                            rotation: s.text_rotation.get(),
                            ..Default::default()
                        });
                        s.refresh();
                    }
                }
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
            gdk::Key::c | gdk::Key::C if ctrl => self.complete("clipboard"),
            gdk::Key::s | gdk::Key::S if ctrl => {
                self.complete(if shift { "quick-save" } else { "file-dialog" })
            }
            gdk::Key::t | gdk::Key::T if ctrl => self.complete("pin"),
            gdk::Key::p | gdk::Key::P if ctrl => self.complete("printer"),
            gdk::Key::z | gdk::Key::Z if ctrl => {
                if shift {
                    self.document.borrow_mut().redo();
                } else {
                    self.document.borrow_mut().undo();
                }
                self.refresh();
            }
            gdk::Key::y | gdk::Key::Y if ctrl => {
                self.document.borrow_mut().redo();
                self.refresh();
            }
            gdk::Key::a | gdk::Key::A if ctrl => {
                let p = self.pointer.get();
                let current = self
                    .info
                    .monitors
                    .iter()
                    .find(|m| m.rect().contains(p))
                    .map(Monitor::rect);
                let full = Rect {
                    x: self.info.origin.x,
                    y: self.info.origin.y,
                    width: self.info.width as f64 / self.info.scale,
                    height: self.info.height as f64 / self.info.scale,
                };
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
                self.commit_pending();
                self.tool.set(Tool::Pencil);
            }
            gdk::Key::t | gdk::Key::T => {
                self.commit_pending();
                self.tool.set(Tool::Text);
            }
            gdk::Key::r | gdk::Key::R => {
                self.commit_pending();
                self.tool.set(if shift {
                    Tool::Ellipse
                } else {
                    Tool::Rectangle
                });
            }
            gdk::Key::e | gdk::Key::E => {
                self.commit_pending();
                self.tool.set(Tool::Eraser);
            }
            gdk::Key::Tab => {
                self.commit_pending();
                self.tool.set(match self.tool.get() {
                    Tool::Rectangle => Tool::Ellipse,
                    Tool::Ellipse => Tool::Rectangle,
                    Tool::Line => Tool::Arrow,
                    Tool::Arrow => Tool::Line,
                    other => other,
                });
            }
            gdk::Key::_1 => self.pen_width.set((self.pen_width.get() - 1.0).max(1.0)),
            gdk::Key::_2 => self.pen_width.set((self.pen_width.get() + 1.0).min(100.0)),
            gdk::Key::w
            | gdk::Key::W
            | gdk::Key::a
            | gdk::Key::A
            | gdk::Key::s
            | gdk::Key::S
            | gdk::Key::d
            | gdk::Key::D => {
                let mut p = self.pointer.get();
                let step = 1.0 / self.info.scale;
                match key {
                    gdk::Key::w | gdk::Key::W => p.y -= step,
                    gdk::Key::s | gdk::Key::S => p.y += step,
                    gdk::Key::a | gdk::Key::A => p.x -= step,
                    _ => p.x += step,
                };
                self.pointer.set(p);
                self.magnifier.set(true);
                self.redraw();
            }
            gdk::Key::Left | gdk::Key::Right | gdk::Key::Up | gdk::Key::Down => {
                if let Some(mut r) = self.selection.get() {
                    let s = 1.0 / self.info.scale;
                    let (dx, dy) = match key {
                        gdk::Key::Left => (-s, 0.0),
                        gdk::Key::Right => (s, 0.0),
                        gdk::Key::Up => (0.0, -s),
                        _ => (0.0, s),
                    };
                    if ctrl || shift {
                        let sign = if shift { -1.0 } else { 1.0 };
                        r.width = (r.width + dx.abs() * sign).max(s);
                        r.height = (r.height + dy.abs() * sign).max(s);
                    } else {
                        r.x += dx;
                        r.y += dy;
                    }
                    self.selection.set(Some(r));
                    self.redraw();
                }
            }
            _ => return glib::Propagation::Proceed,
        }
        glib::Propagation::Stop
    }

    fn commit_pending(&self) {
        if let Some(annotation) = self.pending.borrow_mut().take() {
            self.document.borrow_mut().push(annotation);
            self.polyline.set(false);
            self.refresh();
        }
    }
    fn refresh(&self) {
        match self.document.borrow().render_surface() {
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
                self.info.origin,
                self.info.scale,
                self.info.width,
                self.info.height,
            )
            .context("截图区域为空")?;
        let original = self.document.borrow();
        let image = image::imageops::crop_imm(original.image.as_ref(), x, y, w, h).to_image();
        let mut doc = Document::new(image);
        doc.annotations = original.annotations.clone();
        for annotation in &mut doc.annotations {
            for p in &mut annotation.points {
                p.x -= x as f64;
                p.y -= y as f64;
            }
        }
        let position = if let Some(origin) = self.edit_position {
            Point {
                x: origin.x + rect.x,
                y: origin.y + rect.y,
            }
        } else {
            Point {
                x: rect.x,
                y: rect.y,
            }
        };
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
        if self.done.replace(true) {
            return;
        }
        for window in self.windows.borrow().iter() {
            window.destroy();
        }
    }
    pub fn is_done(&self) -> bool {
        self.done.get()
    }
    pub fn rect(&self) -> Option<Rect> {
        self.selection.get().or(self.hover.get())
    }
    pub fn full_document(&self) -> Document {
        self.document.borrow().clone()
    }
    pub fn resume(&self) {
        self.suspended.set(false);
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
