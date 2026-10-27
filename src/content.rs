//! Convert clipboard text, colors and HTML into ordinary editable image documents.
use anyhow::{Result, ensure};
use gtk::{cairo, gdk, glib, pango, prelude::*};
use image::{Rgba, RgbaImage};
use snapwell::document::{Document, surface_image};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    time::Duration,
};
use webkit6::prelude::*;

pub fn print_image(image: &RgbaImage, parent: Option<&impl IsA<gtk::Window>>) -> Result<bool> {
    let surface = snapwell::document::image_surface(image)?;
    let operation = gtk::PrintOperation::new();
    operation.set_job_name("Snapwell");
    operation.set_n_pages(1);
    let drawing_error = Rc::new(RefCell::new(None));
    let error = drawing_error.clone();
    operation.connect_draw_page(move |operation, context, _| {
        let cairo = context.cairo_context();
        let scale = (context.width() / surface.width() as f64)
            .min(context.height() / surface.height() as f64);
        cairo.scale(scale, scale);
        if let Err(failure) = cairo
            .set_source_surface(&surface, 0.0, 0.0)
            .and_then(|_| cairo.paint())
        {
            *error.borrow_mut() = Some(failure);
            operation.cancel();
        }
    });
    let result = operation.run(gtk::PrintOperationAction::PrintDialog, parent)?;
    if let Some(error) = drawing_error.borrow_mut().take() {
        return Err(error.into());
    }
    Ok(result == gtk::PrintOperationResult::Apply)
}

pub fn parse_color(text: &str) -> Option<[u8; 4]> {
    let text = text.trim();
    if let Some(hex) = text.strip_prefix('#') {
        if !hex.is_ascii() || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        let parse = |s: &str| u8::from_str_radix(s, 16).ok();
        return match hex.len() {
            3 => Some([
                parse(&hex[0..1])? * 17,
                parse(&hex[1..2])? * 17,
                parse(&hex[2..3])? * 17,
                255,
            ]),
            4 => Some([
                parse(&hex[0..1])? * 17,
                parse(&hex[1..2])? * 17,
                parse(&hex[2..3])? * 17,
                parse(&hex[3..4])? * 17,
            ]),
            6 => Some([
                parse(&hex[0..2])?,
                parse(&hex[2..4])?,
                parse(&hex[4..6])?,
                255,
            ]),
            8 => Some([
                parse(&hex[0..2])?,
                parse(&hex[2..4])?,
                parse(&hex[4..6])?,
                parse(&hex[6..8])?,
            ]),
            _ => None,
        };
    }
    let body = text
        .strip_prefix("rgb(")
        .or_else(|| text.strip_prefix("rgba("))
        .map(|v| v.strip_suffix(')'))
        .unwrap_or(Some(text))?;
    let parts: Vec<_> = body
        .trim_matches(['(', ')'])
        .split(|c: char| c == ',' || c.is_whitespace())
        .filter(|s| !s.is_empty())
        .collect();
    if !(3..=4).contains(&parts.len()) {
        return None;
    }
    let numbers = parts
        .iter()
        .map(|s| s.parse::<f64>().ok())
        .collect::<Option<Vec<_>>>()?;
    if !numbers.iter().all(|v| v.is_finite()) {
        return None;
    }
    let fractional = parts[..3].iter().any(|s| s.contains('.'))
        && numbers[..3].iter().all(|v| (0.0..=1.0).contains(v));
    let mut color = [0, 0, 0, 255];
    for index in 0..3 {
        let value = if fractional {
            numbers[index] * 255.0
        } else {
            numbers[index]
        };
        if !(0.0..=255.0).contains(&value) || (!fractional && value.fract() != 0.0) {
            return None;
        }
        color[index] = value.round() as u8;
    }
    if parts.len() == 4 {
        let alpha = numbers[3];
        if !(0.0..=1.0).contains(&alpha) {
            return None;
        }
        color[3] = (alpha * 255.0).round() as u8;
    }
    Some(color)
}

pub async fn from_text(text: &str, font: &str) -> Result<Document> {
    ensure!(!text.is_empty(), "剪贴板文本为空");
    ensure!(text.len() <= 8 * 1024 * 1024, "文本超过 8 MiB");
    if let Some(color) = parse_color(text) {
        return color_card(color, font);
    }
    text_image(text, font)
}

