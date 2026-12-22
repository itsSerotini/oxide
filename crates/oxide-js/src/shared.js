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

  Object.defineProperty(global, '__oxide_shared', { value: { URL, URLSearchParams, TextDecoder, SubtleCrypto }, configurable: true });
})(globalThis);
