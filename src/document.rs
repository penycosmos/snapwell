//! Editable image documents. Annotation and export share the same renderer.
use crate::geometry::{Point, Rect};
use anyhow::{Context as _, Result, anyhow, ensure};
use gtk::{cairo, pango};
use image::{AnimationDecoder, ImageFormat, Rgba, RgbaImage};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File, OpenOptions},
    io::{BufReader, BufWriter, Write},
    path::Path,
    sync::Arc,
};

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tool {
    #[default]
    Select,
    Rectangle,
    Ellipse,
    Line,
    Arrow,
    Pencil,
    Highlight,
    Text,
    Mosaic,
    Blur,
    Eraser,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Annotation {
    pub tool: Tool,
    pub points: Vec<Point>,
    pub color: [f64; 4],
    pub width: f64,
    pub text: String,
    pub font_size: f64,
    pub font: String,
    pub text_scale: [f64; 2],
    /// Clockwise rotation in degrees.
    pub rotation: f64,
    pub fill: bool,
    pub strength: f32,
}

impl Default for Annotation {
    fn default() -> Self {
        Self {
            tool: Tool::Select,
            points: Vec::new(),
            color: [0.95, 0.15, 0.2, 1.0],
            width: 3.0,
            text: String::new(),
            font_size: 24.0,
            font: "Sans".into(),
            text_scale: [1.0, 1.0],
            rotation: 0.0,
            fill: false,
            strength: 10.0,
        }
    }
}

impl Annotation {
    pub fn is_valid(&self) -> bool {
        !self.points.is_empty()
            && self
                .points
                .iter()
                .all(|p| p.x.is_finite() && p.y.is_finite())
            && self
                .color
                .iter()
                .all(|v| v.is_finite() && (0.0..=1.0).contains(v))
            && self.width.is_finite()
            && self.width > 0.0
            && self.font_size.is_finite()
            && self.font_size > 0.0
            && self
                .text_scale
                .iter()
                .all(|value| value.is_finite() && *value > 0.0)
            && self.rotation.is_finite()
            && self.strength.is_finite()
    }
}

#[derive(Debug, Clone)]
pub struct Document {
    pub image: Arc<RgbaImage>,
    pub annotations: Vec<Annotation>,
    undo: Vec<Vec<Annotation>>,
    redo: Vec<Vec<Annotation>>,
}

impl Document {
    pub fn new(image: RgbaImage) -> Self {
        Self {
            image: Arc::new(image),
            annotations: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    pub fn open(path: &Path) -> Result<Self> {
        let image = image::ImageReader::open(path)?
            .with_guessed_format()?
            .decode()
            .with_context(|| format!("无法读取图片 {}", path.display()))?
            .to_rgba8();
        ensure!(image.width() > 0 && image.height() > 0, "图片尺寸为空");
        Ok(Self::new(image))
    }

    pub fn push(&mut self, annotation: Annotation) {
        if annotation.is_valid() && annotation.tool != Tool::Select {
            self.undo.push(self.annotations.clone());
            self.annotations.push(annotation);
            self.redo.clear();
        }
    }

    pub fn undo(&mut self) -> bool {
        let previous = if let Some(previous) = self.undo.pop() {
            previous
        } else if !self.annotations.is_empty() {
            let mut previous = self.annotations.clone();
            previous.pop();
            previous
        } else {
            return false;
        };
        self.redo
            .push(std::mem::replace(&mut self.annotations, previous));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(next) = self.redo.pop() else {
            return false;
        };
        self.undo
            .push(std::mem::replace(&mut self.annotations, next));
        true
    }

    pub fn replace_annotation(&mut self, index: usize, annotation: Annotation) -> Result<()> {
        ensure!(
            index < self.annotations.len() && annotation.is_valid(),
            "待编辑标注已不存在或数据无效"
        );
        if self.annotations[index] != annotation {
            self.undo.push(self.annotations.clone());
            self.annotations[index] = annotation;
            self.redo.clear();
        }
        Ok(())
    }

    pub fn paint(&self, context: &cairo::Context) -> Result<()> {
        let surface = self.render_surface()?;
        context.set_source_surface(&surface, 0.0, 0.0)?;
        context.paint()?;
        Ok(())
    }

    pub fn render(&self, crop: Option<Rect>) -> Result<RgbaImage> {
        let image = if self.annotations.is_empty() {
            (*self.image).clone()
        } else {
            surface_image(&self.render_surface()?)?
        };
        match crop {
            Some(rect) => {
                let (x, y, w, h) = rect
                    .to_pixels(Point::default(), 1.0, image.width(), image.height())
                    .ok_or_else(|| anyhow!("截图区域为空或超出图片范围"))?;
                Ok(image::imageops::crop_imm(&image, x, y, w, h).to_image())
            }
            None => Ok(image),
        }
    }

    pub fn save(&self, path: &Path, crop: Option<Rect>, quality: u8) -> Result<()> {
        save_image(&self.render(crop)?, path, quality)
    }

    pub fn sample(&self, point: Point) -> Option<[u8; 4]> {
        if !point.x.is_finite() || !point.y.is_finite() || point.x < 0.0 || point.y < 0.0 {
            return None;
        }
        let (x, y) = (point.x.floor() as u32, point.y.floor() as u32);
        if x >= self.image.width() || y >= self.image.height() {
            return None;
        }
        if self.annotations.is_empty() {
            Some(self.image.get_pixel(x, y).0)
        } else {
            self.render(None).ok().map(|image| image.get_pixel(x, y).0)
        }
    }

    pub fn render_surface(&self) -> Result<cairo::ImageSurface> {
        self.render_surface_skipping(None)
    }

    pub fn render_surface_skipping(&self, skip: Option<usize>) -> Result<cairo::ImageSurface> {
        let surface = image_surface(&self.image)?;
        let context = cairo::Context::new(&surface)?;
        for (index, annotation) in self.annotations.iter().enumerate() {
            if skip == Some(index) {
                continue;
            }
            ensure!(annotation.is_valid(), "标注数据无效");
            if matches!(annotation.tool, Tool::Mosaic | Tool::Blur) {
                paint_effect(&context, &surface, annotation)?;
            } else {
                paint_annotation(&context, annotation)?;
            }
        }
        surface.flush();
        Ok(surface)
    }
}

/// Draws a pending annotation over an already rendered document without rebuilding its background.
pub fn paint_preview(
    context: &cairo::Context,
    background: &cairo::ImageSurface,
    annotation: &Annotation,
) -> Result<()> {
    ensure!(annotation.is_valid(), "标注数据无效");
    if matches!(annotation.tool, Tool::Mosaic | Tool::Blur) {
        paint_effect(context, background, annotation)
    } else {
        paint_annotation(context, annotation)
    }
}

/// Converts straight RGBA into Cairo's native-endian, premultiplied ARGB32.
pub fn image_surface(image: &RgbaImage) -> Result<cairo::ImageSurface> {
    let width = i32::try_from(image.width())?;
    let height = i32::try_from(image.height())?;
    ensure!(width > 0 && height > 0, "图片尺寸为空");
    let stride = cairo::Format::ARgb32.stride_for_width(image.width())?;
    let length = (stride as usize)
        .checked_mul(height as usize)
        .ok_or_else(|| anyhow!("图片过大"))?;
    let mut data = vec![0; length];
    for (x, y, pixel) in image.enumerate_pixels() {
        let [r, g, b, a] = pixel.0;
        let premultiply = |channel: u8| (u32::from(channel) * u32::from(a) + 127) / 255;
        let value =
            (u32::from(a) << 24) | (premultiply(r) << 16) | (premultiply(g) << 8) | premultiply(b);
        let offset = y as usize * stride as usize + x as usize * 4;
        data[offset..offset + 4].copy_from_slice(&value.to_ne_bytes());
    }
    Ok(cairo::ImageSurface::create_for_data(
        data,
        cairo::Format::ARgb32,
        width,
        height,
        stride,
    )?)
}

pub fn surface_image(surface: &cairo::ImageSurface) -> Result<RgbaImage> {
    ensure!(
        surface.format() == cairo::Format::ARgb32,
        "不支持的 Cairo 图片格式"
    );
    surface.flush();
    let mut image = RgbaImage::new(surface.width() as u32, surface.height() as u32);
    let stride = surface.stride() as usize;
    surface.with_data(|data| {
        for (x, y, pixel) in image.enumerate_pixels_mut() {
            let offset = y as usize * stride + x as usize * 4;
            let value = u32::from_ne_bytes([
                data[offset],
                data[offset + 1],
                data[offset + 2],
                data[offset + 3],
            ]);
            let a = (value >> 24) as u8;
            let straight = |shift: u32| {
                if a == 0 {
                    0
                } else {
                    ((((value >> shift) & 255) * 255 + u32::from(a) / 2) / u32::from(a)).min(255)
                        as u8
                }
            };
            *pixel = Rgba([straight(16), straight(8), straight(0), a]);
        }
    })?;
    Ok(image)
}

fn path(context: &cairo::Context, points: &[Point]) {
    if let Some(first) = points.first() {
        context.move_to(first.x, first.y);
        for point in &points[1..] {
            context.line_to(point.x, point.y);
        }
        if points.len() == 1 {
            context.line_to(first.x + 0.01, first.y);
        }
    }
}

fn paint_annotation(context: &cairo::Context, annotation: &Annotation) -> Result<()> {
    let Some(first) = annotation.points.first() else {
        return Ok(());
    };
    let last = annotation.points.last().copied().unwrap_or(*first);
    let rect = Rect::from_points(*first, last);
    context.save()?;
    let result = (|| -> Result<()> {
        context.set_line_width(annotation.width);
        context.set_line_cap(cairo::LineCap::Round);
        context.set_line_join(cairo::LineJoin::Round);
        let [r, g, b, a] = annotation.color;
        context.set_source_rgba(
            r,
            g,
            b,
            if annotation.tool == Tool::Highlight {
                a * 0.3
            } else {
                a
            },
        );
        if annotation.tool == Tool::Eraser {
            context.set_operator(cairo::Operator::Clear);
        }
        if annotation.rotation != 0.0 && annotation.tool != Tool::Text {
            let center = Point {
                x: rect.x + rect.width / 2.0,
                y: rect.y + rect.height / 2.0,
            };
            context.translate(center.x, center.y);
            context.rotate(annotation.rotation.to_radians());
            context.translate(-center.x, -center.y);
        }
        match annotation.tool {
            Tool::Select | Tool::Mosaic | Tool::Blur => {}
            Tool::Text => {
                // Shape in document pixels so Cairo scaling cannot change Pango's glyph advances.
                context.save()?;
                context.identity_matrix();
                let layout = pangocairo::functions::create_layout(context);
                let mut font = pango::FontDescription::from_string(&annotation.font);
                font.set_absolute_size(annotation.font_size * pango::SCALE as f64);
                layout.set_font_description(Some(&font));
                layout.set_text(&annotation.text);
                context.restore()?;
                context.translate(first.x, first.y);
                context.rotate(annotation.rotation.to_radians());
                context.scale(annotation.text_scale[0], annotation.text_scale[1]);
                pangocairo::functions::show_layout(context, &layout);
            }
            Tool::Rectangle => {
                context.rectangle(rect.x, rect.y, rect.width, rect.height);
                if annotation.fill {
                    context.fill()?;
                } else {
                    context.stroke()?;
                }
            }
            Tool::Ellipse => {
                if rect.width > 0.0 && rect.height > 0.0 {
                    context.save()?;
                    context.translate(rect.x + rect.width / 2.0, rect.y + rect.height / 2.0);
                    context.scale(rect.width / 2.0, rect.height / 2.0);
                    context.arc(0.0, 0.0, 1.0, 0.0, std::f64::consts::TAU);
                    context.restore()?;
                    if annotation.fill {
                        context.fill()?;
                    } else {
                        context.stroke()?;
                    }
                }
            }
            Tool::Eraser if annotation.fill && annotation.points.len() == 2 => {
                context.rectangle(rect.x, rect.y, rect.width, rect.height);
                context.fill()?;
            }
            _ => {
                path(context, &annotation.points);
                context.stroke()?;
                if annotation.tool == Tool::Arrow && annotation.points.len() >= 2 {
                    let previous = annotation.points[annotation.points.len() - 2];
                    let angle = (last.y - previous.y).atan2(last.x - previous.x);
                    let length = (annotation.width * 4.0).max(12.0);
                    for offset in [-0.45, 0.45] {
                        context.move_to(last.x, last.y);
                        context.line_to(
                            last.x - length * (angle + offset).cos(),
                            last.y - length * (angle + offset).sin(),
                        );
                    }
                    context.stroke()?;
                }
            }
        }
        Ok(())
    })();
    let restored = context.restore();
    result?;
    restored?;
    Ok(())
}

fn paint_effect(
    context: &cairo::Context,
    surface: &cairo::ImageSurface,
    annotation: &Annotation,
) -> Result<()> {
    let mut bounds = Rect {
        x: f64::INFINITY,
        y: f64::INFINITY,
        width: 0.0,
        height: 0.0,
    };
    let mut right = f64::NEG_INFINITY;
    let mut bottom = f64::NEG_INFINITY;
    for point in &annotation.points {
        bounds.x = bounds.x.min(point.x);
        bounds.y = bounds.y.min(point.y);
        right = right.max(point.x);
        bottom = bottom.max(point.y);
    }
    let padding = if annotation.points.len() > 2 {
        annotation.width / 2.0 + 2.0
    } else {
        0.0
    };
    bounds.x -= padding;
    bounds.y -= padding;
    bounds.width = right - bounds.x + padding;
    bounds.height = bottom - bounds.y + padding;
    let Some((x, y, width, height)) = bounds.to_pixels(
        Point::default(),
        1.0,
        surface.width() as u32,
        surface.height() as u32,
    ) else {
        return Ok(());
    };
    let snapshot = surface_image(surface)?;
    let mut region = image::imageops::crop_imm(&snapshot, x, y, width, height).to_image();
    // Filters must average premultiplied colors so transparent pixels do not add black halos.
    for pixel in region.pixels_mut() {
        let alpha = u32::from(pixel.0[3]);
        for channel in &mut pixel.0[..3] {
            *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
        }
    }
    if annotation.tool == Tool::Blur {
        region = image::imageops::blur(&region, annotation.strength.clamp(0.5, 100.0));
    } else {
        let block = annotation.strength.clamp(2.0, 100.0) as u32;
        for by in (0..height).step_by(block as usize) {
            for bx in (0..width).step_by(block as usize) {
                let bw = block.min(width - bx);
                let bh = block.min(height - by);
                let mut sum = [0u64; 4];
                for py in by..by + bh {
                    for px in bx..bx + bw {
                        for (s, c) in sum.iter_mut().zip(region.get_pixel(px, py).0) {
                            *s += u64::from(c);
                        }
                    }
                }
                let count = u64::from(bw) * u64::from(bh);
                let color = Rgba(sum.map(|s| (s / count) as u8));
                for py in by..by + bh {
                    for px in bx..bx + bw {
                        region.put_pixel(px, py, color);
                    }
                }
            }
        }
    }
    for pixel in region.pixels_mut() {
        let alpha = u32::from(pixel.0[3]);
        for channel in &mut pixel.0[..3] {
            *channel = (u32::from(*channel) * 255 + alpha / 2)
                .checked_div(alpha)
                .unwrap_or(0)
                .min(255) as u8;
        }
    }
    let filtered = image_surface(&region)?;
    context.save()?;
    context.set_operator(cairo::Operator::Source);
    context.set_source_surface(&filtered, x as f64, y as f64)?;
    if annotation.points.len() <= 2 {
        context.rectangle(x as f64, y as f64, width as f64, height as f64);
        context.fill()?;
    } else {
        let mask = cairo::ImageSurface::create(cairo::Format::ARgb32, width as i32, height as i32)?;
        let mask_context = cairo::Context::new(&mask)?;
        mask_context.set_source_rgba(1.0, 1.0, 1.0, 1.0);
        mask_context.translate(-(x as f64), -(y as f64));
        mask_context.set_line_width(annotation.width);
        mask_context.set_line_cap(cairo::LineCap::Round);
        mask_context.set_line_join(cairo::LineJoin::Round);
        path(&mask_context, &annotation.points);
        mask_context.stroke()?;
        context.mask_surface(&mask, x as f64, y as f64)?;
    }
    context.restore()?;
    Ok(())
}

/// Writes a complete image before replacing the destination, so failed encoding keeps the old file.
pub fn save_image(image: &RgbaImage, path: &Path, quality: u8) -> Result<()> {
    let format = ImageFormat::from_path(path)
        .with_context(|| format!("不支持的图片格式: {}", path.display()))?;
    let directory = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let temporary = directory.join(format!(".snapwell-{}.tmp", new_id()));
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| -> Result<()> {
        let file = options.open(&temporary)?;
        let mut writer = BufWriter::new(file);
        if format == ImageFormat::Jpeg {
            let flattened = image::RgbImage::from_fn(image.width(), image.height(), |x, y| {
                let [r, g, b, a] = image.get_pixel(x, y).0;
                let flatten = |c: u8| {
                    ((u32::from(c) * u32::from(a) + 255 * (255 - u32::from(a)) + 127) / 255) as u8
                };
                image::Rgb([flatten(r), flatten(g), flatten(b)])
            });
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut writer, quality.clamp(1, 100))
                .encode_image(&flattened)?;
        } else {
            image::DynamicImage::ImageRgba8(image.clone()).write_to(&mut writer, format)?;
        }
        writer.flush()?;
        writer.get_ref().sync_all()?;
        fs::rename(&temporary, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

pub struct Animation {
    pub frames: Vec<(RgbaImage, u32)>,
}

/// Decodes GIF/APNG with a total decoded-frame bound, rather than keeping an unbounded animation in RAM.
pub fn load_animation(path: &Path) -> Result<Option<Animation>> {
    let format = image::ImageReader::open(path)?
        .with_guessed_format()?
        .format();
    let frames = match format {
        Some(ImageFormat::Gif) => {
            image::codecs::gif::GifDecoder::new(BufReader::new(File::open(path)?))?.into_frames()
        }
        Some(ImageFormat::Png) => {
            let decoder = image::codecs::png::PngDecoder::new(BufReader::new(File::open(path)?))?;
            if !decoder.is_apng()? {
                return Ok(None);
            }
            decoder.apng()?.into_frames()
        }
        _ => return Ok(None),
    };
    let mut result = Vec::new();
    let mut bytes = 0usize;
    for frame in frames {
        let frame = frame?;
        bytes = bytes
            .checked_add(frame.buffer().as_raw().len())
            .ok_or_else(|| anyhow!("动画过大"))?;
        ensure!(bytes <= 512 * 1024 * 1024, "动画解码后超过 512 MiB");
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let delay = numerator.checked_div(denominator).unwrap_or(100).max(10);
        result.push((frame.into_buffer(), delay));
    }
    if result.len() <= 1 {
        Ok(None)
    } else {
        Ok(Some(Animation { frames: result }))
    }
}

pub(crate) fn new_id() -> String {
    use std::{
        sync::atomic::{AtomicU64, Ordering},
        time::{SystemTime, UNIX_EPOCH},
    };
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let time = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    format!(
        "{time:x}-{:x}-{:x}",
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed)
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn apng_decodes_both_frames_with_their_delay_and_rgba_pixels() -> Result<()> {
        // Self-authored fixture, generated with Python's struct and zlib only:
        // PNG RGBA8 IHDR(32,24), acTL(2,0), fcTL(sequence=0), red IDAT,
        // fcTL(sequence=1), blue fdAT(sequence=2), IEND. Each fcTL uses
        // struct.pack('>IIIIIHHBB', sequence,32,24,0,0,1,10,0,0): 100 ms,
        // no disposal and source blending. Each zlib level-9 payload is
        // (b'\0' + bytes(color)*32)*24. All chunks have big-endian length
        // and zlib.crc32(type+payload), following the standard PNG signature.
        let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/two-frame.png");
        let animation = load_animation(&path)?.context("fixture must decode as APNG")?;
        assert_eq!(animation.frames.len(), 2);
        for ((image, delay), color) in animation
            .frames
            .iter()
            .zip([[220, 10, 20, 255], [10, 20, 220, 255]])
        {
            assert_eq!(image.dimensions(), (32, 24));
            assert_eq!(*delay, 100);
            assert!(image.pixels().all(|pixel| pixel.0 == color));
        }
        Ok(())
    }

    #[test]
    fn older_text_annotations_keep_their_original_size() -> Result<()> {
        let annotation = Annotation {
            tool: Tool::Text,
            points: vec![Point { x: 12.0, y: 18.0 }],
            text: "Snapwell".into(),
            ..Default::default()
        };
        let mut old = serde_json::to_value(&annotation)?;
        old.as_object_mut()
            .context("serialized annotation must be an object")?
            .remove("text_scale");
        let restored: Annotation = serde_json::from_value(old)?;
        assert_eq!(restored, annotation);
        assert!(restored.is_valid());
        Ok(())
    }

    #[test]
    fn premultiplied_roundtrip_preserves_alpha_and_visible_color() -> Result<()> {
        let image = RgbaImage::from_pixel(3, 2, Rgba([200, 100, 50, 128]));
        let output = surface_image(&image_surface(&image)?)?;
        let pixel = output.get_pixel(1, 1).0;
        assert_eq!(pixel[3], 128);
        assert!((i32::from(pixel[0]) - 200).abs() <= 1);
        Ok(())
    }

    #[test]
    fn undo_redo_and_new_stroke_form_one_history() -> Result<()> {
        let mut document = Document::new(RgbaImage::from_pixel(20, 20, Rgba([255; 4])));
        let annotation = Annotation {
            tool: Tool::Rectangle,
            points: vec![Point { x: 2.0, y: 2.0 }, Point { x: 12.0, y: 12.0 }],
            fill: true,
            ..Annotation::default()
        };
        document.push(annotation.clone());
        assert_ne!(document.sample(Point { x: 5.0, y: 5.0 }), Some([255; 4]));
        assert!(document.undo());
        assert_eq!(document.sample(Point { x: 5.0, y: 5.0 }), Some([255; 4]));
        assert!(document.redo());
        document.undo();
        document.push(annotation);
        assert!(!document.redo());
        Ok(())
    }

    #[test]
    fn export_crops_actual_pixels_and_does_not_mutate_document() -> Result<()> {
        let document = Document::new(RgbaImage::from_pixel(30, 20, Rgba([1, 2, 3, 255])));
        let path = std::env::temp_dir().join(format!("snapwell-render-{}.png", new_id()));
        document.save(
            &path,
            Some(Rect {
                x: 4.0,
                y: 5.0,
                width: 11.0,
                height: 7.0,
            }),
            95,
        )?;
        let saved = image::open(&path)?.to_rgba8();
        fs::remove_file(path)?;
        assert_eq!(saved.dimensions(), (11, 7));
        assert_eq!(document.image.dimensions(), (30, 20));
        Ok(())
    }

    #[test]
    fn erase_can_be_undone_without_losing_original_pixels() -> Result<()> {
        let mut document = Document::new(RgbaImage::from_pixel(16, 16, Rgba([70, 80, 90, 255])));
        document.push(Annotation {
            tool: Tool::Eraser,
            points: vec![Point { x: 2.0, y: 2.0 }, Point { x: 12.0, y: 12.0 }],
            fill: true,
            ..Annotation::default()
        });
        assert_eq!(document.sample(Point { x: 5.0, y: 5.0 }), Some([0; 4]));
        document.undo();
        assert_eq!(
            document.sample(Point { x: 5.0, y: 5.0 }),
            Some([70, 80, 90, 255])
        );
        Ok(())
    }

    #[test]
    fn text_renders_without_a_display_and_can_rotate() -> Result<()> {
        let mut document = Document::new(RgbaImage::from_pixel(120, 60, Rgba([255; 4])));
        document.push(Annotation {
            tool: Tool::Text,
            points: vec![Point { x: 8.0, y: 8.0 }],
            text: "Snapwell".into(),
            rotation: 8.0,
            ..Annotation::default()
        });
        assert!(document.render(None)?.pixels().any(|p| p.0 != [255; 4]));
        Ok(())
    }

    #[test]
    fn mosaic_changes_only_selected_pixels_and_undo_recovers_them() -> Result<()> {
        let image = RgbaImage::from_fn(12, 12, |x, y| {
            let value = if (x + y) % 2 == 0 { 0 } else { 255 };
            Rgba([value, value, value, 255])
        });
        let mut document = Document::new(image.clone());
        document.push(Annotation {
            tool: Tool::Mosaic,
            points: vec![Point { x: 2.0, y: 2.0 }, Point { x: 10.0, y: 10.0 }],
            strength: 4.0,
            ..Annotation::default()
        });
        let rendered = document.render(None)?;
        assert_eq!(rendered.get_pixel(0, 0), image.get_pixel(0, 0));
        assert_eq!(rendered.get_pixel(3, 3).0, [127, 127, 127, 255]);
        document.undo();
        assert_eq!(document.render(None)?, image);
        Ok(())
    }

    #[test]
    fn blur_softens_the_image_and_jpeg_flattens_transparency() -> Result<()> {
        let mut document = Document::new(RgbaImage::from_fn(16, 16, |x, _| {
            if x < 8 {
                Rgba([0, 0, 0, 255])
            } else {
                Rgba([255; 4])
            }
        }));
        document.push(Annotation {
            tool: Tool::Blur,
            points: vec![Point::default(), Point { x: 16.0, y: 16.0 }],
            strength: 2.0,
            ..Annotation::default()
        });
        let rendered = document.render(None)?;
        assert!((1..255).contains(&rendered.get_pixel(7, 8).0[0]));
        let path = std::env::temp_dir().join(format!("snapwell-alpha-{}.jpg", new_id()));
        save_image(&RgbaImage::from_pixel(8, 8, Rgba([0; 4])), &path, 95)?;
        let flattened = image::open(&path)?.to_rgb8();
        fs::remove_file(path)?;
        assert!(
            flattened
                .get_pixel(0, 0)
                .0
                .iter()
                .all(|channel| *channel > 250)
        );
        Ok(())
    }

    #[test]
    fn blur_does_not_turn_transparent_red_edges_black() -> Result<()> {
        let mut document = Document::new(RgbaImage::from_fn(16, 16, |x, _| {
            if x < 8 {
                Rgba([255, 0, 0, 255])
            } else {
                Rgba([0; 4])
            }
        }));
        document.push(Annotation {
            tool: Tool::Blur,
            points: vec![Point::default(), Point { x: 16.0, y: 16.0 }],
            strength: 2.0,
            ..Annotation::default()
        });
        let rendered = document.render(None)?;
        let pixel = rendered.get_pixel(9, 8).0;
        assert!(pixel[0] > 250);
        assert!((1..255).contains(&pixel[3]));
        assert!(rendered.get_pixel(7, 8).0[3] < 255);
        Ok(())
    }

    #[test]
    fn editing_an_earlier_shape_preserves_other_shapes_and_undo_redo() -> Result<()> {
        let mut document = Document::new(RgbaImage::from_pixel(30, 30, Rgba([255; 4])));
        let line = Annotation {
            tool: Tool::Line,
            points: vec![Point { x: 2.0, y: 2.0 }, Point { x: 20.0, y: 20.0 }],
            ..Default::default()
        };
        document.push(line.clone());
        document.push(Annotation {
            tool: Tool::Text,
            points: vec![Point { x: 2.0, y: 2.0 }],
            text: "keep".into(),
            ..Default::default()
        });
        let original = document.annotations.clone();
        let mut edited = line;
        edited.color = [0.0, 0.0, 1.0, 1.0];
        document.replace_annotation(0, edited.clone())?;
        assert_eq!(document.annotations[1], original[1]);
        assert!(document.undo());
        assert_eq!(document.annotations, original);
        assert!(document.redo());
        assert_eq!(document.annotations[0], edited);
        assert_eq!(document.annotations.len(), 2);
        Ok(())
    }

    #[test]
    fn freehand_mosaic_keeps_pixels_outside_the_brush_path() -> Result<()> {
        let original = RgbaImage::from_fn(24, 24, |x, y| {
            let c = if (x + y) % 2 == 0 { 0 } else { 255 };
            Rgba([c, c, c, 255])
        });
        let mut document = Document::new(original.clone());
        document.push(Annotation {
            tool: Tool::Mosaic,
            points: vec![
                Point { x: 3.0, y: 3.0 },
                Point { x: 20.0, y: 3.0 },
                Point { x: 20.0, y: 20.0 },
            ],
            width: 4.0,
            strength: 6.0,
            ..Default::default()
        });
        let rendered = document.render(None)?;
        assert_eq!(rendered.get_pixel(5, 16), original.get_pixel(5, 16));
        assert_ne!(rendered.get_pixel(12, 3), original.get_pixel(12, 3));
        Ok(())
    }
}
