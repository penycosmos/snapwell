import Clutter from 'gi://Clutter';
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Meta from 'gi://Meta';
import Shell from 'gi://Shell';
import St from 'gi://St';

import {Extension} from 'resource:///org/gnome/shell/extensions/extension.js';
import * as Main from 'resource:///org/gnome/shell/ui/main.js';
import * as PanelMenu from 'resource:///org/gnome/shell/ui/panelMenu.js';
import * as PopupMenu from 'resource:///org/gnome/shell/ui/popupMenu.js';

import {APP_ID, BUS_NAME, BUS_PATH, clipboardLimit, ownedWindow, privatePath, validateToken, windowPolicy} from './bridge.js';

const APP_PATH = '/org/snapwell/Snapwell';
const RESULTS = {
    Version: '(u)', Capture: '(s)', Release: '()', ConfigureWindow: '(b)',
    Pointer: '(dd)', WarpPointer: '()', ClipboardTypes: '(as)',
    ReadClipboard: '(s)', WriteClipboard: '()', ToggleClickThrough: '()', ShowMenu: '()',
};
const SHORTCUTS = {
    'snip-hotkey': 'snip', 'paste-hotkey': 'paste',
    'toggle-hotkey': 'toggle-images', 'click-through-hotkey': 'toggle-click-through',
};

function callBus(name, path, iface, method, parameters, resultType, cancellable = null) {
    return new Promise((resolve, reject) => {
        Gio.DBus.session.call(name, path, iface, method, parameters,
            resultType ? new GLib.VariantType(resultType) : null,
            Gio.DBusCallFlags.NONE, 5000, cancellable, (connection, result) => {
                try {
                    resolve(connection.call_finish(result).deep_unpack());
                } catch (error) {
                    reject(error);
                }
            });
    });
}

export default class SnapwellExtension extends Extension {
    enable() {
        this._enabled = true;
        this._signals = [];
        this._operations = new Set();
        this._waits = new Map();
        this._files = new Map();
        this._uid = Gio.Credentials.new().get_unix_user();
        this._directory = `${GLib.get_user_runtime_dir()}/snapwell`;
        try {
            this._ensureDirectory();
            this._settings = this.getSettings();
            const handlers = {};
            for (const method of Object.keys(RESULTS))
                handlers[`${method}Async`] = (args, invocation) => this._dispatch(method, args, invocation);
            const [, xml] = this.dir.get_child('dbus.xml').load_contents(null);
            this._dbus = Gio.DBusExportedObject.wrapJSObject(new TextDecoder().decode(xml), handlers);
            this._dbus.export(Gio.DBus.session, BUS_PATH);
            this._busId = Gio.bus_own_name_on_connection(Gio.DBus.session, BUS_NAME,
                Gio.BusNameOwnerFlags.NONE, null, () => console.error('Snapwell: unable to own Shell bridge bus name'));
            this._appWatch = Gio.bus_watch_name(Gio.BusType.SESSION, APP_ID,
                Gio.BusNameWatcherFlags.NONE, null, () => this._releaseAll());
            this._signals.push([Main.overview, Main.overview.connect('showing', () => this._desktopChanged())]);
            this._signals.push([Main.layoutManager, Main.layoutManager.connect('monitors-changed', () => this._desktopChanged())]);
            const selection = global.display.get_selection();
            this._signals.push([selection, selection.connect('owner-changed', (_selection, type) => {
                if (type === Meta.SelectionType.SELECTION_CLIPBOARD)
                    this._dbus?.emit_signal('ClipboardChanged', new GLib.Variant('()', []));
            })]);
            this._signals.push([Main.sessionMode, Main.sessionMode.connect('updated', () => {
                if (Main.sessionMode.isLocked)
                    this._desktopChanged();
            })]);
            for (const [key, action] of Object.entries(SHORTCUTS)) {
                Main.wm.addKeybinding(key, this._settings, Meta.KeyBindingFlags.IGNORE_AUTOREPEAT,
                    Shell.ActionMode.NORMAL, () => this._activate(action));
            }
            this._createMenu();
        } catch (error) {
            this.disable();
            throw error;
        }
    }

    disable() {
        this._enabled = false;
        for (const [object, id] of this._signals ?? [])
            object.disconnect(id);
        this._signals = [];
        for (const key of Object.keys(SHORTCUTS))
            Main.wm.removeKeybinding(key);
        this._indicator?.destroy();
        this._indicator = null;
        this._releaseAll();
        if (this._appWatch)
            Gio.bus_unwatch_name(this._appWatch);
        if (this._busId)
            Gio.bus_unown_name(this._busId);
        this._appWatch = this._busId = 0;
        this._dbus?.unexport();
        this._dbus = null;
        this._pointerDevice?.run_dispose();
        this._pointerDevice = null;
        this._settings = null;
    }

