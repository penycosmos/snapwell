import assert from 'node:assert/strict';
import {mkdtempSync, rmSync, writeFileSync} from 'node:fs';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {spawnSync} from 'node:child_process';
import test from 'node:test';

test('real GNOME bridge captures, controls owned windows and transfers background clipboard bytes', {
    skip: process.env.SNAPWELL_TEST_SESSION !== '1', timeout: 90000,
}, () => {
    const directory = mkdtempSync(join(tmpdir(), 'snapwell-extension-test-'));
    const path = join(directory, 'client.mjs');
    writeFileSync(path, String.raw`
import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import Gtk from 'gi://Gtk?version=4.0';
import Gdk from 'gi://Gdk?version=4.0';
import GdkPixbuf from 'gi://GdkPixbuf';
import System from 'system';

if (GLib.getenv('SNAPWELL_TEST_SESSION') !== '1')
    throw new Error('This test requires the isolated compositor');
Gtk.init();
const app = new Gtk.Application({application_id: 'org.snapwell.Snapwell', flags: Gio.ApplicationFlags.IS_SERVICE});
app.register(null);
app.hold();
let clickThroughActions = 0;
const clickThrough = new Gio.SimpleAction({name: 'toggle-click-through'});
clickThrough.connect('activate', () => clickThroughActions++);
app.add_action(clickThrough);
const bus = app.get_dbus_connection();
const loop = new GLib.MainLoop(null, false);
const window = new Gtk.ApplicationWindow({application: app, title: 'Snapwell:integration-window', default_width: 220, default_height: 160, decorated: false});
window.set_child(new Gtk.Label({label: 'Snapwell native integration test'}));
window.present();
const wait = ms => new Promise(resolve => GLib.timeout_add(GLib.PRIORITY_DEFAULT, ms, () => { resolve(); return GLib.SOURCE_REMOVE; }));
function check(condition, message) { if (!condition) throw new Error(message); }
function call(method, type = '()', args = [], connection = bus) {
    return new Promise((resolve, reject) => connection.call('org.snapwell.Shell', '/org/snapwell/Shell', 'org.snapwell.Shell', method,
        new GLib.Variant(type, args), null, Gio.DBusCallFlags.NONE, 30000, null, (source, result) => {
            try { resolve(source.call_finish(result).deep_unpack()); } catch (error) { reject(error); }
        }));
}
async function fails(method, type, args) {
    let rejected = false;
    try { await call(method, type, args); } catch { rejected = true; }
    check(rejected, method + ' should reject invalid input');
}
function bytes(path) { return Gio.File.new_for_path(path).load_bytes(null)[0]; }
function text(path) { return new TextDecoder().decode(bytes(path).get_data()); }
async function run() {
    await wait(800);
    check((await call('Version'))[0] === 1, 'Unexpected bridge version');
    const other = Gio.DBusConnection.new_for_address_sync(GLib.getenv('DBUS_SESSION_BUS_ADDRESS'),
        Gio.DBusConnectionFlags.AUTHENTICATION_CLIENT | Gio.DBusConnectionFlags.MESSAGE_BUS_CONNECTION, null, null);
    let unauthorized = false;
    try { await call('Version', '()', [], other); } catch { unauthorized = true; }
    other.close_sync(null);
    check(unauthorized, 'Bridge accepted a caller without the application name');
    const policy = {x: 40, y: 50, width: 220, height: 160, above: true, sticky: true, focus: true, kind: 'normal'};
    check((await call('ConfigureWindow', '(ss)', [window.title, JSON.stringify(policy)]))[0], 'Owned window did not map');
    await wait(200);
    check(window.get_width() === 220 && window.get_height() === 160, 'Window dimensions did not match policy');
    await fails('ConfigureWindow', '(ss)', [window.title, JSON.stringify({...policy, width: 0})]);
    const capture = JSON.parse((await call('Capture', '(b)', [false]))[0]);
    check(capture.monitors.length === 2 && capture.scale > 0, 'Expected both virtual monitors');
    const image = GdkPixbuf.Pixbuf.new_from_file(capture.path);
    check(image.width === capture.width && image.height === capture.height, 'Capture metadata differs from actual PNG dimensions');
    check(capture.width >= Math.max(...capture.monitors.map(m => m.width)), 'Capture is smaller than its monitor geometry');
    check((Gio.File.new_for_path(capture.path).query_info('unix::mode', 0, null).get_attribute_uint32('unix::mode') & 0o777) === 0o600, 'Capture is not private');
    const pngDigest = GLib.compute_checksum_for_bytes(GLib.ChecksumType.SHA256, bytes(capture.path));
    window.hide();
    await wait(100);
    check(!window.is_active, 'Clipboard test window must be unfocused');
    const runtime = GLib.get_user_runtime_dir() + '/snapwell';
    const sourcePath = runtime + '/synthetic.txt';
    const content = 'Snapwell synthetic clipboard\n中文';
    GLib.file_set_contents(sourcePath, new TextEncoder().encode(content));
    for (const mime of ['text/plain;charset=utf-8', 'text/html', 'text/uri-list']) {
        await call('WriteClipboard', '(ss)', [mime, sourcePath]);
        check((await call('ClipboardTypes'))[0].includes(mime), 'Clipboard MIME missing: ' + mime);
        const [resultPath] = await call('ReadClipboard', '(s)', [mime]);
        check(text(resultPath) === content, 'Clipboard bytes changed: ' + mime);
        await call('Release', '(s)', [resultPath]);
        check(!Gio.File.new_for_path(resultPath).query_exists(null), 'Clipboard temporary file was not released');
    }
    await call('WriteClipboard', '(ss)', ['image/png', capture.path]);
    const [imagePath] = await call('ReadClipboard', '(s)', ['image/png']);
    check(GLib.compute_checksum_for_bytes(GLib.ChecksumType.SHA256, bytes(imagePath)) === pngDigest, 'Background PNG clipboard transfer changed bytes');
    await call('Release', '(s)', [imagePath]);
    await fails('WriteClipboard', '(ss)', ['text/plain', '/etc/passwd']);
    await fails('ReadClipboard', '(s)', ['application/octet-stream']);
    const symlink = Gio.File.new_for_path(runtime + '/test-link');
    symlink.make_symbolic_link(sourcePath, null);
    await fails('WriteClipboard', '(ss)', ['text/plain', symlink.get_path()]);
    symlink.delete(null);
    const large = Gio.File.new_for_path(runtime + '/large.txt').create(Gio.FileCreateFlags.PRIVATE, null);
    large.truncate(8 * 1024 * 1024 + 1, null);
    large.close(null);
    await fails('WriteClipboard', '(ss)', ['text/plain', runtime + '/large.txt']);
    const [unchangedPath] = await call('ReadClipboard', '(s)', ['image/png']);
    check(GLib.compute_checksum_for_bytes(GLib.ChecksumType.SHA256, bytes(unchangedPath)) === pngDigest, 'Failed writes overwrote the clipboard');
    await call('Release', '(s)', [unchangedPath]);
    window.present();
    await call('ConfigureWindow', '(ss)', [window.title, JSON.stringify(policy)]);
    await wait(100);
    window.get_clipboard().set_content(Gdk.ContentProvider.new_for_bytes(
        'text/plain;charset=utf-8', new GLib.Bytes(new TextEncoder().encode('x'.repeat(8 * 1024 * 1024 + 1)))));
    await wait(100);
    await fails('ReadClipboard', '(s)', ['text/plain;charset=utf-8']);
    window.hide();
    await call('WriteClipboard', '(ss)', ['image/png', capture.path]);
    await call('WarpPointer', '(dd)', [100.5, 110.25]);
    await wait(100);
    const [x, y] = await call('Pointer');
    check(Math.abs(x - 100.5) < 0.1 && Math.abs(y - 110.25) < 0.1, 'Pointer lost fractional precision');
    await call('ToggleClickThrough');
    await wait(100);
    check(clickThroughActions === 1, 'Click-through action did not reach the application');
    const cursorCapture = JSON.parse((await call('Capture', '(b)', [true]))[0]);
    check(GdkPixbuf.Pixbuf.new_from_file(cursorCapture.path).width === cursorCapture.width, 'Cursor capture did not encode a valid PNG');
    await call('Release', '(s)', [cursorCapture.id]);
    await call('Release', '(s)', [capture.id]);
    await call('Release', '(s)', [capture.id]);
    check(!Gio.File.new_for_path(capture.path).query_exists(null), 'Capture was not released');
    await call('ShowMenu');
    print('native bridge: owner authorization, two-monitor PNG, window policy, background PNG/text/HTML/URI bytes, bounds, symlink rejection, failed-write preservation, fractional pointer, release passed');
}
let exitCode = 0;
run().catch(error => { printerr(error.message + '\n' + (error.stack ?? '')); exitCode = 1; }).finally(() => loop.quit());
loop.run();
window.destroy();
app.release();
app.quit();
System.exit(exitCode);
`);
    try {
        const result = spawnSync('gjs', ['-m', path], {encoding: 'utf8', timeout: 65000});
        assert.equal(result.status, 0, `${result.stdout}\n${result.stderr}\n${result.error ?? ''}`);
        process.stdout.write(result.stdout);
    } finally {
        rmSync(directory, {recursive: true, force: true});
    }
});
