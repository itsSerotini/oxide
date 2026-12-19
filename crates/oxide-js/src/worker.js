// Dedicated Web Worker global environment built on the native `__oxide` host bridge.
// Not yet available in workers: fetch, XMLHttpRequest, indexedDB, caches, WebSocket.
(function (global) {
  'use strict';
  const O = global.__oxide;
  delete global.__oxide;

  function def(obj, name, value) {
    Object.defineProperty(obj, name, {
      value,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }

  // ---------------------------------------------------------------- DOMException
  const DOM_EXCEPTION_CODES = {
    IndexSizeError: 1,
    HierarchyRequestError: 3,
    WrongDocumentError: 4,
    InvalidCharacterError: 5,
    NoModificationAllowedError: 7,
    NotFoundError: 8,
    NotSupportedError: 9,
    InvalidStateError: 11,
    SyntaxError: 12,
    InvalidModificationError: 13,
    NamespaceError: 14,
    InvalidAccessError: 15,
    TypeMismatchError: 17,
    SecurityError: 18,
    NetworkError: 19,
    AbortError: 20,
    URLMismatchError: 21,
    QuotaExceededError: 22,
    TimeoutError: 23,
    DataCloneError: 25,
  };

  class DOMException extends Error {
    constructor(message = '', name = 'Error') {
      super(message);
      this.name = String(name);
      this.code = DOM_EXCEPTION_CODES[this.name] || 0;
    }
  }

  // ---------------------------------------------------------------- console & errors
  function fmt(v) {
    if (typeof v === 'string') return v;
    if (v instanceof Error) return (v.name || 'Error') + ': ' + v.message;
    if (typeof v === 'object' && v !== null) {
      try { return JSON.stringify(v); } catch (_) { return String(v); }
    }
    return String(v);
  }
  const out = (level) => (...args) => O.log(level, args.map(fmt).join(' '));
  const counters = new Map();
  const timersByLabel = new Map();
  const console = {
    log: out('log'),
    info: out('info'),
    debug: out('debug'),
    warn: out('warn'),
    error: out('error'),
    trace: out('debug'),
    dir: out('log'),
    table: out('log'),
    group: out('log'),
    groupCollapsed: out('log'),
    groupEnd() {},
    assert(c, ...a) { if (!c) out('error')('Assertion failed:', ...a); },
    count(l = 'default') {
      const key = String(l);
      const n = (counters.get(key) || 0) + 1;
      counters.set(key, n);
      out('log')(key + ': ' + n);
    },
    countReset(l = 'default') { counters.delete(String(l)); },
    time(l = 'default') { timersByLabel.set(String(l), O.now()); },
    timeEnd(l = 'default') {
      const key = String(l);
      const t = timersByLabel.get(key);
      if (t !== undefined) out('log')(key + ': ' + (O.now() - t).toFixed(1) + 'ms');
      timersByLabel.delete(key);
    },
    timeLog(l = 'default') {
      const key = String(l);
      const t = timersByLabel.get(key);
      if (t !== undefined) out('log')(key + ': ' + (O.now() - t).toFixed(1) + 'ms');
    },
  };

  // ---------------------------------------------------------------- events
  class Event {
    constructor(type, init = {}) {
      this.type = String(type);
      this.bubbles = !!init.bubbles;
      this.cancelable = !!init.cancelable;
      this.composed = !!init.composed;
      this.defaultPrevented = false;
      this.target = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this.timeStamp = O.now();
      this.isTrusted = false;
      def(this, '_stop', false);
      def(this, '_stopNow', false);
    }
    preventDefault() { if (this.cancelable) this.defaultPrevented = true; }
    stopPropagation() { this._stop = true; }
    stopImmediatePropagation() { this._stop = true; this._stopNow = true; }
    get returnValue() { return !this.defaultPrevented; }
    set returnValue(v) { if (!v) this.preventDefault(); }
    get srcElement() { return this.target; }
    composedPath() { return this.target ? [this.target] : []; }
    initEvent(type, bubbles, cancelable) {
      this.type = String(type);
      this.bubbles = !!bubbles;
      this.cancelable = !!cancelable;
    }
  }
  Event.NONE = 0;
  Event.CAPTURING_PHASE = 1;
  Event.AT_TARGET = 2;
  Event.BUBBLING_PHASE = 3;

  class MessageEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      this.data = init.data === undefined ? null : init.data;
      this.origin = init.origin === undefined ? '' : String(init.origin);
      this.lastEventId = init.lastEventId === undefined ? '' : String(init.lastEventId);
      this.source = init.source === undefined ? null : init.source;
      this.ports = init.ports ? Array.from(init.ports) : [];
    }
  }

  class ErrorEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      this.message = init.message === undefined ? '' : String(init.message);
      this.filename = init.filename === undefined ? '' : String(init.filename);
      this.lineno = init.lineno ? Number(init.lineno) : 0;
      this.colno = init.colno ? Number(init.colno) : 0;
      this.error = init.error === undefined ? null : init.error;
    }
  }

  const listeners = new WeakMap(); // target -> Map(type -> [{fn, capture, once}])
  function listenerMap(target, create) {
    let m = listeners.get(target);
    if (!m && create) {
      m = new Map();
      listeners.set(target, m);
    }
    return m;
  }

  class EventTarget {
    addEventListener(type, fn, opts) {
      if (!fn) return;
      // Bare strict-mode calls like `addEventListener(...)` pass undefined `this`.
      const target = this === undefined || this === null ? global : this;
      const t = String(type);
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const once = !!(opts && typeof opts === 'object' && opts.once);
      const m = listenerMap(target, true);
      const list = m.get(t) || [];
      if (!list.some((l) => l.fn === fn && l.capture === capture)) {
        list.push({ fn, capture, once });
      }
      m.set(t, list);
    }
    removeEventListener(type, fn, opts) {
      const target = this === undefined || this === null ? global : this;
      const t = String(type);
      const capture = typeof opts === 'boolean' ? opts : !!(opts && opts.capture);
      const m = listenerMap(target, false);
      if (!m || !m.has(t)) return;
      m.set(t, m.get(t).filter((l) => !(l.fn === fn && l.capture === capture)));
    }
    dispatchEvent(ev) {
      const target = this === undefined || this === null ? global : this;
      return dispatch(target, ev);
    }
  }

  function dispatch(target, ev) {
    ev.target = target;
    ev.currentTarget = target;
    ev.eventPhase = 2;
    ev._stop = false;
    ev._stopNow = false;
    const m = listenerMap(target, false);
    const list = m && m.get(ev.type) ? m.get(ev.type).slice() : [];
    for (let i = 0; i < list.length; i++) {
      const l = list[i];
      if (l.once) EventTarget.prototype.removeEventListener.call(target, ev.type, l.fn, l.capture);
      try {
        if (typeof l.fn === 'function') l.fn.call(target, ev);
        else if (l.fn && typeof l.fn.handleEvent === 'function') l.fn.handleEvent(ev);
      } catch (e) {
        reportError(e);
      }
      if (ev._stopNow) break;
    }
    ev.currentTarget = null;
    ev.eventPhase = 0;
    return !ev.defaultPrevented;
  }

  const globalHandlers = { message: null, messageerror: null, error: null };

  function dispatchGlobalEvent(ev) {
    dispatch(global, ev);
    if (!ev._stopNow) {
      const handler = globalHandlers[ev.type];
      if (typeof handler === 'function') {
        ev.currentTarget = global;
        ev.eventPhase = 2;
        try {
          if (ev.type === 'error') {
            if (handler.call(global, ev.message, ev.filename, ev.lineno, ev.colno, ev.error) === true) {
              ev.preventDefault();
            }
          } else if (handler.call(global, ev) === false) {
            ev.preventDefault();
          }
        } catch (e) {
          reportError(e);
        } finally {
          ev.currentTarget = null;
          ev.eventPhase = 0;
        }
      }
    }
    return !ev.defaultPrevented;
  }

  // Re-entrancy guard prevents an error inside an `onerror` handler from recursing forever.
  let reportingError = false;
  function reportError(e) {
    const msg = fmt(e);
    if (reportingError) {
      O.log('error', 'Uncaught ' + msg + (e && e.stack ? '\n' + e.stack : ''));
      return;
    }
    reportingError = true;
    try {
      const ev = new ErrorEvent('error', {
        cancelable: true,
        message: msg,
        filename: workerHref,
        lineno: 0,
        colno: 0,
        error: e,
      });
      ev.isTrusted = true;
      if (dispatchGlobalEvent(ev)) {
        // Not handled in the worker: log it and fire it at the page's Worker object.
        O.uncaught(msg, e && e.stack ? String(e.stack) : '');
      }
    } finally {
      reportingError = false;
    }
  }

  // ---------------------------------------------------------------- timers
  const timers = new Map();
  let nextTimerId = 1;

  function addTimer(fn, ms, repeat, args) {
    const id = nextTimerId++;
    let delay = Number(ms);
    if (!Number.isFinite(delay) || delay < 0) delay = 0;
    timers.set(id, { fn, args, repeat });
    O.setTimer(id, delay, repeat);
    return id;
  }

  function setTimeout(fn, ms, ...args) { return addTimer(fn, ms, false, args); }
  function setInterval(fn, ms, ...args) { return addTimer(fn, ms, true, args); }
  function clearTimer(id) {
    const numId = Number(id);
    if (timers.delete(numId)) O.clearTimer(numId);
  }
  function queueMicrotask(fn) {
    if (typeof fn !== 'function') throw new TypeError('queueMicrotask: callback is not a function');
    Promise.resolve().then(fn);
  }

  // ---------------------------------------------------------------- location & navigator
  const info = O.info();
  const workerHref = String(info[0] || '');
  const workerName = String(info[1] || '');
  let navData = {};
  try {
    navData = JSON.parse(info[2] || '{}') || {};
  } catch (_) {
    navData = {};
  }

  const locParts = O.urlParts(workerHref, '') || [workerHref, '', '', '', '', '', '', '', 'null'];

  class WorkerLocation {
    get href() { return locParts[0]; }
    get protocol() { return locParts[1]; }
    get host() { return locParts[2]; }
    get hostname() { return locParts[3]; }
    get port() { return locParts[4]; }
    get pathname() { return locParts[5]; }
    get search() { return locParts[6]; }
    get hash() { return locParts[7]; }
    get origin() { return locParts[8]; }
    toString() { return locParts[0]; }
  }
  const location = new WorkerLocation();

  class WorkerNavigator {}
  const navKeys = Object.keys(navData);
  for (let i = 0; i < navKeys.length; i++) {
    const key = navKeys[i];
    // Never expose locks or serviceWorker so feature checks accurately see them absent.
    if (key === 'locks' || key === 'serviceWorker') continue;
    const raw = navData[key];
    const value = Array.isArray(raw) ? Object.freeze(raw.slice()) : raw;
    Object.defineProperty(WorkerNavigator.prototype, key, {
      get() { return value; },
      enumerable: true,
      configurable: true,
    });
  }
  const navigator = new WorkerNavigator();

  const isSecureContext =
    location.protocol === 'https:' ||
    location.hostname === 'localhost' ||
    location.hostname === '127.0.0.1' ||
    location.hostname === '[::1]' ||
    location.origin.startsWith('https://');

  // ---------------------------------------------------------------- URL
  let blobUrls = 0;
  const blobStore = new Map();

  class URLSearchParams {
    constructor(init = '') {
      def(this, '_p', []);
      if (typeof init === 'string') {
        for (const pair of init.replace(/^\?/, '').split('&')) {
          if (!pair) continue;
          const i = pair.indexOf('=');
          const dec = (s) => { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (_) { return s; } };
          this._p.push(i < 0 ? [dec(pair), ''] : [dec(pair.slice(0, i)), dec(pair.slice(i + 1))]);
        }
      } else if (init && typeof init === 'object') {
        const entries = typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init);
        for (const pair of entries) {
          this._p.push([String(pair[0]), String(pair[1])]);
        }
      }
    }
    get size() { return this._p.length; }
    get(k) { const key = String(k); const e = this._p.find((p) => p[0] === key); return e ? e[1] : null; }
    getAll(k) { const key = String(k); return this._p.filter((p) => p[0] === key).map((p) => p[1]); }
    has(k) { const key = String(k); return this._p.some((p) => p[0] === key); }
    set(k, v) { this.delete(k); this._p.push([String(k), String(v)]); }
    append(k, v) { this._p.push([String(k), String(v)]); }
    delete(k) { const key = String(k); this._p = this._p.filter((p) => p[0] !== key); }
    sort() { this._p.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); }
    forEach(f, thisArg) { for (const [k, v] of this._p) f.call(thisArg, v, k, this); }
    entries() { return this._p[Symbol.iterator](); }
    keys() { return this._p.map((p) => p[0])[Symbol.iterator](); }
    values() { return this._p.map((p) => p[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
    toString() {
      const enc = (s) => encodeURIComponent(s).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
      return this._p.map(([k, v]) => enc(k) + '=' + enc(v)).join('&');
    }
  }

  class URL {
    constructor(u, base) {
      const p = O.urlParts(String(u), base === undefined ? '' : String(base));
      if (p === null) throw new TypeError(`Invalid URL: ${u}`);
      [this.href, this.protocol, this.host, this.hostname, this.port, this.pathname, this.search, this.hash, this.origin] = p;
      this.searchParams = new URLSearchParams(this.search);
      this.username = '';
      this.password = '';
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static canParse(u, b) { return O.urlParts(String(u), b === undefined ? '' : String(b)) !== null; }
    static parse(u, b) { try { return new URL(u, b); } catch (_) { return null; } }
    static createObjectURL(b) { const u = 'blob:' + location.origin + '/' + (++blobUrls); blobStore.set(u, b); return u; }
    static revokeObjectURL(u) { blobStore.delete(String(u)); }
  }

  // ---------------------------------------------------------------- base64
  const b64 = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';

  function btoa(s) {
    s = String(s);
    let outStr = '';
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i);
      const b = s.charCodeAt(i + 1);
      const c = s.charCodeAt(i + 2);
      if (a > 255 || b > 255 || c > 255) {
        throw new DOMException('The string to be encoded contains characters outside of the Latin1 range.', 'InvalidCharacterError');
      }
      const n = (a << 16) | ((b || 0) << 8) | (c || 0);
      outStr += b64[(n >> 18) & 63]
        + b64[(n >> 12) & 63]
        + (i + 1 < s.length ? b64[(n >> 6) & 63] : '=')
        + (i + 2 < s.length ? b64[n & 63] : '=');
    }
    return outStr;
  }

  function atob(s) {
    s = String(s).replace(/[\t\n\f\r ]+/g, '');
    if (s.length % 4 === 0) s = s.replace(/==?$/, '');
    if (s.length % 4 === 1) {
      throw new DOMException('The string to be decoded is not correctly encoded.', 'InvalidCharacterError');
    }
    let outStr = '';
    let buf = 0;
    let bits = 0;
    for (let i = 0; i < s.length; i++) {
      const v = b64.indexOf(s[i]);
      if (v < 0) {
        throw new DOMException('The string to be decoded is not correctly encoded.', 'InvalidCharacterError');
      }
      buf = (buf << 6) | v;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        outStr += String.fromCharCode((buf >> bits) & 255);
      }
    }
    return outStr;
  }

  // ---------------------------------------------------------------- encoding, Blob, File
  function toBytes(v) {
    if (v instanceof Uint8Array) return v;
    if (v instanceof ArrayBuffer) return new Uint8Array(v);
    if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
    return null;
  }

  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(s = '') {
      s = String(s);
      const outBytes = [];
      for (let i = 0; i < s.length; i++) {
        let c = s.charCodeAt(i);
        if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) {
          const d = s.charCodeAt(i + 1);
          if (d >= 0xdc00 && d < 0xe000) {
            c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00);
            i++;
          } else {
            c = 0xfffd;
          }
        } else if (c >= 0xd800 && c < 0xe000) {
          c = 0xfffd;
        }
        if (c < 0x80) outBytes.push(c);
        else if (c < 0x800) outBytes.push(0xc0 | (c >> 6), 0x80 | (c & 63));
        else if (c < 0x10000) outBytes.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
        else outBytes.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
      }
      return new Uint8Array(outBytes);
    }
    encodeInto(source, dest) {
      if (!(dest instanceof Uint8Array)) {
        throw new TypeError('TextEncoder.encodeInto: expected a Uint8Array');
      }
      const s = String(source);
      let read = 0;
      let written = 0;
      const max = dest.length;
      for (let i = 0; i < s.length; i++) {
        let c = s.charCodeAt(i);
        let units = 1;
        if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) {
          const d = s.charCodeAt(i + 1);
          if (d >= 0xdc00 && d < 0xe000) {
            c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00);
            units = 2;
          } else {
            c = 0xfffd;
          }
        } else if (c >= 0xd800 && c < 0xe000) {
          c = 0xfffd;
        }
        const need = c < 0x80 ? 1 : c < 0x800 ? 2 : c < 0x10000 ? 3 : 4;
        if (written + need > max) break;
        if (need === 1) {
          dest[written++] = c;
        } else if (need === 2) {
          dest[written++] = 0xc0 | (c >> 6);
          dest[written++] = 0x80 | (c & 63);
        } else if (need === 3) {
          dest[written++] = 0xe0 | (c >> 12);
          dest[written++] = 0x80 | ((c >> 6) & 63);
          dest[written++] = 0x80 | (c & 63);
        } else {
          dest[written++] = 0xf0 | (c >> 18);
          dest[written++] = 0x80 | ((c >> 12) & 63);
          dest[written++] = 0x80 | ((c >> 6) & 63);
          dest[written++] = 0x80 | (c & 63);
        }
        read += units;
        if (units === 2) i++;
      }
      return { read, written };
    }
  }

  class TextDecoder {
    constructor(label = 'utf-8', opts = {}) {
      const l = String(label).trim().toLowerCase();
      if (!['utf-8', 'utf8', 'unicode-1-1-utf-8'].includes(l)) {
        throw new RangeError('TextDecoder: only UTF-8 is supported');
      }
      this.fatal = !!(opts && opts.fatal);
      this.ignoreBOM = !!(opts && opts.ignoreBOM);
    }
    get encoding() { return 'utf-8'; }
    decode(input) {
      const b = input === undefined ? new Uint8Array(0) : toBytes(input);
      if (!b) throw new TypeError('TextDecoder.decode: expected a buffer');
      let s = '';
      let i = 0;
      if (!this.ignoreBOM && b.length >= 3 && b[0] === 0xef && b[1] === 0xbb && b[2] === 0xbf) i = 3;
      const bad = () => {
        if (this.fatal) throw new TypeError('The encoded data was not valid UTF-8');
        s += '\ufffd';
      };
      while (i < b.length) {
        const c = b[i];
        let n = 0;
        let cp = 0;
        if (c < 0x80) { s += String.fromCharCode(c); i++; continue; }
        if (c >= 0xc2 && c < 0xe0) { n = 1; cp = c & 31; }
        else if (c >= 0xe0 && c < 0xf0) { n = 2; cp = c & 15; }
        else if (c >= 0xf0 && c < 0xf5) { n = 3; cp = c & 7; }
        else { bad(); i++; continue; }
        let ok = true;
        for (let k = 1; k <= n; k++) {
          const d = b[i + k];
          if (d === undefined || (d & 0xc0) !== 0x80) { ok = false; break; }
          cp = (cp << 6) | (d & 63);
        }
        if (!ok || (n === 2 && cp < 0x800) || (n === 3 && (cp < 0x10000 || cp > 0x10ffff)) || (cp >= 0xd800 && cp < 0xe000)) {
          bad();
          i++;
          continue;
        }
        s += String.fromCodePoint(cp);
        i += n + 1;
      }
      return s;
    }
  }

  class Blob {
    constructor(parts = [], opts = {}) {
      const chunks = [];
      for (const p of parts) {
        if (p instanceof Blob) chunks.push(p._bytes);
        else if (toBytes(p)) chunks.push(toBytes(p));
        else chunks.push(new TextEncoder().encode(String(p)));
      }
      const len = chunks.reduce((n, c) => n + c.length, 0);
      const bytes = new Uint8Array(len);
      let o = 0;
      for (const c of chunks) { bytes.set(c, o); o += c.length; }
      Object.defineProperty(this, '_bytes', { value: bytes });
      this.type = String(opts.type || '').toLowerCase();
    }
    get size() { return this._bytes.length; }
    text() { return Promise.resolve(new TextDecoder().decode(this._bytes)); }
    arrayBuffer() { return Promise.resolve(this._bytes.slice().buffer); }
    bytes() { return Promise.resolve(this._bytes.slice()); }
    slice(a = 0, b = this.size, type = '') { return new Blob([this._bytes.slice(a, b)], { type }); }
  }

  class File extends Blob {
    constructor(parts, name, opts = {}) {
      super(parts, opts);
      this.name = String(name);
      this.lastModified = opts.lastModified !== undefined ? Number(opts.lastModified) : Date.now();
    }
  }

  // ---------------------------------------------------------------- performance
  const workerTimeOrigin = O.timeOrigin();
  const perfEntries = [];

  function makePerfEntry(name, entryType, startTime, duration, detail) {
    const entry = {
      name,
      entryType,
      startTime,
      duration,
      toJSON() {
        return { name: this.name, entryType: this.entryType, startTime: this.startTime, duration: this.duration };
      },
    };
    if (detail !== undefined) entry.detail = detail;
    return entry;
  }

  function resolveMarkTime(mark, fallback) {
    if (mark === undefined || mark === null) return fallback;
    if (typeof mark === 'number') return mark;
    const target = String(mark);
    for (let i = perfEntries.length - 1; i >= 0; i--) {
      if (perfEntries[i].entryType === 'mark' && perfEntries[i].name === target) {
        return perfEntries[i].startTime;
      }
    }
    return fallback;
  }

  const performance = {
    get timeOrigin() { return workerTimeOrigin; },
    now() { return O.now(); },
    mark(name, opts) {
      const startTime = opts && opts.startTime !== undefined ? Number(opts.startTime) : O.now();
      const detail = opts && opts.detail !== undefined ? opts.detail : null;
      const entry = makePerfEntry(String(name), 'mark', startTime, 0, detail);
      perfEntries.push(entry);
      return entry;
    },
    measure(name, start, end) {
      let s;
      let e;
      let detail = null;
      if (start && typeof start === 'object') {
        s = resolveMarkTime(start.start, 0);
        e = start.end !== undefined ? resolveMarkTime(start.end, O.now())
          : start.duration !== undefined ? s + Number(start.duration)
          : O.now();
        detail = start.detail !== undefined ? start.detail : null;
      } else {
        s = resolveMarkTime(start, 0);
        e = resolveMarkTime(end, O.now());
      }
      const entry = makePerfEntry(String(name), 'measure', s, e - s, detail);
      perfEntries.push(entry);
      return entry;
    },
    getEntries() { return perfEntries.slice(); },
    getEntriesByName(name, type) {
      const target = String(name);
      return perfEntries.filter((e) => e.name === target && (type === undefined || e.entryType === type));
    },
    getEntriesByType(type) {
      const target = String(type);
      return perfEntries.filter((e) => e.entryType === target);
    },
    clearMarks(name) {
      for (let i = perfEntries.length - 1; i >= 0; i--) {
        if (perfEntries[i].entryType === 'mark' && (name === undefined || perfEntries[i].name === String(name))) {
          perfEntries.splice(i, 1);
        }
      }
    },
    clearMeasures(name) {
      for (let i = perfEntries.length - 1; i >= 0; i--) {
        if (perfEntries[i].entryType === 'measure' && (name === undefined || perfEntries[i].name === String(name))) {
          perfEntries.splice(i, 1);
        }
      }
    },
    toJSON() { return { timeOrigin: workerTimeOrigin }; },
  };

  // ---------------------------------------------------------------- crypto
  function isIntegerTypedArray(v) {
    return (
      v instanceof Int8Array ||
      v instanceof Uint8Array ||
      v instanceof Uint8ClampedArray ||
      v instanceof Int16Array ||
      v instanceof Uint16Array ||
      v instanceof Int32Array ||
      v instanceof Uint32Array ||
      (typeof BigInt64Array === 'function' && v instanceof BigInt64Array) ||
      (typeof BigUint64Array === 'function' && v instanceof BigUint64Array)
    );
  }

  const crypto = {
    getRandomValues(typedArray) {
      if (!isIntegerTypedArray(typedArray)) {
        throw new DOMException('The provided value is not an integer TypedArray.', 'TypeMismatchError');
      }
      if (typedArray.byteLength > 65536) {
        throw new DOMException('The ArrayBufferView byte length exceeds 65536.', 'QuotaExceededError');
      }
      const bytes = new Uint8Array(typedArray.buffer, typedArray.byteOffset, typedArray.byteLength);
      if (bytes.length > 0) {
        const rand = O.randomBytes(bytes.length);
        for (let i = 0; i < bytes.length; i++) bytes[i] = rand[i] & 0xff;
      }
      return typedArray;
    },
    randomUUID() {
      const b = crypto.getRandomValues(new Uint8Array(16));
      b[6] = (b[6] & 0x0f) | 0x40;
      b[8] = (b[8] & 0x3f) | 0x80;
      let hex = '';
      for (let i = 0; i < 16; i++) {
        if (i === 4 || i === 6 || i === 8 || i === 10) hex += '-';
        hex += (b[i] < 16 ? '0' : '') + b[i].toString(16);
      }
      return hex;
    },
  };

  // ---------------------------------------------------------------- messaging
  const messaging = global.__oxide_messaging({
    EventTarget,
    MessageEvent,
    dispatch,
    reportError,
    DOMException,
    Blob,
    File,
    setTimeout,
    portSend(destPortId, json, portIds) { O.portSend(destPortId, json, portIds); },
    newPortId() { return O.newPortId(); },
  });

  function postMessage(message, transferOrOptions) {
    if (arguments.length < 1) {
      throw new TypeError("Failed to execute 'postMessage': 1 argument required, but only 0 present.");
    }
    const transfer = messaging.transferList(transferOrOptions);
    const res = messaging.serialize(message, transfer);
    O.postToParent(res.json, res.ports);
  }

  function close() {
    O.close();
  }

  function importScripts(...urls) {
    for (let i = 0; i < urls.length; i++) {
      const err = O.importScript(String(urls[i]));
      if (typeof err === 'string') {
        throw new DOMException(err, 'NetworkError');
      }
    }
  }

  // ---------------------------------------------------------------- scopes & globals
  class WorkerGlobalScope extends EventTarget {}
  class DedicatedWorkerGlobalScope extends WorkerGlobalScope {}

  const globals = {
    self: global,
    name: workerName,
    location,
    navigator,
    origin: location.origin,
    isSecureContext,
    WorkerGlobalScope,
    DedicatedWorkerGlobalScope,
    WorkerLocation,
    WorkerNavigator,
    EventTarget,
    Event,
    MessageEvent,
    ErrorEvent,
    DOMException,
    setTimeout,
    setInterval,
    clearTimeout: clearTimer,
    clearInterval: clearTimer,
    queueMicrotask,
    reportError,
    console,
    atob,
    btoa,
    TextEncoder,
    TextDecoder,
    Blob,
    File,
    URL,
    URLSearchParams,
    performance,
    crypto,
    structuredClone: messaging.structuredClone,
    MessageChannel: messaging.MessageChannel,
    MessagePort: messaging.MessagePort,
    postMessage,
    close,
    importScripts,
  };
  const globalNames = Object.keys(globals);
  for (let i = 0; i < globalNames.length; i++) {
    def(global, globalNames[i], globals[globalNames[i]]);
  }

  for (const type of ['message', 'messageerror', 'error']) {
    Object.defineProperty(global, 'on' + type, {
      get() { return globalHandlers[type]; },
      set(fn) { globalHandlers[type] = typeof fn === 'function' ? fn : null; },
      enumerable: false,
      configurable: true,
    });
  }

  // ---------------------------------------------------------------- host entry points
  def(global, '__oxide_fireTimer', function (id) {
    const t = timers.get(id);
    if (!t) return;
    if (!t.repeat) timers.delete(id);
    try {
      const f = typeof t.fn === 'function' ? t.fn : new Function(String(t.fn));
      f.apply(global, t.args || []);
    } catch (e) {
      reportError(e);
    }
  });

  def(global, '__oxide_message', function (json, ports) {
    let ev;
    try {
      const res = messaging.deserialize(json, ports);
      ev = new MessageEvent('message', { data: res.value, ports: res.ports });
    } catch (_) {
      ev = new MessageEvent('messageerror', { data: null, ports: [] });
    }
    ev.isTrusted = true;
    dispatchGlobalEvent(ev);
  });

  def(global, '__oxide_portMessage', function (portId, json, ports) {
    messaging.deliverPortMessage(portId, json, ports);
  });

  def(global, '__oxide_error', function (message, filename, lineno, colno) {
    const ev = new ErrorEvent('error', {
      cancelable: true,
      message: message === undefined || message === null ? '' : String(message),
      filename: filename === undefined || filename === null ? '' : String(filename),
      lineno: lineno ? Number(lineno) : 0,
      colno: colno ? Number(colno) : 0,
      error: null,
    });
    ev.isTrusted = true;
    return dispatchGlobalEvent(ev);
  });

  // Set prototype last so global inherits EventTarget methods cleanly.
  Object.setPrototypeOf(global, DedicatedWorkerGlobalScope.prototype);
})(globalThis);