    _ensureDirectory() {
        if (GLib.mkdir_with_parents(this._directory, 0o700) !== 0)
            throw new Error('Cannot create the Snapwell runtime directory');
        const info = Gio.File.new_for_path(this._directory).query_info(
            'standard::type,unix::mode,unix::uid', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, null);
        if (info.get_file_type() !== Gio.FileType.DIRECTORY ||
            info.get_attribute_uint32('unix::uid') !== this._uid ||
            (info.get_attribute_uint32('unix::mode') & 0o777) !== 0o700)
            throw new Error('Snapwell requires an owned runtime directory with mode 0700');
    }

    _check(cancellable) {
        if (!this._enabled || cancellable?.is_cancelled())
            throw new Error('Snapwell operation was cancelled');
        if (Main.sessionMode.isLocked)
            throw new Error('The desktop is locked');
    }

    async _authorize(sender, cancellable) {
        const [owner] = await callBus('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'GetNameOwner', new GLib.Variant('(s)', [APP_ID]), '(s)', cancellable);
        if (owner !== sender)
            throw new Error('Only the Snapwell application may use the Shell bridge');
        const [pid] = await callBus('org.freedesktop.DBus', '/org/freedesktop/DBus',
            'org.freedesktop.DBus', 'GetConnectionUnixProcessID', new GLib.Variant('(s)', [sender]), '(u)', cancellable);
        return pid;
    }

    async _dispatch(method, args, invocation) {
        const cancellable = new Gio.Cancellable();
        this._operations.add(cancellable);
        try {
            const pid = await this._authorize(invocation.get_sender(), cancellable);
            if (!this._enabled || cancellable.is_cancelled())
                throw new Error('Snapwell operation was cancelled');
            const values = await this[`_${method}`](args, cancellable, pid);
            invocation.return_value(new GLib.Variant(RESULTS[method], values));
        } catch (error) {
            invocation.return_dbus_error('org.snapwell.Error.Failed', error.message);
        } finally {
            this._operations.delete(cancellable);
        }
    }

    _Version() {
        return [1];
    }

    _Pointer(_args, cancellable) {
        this._check(cancellable);
        const [point] = global.backend.get_cursor_tracker().get_pointer();
        return [point.x, point.y];
    }

    _WarpPointer([x, y], cancellable) {
        this._check(cancellable);
        if (!Number.isFinite(x) || !Number.isFinite(y) ||
            x < 0 || y < 0 || x >= global.screen_width || y >= global.screen_height)
            throw new Error('Pointer coordinates are outside the desktop');
        if (!this._pointerDevice) {
            const seat = global.stage.get_context().get_backend().get_default_seat();
            this._pointerDevice = seat.create_virtual_device(Clutter.InputDeviceType.POINTER_DEVICE);
        }
        this._pointerDevice.notify_absolute_motion(GLib.get_monotonic_time(), x, y);
        return [];
    }

    _windowInfo(window) {
        const rect = window.get_frame_rect();
        const client = window.get_client_content_rect();
        const protocol = window.stage_to_protocol_rect(client);
        return {
            id: String(window.get_stable_sequence()), pid: window.get_pid(),
            title: window.get_title() ?? '',
            app_id: window.get_gtk_application_id() ?? window.get_wm_class() ?? '',
            x: rect.x, y: rect.y, width: rect.width, height: rect.height,
            client_x: client.x, client_y: client.y,
            client_width: client.width, client_height: client.height,
            protocol_width: protocol.width, protocol_height: protocol.height,
            client_type: window.get_client_type() === Meta.WindowClientType.WAYLAND ? 'wayland' : 'x11',
        };
    }

    async _Capture([includeCursor], cancellable) {
        this._check(cancellable);
        if (this._capturing || Main.overview.visible)
            throw new Error('The desktop is not ready for another capture');
        this._capturing = true;
        let stream;
        let path;
        let complete = false;
        try {
            const monitors = Main.layoutManager.monitors.map(monitor => ({
                x: monitor.x, y: monitor.y, width: monitor.width, height: monitor.height,
                ...(monitor.connector ? {connector: monitor.connector} : {}),
            }));
            const windows = global.display.sort_windows_by_stacking(
                global.get_window_actors().map(actor => actor.meta_window)
                    .filter(window => window.showing_on_its_workspace() && !window.minimized &&
                        window.get_window_type() !== Meta.WindowType.DESKTOP &&
                        window.get_gtk_application_id() !== APP_ID))
                .reverse().map(window => this._windowInfo(window))
                .filter(window => window.width > 0 && window.height > 0);
            const [pointer] = global.backend.get_cursor_tracker().get_pointer();
            const shooter = new Shell.Screenshot();
            const [content, scale, cursorContent, cursorPoint, cursorScale] =
                await shooter.screenshot_stage_to_content();
            this._check(cancellable);
            const texture = content.get_texture();
            const id = GLib.uuid_string_random();
            path = `${this._directory}/${id}.png`;
            stream = Gio.File.new_for_path(path).create(Gio.FileCreateFlags.PRIVATE, cancellable);
            this._files.set(id, path);
            await Shell.Screenshot.composite_to_stream(texture, 0, 0, -1, -1, scale,
                includeCursor ? cursorContent?.get_texture() ?? null : null,
                cursorPoint.x * scale, cursorPoint.y * scale, cursorScale, stream);
            this._check(cancellable);
            stream.close(null);
            stream = null;
            complete = true;
            return [JSON.stringify({
                id, path, scale, width: texture.get_width(), height: texture.get_height(),
                origin: {x: 0, y: 0}, monitors, windows, cursor: {x: pointer.x, y: pointer.y},
            })];
        } finally {
            stream?.close(null);
            if (!complete && path) {
                this._deleteFile(path);
                for (const [id, file] of this._files) {
                    if (file === path)
                        this._files.delete(id);
                }
            }
            this._capturing = false;
        }
    }

    _Release([id]) {
        for (const [key, path] of this._files) {
            if (key === id || path === id) {
                this._deleteFile(path);
                this._files.delete(key);
                break;
            }
        }
        return [];
    }

    _waitWindow(token, pid, cancellable) {
        const find = () => global.get_window_actors().map(actor => actor.meta_window)
            .find(window => window.get_compositor_private()?.mapped &&
                ownedWindow(this._windowInfo(window), token, pid));
        const existing = find();
        if (existing)
            return Promise.resolve(existing);
        return new Promise(resolve => {
            const deadline = GLib.get_monotonic_time() + 5_000_000;
            const id = GLib.timeout_add(GLib.PRIORITY_DEFAULT, 50, () => {
                const window = find();
                if (!this._enabled || cancellable.is_cancelled() || window || GLib.get_monotonic_time() >= deadline) {
                    this._waits.delete(id);
                    resolve(cancellable.is_cancelled() ? null : window ?? null);
                    return GLib.SOURCE_REMOVE;
                }
                return GLib.SOURCE_CONTINUE;
            });
            this._waits.set(id, resolve);
        });
    }

    async _ConfigureWindow([token, json], cancellable, pid) {
        this._check(cancellable);
        validateToken(token);
        const policy = windowPolicy(json);
        const window = await this._waitWindow(token, pid, cancellable);
        this._check(cancellable);
        if (!window)
            return [false];
        if (policy.kind === 'capture' || policy.kind === 'overlay') {
            const monitor = Main.layoutManager.monitors.find(m => m.x === policy.x && m.y === policy.y);
            if (monitor) {
                window.move_to_monitor(monitor.index);
                window.make_fullscreen();
            }
        }
        window.move_resize_frame(false, policy.x, policy.y, policy.width, policy.height);
        policy.above ? window.make_above() : window.unmake_above();
        policy.sticky ? window.stick() : window.unstick();
        if (['pin', 'capture', 'overlay'].includes(policy.kind))
            window.hide_from_window_list();
        if (policy.focus)
            window.activate(global.get_current_time());
        return [true];
    }

    _ClipboardTypes(_args, cancellable) {
        this._check(cancellable);
        return [global.display.get_selection().get_mimetypes(Meta.SelectionType.SELECTION_CLIPBOARD) ?? []];
    }

    async _ReadClipboard([mime], cancellable) {
        this._check(cancellable);
        const limit = clipboardLimit(mime);
        const selection = global.display.get_selection();
        if (!(selection.get_mimetypes(Meta.SelectionType.SELECTION_CLIPBOARD) ?? []).includes(mime))
            throw new Error('The clipboard does not offer the requested format');
        const id = GLib.uuid_string_random();
        const path = `${this._directory}/${id}.clipboard`;
        const file = Gio.File.new_for_path(path);
        const stream = file.create(Gio.FileCreateFlags.PRIVATE, cancellable);
        this._files.set(id, path);
        let complete = false;
        try {
            await new Promise((resolve, reject) => {
                selection.transfer_async(Meta.SelectionType.SELECTION_CLIPBOARD, mime,
                    limit + 1, stream, cancellable, (source, result) => {
                        try {
                            source.transfer_finish(result);
                            resolve();
                        } catch (error) {
                            reject(error);
                        }
                    });
            });
            this._check(cancellable);
            stream.close(null);
            if (file.query_info('standard::size', Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, cancellable).get_size() > limit)
                throw new Error('Clipboard content exceeds the supported size');
            complete = true;
            return [path];
        } finally {
            if (!stream.is_closed())
                stream.close(null);
            if (!complete) {
                this._deleteFile(path);
                this._files.delete(id);
            }
        }
    }

    async _readPrivateBytes(path, limit, cancellable) {
        const file = Gio.File.new_for_path(privatePath(this._directory, path));
        const info = file.query_info('standard::type,standard::size,unix::uid',
            Gio.FileQueryInfoFlags.NOFOLLOW_SYMLINKS, cancellable);
        if (info.get_file_type() !== Gio.FileType.REGULAR || info.get_attribute_uint32('unix::uid') !== this._uid)
            throw new Error('Clipboard source must be an owned regular file');
        if (info.get_size() > limit)
            throw new Error('Clipboard content exceeds the supported size');
        const input = await new Promise((resolve, reject) => {
            file.read_async(GLib.PRIORITY_DEFAULT, cancellable, (source, result) => {
                try { resolve(source.read_finish(result)); } catch (error) { reject(error); }
            });
        });
        const output = Gio.MemoryOutputStream.new_resizable();
        let total = 0;
        try {
            while (true) {
                const bytes = await new Promise((resolve, reject) => {
                    input.read_bytes_async(Math.min(65536, limit + 1 - total),
                        GLib.PRIORITY_DEFAULT, cancellable, (source, result) => {
                            try { resolve(source.read_bytes_finish(result)); } catch (error) { reject(error); }
                        });
                });
                if (bytes.get_size() === 0)
                    break;
                total += bytes.get_size();
                if (total > limit)
                    throw new Error('Clipboard content exceeds the supported size');
                output.write_bytes(bytes, cancellable);
            }
            output.close(null);
            return output.steal_as_bytes();
        } finally {
            input.close(null);
            if (!output.is_closed())
                output.close(null);
        }
    }

    async _WriteClipboard([mime, path], cancellable) {
        this._check(cancellable);
        const bytes = await this._readPrivateBytes(path, clipboardLimit(mime), cancellable);
        this._check(cancellable);
        const source = Meta.SelectionSourceMemory.new(mime, bytes);
        global.display.get_selection().set_owner(Meta.SelectionType.SELECTION_CLIPBOARD, source);
        return [];
    }

    _desktopChanged() {
        this._releaseAll();
        this._dbus?.emit_signal('DesktopChanged', new GLib.Variant('()', []));
    }

    _releaseAll() {
        for (const cancellable of this._operations ?? [])
            cancellable.cancel();
        for (const [id, finish] of this._waits ?? []) {
            GLib.Source.remove(id);
            finish(null);
        }
        this._waits?.clear();
        for (const path of this._files?.values() ?? [])
            this._deleteFile(path);
        this._files?.clear();
    }

    _deleteFile(path) {
        try {
            Gio.File.new_for_path(path).delete(null);
        } catch (error) {
            if (!error.matches(Gio.IOErrorEnum, Gio.IOErrorEnum.NOT_FOUND))
                console.error(`Snapwell: cannot remove ${path}: ${error.message}`);
        }
    }

    async _activate(action) {
        try {
            await callBus(APP_ID, APP_PATH, 'org.gtk.Actions', 'Activate',
                new GLib.Variant('(sava{sv})', [action, [], {}]), '()');
        } catch (error) {
            if (this._enabled)
                Main.notifyError('Snapwell', error.message);
        }
    }

    _ToggleClickThrough() {
        this._activate('toggle-click-through');
        return [];
    }

    _ShowMenu(_args, cancellable) {
        this._check(cancellable);
        this._indicator.menu.open();
        return [];
    }

    _createMenu() {
        this._indicator = new PanelMenu.Button(0, 'Snapwell');
        this._indicator.add_child(new St.Icon({icon_name: 'edit-cut-symbolic', style_class: 'system-status-icon'}));
        const actions = [
            ['截图', 'snip'], ['贴图', 'paste'], ['显示／隐藏所有贴图', 'toggle-images'],
            null, ['历史记录', 'history'], ['贴图分组', 'groups'], ['首选项', 'preferences'], null, ['退出', 'quit'],
        ];
        for (const item of actions) {
            if (item)
                this._indicator.menu.addAction(item[0], () => this._activate(item[1]));
            else
                this._indicator.menu.addMenuItem(new PopupMenu.PopupSeparatorMenuItem());
        }
        Main.panel.addToStatusArea(this.uuid, this._indicator);
    }
}
