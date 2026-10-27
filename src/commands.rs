use anyhow::{Result, bail, ensure};
use serde::{Deserialize, Serialize};
use snapwell::geometry::{Point, Rect};
use std::path::PathBuf;

#[derive(Debug, Default, Clone, Serialize, Deserialize)]
pub struct SnipOptions {
    pub mode: SnipMode,
    pub area: Option<Rect>,
    pub size: Option<(f64, f64)>,
    pub delay: f64,
    pub output: Option<String>,
    pub shadow: Option<bool>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnipMode {
    #[default]
    Interactive,
    Full,
    Last,
    Window,
    Screen,
    Custom,
    Whiteboard,
}

#[derive(Debug, Clone)]
pub enum PasteSource {
    Clipboard,
    Text(String),
    Html(String),
    Files(Vec<PathBuf>),
}

#[derive(Debug, Clone)]
pub enum Command {
    Resident,
    Snip(SnipOptions),
    Paste(PasteSource, Option<Point>),
    ToggleImages,
    ShowImages,
    HideImages,
    CreateGroup(Option<String>),
    SwitchGroup(Option<String>),
    EmptyGroup,
    Groups,
    History,
    Preferences,
    NoClickThrough,
    ToggleClickThrough,
    TrayMenu,
    Quit,
}

#[derive(Debug)]
pub struct Parsed {
    pub config: Option<PathBuf>,
    pub command: Command,
}

pub fn parse(args: &[String]) -> Result<Parsed> {
    let mut args = args.to_vec();
    args.retain(|a| a != "--gapplication-service");
    let config = args
        .iter()
        .position(|a| a.starts_with("--config="))
        .map(|i| PathBuf::from(args.remove(i).trim_start_matches("--config=")));
    if let Some(path) = &config {
        ensure!(!path.as_os_str().is_empty(), "配置路径不能为空");
    }
    let Some(first) = args.first().map(String::as_str) else {
        return Ok(Parsed {
            config,
            command: Command::Resident,
        });
    };
    let rest = &args[1..];
    let command = match first {
        "snip" => Command::Snip(parse_snip(rest)?),
        "whiteboard" => {
            ensure!(rest.is_empty(), "免费版白板不支持附加参数");
            Command::Snip(SnipOptions {
                mode: SnipMode::Whiteboard,
                ..Default::default()
            })
        }
        "paste" => parse_paste(rest)?,
        "toggle-images" => Command::ToggleImages,
        "show-images" => Command::ShowImages,
        "hide-images" => Command::HideImages,
        "create-group" => Command::CreateGroup(optional_name(rest)?),
        "switch-group" | "switch-groups" => Command::SwitchGroup(optional_name(rest)?),
        "empty-group" => Command::EmptyGroup,
        "show-group-manager" | "groups" => Command::Groups,
        "history" => Command::History,
        "preferences" | "open-preferences" => Command::Preferences,
        "no-click-through" => Command::NoClickThrough,
        "toggle-click-through" => Command::ToggleClickThrough,
        "show-tray-menu" => Command::TrayMenu,
        "quit" | "exit" => Command::Quit,
        name if !name.starts_with('-') && PathBuf::from(name).exists() => Command::Paste(
            PasteSource::Files(args.iter().map(PathBuf::from).collect()),
            None,
        ),
        _ => bail!("未知命令：{first}；运行 snapwell --help 查看用法"),
    };
    if !matches!(
        first,
        "snip" | "paste" | "create-group" | "switch-group" | "switch-groups"
    ) && !matches!(command, Command::Paste(..))
    {
        ensure!(rest.is_empty(), "{first} 不接受附加参数");
    }
    Ok(Parsed { config, command })
}

fn optional_name(args: &[String]) -> Result<Option<String>> {
    ensure!(args.len() <= 1, "分组名称包含空格时请加引号");
    Ok(args.first().cloned())
}

fn number(value: Option<&String>, name: &str) -> Result<f64> {
    let v = value
        .ok_or_else(|| anyhow::anyhow!("缺少 {name}"))?
        .parse::<f64>()?;
    ensure!(v.is_finite(), "{name} 必须是有限数字");
    Ok(v)
}

fn parse_snip(args: &[String]) -> Result<SnipOptions> {
    let mut options = SnipOptions::default();
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--full" => options.mode = SnipMode::Full,
            "--last" => options.mode = SnipMode::Last,
            "--active-window" => options.mode = SnipMode::Window,
            "--active-screen" => options.mode = SnipMode::Screen,
            "--custom" => options.mode = SnipMode::Custom,
            "--shadow" => options.shadow = Some(true),
            "--no-shadow" => options.shadow = Some(false),
            "--area" => {
                let values = (1..=4)
                    .map(|n| number(args.get(i + n), "区域坐标和尺寸"))
                    .collect::<Result<Vec<_>>>()?;
                ensure!(values[2] > 0.0 && values[3] > 0.0, "截图尺寸必须大于零");
                options.area = Some(Rect {
                    x: values[0],
                    y: values[1],
                    width: values[2],
                    height: values[3],
                });
                i += 4;
            }
            "--size" => {
                let width = number(args.get(i + 1), "宽度")?;
                let height = number(args.get(i + 2), "高度")?;
                ensure!(width > 0.0 && height > 0.0, "截图尺寸必须大于零");
                options.size = Some((width, height));
                i += 2;
            }
            "--delay" => {
                options.delay = number(args.get(i + 1), "延时秒数")?;
                ensure!(
                    (0.0..=86400.0).contains(&options.delay),
                    "延时须在 0 到 86400 秒之间"
                );
                i += 1;
            }
            "-o" | "--output" => {
                options.output = Some(
                    args.get(i + 1)
                        .ok_or_else(|| anyhow::anyhow!("缺少输出目标"))?
                        .clone(),
                );
                i += 1;
            }
            unsupported => bail!("不支持的免费版截图参数：{unsupported}"),
        }
        i += 1;
    }
    if let Some(output) = &options.output {
        ensure!(!output.is_empty(), "输出目标不能为空");
        ensure!(
            !output.contains(';'),
            "输出组合属于原版专业版能力，不在免费版命令范围内"
        );
    }
    Ok(options)
}

