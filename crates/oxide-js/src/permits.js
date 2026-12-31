'use strict';

// What a page may do only if the user has said so: `Notification`, `navigator.permissions`,
// and `navigator.clipboard`. The browser asks the user, and keeps to what they said whatever
// is told here. Evaluated before the prelude, which calls it with what it needs of its own.
globalThis.__oxide_permits = function (env) {
  const { O, global, EventTarget, Event, DOMException, Blob, dispatch, trusted, eventHandler, setTimeout } = env;
  const waiting = new Map(); // id -> what to do with the answer
  const notices = new Map(); // id -> Notification that is shown
  const statuses = new Set(); // weak ones, to tell of changes
  const refused = (what) => new DOMException(what, 'NotAllowedError');
  const ask = (id) => new Promise((resolve) => waiting.set(id, resolve));
  const isClipboard = (name) => name === 'clipboard-read';
  // Writing takes a click each time, and nothing else.
  const stateOf = (name) => name === 'clipboard-write' ? 'granted' : O.permits()[isClipboard(name) ? 1 : 0];

  // ---------------------------------------------------------------- permissions
  const making = {};
  class PermissionStatus extends EventTarget {
    constructor(key, name) {
      if (key !== making) throw new TypeError('Illegal constructor');
      super();
      Object.defineProperty(this, 'name', { value: name, enumerable: true });
      Object.defineProperty(this, '_was', { value: stateOf(name), writable: true });
      statuses.add(new WeakRef(this));
    }
    get state() { return this._was; }
  }
  eventHandler(PermissionStatus.prototype, 'change');
  // Names of the standard that this browser has nothing for: never.
  const NEVER = ['geolocation', 'camera', 'microphone', 'midi', 'push', 'persistent-storage', 'background-sync', 'accelerometer', 'gyroscope',
    'magnetometer', 'screen-wake-lock', 'storage-access'];
  class Permissions {
    query(what) {
      return new Promise((resolve) => {
        if (what === null || typeof what !== 'object') throw new TypeError("Failed to execute 'query' on 'Permissions': parameter 1 is not of type 'object'.");
        const name = String(what.name);
        if (NEVER.includes(name)) {
          const s = new PermissionStatus(making, name);
          s._was = 'denied';
          return resolve(s);
        }
        if (!['notifications', 'clipboard-read', 'clipboard-write'].includes(name)) {
          throw new TypeError(`Failed to execute 'query' on 'Permissions': The provided value '${name}' is not a valid enum value of type PermissionName.`);
        }
        resolve(new PermissionStatus(making, name));
      });
    }
  }
  // The user, or an answer of theirs, may have changed something.
  function changed() {
    for (const ref of statuses) {
      const s = ref.deref();
      if (!s) { statuses.delete(ref); continue; }
      if (NEVER.includes(s.name)) continue;
      const now = stateOf(s.name);
      if (now !== s._was) { s._was = now; dispatch(s, trusted(new Event('change'))); }
    }
  }

  // ---------------------------------------------------------------- notifications
  const forPage = (state) => state === 'prompt' ? 'default' : state;
  class Notification extends EventTarget {
    constructor(title, options) {
      if (!arguments.length) throw new TypeError("Failed to construct 'Notification': 1 argument required, but only 0 present.");
      super();
      const o = options === undefined || options === null ? {} : Object(options);
      const text = (k) => o[k] === undefined ? '' : String(o[k]);
      const own = { title: String(title), body: text('body'), tag: text('tag'), icon: text('icon'), lang: text('lang'), dir: text('dir') || 'auto',
        silent: o.silent === undefined || o.silent === null ? null : !!o.silent, requireInteraction: !!o.requireInteraction,
        data: o.data === undefined ? null : structuredClone(o.data) };
      for (const k in own) Object.defineProperty(this, k, { value: own[k], enumerable: true });
      let id = 0;
      if (Notification.permission === 'granted') {
        id = O.notify(own.title, own.body, own.tag, !!own.silent);
        notices.set(id, this);
      } else setTimeout(() => dispatch(this, trusted(new Event('error'))), 0);
      Object.defineProperty(this, '_id', { value: id });
    }
    close() { if (notices.has(this._id)) O.closeNotice(this._id); }
    static get permission() { return O.isSecure() ? forPage(stateOf('notifications')) : 'denied'; }
    static get maxActions() { return 0; }
    static requestPermission(callback) {
      const told = (state) => { const s = forPage(state); if (typeof callback === 'function') callback(s); return s; };
      const now = O.isSecure() ? stateOf('notifications') : 'denied';
      // Only as the user acts in the page: otherwise nobody is asked, and nothing is kept.
      if (now !== 'prompt' || !O.recentlyUsed()) return Promise.resolve(now).then(told);
      return ask(O.askPower(false)).then(told);
    }
  }
  for (const t of ['show', 'click', 'close', 'error']) eventHandler(Notification.prototype, t);
  function noticed(id, type) {
    const n = notices.get(id);
    if (!n) return;
    if (type === 'close' || type === 'error') notices.delete(id);
    dispatch(n, trusted(new Event(type, { cancelable: type === 'click' })));
  }

  // ---------------------------------------------------------------- clipboard
  class ClipboardItem {
    constructor(items, options) {
      const all = new Map(Object.entries(Object(items)));
      if (!all.size) throw new TypeError("Failed to construct 'ClipboardItem': Empty dictionary argument");
      Object.defineProperty(this, '_all', { value: all });
      Object.defineProperty(this, 'presentationStyle', { value: options && options.presentationStyle ? String(options.presentationStyle) : 'unspecified', enumerable: true });
    }
    get types() { return Object.freeze([...this._all.keys()]); }
    async getType(type) {
      if (!this._all.has(String(type))) throw new DOMException(`The type '${type}' was not found`, 'NotFoundError');
      const v = await this._all.get(String(type));
      return v instanceof Blob ? v : new Blob([String(v)], { type: String(type) });
    }
    static supports(type) { return String(type) === 'text/plain'; }
  }
  async function writeText(text) {
    // (`O.recentlyUsed` only saves asking: the browser looks at the user's clicks itself.)
    const id = O.recentlyUsed() ? O.writeClip(text) : null;
    if (id === null || !(await ask(id))) throw refused("Failed to execute 'writeText' on 'Clipboard': Write permission denied.");
  }
  async function readText() {
    const got = stateOf('clipboard-read') === 'denied' ? null : await ask(O.readClip());
    if (got === null) throw refused("Failed to execute 'readText' on 'Clipboard': Read permission denied.");
    return got;
  }
  class Clipboard extends EventTarget {
    async writeText(text) {
      if (!arguments.length) throw new TypeError("Failed to execute 'writeText' on 'Clipboard': 1 argument required, but only 0 present.");
      return writeText(String(text));
    }
    readText() { return readText(); }
    async write(items) {
      const all = Array.from(items);
      const item = all.find((i) => i instanceof ClipboardItem && i.types.includes('text/plain'));
      if (all.length !== 1 || !item) throw refused("Failed to execute 'write' on 'Clipboard': only text can be written.");
      return writeText(await (await item.getType('text/plain')).text());
    }
    async read() {
      const text = await readText();
      return text ? [new ClipboardItem({ 'text/plain': new Blob([text], { type: 'text/plain' }) })] : [];
    }
  }
  const clipboard = new Clipboard();

  global.__oxide_site = (kind, id, what) => {
    if (kind === 'notice') return noticed(id, what);
    const f = waiting.get(id);
    waiting.delete(id);
    if (f) f(what);
  };

  Object.assign(global, { Notification, Permissions, PermissionStatus, Clipboard, ClipboardItem });
  // As elsewhere, pages that others can change on the way don't have these at all.
  return { permissions: new Permissions(), clipboard: () => O.isSecure() ? clipboard : undefined, changed };
};
