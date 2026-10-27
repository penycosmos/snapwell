use anyhow::{Context, Result, bail};
use gtk::{gio, glib, prelude::*};
use serde::Deserialize;
use snapwell::geometry::{Point, Rect};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Deserialize)]
pub struct Monitor {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Monitor {
    pub fn rect(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct WindowInfo {
    pub id: String,
    pub pid: i32,
    pub title: String,
    #[serde(default)]
    pub app_id: String,
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
    #[serde(default)]
    pub client_x: f64,
    #[serde(default)]
    pub client_y: f64,
    #[serde(default)]
    pub client_width: f64,
    #[serde(default)]
    pub client_height: f64,
    #[serde(default)]
    pub client_type: String,
    #[serde(default)]
    pub protocol_width: f64,
    #[serde(default)]
    pub protocol_height: f64,
}

impl WindowInfo {
    pub fn rect(&self) -> Rect {
        Rect {
            x: self.x,
            y: self.y,
            width: self.width,
            height: self.height,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
pub struct CaptureInfo {
    pub id: String,
    pub path: PathBuf,
    pub scale: f64,
    pub width: u32,
    pub height: u32,
    pub origin: Point,
    pub monitors: Vec<Monitor>,
    pub windows: Vec<WindowInfo>,
    pub cursor: Point,
}

#[derive(Clone)]
pub struct Bridge {
    pub proxy: gio::DBusProxy,
}

impl Bridge {
    pub async fn connect() -> Result<Self> {
        let proxy = gio::DBusProxy::for_bus_future(
            gio::BusType::Session,
            gio::DBusProxyFlags::DO_NOT_AUTO_START,
            None,
            "org.snapwell.Shell",
            "/org/snapwell/Shell",
            "org.snapwell.Shell",
        )
        .await
        .context("无法连接 Snapwell GNOME 扩展，请安装并启用扩展")?;
        if proxy.name_owner().is_none() {
            bail!(
                "Snapwell GNOME 扩展尚未启用；请在扩展管理器中启用 Snapwell，首次安装可能需要重新登录"
            );
        }
        let bridge = Self { proxy };
        let version = bridge
            .call("Version", None)
            .await?
            .get::<(u32,)>()
            .context("扩展返回了无效版本")?
            .0;
        if version != 1 {
            bail!("扩展与程序版本不兼容，请同时更新");
        }
        Ok(bridge)
    }

    pub async fn call(
        &self,
        method: &str,
        parameters: Option<&glib::Variant>,
    ) -> Result<glib::Variant> {
        Ok(self
            .proxy
            .call_future(method, parameters, gio::DBusCallFlags::NONE, 30_000)
            .await
            .with_context(|| format!("桌面操作 {method} 失败"))?)
    }

    pub async fn capture(&self, cursor: bool) -> Result<CaptureInfo> {
        let result = self.call("Capture", Some(&(cursor,).to_variant())).await?;
        let json = result.get::<(String,)>().context("无效的截图响应")?.0;
        let capture: CaptureInfo = serde_json::from_str(&json)?;
        if !capture.scale.is_finite()
            || capture.scale <= 0.0
            || capture.width == 0
            || capture.height == 0
            || capture.monitors.is_empty()
        {
            bail!("扩展返回了无效的截图几何");
        }
        validate_runtime_file(&capture.path)?;
        Ok(capture)
    }

    pub async fn release(&self, id: &str) {
        if let Err(error) = self.call("Release", Some(&(id,).to_variant())).await {
            eprintln!("Snapwell: {error:#}");
        }
    }

    pub async fn configure(&self, token: &str, policy: serde_json::Value) -> Result<()> {
        let result = self
            .call(
                "ConfigureWindow",
                Some(&(token, policy.to_string()).to_variant()),
            )
            .await?;
        if !result.get::<(bool,)>().context("无效的窗口配置响应")?.0 {
            bail!("桌面未接受窗口位置配置");
        }
        Ok(())
    }

    pub async fn clipboard_types(&self) -> Result<Vec<String>> {
        self.call("ClipboardTypes", None)
            .await?
            .get::<(Vec<String>,)>()
            .map(|v| v.0)
            .context("无效的剪贴板类型响应")
    }

    pub async fn read_clipboard(&self, mime: &str) -> Result<Vec<u8>> {
        let path = self
            .call("ReadClipboard", Some(&(mime,).to_variant()))
            .await?
            .get::<(String,)>()
            .context("无效的剪贴板响应")?
            .0;
        let path = PathBuf::from(path);
        validate_runtime_file(&path)?;
        let bytes = fs::read(&path).context("读取剪贴板传输文件失败");
        let _ = fs::remove_file(path);
        bytes
    }

    pub async fn write_clipboard_file(&self, mime: &str, path: &Path) -> Result<()> {
        validate_runtime_file(path)?;
        self.call(
            "WriteClipboard",
            Some(&(mime, path.to_string_lossy().as_ref()).to_variant()),
        )
        .await?;
        Ok(())
    }

    pub async fn write_text(&self, text: &str) -> Result<()> {
        let path = runtime_file("txt")?;
        fs::write(&path, text)?;
        let result = self
            .write_clipboard_file("text/plain;charset=utf-8", &path)
            .await;
        let _ = fs::remove_file(path);
        result
    }

    pub async fn pointer(&self) -> Result<Point> {
        let (x, y) = self
            .call("Pointer", None)
            .await?
            .get::<(f64, f64)>()
            .context("无效的指针位置")?;
        Ok(Point { x, y })
    }
}

pub fn runtime_dir() -> Result<PathBuf> {
    let dir = glib::user_runtime_dir().join("snapwell");
    if dir
        .symlink_metadata()
        .is_ok_and(|m| m.file_type().is_symlink())
    {
        bail!("临时目录不能是符号链接");
    }
    fs::create_dir_all(&dir)?;
    fs::set_permissions(&dir, fs::Permissions::from_mode(0o700))?;
    Ok(dir)
}

pub fn runtime_file(extension: &str) -> Result<PathBuf> {
    use std::os::unix::fs::OpenOptionsExt;
    let path = runtime_dir()?.join(format!("{}.{}", glib::uuid_string_random(), extension));
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok(path)
}

pub fn validate_runtime_file(path: &Path) -> Result<()> {
    let dir = runtime_dir()?;
    if path.parent() != Some(dir.as_path())
        || path.symlink_metadata()?.file_type().is_symlink()
        || !path.is_file()
    {
        bail!("拒绝不属于当前截图会话的传输文件");
    }
    Ok(())
}
