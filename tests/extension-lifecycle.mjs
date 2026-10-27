import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';
import test from 'node:test';
import * as boundary from '../extension/bridge.js';

const source = readFileSync(new URL('../extension/extension.js', import.meta.url), 'utf8')
    .replace(/^import .*;\n/gm, '')
    .replace('export default class SnapwellExtension', 'globalThis.SnapwellExtension = class SnapwellExtension');

function fixture() {
    const removed = [];
    const state = {owner: ':1.snapwell', pid: 20};
    class Variant {
        constructor(type, values) { this.type = type; this.values = values; }
        deep_unpack() { return this.values; }
    }
    class Cancellable {
        cancel() { this.cancelled = true; }
        is_cancelled() { return Boolean(this.cancelled); }
    }
    const context = {
        ...boundary, Extension: class {}, console,
        Gio: {Cancellable, DBusCallFlags: {NONE: 0}, DBus: {session: {
            call(_name, _path, _iface, method, _args, _resultType, _flags, _timeout, _cancel, callback) {
                const values = method === 'GetNameOwner' ? [state.owner] : [state.pid];
                queueMicrotask(() => callback({call_finish: () => new Variant('', values)}, {}));
            },
        }}},
        GLib: {Variant, VariantType: class {}, Source: {remove: id => removed.push(id)}},
        Main: {sessionMode: {isLocked: false}},
    };
    vm.runInNewContext(source, context);
    const extension = new context.SnapwellExtension();
    Object.assign(extension, {_enabled: true, _operations: new Set(), _waits: new Map(), _files: new Map()});
    const response = {};
    const invocation = {
        get_sender: () => ':1.snapwell',
        return_value: value => { response.value = value; },
        return_dbus_error: (name, message) => { response.error = {name, message}; },
    };
    return {extension, state, invocation, response, removed, Cancellable};
}

test('bridge rejects a caller that does not own the application name before invoking a handler', async () => {
    const {extension, state, invocation, response} = fixture();
    state.owner = ':1.other';
    let ran = false;
    extension._Version = () => { ran = true; return [1]; };
    await extension._dispatch('Version', [], invocation);
    assert.equal(ran, false);
    assert.match(response.error.message, /Only the Snapwell application/);
    assert.equal(extension._operations.size, 0);
});

test('authorized methods return the declared D-Bus signature and release their operation', async () => {
    const {extension, invocation, response} = fixture();
    await extension._dispatch('Version', [], invocation);
    assert.equal(response.value.type, '(u)');
    assert.equal(response.value.values[0], 1);
    assert.equal(extension._operations.size, 0);
});

test('desktop cancellation resolves map waits and removes only bridge-owned files', () => {
    const {extension, removed, Cancellable} = fixture();
    const operation = new Cancellable();
    extension._operations.add(operation);
    let result = 'pending';
    extension._waits.set(99, value => { result = value; });
    extension._files.set('capture', '/private/capture.png');
    const deleted = [];
    extension._deleteFile = path => deleted.push(path);
    extension._releaseAll();
    assert.equal(operation.is_cancelled(), true);
    assert.equal(result, null);
    assert.deepEqual(removed, [99]);
    assert.deepEqual(deleted, ['/private/capture.png']);
    assert.equal(extension._waits.size, 0);
    assert.equal(extension._files.size, 0);
});

test('release is idempotent and accepts the owned clipboard path', () => {
    const {extension} = fixture();
    const deleted = [];
    extension._deleteFile = path => deleted.push(path);
    extension._files.set('one', '/private/one.clipboard');
    extension._Release(['/private/one.clipboard']);
    extension._Release(['/private/one.clipboard']);
    extension._Release(['/private/unowned-file']);
    assert.deepEqual(deleted, ['/private/one.clipboard']);
});
