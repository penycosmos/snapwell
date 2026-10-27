# Snapwell

面向 GNOME Wayland 的原生截图、标注和贴图工具。主程序使用 Rust、GTK4/libadwaita，配套 GNOME Shell 扩展提供桌面截图、全局快捷键和贴图窗口控制。

功能基准为 Snipaste 2.11.3 Linux 免费版，采用 GNOME 原生界面。[功能对照与验证状态](docs/parity.md) 区分原版说明、实际观察、代码实现和测试结果；当前仍在实现中。

## 构建与安装

首批目标是 GNOME 50 的 Wayland 会话。需要 Rust 1.92 或更新版本，以及原生开发库：

```sh
sudo apt install libgtk-4-dev libadwaita-1-dev libwebkitgtk-6.0-dev
make build
make install
```

默认安装到 `~/.local`，包括主程序、应用菜单入口、设置 schema 和 `snapwell@snapwell.local` 扩展。启用扩展：

```sh
gnome-extensions enable snapwell@snapwell.local
```

GNOME 可能需要重新登录才能识别首次安装或更新的扩展；安装脚本不会注销当前会话。完整桌面功能需要扩展处于启用状态。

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

真实 GNOME 集成检查可以在独立 D-Bus、XDG 配置和双虚拟显示器会话中执行：

```sh
sh scripts/test-session.sh COMMAND ARGUMENT...
```

这个辅助脚本启动独立无屏 GNOME 会话，不复用当前用户的 GNOME 设置或剪贴板。需要应用驱动的检查命令时，必须使用实际测试入口；仅启动成功不代表交互功能已经通过。

## 逆向依据

使用项目中 `rea` 的 `reverse-engineer-anything` 技能，保存原包和 ELF 身份、REA Evidence，以及可复现的 Qt 资源清单。[对照文档](docs/parity.md) 包含复现命令和证据边界。`rea/` 是分析工具，独立于 Snapwell 的应用构建。