fn parse_paste(args: &[String]) -> Result<Command> {
    let mut source = PasteSource::Clipboard;
    let mut pos = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--clipboard" => source = PasteSource::Clipboard,
            "--plain" | "--html" => {
                let text = args
                    .get(i + 1)
                    .ok_or_else(|| anyhow::anyhow!("缺少贴图文本"))?
                    .clone();
                source = if args[i] == "--html" {
                    PasteSource::Html(text)
                } else {
                    PasteSource::Text(text)
                };
                i += 1;
            }
            "--pos" => {
                pos = Some(Point {
                    x: number(args.get(i + 1), "X")?,
                    y: number(args.get(i + 2), "Y")?,
                });
                i += 2;
            }
            "--files" => {
                let mut files = Vec::new();
                let mut base = PathBuf::new();
                i += 1;
                while let Some(path) = args.get(i).filter(|p| !p.starts_with("--")) {
                    if path.ends_with('/') {
                        base = PathBuf::from(path);
                    } else {
                        files.push(base.join(path));
                    }
                    i += 1;
                }
                ensure!(!files.is_empty(), "没有指定图片文件");
                source = PasteSource::Files(files);
                continue;
            }
            unknown => bail!("未知贴图参数：{unknown}"),
        }
        i += 1;
    }
    Ok(Command::Paste(source, pos))
}

pub const HELP: &str = "Snapwell — GNOME Wayland 原生截图与贴图\n\n用法：snapwell [命令]\n  snip [--full|--last|--active-window|--active-screen|--custom]\n       [--area X Y WIDTH HEIGHT|--size WIDTH HEIGHT] [--delay SECONDS]\n       [-o clipboard|pin|quick-save|file-dialog|printer|success|FILE]\n  paste [--clipboard|--plain TEXT|--html HTML|--files FILE...] [--pos X Y]\n  toggle-images | show-images | hide-images\n  create-group [NAME] | switch-group [NAME] | empty-group | groups\n  no-click-through | toggle-click-through\n  whiteboard | history | preferences | show-tray-menu | quit\n\n默认快捷键：F1 截图，F3 贴图，Shift+F3 显示/隐藏贴图。\n截图中：Enter/Ctrl+C 复制，Ctrl+S 保存，Ctrl+T 贴图，Esc 取消。\n";

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    fn args(s: &[&str]) -> Vec<String> {
        s.iter().map(|v| (*v).into()).collect()
    }
    #[test]
    fn rejects_non_finite_and_negative_sizes() {
        assert!(parse(&args(&["snip", "--area", "0", "0", "NaN", "2"])).is_err());
        assert!(parse(&args(&["snip", "--size", "-1", "2"])).is_err());
    }
    #[test]
    fn preserves_negative_monitor_coordinates() {
        let p = parse(&args(&[
            "snip",
            "--area",
            "-100",
            "0",
            "50",
            "20",
            "-o",
            "clipboard",
        ]))
        .unwrap();
        let Command::Snip(o) = p.command else {
            panic!()
        };
        assert_eq!(o.area.unwrap().x, -100.0);
    }
    #[test]
    fn file_base_directory_preserves_pos_option() {
        let p = parse(&args(&[
            "paste", "--files", "/tmp/", "a.png", "b.png", "--pos", "-20", "40",
        ]))
        .unwrap();
        let Command::Paste(PasteSource::Files(f), p) = p.command else {
            panic!()
        };
        assert_eq!(f[1], PathBuf::from("/tmp/b.png"));
        assert_eq!(p.unwrap().x, -20.0);
    }
}