fn text_image(text: &str, font: &str) -> Result<Document> {
    let measure = cairo::ImageSurface::create(cairo::Format::ARgb32, 1, 1)?;
    let measure_context = cairo::Context::new(&measure)?;
    let layout = pangocairo::functions::create_layout(&measure_context);
    layout.set_font_description(Some(&pango::FontDescription::from_string(font)));
    layout.set_width(1200 * pango::SCALE);
    layout.set_wrap(pango::WrapMode::WordChar);
    layout.set_text(text);
    let (width, height) = layout.pixel_size();
    ensure!(height <= 16_000, "文本转图高度超过 16000 像素，请缩短内容");
    let surface =
        cairo::ImageSurface::create(cairo::Format::ARgb32, width.max(1) + 32, height.max(1) + 32)?;
    let context = cairo::Context::new(&surface)?;
    context.set_source_rgb(1.0, 1.0, 1.0);
    context.paint()?;
    context.set_source_rgb(0.08, 0.08, 0.08);
    context.move_to(16.0, 16.0);
    pangocairo::functions::update_layout(&context, &layout);
    pangocairo::functions::show_layout(&context, &layout);
    Ok(Document::new(surface_image(&surface)?))
}

fn color_card(color: [u8; 4], font: &str) -> Result<Document> {
    let surface = cairo::ImageSurface::create(cairo::Format::ARgb32, 320, 190)?;
    let context = cairo::Context::new(&surface)?;
    context.set_source_rgb(1.0, 1.0, 1.0);
    context.paint()?;
    context.set_source_rgba(
        color[0] as f64 / 255.0,
        color[1] as f64 / 255.0,
        color[2] as f64 / 255.0,
        color[3] as f64 / 255.0,
    );
    context.rectangle(0.0, 0.0, 320.0, 120.0);
    context.fill()?;
    let layout = pangocairo::functions::create_layout(&context);
    layout.set_font_description(Some(&pango::FontDescription::from_string(font)));
    layout.set_text(&format!(
        "#{:02X}{:02X}{:02X}\nRGB {}, {}, {}",
        color[0], color[1], color[2], color[0], color[1], color[2]
    ));
    context.set_source_rgb(0.1, 0.1, 0.1);
    context.move_to(16.0, 130.0);
    pangocairo::functions::show_layout(&context, &layout);
    Ok(Document::new(surface_image(&surface)?))
}

pub async fn from_html(html: &str, font: &str) -> Result<Document> {
    ensure!(!html.trim().is_empty(), "HTML 内容为空");
    ensure!(html.len() <= 8 * 1024 * 1024, "HTML 超过 8 MiB");
    let directory = glib::user_cache_dir().join("snapwell").join("html-filters");
    ensure!(
        !directory
            .symlink_metadata()
            .is_ok_and(|m| m.file_type().is_symlink()),
        "HTML 缓存目录不能是符号链接"
    );
    std::fs::create_dir_all(&directory)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&directory, std::fs::Permissions::from_mode(0o700))?;
    }
    let filter_store = webkit6::UserContentFilterStore::new(&directory.to_string_lossy());
    let filter = match filter_store.load_future("snapwell-offline-v1").await {
        Ok(filter) => filter,
        Err(_) => {
            let rules=br#"[{"trigger":{"url-filter":".*"},"action":{"type":"block"}},{"trigger":{"url-filter":"^data:"},"action":{"type":"ignore-previous-rules"}},{"trigger":{"url-filter":"^about:"},"action":{"type":"ignore-previous-rules"}}]"#;
            filter_store
                .save_future("snapwell-offline-v1", &glib::Bytes::from_static(rules))
                .await?
        }
    };
    let manager = webkit6::UserContentManager::new();
    manager.add_filter(&filter);
    let settings = webkit6::Settings::new();
    settings.set_enable_javascript(false);
    settings.set_enable_javascript_markup(false);
    settings.set_allow_file_access_from_file_urls(false);
    settings.set_allow_universal_access_from_file_urls(false);
    settings.set_enable_html5_database(false);
    settings.set_enable_html5_local_storage(false);
    settings.set_enable_page_cache(false);
    let view = webkit6::WebView::builder()
        .settings(&settings)
        .user_content_manager(&manager)
        .network_session(&webkit6::NetworkSession::new_ephemeral())
        .build();
    view.set_background_color(&gdk::RGBA::new(0.0, 0.0, 0.0, 0.0));
    let finished = Rc::new(Cell::new(false));
    let done = finished.clone();
    view.connect_load_changed(move |_, event| {
        if event == webkit6::LoadEvent::Finished {
            done.set(true);
        }
    });
    let failure = Rc::new(RefCell::new(None::<String>));
    let failed = failure.clone();
    view.connect_load_failed(move |_, _, _, error| {
        *failed.borrow_mut() = Some(error.to_string());
        true
    });
    let window = gtk::Window::builder()
        .decorated(false)
        .focusable(false)
        .default_width(1200)
        .default_height(80)
        .opacity(0.0)
        .build();
    window.set_child(Some(&view));
    window.set_visible(true);
    let font = pango::FontDescription::from_string(font);
    let family = font
        .family()
        .map(|f| f.to_string())
        .unwrap_or_else(|| "sans-serif".into())
        .replace(['\'', '"', '\\'], "");
    let size = (font.size() as f64 / pango::SCALE as f64).max(10.0);
    let html = format!(
        "<!doctype html><html><head><meta charset='utf-8'><meta http-equiv='Content-Security-Policy' content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline' data:; font-src data:; script-src 'none'; connect-src 'none'; frame-src 'none'\"><style>html{{background:transparent}}body{{display:inline-block;margin:0;padding:16px;background:white;color:#161616;font-family:'{family}',sans-serif;font-size:{size}pt;max-width:1168px;overflow-wrap:anywhere}}img{{max-width:1168px}}pre{{white-space:pre-wrap}}</style></head><body>{html}</body></html>"
    );
    view.load_html(&html, Some("about:blank"));
    let result = async {
        for _ in 0..1000 {
            if let Some(error) = failure.borrow().as_ref() {
                anyhow::bail!("HTML 渲染失败：{error}");
            }
            if finished.get() {
                break;
            }
            glib::timeout_future(Duration::from_millis(20)).await;
        }
        ensure!(finished.get(), "HTML 渲染超时");
        let texture = view
            .snapshot_future(
                webkit6::SnapshotRegion::FullDocument,
                webkit6::SnapshotOptions::TRANSPARENT_BACKGROUND,
            )
            .await?;
        let image = texture_image(&texture)?;
        Ok(Document::new(trim_transparent(image)))
    }
    .await;
    view.stop_loading();
    window.destroy();
    result
}

