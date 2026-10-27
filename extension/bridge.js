export const APP_ID = 'org.snapwell.Snapwell';
export const BUS_PATH = '/org/snapwell/Shell';
export const BUS_NAME = 'org.snapwell.Shell';

export function validateToken(token) {
    if (typeof token !== 'string' || !/^Snapwell:[a-zA-Z0-9-]{1,80}$/.test(token))
        throw new Error('Invalid Snapwell window token');
    return token;
}

export function windowPolicy(json) {
    const value = JSON.parse(json);
    if (!value || typeof value !== 'object' || Array.isArray(value))
        throw new Error('Window policy must be an object');
    for (const key of ['x', 'y', 'width', 'height']) {
        if (!Number.isFinite(value[key]) || Math.abs(value[key]) > 65535)
            throw new Error(`Invalid window ${key}`);
    }
    if (value.width < 1 || value.height < 1)
        throw new Error('Window dimensions must be positive');
    for (const key of ['above', 'sticky', 'focus']) {
        if (value[key] !== undefined && typeof value[key] !== 'boolean')
            throw new Error(`Invalid window ${key}`);
    }
    if (value.kind !== undefined && (typeof value.kind !== 'string' || value.kind.length > 32))
        throw new Error('Invalid window kind');
    return {
        x: Math.round(value.x), y: Math.round(value.y),
        width: Math.round(value.width), height: Math.round(value.height),
        above: value.above ?? false, sticky: value.sticky ?? false,
        focus: value.focus ?? false, kind: value.kind ?? 'pin',
    };
}

export function privatePath(directory, path) {
    if (typeof path !== 'string' || !path.startsWith(`${directory}/`))
        throw new Error('File must be in the Snapwell runtime directory');
    const name = path.slice(directory.length + 1);
    if (!/^[a-zA-Z0-9][a-zA-Z0-9._-]{0,199}$/.test(name) || name === '.' || name === '..')
        throw new Error('Invalid private filename');
    return path;
}

export function clipboardLimit(mime) {
    if (typeof mime !== 'string')
        throw new Error('Invalid clipboard MIME type');
    if (/^image\/[a-zA-Z0-9.+-]{1,80}$/.test(mime))
        return 64 * 1024 * 1024;
    if (['text/plain', 'text/plain;charset=utf-8', 'text/html', 'text/uri-list', 'UTF8_STRING', 'STRING', 'TEXT'].includes(mime))
        return 8 * 1024 * 1024;
    throw new Error('Unsupported clipboard MIME type');
}

export function ownedWindow(window, token, pid) {
    return window.title === token && window.app_id === APP_ID && window.pid === pid;
}
