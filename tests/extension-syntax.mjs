import assert from 'node:assert/strict';
import {spawnSync} from 'node:child_process';
import {fileURLToPath} from 'node:url';
import test from 'node:test';

const root = fileURLToPath(new URL('..', import.meta.url));

test('GNOME modules parse in SpiderMonkey and the D-Bus interface is valid', () => {
    const script = `
        const GLib = imports.gi.GLib;
        const Gio = imports.gi.Gio;
        for (const path of ARGV) {
            const [, bytes] = GLib.file_get_contents(path);
            const source = new TextDecoder().decode(bytes);
            if (path.endsWith('.xml')) Gio.DBusNodeInfo.new_for_xml(source);
            else Reflect.parse(source, {target: 'module'});
        }
    `;
    const result = spawnSync('gjs', ['-c', script, 'extension/extension.js', 'extension/bridge.js', 'extension/dbus.xml'], {cwd: root, encoding: 'utf8'});
    assert.equal(result.status, 0, result.stderr || String(result.error ?? 'GJS parse failed'));
});

test('settings schema satisfies strict GLib validation', () => {
    const result = spawnSync('glib-compile-schemas', ['--strict', '--dry-run', 'extension/schemas'], {cwd: root, encoding: 'utf8'});
    assert.equal(result.status, 0, result.stderr || String(result.error ?? 'Schema validation failed'));
});
