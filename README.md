# Snapwell

面向 GNOME Wayland 的原生截图、标注和贴图工具。主程序使用 Rust、GTK4/libadwaita，配套 GNOME Shell 扩展提供桌面截图、全局快捷键和贴图窗口控制。

功能基准为 Snipaste 2.11.3 Linux 免费版，采用 GNOME 原生界面。支持多屏截图、窗口/可访问控件吸附、标注、历史回放、贴图、动画、分组与原生设置。自有代码由 Rust 和 Shell 扩展 JavaScript 组成，不使用 C++。[功能对照与验证状态](docs/parity.md) 区分原版说明、代码实现和实际测试结果。

## 构建与安装

目标环境是 GNOME 50 的 Wayland 会话。需要 Rust 1.92 或更新版本、GTK ≥4.20、libadwaita ≥1.7 及 WebKitGTK 6.0。在 Ubuntu 26.04 中构建：

```sh
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev
make build
make install
```

默认安装到 `~/.local`，包括主程序、应用菜单入口、设置 schema 和 `snapwell@snapwell.local` 扩展。启用扩展：

```sh
gnome-extensions enable snapwell@snapwell.local
```

GNOME 可能需要重新登录才能识别首次安装或更新的扩展；安装脚本不会注销当前会话。完整桌面功能需要扩展处于启用状态。

从应用菜单打开 Snapwell，或运行 `~/.local/bin/snapwell`。默认 F1 截图，F3 贴出剪贴板，Shift+F3 隐藏/显示贴图；也可从顶栏菜单进入设置、历史和分组。

| 场景 | 操作 |
|---|---|
| 截图 | 拖动选择；Enter/Ctrl+C 复制；Ctrl+S 保存；Ctrl+T 贴图；Esc 取消 |
| 精细选择 | 方向键移动选区；Ctrl/Shift+方向键扩缩；WASD 移动真实指针；Alt 放大镜、C 取色 |
| 历史 | 截图中逗号/句号切换；或打开历史管理窗口 |
| 贴图 | 拖动移动，滚轮缩放，1/2 旋转，3/4 翻转，Ctrl+加减调整透明度，Space 编辑 |
| 动画贴图 | P 暂停/播放，1/2 逐帧，滚轮调整播放速度 |
| 关闭与销毁 | Esc 关闭并按设置保留恢复；Shift+Esc 销毁；F3 优先恢复最近关闭的贴图 |

控件吸附需要目标程序提供 AT-SPI 信息，在设置中开启；不可用时自动退回窗口或手选，不修改系统屏幕阅读器设置。文件剪贴板首次贴图显示图片，同一剪贴板再次贴图显示文件路径，可在设置中关闭路径转文字。

命令行示例：

```sh
snapwell snip --full -o ~/Pictures/example.png
snapwell snip --size 800 600 --delay 1
snapwell paste --files ~/Pictures/example.png
snapwell whiteboard
snapwell --help
```

默认设置保存在 GSettings `/org/snapwell/Snapwell/`，会话、历史和图片位于 `${XDG_DATA_HOME:-~/.local/share}/snapwell/`。可在首个进程启动时使用 `--config=/path/to/config.ini` 指定独立设置文件。导入导出通过分组管理界面完成。

安装流程保持原 Snipaste 的配置、历史、启动器和自动启动项不变。卸载程序文件并保留 Snapwell 用户数据：

```sh
make uninstall
```

可以通过 `PREFIX` 指定安装前缀，通过 `DESTDIR` 生成打包目录。例如 `make install PREFIX=/usr DESTDIR=/tmp/snapwell-package`。扩展单独打包使用 `make extension`，产物位于 `dist/`。

## 开发检查

```sh
make test
make check
```

`make test` 运行 Rust、扩展、静态资源解析和隔离安装自检。安装自检使用临时目录，不修改当前桌面或已安装程序。

原生集成检查另需 Node.js、Python GI/Cairo 与 AT-SPI introspection 包，例如 `python3-gi python3-cairo gir1.2-atspi-2.0`。在独立 D-Bus、XDG 配置和双虚拟显示器会话中执行完整检查：

```sh
make test-native
```

辅助脚本启动独立无屏 GNOME 会话，不复用当前用户的 GNOME 设置或剪贴板。测试使用真实 Mutter 虚拟键鼠输入，解码实际图像检查颜色、尺寸和状态，并在结束时清理测试会话。仅运行某组时，例如：

```sh
sh scripts/test-session.sh python3 tests/application-mixed.py --binary target/release/snapwell
```

当前验证覆盖 GNOME 50、双屏和 5/3+1.0 混合缩放；实体打印机和物理热插拔未验收。原版完整逐操作黑盒对照尚未执行，不能把测试通过理解为原程序每项细节均相同。

## 逆向依据

使用项目中 `rea` 的 `reverse-engineer-anything` 技能，保存原包和 ELF 身份、REA Evidence，以及可复现的 Qt 资源清单。[对照文档](docs/parity.md) 包含复现命令和证据边界。`rea/` 是分析工具，独立于 Snapwell 的应用构建。
