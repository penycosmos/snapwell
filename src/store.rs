//! Private, versioned session storage. Images are written before the manifest.
use crate::{
    document::{Annotation, Document, new_id, save_image},
    geometry::{Point, Rect},
};
use anyhow::{Context as _, Result, anyhow, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

const VERSION: u32 = 1;
const MANIFEST_LIMIT: u64 = 8 * 1024 * 1024;
const ARCHIVE_LIMIT: u64 = 512 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Group {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PinStatus {
    #[default]
    Visible,
    Hidden,
    Closed,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct PinRecord {
    pub id: String,
    pub asset: String,
    pub group: String,
    pub status: PinStatus,
    pub x: f64,
    pub y: f64,
    pub zoom: f64,
    pub rotation: f64,
    pub flip_x: bool,
    pub flip_y: bool,
    pub opacity: f64,
    pub thumbnail: bool,
    pub click_through: bool,
    pub annotations: Vec<Annotation>,
    pub closed_at: u64,
}

impl Default for PinRecord {
    fn default() -> Self {
        Self {
            id: new_id(),
            asset: String::new(),
            group: "default".into(),
            status: PinStatus::Visible,
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
            rotation: 0.0,
            flip_x: false,
            flip_y: false,
            opacity: 1.0,
            thumbnail: false,
            click_through: false,
            annotations: Vec::new(),
            closed_at: 0,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HistoryRecord {
    pub id: String,
    pub asset: String,
    /// Unix timestamp in seconds.
    pub created: u64,
    pub label: String,
    #[serde(default)]
    pub rect: Option<Rect>,
    #[serde(default = "unit_scale")]
    pub scale: f64,
    #[serde(default)]
    pub origin: Point,
    #[serde(default)]
    pub full_frame: bool,
    #[serde(default)]
    pub preview: Option<String>,
}

fn unit_scale() -> f64 {
    1.0
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct State {
    pub version: u32,
    pub groups: Vec<Group>,
    pub active_group: String,
    pub pins: Vec<PinRecord>,
    pub history: Vec<HistoryRecord>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            version: VERSION,
            groups: vec![Group {
                id: "default".into(),
                name: "默认".into(),
            }],
            active_group: "default".into(),
            pins: Vec::new(),
            history: Vec::new(),
        }
    }
}

impl State {
    fn validate(&self) -> Result<()> {
        ensure!(
            self.version == VERSION,
            "不支持的 Snapwell 数据版本 {}",
            self.version
        );
        let mut groups = HashSet::new();
        for group in &self.groups {
            ensure!(
                !group.id.is_empty() && !group.name.trim().is_empty(),
                "分组名称或标识为空"
            );
            ensure!(groups.insert(group.id.as_str()), "分组标识重复");
        }
        ensure!(
            groups.contains(self.active_group.as_str()),
            "当前分组不存在"
        );
        let mut pins = HashSet::new();
        for pin in &self.pins {
            ensure!(
                !pin.id.is_empty() && pins.insert(pin.id.as_str()),
                "贴图标识为空或重复"
            );
            ensure!(groups.contains(pin.group.as_str()), "贴图所属分组不存在");
            validate_asset(&pin.asset)?;
            ensure!(
                [pin.x, pin.y, pin.zoom, pin.rotation, pin.opacity]
                    .iter()
                    .all(|v| v.is_finite())
                    && pin.zoom > 0.0
                    && (0.0..=1.0).contains(&pin.opacity),
                "贴图变换数据无效"
            );
            ensure!(
                pin.annotations.iter().all(Annotation::is_valid),
                "贴图标注数据无效"
            );
        }
        let mut history = HashSet::new();
        for record in &self.history {
            ensure!(
                !record.id.is_empty() && history.insert(record.id.as_str()),
                "历史标识为空或重复"
            );
            validate_asset(&record.asset)?;
            if let Some(preview) = &record.preview {
                validate_asset(preview)?;
            }
            ensure!(
                record.scale.is_finite()
                    && record.scale > 0.0
                    && record.origin.x.is_finite()
                    && record.origin.y.is_finite(),
                "历史截图坐标无效"
            );
            if let Some(rect) = record.rect {
                ensure!(
                    [rect.x, rect.y, rect.width, rect.height]
                        .iter()
                        .all(|v| v.is_finite())
                        && rect.width > 0.0
                        && rect.height > 0.0,
                    "历史选区数据无效"
                );
            }
        }
        Ok(())
    }
}

pub struct Store {
    pub root: PathBuf,
    pub state: State,
}

impl Store {
    pub fn open(root: PathBuf) -> Result<Self> {
        private_directory(&root)?;
        private_directory(&root.join("assets"))?;
        let path = root.join("state.json");
        let state = if path.exists() {
            let bytes = read_limited(&path, MANIFEST_LIMIT)?;
            let state: State = serde_json::from_slice(&bytes)
                .with_context(|| format!("会话文件损坏，已保留原文件 {}", path.display()))?;
            state.validate()?;
            state
        } else {
            State::default()
        };
        Ok(Self { root, state })
    }

    pub fn save(&self) -> Result<()> {
        self.write_state(&self.state)
    }

    fn write_state(&self, state: &State) -> Result<()> {
        state.validate()?;
        let bytes = serde_json::to_vec_pretty(state)?;
        ensure!(bytes.len() as u64 <= MANIFEST_LIMIT, "会话元数据超过 8 MiB");
        atomic_write(&self.root.join("state.json"), &bytes)
    }

    pub fn asset_path(&self, asset: &str) -> Result<PathBuf> {
        validate_asset(asset)?;
        let path = self.root.join("assets").join(asset);
        if let Ok(metadata) = fs::symlink_metadata(&path) {
            ensure!(!metadata.file_type().is_symlink(), "图片资源不能是符号链接");
        }
        Ok(path)
    }

    /// Stores the original pixels plus annotations; it never flattens editable content.
    pub fn add_asset(&mut self, document: &Document) -> Result<String> {
        ensure!(
            document.annotations.iter().all(Annotation::is_valid),
            "标注数据无效"
        );
        let asset = format!("{}.png", new_id());
        let path = self.asset_path(&asset)?;
        save_image(&document.image, &path, 100)?;
        if let Err(error) = atomic_write(
            &self.sidecar_path(&asset)?,
            &serde_json::to_vec(&document.annotations)?,
        ) {
            let _ = fs::remove_file(path);
            return Err(error);
        }
        Ok(asset)
    }

    /// Keeps original GIF/APNG bytes so backup does not turn an animation into a still image.
    pub fn add_file_asset(&mut self, path: &Path) -> Result<String> {
        Document::open(path)?;
        let format = image::ImageReader::open(path)?
            .with_guessed_format()?
            .format()
            .ok_or_else(|| anyhow!("未知图片格式"))?;
        let extension = format
            .extensions_str()
            .first()
            .copied()
            .ok_or_else(|| anyhow!("未知图片扩展名"))?;
        let asset = format!("{}.{}", new_id(), extension);
        let bytes = read_limited(path, ARCHIVE_LIMIT)?;
        atomic_write(&self.asset_path(&asset)?, &bytes)?;
        Ok(asset)
    }

    pub fn document(&self, asset: &str) -> Result<Document> {
        let mut document = Document::open(&self.asset_path(asset)?)?;
        let sidecar = self.sidecar_path(asset)?;
        if sidecar.exists() {
            document.annotations = serde_json::from_slice(&read_limited(&sidecar, MANIFEST_LIMIT)?)
                .with_context(|| format!("标注资源损坏 {}", sidecar.display()))?;
            ensure!(
                document.annotations.iter().all(Annotation::is_valid),
                "标注资源无效"
            );
        }
        Ok(document)
    }

    fn sidecar_path(&self, asset: &str) -> Result<PathBuf> {
        validate_asset(asset)?;
        Ok(self.root.join("assets").join(format!("{asset}.json")))
    }

    pub fn add_history(&mut self, document: &Document, limit: usize) -> Result<()> {
        if limit == 0 {
            self.state.history.clear();
            return Ok(());
        }
        let asset = self.add_asset(document)?;
        self.state.history.push(HistoryRecord {
            id: new_id(),
            asset,
            created: unix_seconds(),
            label: "截图".into(),
            rect: None,
            scale: 1.0,
            origin: Point::default(),
            full_frame: false,
            preview: None,
        });
        if self.state.history.len() > limit {
            self.state.history.drain(..self.state.history.len() - limit);
        }
        Ok(())
    }

    pub fn create_group(&mut self, name: &str) -> Result<String> {
        ensure!(!name.trim().is_empty(), "分组名称不能为空");
        let id = new_id();
        self.state.groups.push(Group {
            id: id.clone(),
            name: name.trim().into(),
        });
        self.state.active_group = id.clone();
        Ok(id)
    }

    pub fn remove_group(&mut self, id: &str) -> Result<()> {
        ensure!(
            self.state.groups.iter().any(|group| group.id == id),
            "分组不存在"
        );
        self.state.pins.retain(|pin| pin.group != id);
        self.state.groups.retain(|group| group.id != id);
        if self.state.groups.is_empty() {
            self.state.groups = State::default().groups;
        }
        if self.state.active_group == id {
            self.state.active_group = self.state.groups[0].id.clone();
        }
        Ok(())
    }

    pub fn toggle_images(&mut self) {
        let visible =
            self.state.pins.iter().any(|pin| {
                pin.group == self.state.active_group && pin.status == PinStatus::Visible
            });
        self.set_images_visible(!visible);
    }

    pub fn set_images_visible(&mut self, visible: bool) {
        for pin in &mut self.state.pins {
            if pin.group == self.state.active_group && pin.status != PinStatus::Closed {
                pin.status = if visible {
                    PinStatus::Visible
                } else {
                    PinStatus::Hidden
                };
            }
        }
    }

    pub fn close_pin(&mut self, id: &str, recoverable: usize) -> Result<()> {
        let pin = self
            .state
            .pins
            .iter_mut()
            .find(|pin| pin.id == id)
            .ok_or_else(|| anyhow!("贴图不存在"))?;
        pin.status = PinStatus::Closed;
        pin.closed_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .min(u128::from(u64::MAX)) as u64;
        let mut closed: Vec<_> = self
            .state
            .pins
            .iter()
            .filter(|pin| pin.status == PinStatus::Closed)
            .map(|pin| (pin.closed_at, pin.id.clone()))
            .collect();
        closed.sort_by_key(|(time, _)| *time);
        let discard: HashSet<_> = closed
            .into_iter()
            .rev()
            .skip(recoverable)
            .map(|(_, id)| id)
            .collect();
        self.state.pins.retain(|pin| !discard.contains(&pin.id));
        Ok(())
    }

    pub fn restore_closed(&mut self) -> Option<String> {
        let pin = self
            .state
            .pins
            .iter_mut()
            .filter(|pin| pin.group == self.state.active_group && pin.status == PinStatus::Closed)
            .max_by_key(|pin| pin.closed_at)?;
        pin.status = PinStatus::Visible;
        pin.closed_at = 0;
        Some(pin.id.clone())
    }

    pub fn destroy_pin(&mut self, id: &str) {
        self.state.pins.retain(|pin| pin.id != id);
    }

    pub fn purge_closed(&mut self) {
        self.state
            .pins
            .retain(|pin| pin.status != PinStatus::Closed);
    }

    /// Commits references before deleting orphaned assets.
    pub fn collect_unused_assets(&self) -> Result<()> {
        self.save()?;
        let used: HashSet<_> = self
            .state
            .pins
            .iter()
            .map(|pin| pin.asset.as_str())
            .chain(self.state.history.iter().flat_map(|record| {
                std::iter::once(record.asset.as_str()).chain(record.preview.as_deref())
            }))
            .collect();
        for entry in fs::read_dir(self.root.join("assets"))? {
            let entry = entry?;
            if !entry.file_type()?.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let asset = name.strip_suffix(".json").unwrap_or(&name);
            if validate_asset(asset).is_ok() && !used.contains(asset) {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }

    pub fn export_group(&self, path: &Path) -> Result<()> {
        self.export_named_group(&self.state.active_group, path)
    }

    pub fn export_named_group(&self, id: &str, path: &Path) -> Result<()> {
        let group = self
            .state
            .groups
            .iter()
            .find(|group| group.id == id)
            .ok_or_else(|| anyhow!("分组不存在"))?
            .clone();
        let pins: Vec<_> = self
            .state
            .pins
            .iter()
            .filter(|pin| pin.group == id)
            .cloned()
            .collect();
        let assets: HashSet<_> = pins.iter().map(|pin| pin.asset.as_str()).collect();
        let manifest = State {
            version: VERSION,
            groups: vec![group],
            active_group: id.into(),
            pins: pins.clone(),
            history: Vec::new(),
        };
        manifest.validate()?;
        let directory = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let temporary = directory.join(format!(".snapwell-export-{}.tmp", new_id()));
        let result = (|| -> Result<()> {
            let mut archive = zip::ZipWriter::new(private_file(&temporary)?);
            let options = zip::write::SimpleFileOptions::default()
                .compression_method(zip::CompressionMethod::Deflated)
                .unix_permissions(0o600);
            archive.start_file("manifest.json", options)?;
            archive.write_all(&serde_json::to_vec_pretty(&manifest)?)?;
            for asset in assets {
                archive.start_file(format!("assets/{asset}"), options)?;
                let mut file = File::open(self.asset_path(asset)?)?;
                std::io::copy(&mut file, &mut archive)?;
                let sidecar = self.sidecar_path(asset)?;
                if sidecar.exists() {
                    archive.start_file(format!("assets/{asset}.json"), options)?;
                    archive.write_all(&read_limited(&sidecar, MANIFEST_LIMIT)?)?;
                }
            }
            archive.finish()?.sync_all()?;
            fs::rename(&temporary, path)?;
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_file(temporary);
        }
        result
    }

    /// Validates the complete archive before adding any references to the session.
    pub fn import_group(&mut self, path: &Path) -> Result<String> {
        let mut archive = zip::ZipArchive::new(File::open(path)?)?;
        ensure!(archive.len() <= 4096, "分组包文件过多");
        let mut names = HashSet::new();
        let mut size = 0u64;
        for index in 0..archive.len() {
            let file = archive.by_index(index)?;
            let name = file.name();
            ensure!(
                file.enclosed_name().is_some() && !name.contains('\\'),
                "分组包包含不安全的路径"
            );
            ensure!(names.insert(name.to_string()), "分组包包含重复文件");
            ensure!(
                file.unix_mode()
                    .is_none_or(|mode| mode & 0o170000 != 0o120000),
                "分组包不允许符号链接"
            );
            size = size
                .checked_add(file.size())
                .ok_or_else(|| anyhow!("分组包过大"))?;
            ensure!(size <= ARCHIVE_LIMIT, "分组包解压后超过 512 MiB");
            if name == "manifest.json" {
                ensure!(file.size() <= MANIFEST_LIMIT, "分组元数据过大");
            } else if name != "assets/" {
                let asset = name
                    .strip_prefix("assets/")
                    .ok_or_else(|| anyhow!("分组包包含未知文件"))?;
                validate_asset(asset.strip_suffix(".json").unwrap_or(asset))?;
            }
        }
        let bytes = read_zip(&mut archive, "manifest.json", MANIFEST_LIMIT)?;
        let incoming: State = serde_json::from_slice(&bytes)?;
        incoming.validate()?;
        ensure!(
            incoming.groups.len() == 1 && incoming.history.is_empty(),
            "仅支持单个贴图分组包"
        );
        let group_id = new_id();
        let asset_names: HashSet<_> = incoming.pins.iter().map(|pin| pin.asset.as_str()).collect();
        let mut assets = Vec::new();
        let mut mapping = HashMap::new();
        for asset in asset_names {
            let bytes = read_zip(&mut archive, &format!("assets/{asset}"), ARCHIVE_LIMIT)?;
            image::ImageReader::new(std::io::Cursor::new(&bytes))
                .with_guessed_format()?
                .decode()
                .context("分组包图片损坏")?;
            let extension = Path::new(asset)
                .extension()
                .and_then(|v| v.to_str())
                .ok_or_else(|| anyhow!("图片扩展名缺失"))?;
            let replacement = format!("{}.{}", new_id(), extension);
            assets.push((replacement.clone(), bytes));
            let sidecar_name = format!("assets/{asset}.json");
            if names.contains(&sidecar_name) {
                let data = read_zip(&mut archive, &sidecar_name, MANIFEST_LIMIT)?;
                let annotations: Vec<Annotation> = serde_json::from_slice(&data)?;
                ensure!(
                    annotations.iter().all(Annotation::is_valid),
                    "分组包标注无效"
                );
                assets.push((format!("{replacement}.json"), data));
            }
            mapping.insert(asset.to_string(), replacement);
        }
        let mut proposed = self.state.clone();
        proposed.groups.push(Group {
            id: group_id.clone(),
            name: incoming.groups[0].name.clone(),
        });
        proposed.active_group = group_id.clone();
        for mut pin in incoming.pins {
            pin.id = new_id();
            pin.group = group_id.clone();
            pin.asset = mapping
                .get(&pin.asset)
                .ok_or_else(|| anyhow!("分组包缺少图片"))?
                .clone();
            proposed.pins.push(pin);
        }
        proposed.validate()?;
        for (name, bytes) in assets {
            let path = self.root.join("assets").join(name);
            atomic_write(&path, &bytes)?;
        }
        // A directory fsync can fail after manifest replacement; keep assets for either surviving state.
        self.write_state(&proposed)?;
        self.state = proposed;
        Ok(group_id)
    }
}

fn validate_asset(asset: &str) -> Result<()> {
    let mut components = Path::new(asset).components();
    ensure!(
        matches!(components.next(), Some(Component::Normal(_))) && components.next().is_none(),
        "无效的图片资源路径"
    );
    ensure!(
        !asset.starts_with('.')
            && asset
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)),
        "无效的图片资源名称"
    );
    let extension = Path::new(asset)
        .extension()
        .and_then(|v| v.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    ensure!(
        [
            "png", "jpg", "jpeg", "gif", "bmp", "ico", "tiff", "tif", "tga", "webp"
        ]
        .contains(&extension.as_str()),
        "不支持的资源扩展名"
    );
    Ok(())
}

fn private_directory(path: &Path) -> Result<()> {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        ensure!(
            metadata.is_dir() && !metadata.file_type().is_symlink(),
            "数据目录不是普通目录: {}",
            path.display()
        );
    }
    fs::create_dir_all(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn private_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.create_new(true).write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    Ok(options.open(path)?)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    let directory = path.parent().ok_or_else(|| anyhow!("目标目录缺失"))?;
    let temporary = directory.join(format!(".snapwell-{}.tmp", new_id()));
    let result = (|| -> Result<()> {
        let mut file = private_file(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        fs::rename(&temporary, path)?;
        File::open(directory)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temporary);
    }
    result
}

fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    ensure!(
        !fs::symlink_metadata(path)?.file_type().is_symlink(),
        "不允许读取符号链接资源"
    );
    let file = File::open(path)?;
    ensure!(
        file.metadata()?.len() <= limit,
        "文件超过大小限制: {}",
        path.display()
    );
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "文件超过大小限制");
    Ok(bytes)
}

fn read_zip(archive: &mut zip::ZipArchive<File>, name: &str, limit: u64) -> Result<Vec<u8>> {
    let file = archive
        .by_name(name)
        .with_context(|| format!("分组包缺少 {name}"))?;
    ensure!(file.size() <= limit, "分组包成员过大");
    let mut bytes = Vec::new();
    file.take(limit + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= limit, "分组包成员解压后过大");
    Ok(bytes)
}

fn unix_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn legacy_history_defaults_keep_records_readable_and_preview_assets_are_retained() -> Result<()>
    {
        let record: HistoryRecord = serde_json::from_str(
            r#"{"id":"old","asset":"image.png","created":1,"label":"截图","rect":null}"#,
        )?;
        assert_eq!(record.scale, 1.0);
        assert!(!record.full_frame);
        let root = std::env::temp_dir().join(format!("snapwell-preview-{}", new_id()));
        let mut store = Store::open(root.clone())?;
        let doc = Document::new(RgbaImage::from_pixel(3, 2, image::Rgba([20, 40, 80, 255])));
        store.add_history(&doc, 10)?;
        let preview = store.add_asset(&doc)?;
        store.state.history[0].preview = Some(preview.clone());
        store.collect_unused_assets()?;
        assert!(store.asset_path(&preview)?.is_file());
        store.state.history.clear();
        store.collect_unused_assets()?;
        assert!(!store.asset_path(&preview)?.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }
    use image::{Rgba, RgbaImage};
    struct Temporary(PathBuf);
    impl Temporary {
        fn new() -> Self {
            Self(std::env::temp_dir().join(format!("snapwell-store-{}", new_id())))
        }
    }
    impl Drop for Temporary {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    fn add_pin(store: &mut Store) -> Result<String> {
        let document = Document::new(RgbaImage::from_pixel(8, 8, Rgba([100, 130, 160, 255])));
        let asset = store.add_asset(&document)?;
        let record = PinRecord {
            asset,
            group: store.state.active_group.clone(),
            ..PinRecord::default()
        };
        let id = record.id.clone();
        store.state.pins.push(record);
        Ok(id)
    }

    #[test]
    fn hidden_closed_and_destroyed_have_distinct_recovery() -> Result<()> {
        let temporary = Temporary::new();
        let mut store = Store::open(temporary.0.clone())?;
        let first = add_pin(&mut store)?;
        store.toggle_images();
        assert_eq!(store.state.pins[0].status, PinStatus::Hidden);
        assert_eq!(store.restore_closed(), None);
        store.close_pin(&first, 1)?;
        assert_eq!(store.restore_closed(), Some(first.clone()));
        store.destroy_pin(&first);
        assert_eq!(store.restore_closed(), None);
        assert!(store.state.pins.is_empty());
        Ok(())
    }

    #[test]
    fn closed_limit_discards_oldest_but_hidden_pins_survive_exit() -> Result<()> {
        let temporary = Temporary::new();
        let mut store = Store::open(temporary.0.clone())?;
        let first = add_pin(&mut store)?;
        let second = add_pin(&mut store)?;
        store.close_pin(&first, 1)?;
        store.close_pin(&second, 1)?;
        assert_eq!(store.state.pins.len(), 1);
        store.restore_closed();
        store.toggle_images();
        store.purge_closed();
        store.save()?;
        let restored = Store::open(temporary.0.clone())?;
        assert_eq!(restored.state.pins[0].status, PinStatus::Hidden);
        Ok(())
    }

    #[test]
    fn corrupted_state_is_reported_and_preserved() -> Result<()> {
        let temporary = Temporary::new();
        let store = Store::open(temporary.0.clone())?;
        let path = store.root.join("state.json");
        fs::write(&path, b"{ broken")?;
        assert!(Store::open(temporary.0.clone()).is_err());
        assert_eq!(fs::read(path)?, b"{ broken");
        Ok(())
    }

    #[test]
    fn group_archive_roundtrip_preserves_images_and_pin_state() -> Result<()> {
        let temporary = Temporary::new();
        let mut store = Store::open(temporary.0.clone())?;
        let original = add_pin(&mut store)?;
        store.state.pins[0].opacity = 0.4;
        store.state.pins[0].status = PinStatus::Hidden;
        let path = temporary.0.join("group.snapwell");
        store.export_group(&path)?;
        let new_group = store.import_group(&path)?;
        let imported = store
            .state
            .pins
            .iter()
            .find(|pin| pin.group == new_group)
            .ok_or_else(|| anyhow!("missing imported pin"))?;
        assert_ne!(imported.id, original);
        assert_eq!(imported.opacity, 0.4);
        assert_eq!(imported.status, PinStatus::Hidden);
        assert_eq!(
            store.document(&imported.asset)?.image.get_pixel(0, 0).0,
            [100, 130, 160, 255]
        );
        Ok(())
    }

    #[test]
    fn unsafe_archive_path_is_rejected_before_session_changes() -> Result<()> {
        let temporary = Temporary::new();
        let mut store = Store::open(temporary.0.clone())?;
        let archive_path = temporary.0.join("unsafe.snapwell");
        let mut archive = zip::ZipWriter::new(File::create(&archive_path)?);
        archive.start_file("../escape.png", zip::write::SimpleFileOptions::default())?;
        archive.write_all(b"bad")?;
        archive.finish()?;
        assert!(store.import_group(&archive_path).is_err());
        assert_eq!(store.state.groups.len(), 1);
        assert!(
            !temporary
                .0
                .parent()
                .ok_or_else(|| anyhow!("missing parent"))?
                .join("escape.png")
                .exists()
        );
        Ok(())
    }

    #[test]
    fn asset_roundtrip_keeps_annotations_editable() -> Result<()> {
        let temporary = Temporary::new();
        let mut store = Store::open(temporary.0.clone())?;
        let mut document = Document::new(RgbaImage::from_pixel(8, 8, Rgba([1, 2, 3, 255])));
        document.push(Annotation {
            tool: crate::document::Tool::Line,
            points: vec![
                crate::geometry::Point { x: 0.0, y: 0.0 },
                crate::geometry::Point { x: 7.0, y: 7.0 },
            ],
            ..Annotation::default()
        });
        let asset = store.add_asset(&document)?;
        let mut restored = store.document(&asset)?;
        assert!(restored.undo());
        assert_eq!(restored.image.get_pixel(0, 0).0, [1, 2, 3, 255]);
        Ok(())
    }
}
