import assert from 'node:assert/strict';
import test from 'node:test';
import {clipboardLimit, ownedWindow, privatePath, validateToken, windowPolicy} from '../extension/bridge.js';

test('window control requires matching application, process and unique title', () => {
    const own = {app_id: 'org.snapwell.Snapwell', title: 'Snapwell:abc-123', pid: 20};
    assert.equal(ownedWindow(own, own.title, 20), true);
    assert.equal(ownedWindow({...own, app_id: 'org.example.Other'}, own.title, 20), false);
    assert.equal(ownedWindow(own, own.title, 21), false);
    assert.equal(ownedWindow(own, 'Snapwell:another', 20), false);
    assert.equal(validateToken(own.title), own.title);
    assert.throws(() => validateToken('Settings'));
});

test('window policy rejects invalid geometry and preserves explicit false flags', () => {
    const input = {x: -1200, y: 0.5, width: 100.4, height: 200, above: false, sticky: true};
    assert.deepEqual(windowPolicy(JSON.stringify(input)), {
        x: -1200, y: 1, width: 100, height: 200, above: false, sticky: true, focus: false, kind: 'pin',
    });
    for (const change of [{width: 0}, {height: -2}, {x: 999999}, {y: null}, {focus: 'yes'}])
        assert.throws(() => windowPolicy(JSON.stringify({...input, ...change})));
    assert.throws(() => windowPolicy('null'));
    assert.throws(() => windowPolicy('[]'));
});

test('private files cannot escape through traversal, sibling prefixes or nested paths', () => {
    const directory = '/run/user/1000/snapwell';
    assert.equal(privatePath(directory, `${directory}/uuid.png`), `${directory}/uuid.png`);
    for (const path of ['/etc/passwd', `${directory}-other/file`, `${directory}/../secret`, `${directory}/sub/file`, `${directory}/.`, `${directory}/..`])
        assert.throws(() => privatePath(directory, path));
});

test('clipboard transfer bounds cover PNG, URI lists, HTML and XWayland text', () => {
    assert.equal(clipboardLimit('image/png'), 64 * 1024 * 1024);
    for (const mime of ['text/uri-list', 'text/html', 'text/plain;charset=utf-8', 'UTF8_STRING'])
        assert.equal(clipboardLimit(mime), 8 * 1024 * 1024);
    for (const mime of ['application/octet-stream', 'text/plain\nimage/png', '', null])
        assert.throws(() => clipboardLimit(mime));
});
