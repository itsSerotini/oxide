// Dedicated Web Worker global environment built on the native `__oxide` host bridge.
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
      def(this, '_threw', false);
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

  class ProgressEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      this.lengthComputable = !!init.lengthComputable;
      this.loaded = Number(init.loaded) || 0;
      this.total = Number(init.total) || 0;
    }
  }
  class PromiseRejectionEvent extends Event {
    constructor(type, init = {}) { super(type, init); this.promise = init.promise; this.reason = init.reason; }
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
      const signal = opts && typeof opts === 'object' ? opts.signal : undefined;
      if (signal && signal.aborted) return;
      const m = listenerMap(target, true);
      const list = m.get(t) || [];
      if (!list.some((l) => l.fn === fn && l.capture === capture)) {
        list.push({ fn, capture, once });
        if (signal) signal.addEventListener('abort', () => EventTarget.prototype.removeEventListener.call(target, t, fn, capture), { once: true });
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

  const UP = Symbol('parent'); // of a database request: see idb.js
  const handlerProps = new WeakMap(); // target -> Map(type -> fn) for `x.onload = …`
  // `on…` properties.
  function handlers(proto, types) {
    for (const t of types) Object.defineProperty(proto, 'on' + t, {
      get() { const m = handlerProps.get(this); return (m && m.get(t)) || null; },
      set(fn) { let m = handlerProps.get(this); if (!m) { m = new Map(); handlerProps.set(this, m); } m.set(t, typeof fn === 'function' ? fn : null); },
      configurable: true, enumerable: true,
    });
  }
  const fire = (target, ev) => { ev.isTrusted = true; return dispatch(target, ev); };

  function invoke(target, ev, phase) {
    ev.currentTarget = target;
    ev.eventPhase = phase;
    const m = listenerMap(target, false);
    const list = m && m.get(ev.type) ? m.get(ev.type).slice() : [];
    for (let i = 0; i < list.length; i++) {
      const l = list[i];
      if ((phase === 1 && !l.capture) || (phase === 3 && l.capture)) continue;
      if (l.once) EventTarget.prototype.removeEventListener.call(target, ev.type, l.fn, l.capture);
      try {
        if (typeof l.fn === 'function') l.fn.call(target, ev);
        else if (l.fn) {
          const f = l.fn.handleEvent;
          if (typeof f !== 'function') throw new TypeError("The event listener's handleEvent is not a function.");
          f.call(l.fn, ev);
        }
      } catch (e) {
        ev._threw = true;
        reportError(e);
      }
      if (ev._stopNow) return;
    }
    const handler = phase !== 1 && handlerProps.get(target)?.get(ev.type);
    if (!handler) return;
    try {
      if (handler.call(target, ev) === false) ev.preventDefault();
    } catch (e) {
      ev._threw = true;
      reportError(e);
    }
  }

  function dispatch(target, ev) {
    ev.target = target;
    const path = [];
    for (let t = target; t; t = t[UP]) path.push(t);
    for (let i = path.length - 1; i > 0 && !ev._stop; i--) invoke(path[i], ev, 1);
    if (!ev._stop) invoke(target, ev, 2);
    if (ev.bubbles) for (let i = 1; i < path.length && !ev._stop; i++) invoke(path[i], ev, 3);
    ev._stop = false;
    ev.currentTarget = null;
    ev.eventPhase = 0;
    return !ev.defaultPrevented;
  }

  const globalHandlers = { message: null, messageerror: null, error: null, unhandledrejection: null, rejectionhandled: null };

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
  function reportError(e, file, line, column) {
    const msg = fmt(e);
    if (file === undefined) {
      const at = /(?:\(|at )([^\s()]+):(\d+):(\d+)\)?/.exec((e && e.stack) || '') || [];
      [file, line, column] = [at[1] || workerHref, Number(at[2]) || 0, Number(at[3]) || 0];
    }
    if (reportingError) {
      O.log('error', 'Uncaught ' + msg + (e && e.stack ? '\n' + e.stack : ''));
      return;
    }
    reportingError = true;
    try {
      const ev = new ErrorEvent('error', {
        cancelable: true,
        message: msg,
        filename: file,
        lineno: line,
        colno: column,
        error: e,
      });
      ev.isTrusted = true;
      if (dispatchGlobalEvent(ev)) {
        // Not handled in the worker: log it and fire it at the page's Worker object.
        O.uncaught(msg, e && e.stack ? String(e.stack) : '', file, line, column);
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

  function setTimeout(fn, ms, ...args) { return addTimer(fn, ms | 0, false, args); }
  function setInterval(fn, ms, ...args) { return addTimer(fn, ms | 0, true, args); }
  function clearTimer(id) {
    const numId = Number(id);
    if (timers.delete(numId)) O.clearTimer(numId);
  }
  function queueMicrotask(fn) {
    if (typeof fn !== 'function') throw new TypeError('queueMicrotask: callback is not a function');
    Promise.resolve().then(fn);
  }

  // ---------------------------------------------------------------- location & navigator
  // Whose worker this is comes later: see `__oxide_begin`.
  let workerHref = '';
  let isModule = false;
  let locParts = [];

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
  const navigator = new WorkerNavigator();

  // ---------------------------------------------------------------- URL
  let blobUrls = 0;
  const blobStore = new Map();

  const { URL, URLSearchParams, TextDecoder, TextEncoder, SubtleCrypto, Blob, File, files } = global.__oxide_shared;
  delete global.__oxide_shared;
  URL.createObjectURL = (b) => { const u = 'blob:' + location.origin + '/' + (++blobUrls); blobStore.set(u, b); return u; };
  URL.revokeObjectURL = (u) => { blobStore.delete(String(u)); };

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

  files.pauseWith(() => new Promise((r) => setTimeout(r, 0)));
  const { FileReader, FileReaderSync } = files.readers({ EventTarget, ProgressEvent, dispatch: (t, ev) => { ev.isTrusted = true; dispatch(t, ev); }, base64: (b) => btoa(files.byteString(b)) });

  // ---------------------------------------------------------------- performance
  let workerTimeOrigin = 0;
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
    subtle: new SubtleCrypto(),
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
  class ImageData {
    constructor(a, b, c) {
      if (a instanceof Uint8ClampedArray) { this.data = a; this.width = b >>> 0; this.height = c === undefined ? a.length / 4 / this.width : c >>> 0; }
      else { this.width = a >>> 0; this.height = b >>> 0; this.data = new Uint8ClampedArray(this.width * this.height * 4); }
      if (!this.width || !this.height) throw new DOMException('The source width is 0.', 'IndexSizeError');
      this.colorSpace = 'srgb';
    }
  }
  Object.defineProperty(ImageData.prototype, Symbol.toStringTag, { value: 'ImageData', configurable: true });
  def(global, 'ImageData', ImageData);
  const messaging = global.__oxide_messaging({
    stays: () => [net.globals.Headers, net.globals.Request, net.globals.Response, net.globals.FormData, net.globals.ReadableStream, Event].filter(Boolean), ImageData,
    EventTarget,
    MessageEvent,
    dispatch,
    reportError,
    DOMException,
    files,
    setTimeout,
    TextEncoder,
    decodeUtf8: (b) => O.decodeUtf8(b),
    portSend(destPortId, json, portIds, buffers) { O.portSend(destPortId, json, portIds, buffers); },
    newPortId() { return O.newPortId(); },
  });
  delete global.__oxide_messaging;

  // ---------------------------------------------------------------- the network, and what stays
  // Shared with pages (net.js, idb.js, caches.js).
  const net = global.__oxide_net({
    O, EventTarget, Event, ProgressEvent, MessageEvent, DOMException, fire, handlers, later: (fn, ms) => addTimer(fn, ms, false, []),
    files, Blob, File, URL, URLSearchParams, TextEncoder, TextDecoder, blobStore,
    baseUrl: () => workerHref, origin: () => location.origin,
  });
  const mayStore = () => O.mayStore();
  const idb = global.__oxide_idb({ O, EventTarget, Event, DOMException, fire, handlers, messaging, UP, mayStore });
  const cacheApi = global.__oxide_caches({ O, DOMException, net, idb, TextEncoder, mayStore });
  delete global.__oxide_net;
  delete global.__oxide_caches;
  def(global, '__oxide_fetch', net.arrived);
  def(global, '__oxide_ws', net.socketEvent);
  def(global, '__oxide_idb', idb.heard);
  def(global, '__oxide_idbNext', idb.next);
  def(global, '__oxide_idbEnded', idb.ended);
  class StorageManager {
    async estimate() { if (!mayStore()) throw new TypeError('This worker may not keep anything.'); return idb.estimate(); }
    async persisted() { return mayStore(); }
  }
  Object.defineProperty(WorkerNavigator.prototype, 'storage', { value: new StorageManager(), enumerable: true, configurable: true });

  function postMessage(message, transferOrOptions) {
    if (arguments.length < 1) {
      throw new TypeError("Failed to execute 'postMessage': 1 argument required, but only 0 present.");
    }
    const transfer = messaging.transferList(transferOrOptions);
    const res = messaging.serialize(message, transfer);
    O.postToParent(res.json, res.ports, res.buffers);
  }

  function close() {
    O.close();
  }

  function importScripts(...urls) {
    if (isModule) throw new TypeError("Failed to execute 'importScripts': module workers use import.");
    for (let i = 0; i < urls.length; i++) {
      const err = O.importScript(String(urls[i]));
      if (typeof err === 'string') {
        throw new DOMException(err, 'NetworkError');
      }
    }
  }

  for (const c of [ErrorEvent, MessageEvent, WorkerLocation, WorkerNavigator]) {
    Object.defineProperty(c.prototype, Symbol.toStringTag, { value: c.name, configurable: true });
  }

  // ---------------------------------------------------------------- scopes & globals
  class WorkerGlobalScope extends EventTarget {}
  class DedicatedWorkerGlobalScope extends WorkerGlobalScope {}

  const globals = {
    ...net.globals,
    ...idb.globals,
    ...cacheApi.globals,
    indexedDB: idb.indexedDB,
    StorageManager,
    PromiseRejectionEvent,
    self: global,
    location,
    navigator,
    WorkerGlobalScope,
    DedicatedWorkerGlobalScope,
    WorkerLocation,
    WorkerNavigator,
    EventTarget,
    Event,
    MessageEvent,
    ErrorEvent,
    ProgressEvent,
    FileReader,
    FileReaderSync,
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
    SubtleCrypto,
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

  for (const type of Object.keys(globalHandlers)) {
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

  def(global, '__oxide_message', function (json, ports, buffers) {
    let ev;
    try {
      const res = messaging.deserialize(json, ports, buffers);
      ev = new MessageEvent('message', { data: res.value, ports: res.ports });
    } catch (_) {
      ev = new MessageEvent('messageerror', { data: null, ports: [] });
    }
    ev.isTrusted = true;
    dispatchGlobalEvent(ev);
  });

  def(global, '__oxide_portMessage', function (portId, json, ports, buffers) {
    messaging.deliverPortMessage(portId, json, ports, buffers);
  });

  // What the worker's own script threw, and where. (True: it has been dealt with.)
  def(global, '__oxide_uncaught', function (e, file, line, column) {
    reportError(e, String(file ?? workerHref), line, column);
    return true;
  });

  def(global, '__oxide_unhandledRejection', function (promise, reason) {
    const ev = new PromiseRejectionEvent('unhandledrejection', { promise, reason, cancelable: true });
    ev.isTrusted = true;
    if (dispatchGlobalEvent(ev)) O.log('error', 'Uncaught (in promise) ' + fmt(reason) + (reason && reason.stack ? '\n' + reason.stack : ''));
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

  // Everything above is done once, while Oxide is built, and every worker starts with what
  // it left (engine/v8/start.rs). So it can't ask the natives anything: this can. The
  // engine calls it once the worker is there, and takes it away.
  global.__oxide_begin = () => {
    const [href, name, nav, module] = O.info();
    workerHref = String(href || '');
    isModule = !!module;
    workerTimeOrigin = O.timeOrigin();
    locParts = O.urlParts(workerHref, '') || [workerHref, '', '', '', '', '', '', '', 'null'];
    let navData = {};
    try { navData = JSON.parse(nav || '{}') || {}; } catch (_) { /* an empty one */ }
    for (const [key, raw] of Object.entries(navData)) {
      // Never expose locks or serviceWorker so feature checks accurately see them absent.
      if (key === 'locks' || key === 'serviceWorker') continue;
      const value = Array.isArray(raw) ? Object.freeze(raw.slice()) : raw;
      Object.defineProperty(WorkerNavigator.prototype, key, { get() { return value; }, enumerable: true, configurable: true });
    }
    const isSecureContext = location.protocol === 'https:' || ['localhost', '127.0.0.1', '[::1]'].includes(location.hostname)
      || location.origin.startsWith('https://');
    def(global, 'name', String(name || ''));
    def(global, 'origin', location.origin);
    def(global, 'isSecureContext', isSecureContext);
    // As in pages, only where nobody can have changed the scripts on their way.
    if (isSecureContext) def(global, 'caches', cacheApi.caches);
  };
})(globalThis);
