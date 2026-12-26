'use strict';

// Web APIs that are the same in pages and workers, evaluated in both engines before their
// own preludes, which take them from here.
(function (global) {
  const O = global.__oxide;
  const accessor = (get, set) => ({ get, set, configurable: true, enumerable: true });

  class URLSearchParams {
    constructor(init = '') {
      Object.defineProperty(this, '_p', { value: [], writable: true });
      if (typeof init === 'string') {
        for (const pair of init.replace(/^\?/, '').split('&')) {
          if (!pair) continue;
          const i = pair.indexOf('=');
          const dec = (s) => { try { return decodeURIComponent(s.replace(/\+/g, ' ')); } catch (_) { return s; } };
          this._p.push(i < 0 ? [dec(pair), ''] : [dec(pair.slice(0, i)), dec(pair.slice(i + 1))]);
        }
      } else if (init && typeof init === 'object') {
        for (const [k, v] of (typeof init[Symbol.iterator] === 'function' ? init : Object.entries(init))) this._p.push([String(k), String(v)]);
      }
    }
    // Changes write through to the URL these belong to, if any.
    _changed() { if (this._url) this._url._set('search', this.toString()); }
    get size() { return this._p.length; }
    get(k) { k = String(k); const e = this._p.find((p) => p[0] === k); return e ? e[1] : null; }
    getAll(k) { k = String(k); return this._p.filter((p) => p[0] === k).map((p) => p[1]); }
    has(k, v) { k = String(k); return this._p.some((p) => p[0] === k && (v === undefined || p[1] === String(v))); }
    set(k, v) {
      k = String(k); v = String(v);
      const i = this._p.findIndex((p) => p[0] === k);
      if (i < 0) this._p.push([k, v]);
      else { this._p[i] = [k, v]; this._p = this._p.filter((p, j) => j <= i || p[0] !== k); }
      this._changed();
    }
    append(k, v) { this._p.push([String(k), String(v)]); this._changed(); }
    delete(k, v) { k = String(k); this._p = this._p.filter((p) => p[0] !== k || (v !== undefined && p[1] !== String(v))); this._changed(); }
    sort() { this._p.sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0)); this._changed(); }
    forEach(f, thisArg) { for (const [k, v] of this._p) f.call(thisArg, v, k, this); }
    entries() { return this._p.map((p) => [p[0], p[1]])[Symbol.iterator](); }
    keys() { return this._p.map((p) => p[0])[Symbol.iterator](); }
    values() { return this._p.map((p) => p[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
    toString() {
      // application/x-www-form-urlencoded: spaces become '+', and a few more characters are escaped.
      const enc = (s) => encodeURIComponent(s).replace(/%20/g, '+').replace(/[!'()~]/g, (c) => '%' + c.charCodeAt(0).toString(16).toUpperCase());
      return this._p.map(([k, v]) => enc(k) + '=' + enc(v)).join('&');
    }
  }
  class URL {
    constructor(u, base) {
      const p = O.urlParts(String(u), base === undefined ? '' : String(base));
      if (p === null) throw new TypeError(`Failed to construct 'URL': Invalid URL`);
      Object.defineProperty(this, '_u', { value: p, writable: true });
    }
    // Setters go through the URL parser; what it refuses changes nothing.
    _set(part, value) { const p = O.urlSet(this._u[0], part, String(value)); if (p !== null) this._u = p; }
    get searchParams() {
      if (!this._params) {
        Object.defineProperty(this, '_params', { value: new URLSearchParams(this.search) });
        Object.defineProperty(this._params, '_url', { value: this });
      }
      return this._params;
    }
    toString() { return this.href; }
    toJSON() { return this.href; }
    static parse(u, b) { try { return new URL(u, b); } catch (_) { return null; } }
    static canParse(u, b) { return O.urlParts(String(u), b === undefined ? '' : String(b)) !== null; }
  }
  ['href', 'protocol', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin', 'username', 'password'].forEach((k, i) => {
    Object.defineProperty(URL.prototype, k, accessor(function () { return this._u[i]; }, k === 'origin' ? undefined : function (v) {
      if (k === 'href') {
        const p = O.urlParts(String(v), '');
        if (p === null) throw new TypeError(`Failed to set the 'href' property on 'URL': Invalid URL`);
        this._u = p;
      } else this._set(k, v);
      if ((k === 'href' || k === 'search') && this._params) this._params._p = new URLSearchParams(this.search)._p;
    }));
  });

  function toBytes(v) {
    if (v instanceof Uint8Array) return v;
    if (v instanceof ArrayBuffer || (typeof SharedArrayBuffer === 'function' && v instanceof SharedArrayBuffer)) return new Uint8Array(v);
    if (ArrayBuffer.isView(v)) return new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
    return null;
  }
  class TextDecoder {
    constructor(label = 'utf-8', opts = {}) {
      const name = O.encodingName(String(label));
      if (name === null) throw new RangeError(`Failed to construct 'TextDecoder': The encoding label provided ('${label}') is invalid.`);
      Object.defineProperty(this, '_name', { value: name });
      Object.defineProperty(this, '_rest', { value: null, writable: true });
      this.fatal = !!opts.fatal; this.ignoreBOM = !!opts.ignoreBOM;
    }
    get encoding() { return this._name; }
    decode(input, opts) {
      let b = input === undefined ? new Uint8Array(0) : toBytes(input);
      if (!b) throw new TypeError('TextDecoder.decode: expected a buffer');
      const stream = !!(opts && opts.stream);
      if (this._rest || stream) {
        const joined = new Uint8Array((this._rest ? this._rest.length : 0) + b.length);
        if (this._rest) joined.set(this._rest);
        joined.set(b, joined.length - b.length);
        // A character cut off at the end of a chunk waits for the next one.
        const keep = stream ? O.incompleteTail(this._name, joined) : 0;
        this._rest = stream ? joined.slice(joined.length - keep) : null;
        b = joined.subarray(0, joined.length - keep);
      }
      const s = O.decodeText(this._name, b, this.fatal, this.ignoreBOM);
      if (s === null) throw new TypeError('The encoded data was not valid.');
      return s;
    }
  }

  class TextEncoder {
    get encoding() { return 'utf-8'; }
    encode(s = '') {
      s = String(s);
      const out = [];
      for (let i = 0; i < s.length; i++) {
        let c = s.charCodeAt(i);
        if (c >= 0xd800 && c < 0xdc00 && i + 1 < s.length) {
          const d = s.charCodeAt(i + 1);
          if (d >= 0xdc00 && d < 0xe000) { c = 0x10000 + ((c - 0xd800) << 10) + (d - 0xdc00); i++; } else c = 0xfffd;
        } else if (c >= 0xd800 && c < 0xe000) c = 0xfffd;
        if (c < 0x80) out.push(c);
        else if (c < 0x800) out.push(0xc0 | (c >> 6), 0x80 | (c & 63));
        else if (c < 0x10000) out.push(0xe0 | (c >> 12), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
        else out.push(0xf0 | (c >> 18), 0x80 | ((c >> 12) & 63), 0x80 | ((c >> 6) & 63), 0x80 | (c & 63));
      }
      return new Uint8Array(out);
    }
    encodeInto(s, dest) {
      // Only whole characters are written.
      let read = 0, written = 0;
      for (const ch of String(s)) {
        const b = this.encode(ch);
        if (written + b.length > dest.length) break;
        dest.set(b, written);
        written += b.length; read += ch.length;
      }
      return { read, written };
    }
  }
  const encoder = new TextEncoder();

  // ---- Blobs. Their contents are parts: bytes in memory, or a stretch of a file the user
  // chose, which stays on the disk until it is read. The page knows such a file by a number
  // the browser gave it, never by its path.
  const PIECE = 4 << 20; // read at a time
  const MOST = 512 << 20; // and in memory at once
  let pause = () => Promise.resolve();
  const isBlob = (v) => typeof v === 'object' && v !== null && '_parts' in v;
  const unreadable = () => new global.DOMException('The requested file could not be read.', 'NotReadableError');
  const hidden = (o, k, value) => Object.defineProperty(o, k, { value, writable: true, configurable: true });
  const partSize = (p) => (p.bytes ? p.bytes.length : p.len);
  function readPiece(p, from) {
    const b = O.readFile(p.file, p.start + from, Math.min(PIECE, p.len - from));
    if (!b) throw unreadable();
    return b;
  }
  function room(size) {
    if (size > MOST) throw unreadable();
    try { return new Uint8Array(size); } catch (_) { throw unreadable(); }
  }
  // The pieces a blob is read in, for `for of`.
  function* pieces(blob) {
    for (const p of blob._parts) {
      if (p.bytes) yield p.bytes;
      else for (let at = 0; at < p.len; at += PIECE) yield readPiece(p, at);
    }
  }
  // `step(loaded)` after each; other tasks run in between.
  async function readAll(blob, step) {
    const out = room(blob.size);
    let at = 0;
    for (const b of pieces(blob)) {
      out.set(b, at);
      at += b.length;
      if (step && step(at) === false) return null;
      if (at < blob.size) await pause();
    }
    return out;
  }
  const inMemory = (blob) => blob._parts.every((p) => p.bytes);
  const typeOf = (t) => { t = String(t ?? ''); return /[^\x20-\x7e]/.test(t) ? '' : t.toLowerCase(); };

  class Blob {
    constructor(parts = [], opts = {}) {
      if (typeof parts !== 'object' || parts === null || typeof parts[Symbol.iterator] !== 'function') throw new TypeError("Failed to construct 'Blob': The provided value cannot be converted to a sequence.");
      const list = [];
      for (const p of parts) {
        if (isBlob(p)) { for (const q of p._parts) list.push(q); continue; }
        const b = toBytes(p);
        const bytes = b ? b.slice() : encoder.encode(String(p));
        if (bytes.length) list.push({ bytes });
      }
      hidden(this, '_parts', list);
      hidden(this, '_size', list.reduce((n, p) => n + partSize(p), 0));
      hidden(this, '_type', typeOf(opts?.type));
    }
    get size() { return this._size; }
    get type() { return this._type; }
    // All of it, now.
    get _bytes() {
      if (this._parts.length === 1 && this._parts[0].bytes) return this._parts[0].bytes;
      const out = room(this._size);
      let at = 0;
      for (const b of pieces(this)) { out.set(b, at); at += b.length; }
      if (inMemory(this)) this._parts = out.length ? [{ bytes: out }] : [];
      return out;
    }
    bytes() {
      try { return inMemory(this) ? Promise.resolve(this._bytes.slice()) : readAll(this); } catch (e) { return Promise.reject(e); }
    }
    arrayBuffer() { return this.bytes().then((b) => b.buffer); }
    text() { return this.bytes().then((b) => new TextDecoder().decode(b)); }
    slice(from = 0, to = this._size, type = '') {
      const place = (n) => { n = Math.trunc(Number(n)) || 0; return n < 0 ? Math.max(this._size + n, 0) : Math.min(n, this._size); };
      from = place(from); to = Math.max(place(to), from);
      const out = new Blob([], { type });
      let at = 0;
      for (const p of this._parts) {
        const size = partSize(p), a = Math.max(from - at, 0), b = Math.min(to - at, size);
        if (a < b) out._parts.push(p.bytes ? { bytes: p.bytes.subarray(a, b) } : { file: p.file, start: p.start + a, len: b - a });
        at += size;
      }
      out._size = to - from;
      return out;
    }
    get [Symbol.toStringTag]() { return 'Blob'; }
  }
  class File extends Blob {
    constructor(parts, name, opts = {}) {
      if (arguments.length < 2) throw new TypeError(`Failed to construct 'File': 2 arguments required, but only ${arguments.length} present.`);
      super(parts, opts);
      hidden(this, '_name', String(name));
      const at = opts?.lastModified;
      hidden(this, '_modified', at === undefined ? Date.now() : Math.trunc(Number(at)) || 0);
    }
    get name() { return this._name; }
    get lastModified() { return this._modified; }
    get lastModifiedDate() { return new Date(this._modified); }
    get webkitRelativePath() { return ''; }
    get [Symbol.toStringTag]() { return 'File'; }
  }
  // Of parts as they are.
  function blobOf(parts, type) {
    const b = new Blob([], { type });
    b._parts = parts;
    b._size = parts.reduce((n, p) => n + partSize(p), 0);
    return b;
  }
  function fileOf(parts, name, type, modified) {
    const f = new File([], name, { type, lastModified: modified });
    f._parts = parts;
    f._size = parts.reduce((n, p) => n + partSize(p), 0);
    return f;
  }
  // A string with one char per byte: how binary bodies cross to Rust.
  function byteString(bytes) { let s = ''; for (let i = 0; i < bytes.length; i += 8192) s += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192)); return s; }
  // A blob on its way out: the bytes in memory as such a string, and where the files go
  // between them, as `length` or `file:start:length`.
  function wire(blob) {
    let text = '';
    const layout = [];
    for (const p of blob._parts) {
      if (p.bytes) { text += byteString(p.bytes); layout.push(String(p.bytes.length)); } else layout.push(p.file + ':' + p.start + ':' + p.len);
    }
    return { text, layout };
  }

  // The event classes are each engine's own.
  function readers({ EventTarget, ProgressEvent, dispatch, base64 }) {
    const states = new WeakMap();
    const fail = (name, message) => new global.DOMException(message, name);
    class FileReader extends EventTarget {
      constructor() { super(); states.set(this, { state: 0, result: null, error: null, run: null, on: {} }); }
      get readyState() { return states.get(this).state; }
      get result() { return states.get(this).result; }
      get error() { return states.get(this).error; }
      readAsArrayBuffer(blob) { start(this, blob, (b) => b.buffer); }
      readAsText(blob, label) { start(this, blob, (b) => { let d; try { d = new TextDecoder(label === undefined ? 'utf-8' : String(label)); } catch (_) { d = new TextDecoder(); } return d.decode(b); }); }
      readAsDataURL(blob) { start(this, blob, (b) => 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + base64(b)); }
      readAsBinaryString(blob) { start(this, blob, byteString); }
      abort() {
        const s = states.get(this);
        if (s.state !== 1) { s.result = null; return; }
        s.run = null; s.state = 2; s.result = null; s.error = fail('AbortError', 'The operation was aborted.');
        tell(this, 'abort'); if (s.state !== 1) tell(this, 'loadend');
      }
      get [Symbol.toStringTag]() { return 'FileReader'; }
    }
    function tell(reader, type, loaded = 0, total = 0) { dispatch(reader, new ProgressEvent(type, { loaded, total, lengthComputable: total > 0 })); }
    function start(reader, blob, form) {
      if (!isBlob(blob)) throw new TypeError("parameter 1 is not of type 'Blob'.");
      const s = states.get(reader);
      if (s.state === 1) throw fail('InvalidStateError', 'The object is already busy reading Blobs.');
      const run = {}, total = blob.size;
      const on = () => s.run === run;
      Object.assign(s, { state: 1, result: null, error: null, run });
      let told = 0;
      pause().then(() => {
        if (on()) tell(reader, 'loadstart', 0, total);
        return on() ? readAll(blob, (at) => {
          if (on() && at < total && Date.now() - told > 50) { told = Date.now(); tell(reader, 'progress', at, total); }
          return on();
        }).then((b) => on() ? form(b) : null) : null;
      }).then((result) => {
        if (!on()) return;
        Object.assign(s, { state: 2, result, run: null });
        if (total) tell(reader, 'progress', total, total);
        tell(reader, 'load', total, total);
        if (s.state !== 1) tell(reader, 'loadend', total, total);
      }, () => {
        if (!on()) return;
        Object.assign(s, { state: 2, error: unreadable(), run: null });
        tell(reader, 'error'); if (s.state !== 1) tell(reader, 'loadend');
      });
    }
    ['EMPTY', 'LOADING', 'DONE'].forEach((k, v) => { for (const o of [FileReader, FileReader.prototype]) Object.defineProperty(o, k, { value: v, enumerable: true }); });
    for (const type of ['loadstart', 'progress', 'load', 'abort', 'error', 'loadend']) {
      Object.defineProperty(FileReader.prototype, 'on' + type, {
        get() { const h = states.get(this).on[type]; return h ? h.fn : null; },
        set(fn) {
          const on = states.get(this).on;
          if (typeof fn !== 'function') { if (on[type]) on[type].fn = null; return; }
          if (on[type]) { on[type].fn = fn; return; }
          const h = (on[type] = { fn });
          this.addEventListener(type, (e) => (h.fn ? h.fn.call(this, e) : undefined));
        },
        configurable: true, enumerable: true,
      });
    }
    // For workers, which may wait.
    class FileReaderSync {
      readAsArrayBuffer(blob) { return blob._bytes.slice().buffer; }
      readAsText(blob, label) { return new TextDecoder(label === undefined ? 'utf-8' : String(label)).decode(blob._bytes); }
      readAsDataURL(blob) { return 'data:' + (blob.type || 'application/octet-stream') + ';base64,' + base64(blob._bytes); }
      readAsBinaryString(blob) { return byteString(blob._bytes); }
    }
    return { FileReader, FileReaderSync };
  }
  const files = { isBlob, pieces, blobOf, fileOf, byteString, wire, toBytes, readers, pauseWith: (f) => { pause = f; } };

  // Only digests: the rest of Web Crypto isn't there to be found.
  class SubtleCrypto {
    digest(algorithm, data) {
      const name = String((algorithm && algorithm.name) ?? algorithm).toUpperCase();
      const bytes = toBytes(data);
      if (!bytes) return Promise.reject(new TypeError('parameter 2 is not a buffer'));
      const out = O.digest(name, bytes);
      if (out === null) return Promise.reject(new global.DOMException('Unrecognized name.', 'NotSupportedError'));
      return Promise.resolve(out.buffer);
    }
  }

  Object.defineProperty(global, '__oxide_shared', { value: { URL, URLSearchParams, TextDecoder, TextEncoder, SubtleCrypto, Blob, File, files }, configurable: true });
})(globalThis);
