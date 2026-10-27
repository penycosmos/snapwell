import Gio from 'gi://Gio';
import GLib from 'gi://GLib';
import GdkPixbuf from 'gi://GdkPixbuf';
import System from 'system';

if (GLib.getenv('SNAPWELL_TEST_SESSION') !== '1')
    throw new Error('This probe requires the private compositor');
const app = new Gio.Application({application_id: 'org.snapwell.Snapwell', flags: Gio.ApplicationFlags.IS_SERVICE});
app.register(null);
if (app.is_remote)
    throw new Error('Stop the real test application before running the capture probe');
app.hold();
const bus = app.get_dbus_connection();
const loop = new GLib.MainLoop(null, false);
function call(method, type, values) {
    return new Promise((resolve, reject) => bus.call('org.snapwell.Shell', '/org/snapwell/Shell', 'org.snapwell.Shell', method,
        new GLib.Variant(type, values), null, Gio.DBusCallFlags.NONE, 30000, null, (source, result) => {
            try { resolve(source.call_finish(result).deep_unpack()); } catch (error) { reject(error); }
        }));
}
let exitCode = 0;
async function capture() {
    const capture = JSON.parse((await call('Capture', '(b)', [false]))[0]);
    try {
        const reference = `${GLib.get_user_cache_dir()}/mixed-reference.png`;
        Gio.File.new_for_path(capture.path).copy(Gio.File.new_for_path(reference), Gio.FileCopyFlags.OVERWRITE, null, null);
        const image = GdkPixbuf.Pixbuf.new_from_file(reference);
        if (image.width !== capture.width || image.height !== capture.height)
            throw new Error('Capture metadata does not describe the actual PNG');
        print(JSON.stringify({...capture, reference_path: reference}));
    } finally {
        await call('Release', '(s)', [capture.id]);
    }
}
capture().catch(error => { printerr(error.message); exitCode = 1; }).finally(() => loop.quit());
loop.run();
app.release();
app.quit();
System.exit(exitCode);