fn texture_image(texture: &gdk::Texture) -> Result<RgbaImage> {
    let width = u32::try_from(texture.width())?;
    let height = u32::try_from(texture.height())?;
    ensure!(
        u64::from(width) * u64::from(height) <= 128 * 1024 * 1024,
        "HTML 转图超过像素限制"
    );
    let mut downloader = gdk::TextureDownloader::new(texture);
    downloader.set_format(gdk::MemoryFormat::R8g8b8a8);
    let (bytes, stride) = downloader.download_bytes();
    let mut image = RgbaImage::new(width, height);
    for (x, y, pixel) in image.enumerate_pixels_mut() {
        let offset = y as usize * stride + x as usize * 4;
        *pixel = Rgba([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]);
    }
    Ok(image)
}

fn trim_transparent(image: RgbaImage) -> RgbaImage {
    let mut left = image.width();
    let mut top = image.height();
    let mut right = 0;
    let mut bottom = 0;
    for (x, y, pixel) in image.enumerate_pixels() {
        if pixel.0[3] != 0 {
            left = left.min(x);
            top = top.min(y);
            right = right.max(x + 1);
            bottom = bottom.max(y + 1);
        }
    }
    if right > left && bottom > top {
        image::imageops::crop_imm(&image, left, top, right - left, bottom - top).to_image()
    } else {
        image
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn colors_accept_hex_and_both_rgb_scales_without_accepting_garbage() {
        assert_eq!(parse_color("#1aF"), Some([17, 170, 255, 255]));
        assert_eq!(parse_color("rgb(255, 0, 128)"), Some([255, 0, 128, 255]));
        assert_eq!(parse_color("0.5, 0.0, 1.0"), Some([128, 0, 255, 255]));
        assert_eq!(parse_color("256, 0, 0"), None);
        assert_eq!(parse_color("NaN, 0, 0"), None);
        assert_eq!(parse_color("hello"), None);
    }
    #[test]
    fn text_and_color_cards_contain_real_rendered_pixels() -> Result<()> {
        let text = text_image("Snapwell\n原生贴图", "Sans 14")?;
        assert!(text.image.width() > 32 && text.image.height() > 32);
        assert!(text.image.pixels().any(|p| p.0[0] < 200));
        let card = color_card([10, 20, 30, 255], "Sans 14")?;
        assert_eq!(card.image.get_pixel(20, 20).0, [10, 20, 30, 255]);
        Ok(())
    }

    #[test]
    #[ignore = "requires an isolated native GTK/Wayland session and WebKit process"]
    fn native_html_and_text_snapshot() -> Result<()> {
        ensure!(
            std::env::var("SNAPWELL_TEST_SESSION").as_deref() == Ok("1"),
            "运行 scripts/test-session.sh 以隔离用户桌面"
        );
        gtk::init()?;
        glib::MainContext::default().block_on(async {
            let text=from_text("Snapwell 原生贴图", "Sans 14").await?;
            assert!(text.image.pixels().any(|pixel|pixel.0[0]<180));
            let html=from_html("<b style='color:#c02020'>Snapwell HTML</b><br><i>原生截图</i><script>document.body.style.background='black'</script>","Sans 14").await?;
            assert!(html.image.width()>32 && html.image.height()>32);
            assert!(html.image.pixels().any(|pixel|pixel.0[0]>120 && pixel.0[1]<100 && pixel.0[2]<100));
            assert_eq!(html.image.get_pixel(0,0).0,[255;4]);
            Ok(())
        })
    }
}
