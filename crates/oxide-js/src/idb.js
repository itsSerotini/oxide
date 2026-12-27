'use strict';

// IndexedDB, for pages and workers. The browser runs the transactions (`sitedata`); this has
// the objects scripts see, and decides when a transaction may be used and when it has all
// it will do. What the two say to each other is in idb.rs.
//
// Answers are put on a list, and the host takes one event at a time off it (`next`), with the
// promise jobs of its listeners after it: only then a transaction stops being active.
globalThis.__oxide_idb = function (env) {
  const { O, EventTarget, Event, DOMException, fire, handlers, messaging, UP } = env;
  const fail = (name, message) => new DOMException(message, name);
  const hide = (o, k, value) => Object.defineProperty(o, k, { value, writable: true, configurable: true });
  const own = (o, k) => Object.prototype.hasOwnProperty.call(o, k);

  // ---------------------------------------------------------------- keys
  const NUMBER = 0x10, DATE = 0x20, TEXT = 0x30, BINARY = 0x40, ARRAY = 0x50;
  // Bytes (or units) one after the other. (A list would do, but a page can change what lists
  // do with what is put in them.)
  class Out {
    constructor(C = Uint8Array) { this.all = new C(32); this.length = 0; }
    push(x, y, z) {
      if (this.length + 3 > this.all.length) { const more = new this.all.constructor(this.length * 2); more.set(this.all); this.all = more; }
      this.all[this.length++] = x;
      if (y !== undefined) this.all[this.length++] = y;
      if (z !== undefined) this.all[this.length++] = z;
    }
    done() { return this.all.slice(0, this.length); }
  }
  const scratch = new DataView(new ArrayBuffer(8));
  function putNumber(out, kind, n) {
    scratch.setFloat64(0, n === 0 ? 0 : n);
    const below = scratch.getUint8(0) & 0x80;
    out.push(kind);
    for (let i = 0; i < 8; i++) { const b = scratch.getUint8(i); out.push(below ? b ^ 0xff : i ? b : b ^ 0x80); }
  }
  function putUnit(out, x) {
    if (x <= 0x7e) out.push(x + 1);
    else if (x <= 0x407e) out.push(0x80 | ((x - 0x7f) >> 8), (x - 0x7f) & 0xff);
    else out.push(0xc0 | (x >> 10), (x >> 2) & 0xff, (x << 6) & 0xff);
  }
  function putText(out, s) {
    out.push(TEXT);
    for (let i = 0; i < s.length; i++) putUnit(out, s.charCodeAt(i));
    out.push(0);
  }
  function putBinary(out, bytes) {
    out.push(BINARY);
    for (let i = 0; i < bytes.length; i++) putUnit(out, bytes[i]);
    out.push(0);
  }
  const bufferLength = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
  function bytesOf(v) {
    if (ArrayBuffer.isView(v)) return v.buffer.detached ? null : new Uint8Array(v.buffer, v.byteOffset, v.byteLength);
    try { bufferLength.call(v); } catch (_) { return undefined; }
    return v.detached ? null : new Uint8Array(v);
  }
  // Writes a value as a key; false if it isn't one.
  function putKey(out, v, within) {
    if (typeof v === 'number') { if (v !== v) return false; putNumber(out, NUMBER, v); return true; }
    if (typeof v === 'string') { putText(out, v); return true; }
    if (typeof v !== 'object' || v === null) return false;
    if (v instanceof Date || Object.prototype.toString.call(v) === '[object Date]') {
      const n = Date.prototype.getTime.call(v);
      if (n !== n) return false;
      putNumber(out, DATE, n);
      return true;
    }
    if (Array.isArray(v)) {
      if (within.includes(v)) return false;
      within = [...within, v];
      out.push(ARRAY);
      const n = v.length;
      for (let i = 0; i < n; i++) if (!own(v, i) || !putKey(out, v[i], within)) return false;
      out.push(0);
      return true;
    }
    const bytes = bytesOf(v);
    if (!bytes) return false;
    putBinary(out, bytes);
    return true;
  }
  function toKey(v) {
    const out = new Out();
    if (!putKey(out, v, [])) throw fail('DataError', 'The parameter is not a valid key.');
    return out.done();
  }
  function fromKey(bytes) {
    let at = 0;
    const unit = () => {
      const c = bytes[at++];
      if (c < 0x80) return c - 1;
      if (c < 0xc0) return (((c & 0x3f) << 8) | bytes[at++]) + 0x7f;
      const x = ((c & 0x3f) << 10) | (bytes[at] << 2) | (bytes[at + 1] >> 6);
      at += 2;
      return x;
    };
    const units = (C) => { const l = new Out(C); while (bytes[at] !== 0) l.push(unit()); at++; return l.done(); };
    const one = () => {
      const kind = bytes[at++];
      if (kind === NUMBER || kind === DATE) {
        const below = !(bytes[at] & 0x80);
        for (let i = 0; i < 8; i++) { const b = bytes[at++]; scratch.setUint8(i, below ? b ^ 0xff : i ? b : b ^ 0x80); }
        const n = scratch.getFloat64(0);
        return kind === DATE ? new Date(n) : n;
      }
      if (kind === TEXT) { const l = units(Uint16Array); let s = ''; for (let i = 0; i < l.length; i += 8192) s += String.fromCharCode.apply(null, l.subarray(i, i + 8192)); return s; }
      if (kind === BINARY) return units(Uint8Array).buffer;
      const list = [];
      for (let i = 0; bytes[at] !== 0; i++) Object.defineProperty(list, i, { value: one(), writable: true, enumerable: true, configurable: true });
      at++;
      return list;
    };
    return one();
  }
  function compare(a, b) {
    const n = Math.min(a.length, b.length);
    for (let i = 0; i < n; i++) if (a[i] !== b[i]) return a[i] < b[i] ? -1 : 1;
    return a.length === b.length ? 0 : a.length < b.length ? -1 : 1;
  }

  // ---------------------------------------------------------------- key paths
  const NAME = /^[\p{ID_Start}$_][\p{ID_Continue}$\u200c\u200d]*$/u;
  const isPath = (p) => p === '' || p.split('.').every((n) => NAME.test(n));
  // What a page gives as a key path: a string, or a list of them.
  function toPath(p) {
    if (p === undefined || p === null) return null;
    if (typeof p === 'object' && typeof p[Symbol.iterator] === 'function') {
      const list = Array.from(p, String);
      if (!list.length || !list.every(isPath)) throw fail('SyntaxError', 'The keyPath argument contains an invalid key path.');
      return list;
    }
    p = String(p);
    if (!isPath(p)) throw fail('SyntaxError', 'The keyPath argument contains an invalid key path.');
    return p;
  }
  // Key paths are followed in what `serialize` has made of the value, which is the clone.
  const real = (c, node) => (node !== null && typeof node === 'object' && node.$ === 'r' ? c.nodes.get(node.i) : node);
  function follow(c, path) {
    let node = c.tree;
    if (path !== '') for (const name of path.split('.')) {
      node = real(c, node);
      let next;
      if (typeof node === 'string') next = name === 'length' ? node.length : undefined;
      else if (node !== null && typeof node === 'object') switch (node.$) {
        case 'o': next = own(node.v, name) ? node.v[name] : undefined; break;
        case 'a': next = name === 'length' ? node.len : own(node.v, name) ? node.v[name] : undefined; break;
        case 'St': next = name === 'length' ? node.v.length : undefined; break;
        case 'Fi': if (name === 'name') next = node.name; else if (name === 'lastModified') next = node.lm;
        // falls through
        case 'Bl': if (name === 'size') next = node.size; else if (name === 'type') next = node.type; break;
        default:
      }
      if (next === undefined || (next !== null && next.$ === 'u')) return undefined;
      node = next;
    }
    return real(c, node);
  }
  function putNode(c, out, node, within) {
    node = real(c, node);
    if (typeof node === 'number' || typeof node === 'string') return putKey(out, node, within);
    if (node === null || typeof node !== 'object') return false;
    switch (node.$) {
      case 'n': return node.v !== 'NaN' && putKey(out, Number(node.v), within);
      case 'D': if (node.v === null) return false; putNumber(out, DATE, node.v); return true;
      case 'AB': putBinary(out, new Uint8Array(c.buffers[node.i])); return true;
      case 'TA': {
        const all = c.buffers[real(c, node.buf).i], size = node.t === 'DataView' ? 1 : globalThis[node.t].BYTES_PER_ELEMENT;
        putBinary(out, new Uint8Array(all, node.off, node.len * size));
        return true;
      }
      case 'a': {
        if (within.includes(node)) return false;
        within = [...within, node];
        out.push(ARRAY);
        for (let i = 0; i < node.len; i++) if (!own(node.v, i) || !putNode(c, out, node.v[i], within)) return false;
        out.push(0);
        return true;
      }
      default: return false;
    }
  }
  // The key at a path: `undefined` if there is nothing, `null` if that is no key. `made` is
  // the path of the key the store will make up; `hole` is where that goes.
  function keyAt(c, path, made) {
    const out = new Out();
    let hole = -1;
    const one = (p) => {
      if (made !== null && p === made) { hole = out.length; return true; }
      const node = follow(c, p);
      return node === undefined ? undefined : putNode(c, out, node, []);
    };
    if (typeof path === 'string') {
      const ok = one(path);
      if (!ok) return ok === undefined ? undefined : null;
    } else {
      out.push(ARRAY);
      for (const p of path) { const ok = one(p); if (!ok) return ok === undefined ? undefined : null; }
      out.push(0);
    }
    return { key: out.done(), hole };
  }
  // The keys an index has for a record.
  function indexKeys(c, index, made) {
    if (index.multi) {
      const node = made === index.keyPath ? undefined : follow(c, index.keyPath);
      if (node !== undefined && node !== null && node.$ === 'a') {
        const all = [];
        for (const v of Object.values(node.v)) {
          const out = new Out();
          if (!putNode(c, out, v, [node])) continue;
          const key = out.done();
          if (!all.some((k) => compare(k.key, key) === 0)) all.push({ key, hole: -1 });
        }
        return all;
      }
    }
    const k = keyAt(c, index.keyPath, made);
    return k ? [k] : [];
  }
  // Whether the store's key can be put where its path says.
  function hasRoom(c, path) {
    let node = real(c, c.tree);
    const names = path.split('.');
    for (let i = 0; ; i++) {
      if (node === null || typeof node !== 'object' || (node.$ !== 'o' && node.$ !== 'a')) return false;
      if (i === names.length - 1) return true;
      if (!own(node.v, names[i])) return true;
      node = real(c, node.v[names[i]]);
    }
  }
  // A record's value. A key the store has made up isn't in what is kept, and goes in now.
  function valueOf(store, record) {
    const v = messaging.unpack(record.value);
    if (!store.auto || typeof store.keyPath !== 'string') return v;
    const names = store.keyPath.split('.'), last = names.pop();
    const define = (o, k, value) => Object.defineProperty(o, k, { value, writable: true, enumerable: true, configurable: true });
    let o = v;
    for (const n of names) { if (!own(o, n)) define(o, n, {}); o = o[n]; }
    // (One that is there and says `undefined` is none, as for the store.)
    if (o !== null && typeof o === 'object' && (!own(o, last) || o[last] === undefined)) define(o, last, fromKey(record.primary));
    return v;
  }

  // ---------------------------------------------------------------- lists of names
  let making = false;
  const make = (C, ...args) => { making = true; try { return new C(...args); } finally { making = false; } };
  const mayBeMade = () => { if (!making) throw new TypeError('Illegal constructor'); making = false; };
  class DOMStringList {
    constructor(names) {
      mayBeMade();
      hide(this, '_l', names);
      names.forEach((n, i) => Object.defineProperty(this, i, { value: n, enumerable: true, configurable: true }));
    }
    get length() { return this._l.length; }
    item(i) { return this._l[i >>> 0] ?? null; }
    contains(s) { return this._l.includes(String(s)); }
    [Symbol.iterator]() { return this._l[Symbol.iterator](); }
  }
  const nameList = (names) => make(DOMStringList, [...names].sort());

  // ---------------------------------------------------------------- key ranges
  class IDBKeyRange {
    constructor(lo, hi, lowerOpen, upperOpen) {
      mayBeMade();
      hide(this, '_r', { lo, hi, lowerOpen, upperOpen, lower: undefined, upper: undefined });
    }
    get lower() { const r = this._r; if (r.lo && r.lower === undefined) r.lower = fromKey(r.lo); return r.lower; }
    get upper() { const r = this._r; if (r.hi && r.upper === undefined) r.upper = fromKey(r.hi); return r.upper; }
    get lowerOpen() { return this._r.lowerOpen; }
    get upperOpen() { return this._r.upperOpen; }
    includes(key) {
      if (!arguments.length) throw new TypeError("Failed to execute 'includes' on 'IDBKeyRange': 1 argument required, but only 0 present.");
      const k = toKey(key), { lo, hi, lowerOpen, upperOpen } = this._r;
      const a = lo ? compare(k, lo) : 1, b = hi ? compare(k, hi) : -1;
      return (a > 0 || (a === 0 && !lowerOpen)) && (b < 0 || (b === 0 && !upperOpen));
    }
    static only(v) { need(arguments, 1); const k = toKey(v); return make(IDBKeyRange, k, k, false, false); }
    static lowerBound(v, open = false) { need(arguments, 1); return make(IDBKeyRange, toKey(v), null, !!open, true); }
    static upperBound(v, open = false) { need(arguments, 1); return make(IDBKeyRange, null, toKey(v), true, !!open); }
    static bound(a, b, lowerOpen = false, upperOpen = false) {
      need(arguments, 2);
      const lo = toKey(a), hi = toKey(b), c = compare(lo, hi);
      if (c > 0) throw fail('DataError', 'The lower key is greater than the upper key.');
      if (c === 0 && (lowerOpen || upperOpen)) throw fail('DataError', 'The lower key and upper key are equal and one of the bounds is open.');
      return make(IDBKeyRange, lo, hi, !!lowerOpen, !!upperOpen);
    }
  }
  function need(args, n) { if (args.length < n) throw new TypeError(`${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present.`); }
  const ALL = { lo: null, hi: null, lowerOpen: false, upperOpen: false };
  function toRange(v, must) {
    if (v instanceof IDBKeyRange) return v._r;
    if (v === undefined || v === null) {
      if (must) throw fail('DataError', 'No key or key range specified.');
      return ALL;
    }
    const k = toKey(v);
    return { lo: k, hi: k, lowerOpen: false, upperOpen: false };
  }
  function toCount(v, most, what) {
    if (v === undefined) return undefined;
    const n = Number(v);
    if (!Number.isFinite(n) || Math.trunc(n) < 0 || Math.trunc(n) > most) throw new TypeError(`Value is outside the '${what}' value range.`);
    return Math.trunc(n);
  }

  // ---------------------------------------------------------------- what the browser says
  let lastId = 0;
  const newId = () => ++lastId;
  const calls = new Map(); // number of a request -> what hears of it
  const conns = new Map(); // number of a connection -> what hears of it
  const txs = new Map(); // number of a transaction -> what hears of it
  const due = []; // events
  let current = null; // the transaction whose event was the last
  function soon(f) { due.push(f); O.idbWake(); }
  function heard(kind, id, a, b, c) {
    if (kind === 'done') { const f = calls.get(id); calls.delete(id); f?.(a, b, c); return; }
    if (kind === 'ended') { const t = txs.get(id); txs.delete(id); t?.(a === null ? null : fail(a, b)); return; }
    if (kind === 'versionchange' || kind === 'closed') { conns.get(id)?.(kind, a, b); return; }
    calls.get(id)?.(kind, a, b, c);
  }
  // Fires the next event, if there is one. The host calls this until there is none, with the
  // promise jobs in between.
  function next() {
    if (current) { const t = current; current = null; settle(t); }
    const f = due.shift();
    if (!f) return false;
    f();
    return true;
  }
  // Transactions made in the task that has just ended, promise jobs included, and the one
  // whose event it was: the next event may come after other tasks.
  let fresh = [], firing = false;
  function ended() {
    // (A script that a listener adds to the page has a checkpoint of its own.)
    if (firing) return;
    for (const t of fresh.splice(0)) settle(t);
    if (current) { const t = current; current = null; settle(t); }
  }
  function fireIn(t, target, ev) {
    current = t;
    firing = true;
    try { return fire(target, ev); } finally { firing = false; O.idbFresh(); }
  }

  // ---------------------------------------------------------------- transactions
  // Bytes on their way to the browser before others wait here.
  const WINDOW = 4 << 20;
  function newTransaction(db, id, mode, durability, names) {
    return { id, db, mode, durability, names, object: null, handles: new Map(), state: 'active', entries: [], held: [], flying: 0, filling: false, kicked: false, error: null, over: null, open: null, was: null, nextId: 0 };
  }
  function settle(t) {
    if (t.state === 'active') t.state = 'inactive';
    if ((t.state === 'inactive' || t.state === 'committing') && !t.entries.length && !t.held.length && !t.flying && !t.filling && !t.sent) {
      t.state = 'committing';
      t.sent = true;
      O.idbCommit(t.id);
    }
  }
  // Has the browser do something, after what it was asked before.
  function submit(t, size, f) {
    if (t.filling || t.held.length || t.flying > WINDOW) t.held.push({ size, f });
    else { t.flying += size; f(); }
  }
  function goOn(t, size) {
    t.flying -= size;
    while (t.held.length && !t.filling && t.flying <= WINDOW) { const h = t.held.shift(); t.flying += h.size; h.f(); }
  }
  // Something without an event. What can go wrong with it ends the transaction.
  function quietly(t, size, send, then) {
    submit(t, size + 64, () => {
      const id = newId();
      calls.set(id, (ok, r, more) => {
        if (t.state === 'finished') return;
        if (!ok) { abort(t, fail(r, more)); return; }
        then?.(r, more);
        goOn(t, size + 64);
        if (t.state !== 'active') settle(t);
      });
      send(id);
    });
  }
  // A request: `convert` makes its result of the answer.
  function place(t, request, size, send, convert) {
    const q = request._q;
    const e = { request, id: 0, ready: false, error: null, answer: undefined, convert };
    q.done = false;
    t.entries.push(e);
    if (send) submit(t, size + 64, () => {
      const id = newId();
      calls.set(id, (ok, r, more) => {
        if (t.state === 'finished') return;
        if (ok) e.answer = [r, more]; else e.error = fail(r, more);
        // (There may be more to come before it is complete.)
        if (ok && e.again && e.again(r, more)) return;
        ready(t, e);
        goOn(t, size + 64);
      });
      e.id = id;
      send(id);
    });
    return e;
  }
  function ready(t, e) {
    e.ready = true;
    kick(t);
  }
  // Has the first request hear, once, if its answer is there.
  function kick(t) {
    if (t.kicked || !t.entries.length || !t.entries[0].ready) return;
    t.kicked = true;
    soon(() => { t.kicked = false; deliver(t); });
  }
  function deliver(t) {
    // (What was asked of a transaction that is over hears so: see `over`.)
    if (t.state === 'finished' || !t.entries.length) return;
    const e = t.entries.shift();
    const { request } = e, q = request._q;
    q.done = true;
    let result;
    if (!e.error) try { result = e.convert ? e.convert(...e.answer) : undefined; } catch (x) { e.error = x instanceof DOMException ? x : fail('DataError', 'The value could not be read.'); }
    q.error = e.error;
    q.result = e.error ? undefined : result;
    if (t.state === 'inactive') t.state = 'active';
    const ev = e.error ? new Event('error', { bubbles: true, cancelable: true }) : new Event('success');
    const passed = fireIn(t, request, ev);
    if (t.state !== 'finished') {
      // (After `commit()` it no longer matters.)
      if (ev._threw && t.state !== 'committing') abort(t, fail('AbortError', 'An event handler threw an exception.'));
      else if (e.error && passed) abort(t, e.error);
    }
    kick(t);
  }
  // Ends a transaction with what it did undone. `told`: the browser has ended it.
  function abort(t, error, told) {
    if (t.state === 'finished') return;
    t.state = 'finished';
    t.error = error;
    t.held = [];
    if (t.was) revert(t);
    if (!told) O.idbAbort(t.id);
  }
  function over(t, error) {
    if (error) abort(t, error, true);
    if (t.state !== 'finished') {
      t.state = 'finished';
      soon(() => { closeUpgrade(t); fire(t.object, new Event('complete')); if (t.open) t.open._q.tx = null; });
      return;
    }
    const gone = fail('AbortError', 'The transaction was aborted, so the request cannot be fulfilled.');
    for (const e of t.entries) { e.error = gone; e.ready = true; }
    for (let i = t.entries.length; i > 0; i--) soon(() => deliverOne(t));
    soon(() => {
      closeUpgrade(t);
      fire(t.object, new Event('abort', { bubbles: true }));
      if (t.open) openFailed(t.open, gone);
    });
  }
  function deliverOne(t) {
    const e = t.entries.shift(), q = e.request._q;
    Object.assign(q, { done: true, result: undefined, error: e.error });
    fire(e.request, new Event('error', { bubbles: true, cancelable: true }));
  }
  function closeUpgrade(t) { const d = t.db._d; if (d.upgrade === t) d.upgrade = null; }

  // Of an upgrade: what stores and indexes were like.
  function revert(t) {
    const d = t.db._d;
    d.version = t.was.version;
    for (const s of new Set([...d.stores.values(), ...t.was.stores.map((x) => x.store), ...t.made])) {
      const old = t.was.stores.find((x) => x.store === s);
      s.deleted = !old;
      if (old) s.name = old.name;
      for (const i of new Set([...s.indexes.values(), ...(old ? old.indexes.map((x) => x.index) : []), ...s.made])) {
        const was = old && old.indexes.find((x) => x.index === i);
        i.deleted = !was;
        if (was) i.name = was.name;
      }
      s.indexes = new Map(old ? old.indexes.map((x) => [x.name, x.index]) : []);
    }
    d.stores = new Map(t.was.stores.map((x) => [x.name, x.store]));
    t.names = [...d.stores.keys()];
    t.list = null;
  }

  // ---------------------------------------------------------------- requests
  class IDBRequest extends EventTarget {
    constructor(source, tx) {
      mayBeMade();
      super();
      hide(this, '_q', { source, tx, done: false, result: undefined, error: null });
      if (tx) hide(this, UP, tx.object);
    }
    get result() { if (!this._q.done) throw fail('InvalidStateError', 'The request has not finished.'); return this._q.result; }
    get error() { if (!this._q.done) throw fail('InvalidStateError', 'The request has not finished.'); return this._q.error; }
    get source() { return this._q.source; }
    get transaction() { const { tx } = this._q; return tx ? tx.object : null; }
    get readyState() { return this._q.done ? 'done' : 'pending'; }
  }
  handlers(IDBRequest.prototype, ['success', 'error']);
  class IDBOpenDBRequest extends IDBRequest {}
  handlers(IDBOpenDBRequest.prototype, ['blocked', 'upgradeneeded']);
  class IDBVersionChangeEvent extends Event {
    constructor(type, init = {}) {
      super(type, init);
      hide(this, '_v', [Number(init?.oldVersion ?? 0), init?.newVersion === undefined || init.newVersion === null ? null : Number(init.newVersion)]);
    }
    get oldVersion() { return this._v[0]; }
    get newVersion() { return this._v[1]; }
  }

  // ---------------------------------------------------------------- the factory
  function openFailed(request, error) {
    Object.assign(request._q, { done: true, result: undefined, error, tx: null });
    fire(request, new Event('error', { bubbles: true, cancelable: true }));
  }
  const storesOf = (list) => new Map(list.map(([id, name, keyPath, auto, indexes]) => [JSON.parse(name), {
    id, name: JSON.parse(name), keyPath: JSON.parse(keyPath), auto, deleted: false, made: [], fresh: false,
    indexes: new Map(indexes.map(([n, iname, path, unique, multi]) => [JSON.parse(iname), { id: n, name: JSON.parse(iname), keyPath: JSON.parse(path), unique, multi, deleted: false }])),
  }]));
  const allowed = () => { if (!env.mayStore()) throw fail('SecurityError', 'Access to IndexedDB is denied in this context.'); };
  class IDBFactory {
    constructor() { mayBeMade(); }
    open(name, version) {
      need(arguments, 1);
      name = String(name);
      if (version !== undefined) {
        version = toCount(version, Number.MAX_SAFE_INTEGER, 'unsigned long long');
        if (version === 0) throw new TypeError("Failed to execute 'open' on 'IDBFactory': The version provided must not be 0.");
      }
      allowed();
      const request = make(IDBOpenDBRequest, null, null), id = newId();
      let db = null;
      calls.set(id, (kind, a, b, c) => {
        if (kind === 'blocked') { soon(() => fire(request, new IDBVersionChangeEvent('blocked', { oldVersion: a, newVersion: b }))); return; }
        if (kind === 'upgrade') { db = connected(id, name, storesOf(b), c); upgrade(request, db, id, a, c); return; }
        calls.delete(id);
        if (kind === 'opened') {
          if (!db) db = connected(id, name, storesOf(b), a);
          soon(() => {
            const { _d: d } = db;
            if (d.closing) { openFailed(request, fail('AbortError', 'The connection was closed.')); return; }
            Object.assign(request._q, { done: true, result: db, error: null, tx: null });
            fire(request, new Event('success'));
          });
        } else soon(() => openFailed(request, fail(a, b)));
      });
      O.idbOpen(id, 0, JSON.stringify(name), version ?? -1);
      return request;
    }
    deleteDatabase(name) {
      need(arguments, 1);
      name = String(name);
      allowed();
      const request = make(IDBOpenDBRequest, null, null), id = newId();
      calls.set(id, (kind, a, b) => {
        if (kind === 'blocked') { soon(() => fire(request, new IDBVersionChangeEvent('blocked', { oldVersion: a, newVersion: null }))); return; }
        calls.delete(id);
        if (kind === 'failed') { soon(() => openFailed(request, fail(a, b))); return; }
        soon(() => {
          Object.assign(request._q, { done: true, result: undefined, error: null });
          fire(request, new IDBVersionChangeEvent('success', { oldVersion: a, newVersion: null }));
        });
      });
      O.idbDelete(id, JSON.stringify(name));
      return request;
    }
    databases() {
      return new Promise((resolve, reject) => {
        allowed();
        const id = newId();
        calls.set(id, (kind, a, b) => {
          calls.delete(id);
          if (kind === 'failed') reject(fail(a, b)); else resolve(a.map(([name, version]) => ({ name: JSON.parse(name), version })));
        });
        O.idbList(id);
      });
    }
    cmp(a, b) { need(arguments, 2); return compare(toKey(a), toKey(b)); }
  }
  function connected(id, name, stores, version) {
    const db = make(IDBDatabase, { id, name, stores, version, closing: false, upgrade: null });
    conns.set(id, (kind, a, b) => {
      if (kind === 'closed') {
        conns.delete(id);
        db._d.closing = true;
        soon(() => fire(db, new Event('close')));
      } else soon(() => {
        if (!db._d.closing) fire(db, new IDBVersionChangeEvent('versionchange', { oldVersion: a, newVersion: b }));
        O.idbHeard(id);
      });
    });
    return db;
  }
  function upgrade(request, db, id, old, version) {
    const d = db._d;
    const t = newTransaction(db, id, 'versionchange', 'default', [...d.stores.keys()]);
    t.made = [];
    t.was = {
      version: old,
      stores: [...d.stores].map(([name, store]) => ({ name, store, indexes: [...store.indexes].map(([n, index]) => ({ name: n, index })) })),
    };
    t.nextId = Math.max(0, ...[...d.stores.values()].flatMap((s) => [s.id, ...[...s.indexes.values()].map((i) => i.id)])) + 1;
    t.object = make(IDBTransaction, t);
    t.open = request;
    t.state = 'inactive';
    d.upgrade = t;
    txs.set(id, (error) => over(t, error));
    soon(() => {
      if (t.state === 'finished') return;
      Object.assign(request._q, { done: true, result: db, error: null, tx: t });
      t.state = 'active';
      const ev = new IDBVersionChangeEvent('upgradeneeded', { oldVersion: old, newVersion: version });
      fireIn(t, request, ev);
      if (ev._threw) abort(t, fail('AbortError', 'An event handler threw an exception.'));
      request._q.done = true;
    });
  }

  // ---------------------------------------------------------------- databases
  class IDBDatabase extends EventTarget {
    constructor(d) { mayBeMade(); super(); hide(this, '_d', d); }
    get name() { return this._d.name; }
    get version() { return this._d.version; }
    get objectStoreNames() { return nameList(this._d.stores.keys()); }
    close() {
      const d = this._d;
      if (d.closing) return;
      d.closing = true;
      conns.delete(d.id);
      O.idbClose(d.id);
    }
    createObjectStore(name, options) {
      need(arguments, 1);
      name = String(name);
      const keyPath = options?.keyPath === undefined || options.keyPath === null ? null : typeof options.keyPath === 'object' && typeof options.keyPath[Symbol.iterator] === 'function' ? Array.from(options.keyPath, String) : String(options.keyPath);
      const auto = !!options?.autoIncrement;
      const d = this._d, t = upgrading(d);
      const path = toPath(keyPath);
      if (d.stores.has(name)) throw fail('ConstraintError', 'An object store with the specified name already exists.');
      if (auto && (path === '' || Array.isArray(path))) throw fail('InvalidAccessError', 'The autoIncrement option was set but the keyPath option was empty or an array.');
      const store = { id: t.nextId++, name, keyPath: path, auto, deleted: false, made: [], indexes: new Map(), fresh: true };
      t.made.push(store);
      d.stores.set(name, store);
      namesChanged(t);
      quietly(t, name.length, (id) => O.idbCreateStore(t.id, id, store.id, JSON.stringify(name), JSON.stringify(path), auto));
      return storeHandle(t, store);
    }
    deleteObjectStore(name) {
      need(arguments, 1);
      name = String(name);
      const d = this._d, t = upgrading(d), store = d.stores.get(name);
      if (!store) throw fail('NotFoundError', 'The specified object store was not found.');
      store.deleted = true;
      for (const i of store.indexes.values()) i.deleted = true;
      store.kept = store.indexes;
      store.indexes = new Map();
      d.stores.delete(name);
      namesChanged(t);
      quietly(t, 0, (id) => O.idbDeleteStore(t.id, id, store.id));
    }
    transaction(names, mode = 'readonly', options = {}) {
      need(arguments, 1);
      const list = typeof names === 'object' && names !== null && typeof names[Symbol.iterator] === 'function' ? Array.from(names, String) : [String(names)];
      mode = String(mode);
      if (mode !== 'readonly' && mode !== 'readwrite' && mode !== 'versionchange') throw new TypeError(`The provided value '${mode}' is not a valid enum value of type IDBTransactionMode.`);
      const durability = options?.durability === undefined ? 'default' : String(options.durability);
      if (!['default', 'strict', 'relaxed'].includes(durability)) throw new TypeError(`The provided value '${durability}' is not a valid enum value of type IDBTransactionDurability.`);
      const d = this._d;
      if (d.upgrade) throw fail('InvalidStateError', 'A version change transaction is running.');
      if (d.closing) throw fail('InvalidStateError', 'The database connection is closing.');
      const scope = [...new Set(list)].sort();
      const stores = scope.map((n) => d.stores.get(n));
      if (stores.includes(undefined)) throw fail('NotFoundError', 'One of the specified object stores was not found.');
      if (!scope.length) throw fail('InvalidAccessError', 'The storeNames parameter was empty.');
      if (mode === 'versionchange') throw new TypeError("The mode provided ('versionchange') is not one of 'readonly' or 'readwrite'.");
      const t = newTransaction(this, newId(), mode, durability, scope);
      t.object = make(IDBTransaction, t);
      txs.set(t.id, (error) => over(t, error));
      O.idbBegin(d.id, t.id, stores.map((s) => s.id), mode === 'readwrite', durability === 'strict');
      fresh.push(t);
      O.idbFresh();
      return t.object;
    }
  }
  handlers(IDBDatabase.prototype, ['abort', 'close', 'error', 'versionchange']);
  function upgrading(d) {
    const t = d.upgrade;
    if (!t) throw fail('InvalidStateError', 'The database is not running a version change transaction.');
    if (t.state !== 'active') throw inactive(t);
    return t;
  }
  const inactive = (t) => (t.state === 'finished' || t.state === 'committing' ? fail('TransactionInactiveError', 'The transaction has finished.') : fail('TransactionInactiveError', 'The transaction is not active.'));
  function namesChanged(t) { t.names = [...t.db._d.stores.keys()]; t.list = null; }

  class IDBTransaction extends EventTarget {
    constructor(t) { mayBeMade(); super(); hide(this, '_t', t); hide(this, UP, t.db); }
    get objectStoreNames() { const t = this._t; return (t.list ??= nameList(t.names)); }
    get mode() { return this._t.mode; }
    get durability() { return this._t.durability; }
    get db() { return this._t.db; }
    get error() { return this._t.error; }
    objectStore(name) {
      need(arguments, 1);
      name = String(name);
      const t = this._t;
      if (t.state === 'finished') throw fail('InvalidStateError', 'The transaction has finished.');
      const store = t.names.includes(name) ? t.db._d.stores.get(name) : null;
      if (!store) throw fail('NotFoundError', 'The specified object store was not found.');
      return storeHandle(t, store);
    }
    commit() {
      const t = this._t;
      if (t.state !== 'active') throw fail('InvalidStateError', 'The transaction is not active.');
      t.state = 'committing';
      settle(t);
    }
    abort() {
      const t = this._t;
      if (t.state === 'committing' || t.state === 'finished') throw fail('InvalidStateError', 'The transaction has finished.');
      abort(t, null);
    }
  }
  handlers(IDBTransaction.prototype, ['abort', 'complete', 'error']);

  // ---------------------------------------------------------------- stores and indexes
  function storeHandle(t, store) {
    let h = t.handles.get(store);
    if (!h) { h = make(IDBObjectStore, { t, store, handles: new Map() }); t.handles.set(store, h); }
    return h;
  }
  const flags = (r, more = 0) => (r.lowerOpen ? 1 : 0) | (r.upperOpen ? 2 : 0) | more;
  const BACK = 4, UNIQUE = 8, SOME = 16, VALUES = 32;
  const scan = (t, id, s, r, bits, limit, after, to, skip) => O.idbScan(t.id, id, s.store.id, s.index ? s.index.id : -1, r.lo, r.hi, flags(r, bits), after?.key ?? null, after?.primary ?? null, to?.key ?? null, to?.primary ?? null, skip || 0, limit);
  const recordsOf = (l, values) => { const out = []; for (let i = 0; i < l.length; i += values ? 3 : 2) out.push({ key: l[i], primary: l[i + 1], value: values ? l[i + 2] : null }); return out; };
  const MOST = 0xffffffff;
  // What `getAll` takes: a query and a count, or an object with them and a direction.
  function allOptions(args) {
    let [query, count] = args, direction = 'next';
    if (typeof query === 'object' && query !== null && !(query instanceof IDBKeyRange) && !(query instanceof Date) && !Array.isArray(query) && bytesOf(query) === undefined) {
      const o = query;
      ({ query } = o);
      count = o.count ?? count;
      if (o.direction !== undefined) direction = toDirection(o.direction);
    }
    const n = toCount(count, MOST, 'unsigned long');
    return { range: toRange(query), limit: n || MOST, direction };
  }
  const directions = { next: 0, nextunique: UNIQUE, prev: BACK, prevunique: BACK | UNIQUE };
  function toDirection(d) {
    d = String(d);
    if (!own(directions, d)) throw new TypeError(`The provided value '${d}' is not a valid enum value of type IDBCursorDirection.`);
    return d;
  }

  // What stores and indexes have in common. `_s`: { t, store, index }.
  class Source {
    get(query) { need(arguments, 1); return first(usable(this), this, toRange(query, true), true); }
    getKey(query) { need(arguments, 1); return first(usable(this), this, toRange(query, true), false); }
    getAll(...args) { const s = usable(this); return all(s, this, allOptions(args), VALUES, (r) => valueOf(s.store, r)); }
    getAllKeys(...args) { return all(usable(this), this, allOptions(args), 0, (r) => fromKey(r.primary)); }
    getAllRecords(options = {}) {
      const s = usable(this);
      return all(s, this, allOptions([options ?? {}]), VALUES, (r) => make(IDBRecord, fromKey(r.key), fromKey(r.primary), valueOf(s.store, r)));
    }
    count(query) {
      const s = usable(this), r = toRange(query), request = make(IDBRequest, this, s.t);
      place(s.t, request, 0, (id) => O.idbCount(s.t.id, id, s.store.id, s.index ? s.index.id : -1, r.lo, r.hi, flags(r)), (n) => n);
      return request;
    }
    openCursor(query, direction = 'next') { return openCursor(this, query, direction, true); }
    openKeyCursor(query, direction = 'next') { return openCursor(this, query, direction, false); }
  }
  const sourceMethods = Object.getOwnPropertyDescriptors(Source.prototype);
  delete sourceMethods.constructor;
  function usable(h) {
    const s = h._s;
    if (s.store.deleted || (s.index && s.index.deleted)) throw fail('InvalidStateError', 'The object store or index has been deleted.');
    if (s.t.state !== 'active') throw inactive(s.t);
    return s;
  }
  function first(s, h, r, value) {
    const request = make(IDBRequest, h, s.t);
    place(s.t, request, 0, (id) => scan(s.t, id, s, r, value ? VALUES : 0, 1), (l) => {
      const [rec] = recordsOf(l, value);
      return rec && (value ? valueOf(s.store, rec) : fromKey(rec.primary));
    });
    return request;
  }
  function all(s, h, { range, limit, direction }, values, convert) {
    const { t } = s, request = make(IDBRequest, h, t), bits = values | directions[direction], got = [];
    const e = place(t, request, 0, (id) => scan(t, id, s, range, bits, limit), () => got.map(convert));
    // (What is too much for one answer comes in several.)
    e.again = (l, more) => {
      for (const r of recordsOf(l, values)) got.push(r);
      if (!more || !l.length) return false;
      const id = newId();
      calls.set(id, (ok, r, m) => {
        if (t.state === 'finished') return;
        if (!ok) e.error = fail(r, m); else if (e.again(r, m)) return;
        ready(t, e);
        goOn(t, 64);
      });
      scan(t, id, s, range, bits, limit === MOST ? MOST : limit - got.length, got[got.length - 1]);
      return true;
    };
    return request;
  }
  class IDBRecord {
    constructor(key, primaryKey, value) { mayBeMade(); hide(this, '_v', [key, primaryKey, value]); }
    get key() { return this._v[0]; }
    get primaryKey() { return this._v[1]; }
    get value() { return this._v[2]; }
  }

  const TOO_MUCH = 120 << 20;
  // A clone to keep. The transaction can't be used by getters meanwhile.
  function clone(t, value) {
    const was = t.state;
    t.state = 'inactive';
    try { return messaging.serialize(value, null, 'store'); } finally { t.state = was === 'active' && t.state === 'inactive' ? was : t.state; }
  }
  function put(request, s, value, key, add) {
    const { t, store } = s;
    const c = clone(t, value);
    if (t.state !== 'active') throw inactive(t);
    let made = null;
    if (store.keyPath !== null) {
      const at = keyAt(c, store.keyPath, null);
      if (at === null) throw fail('DataError', "Evaluating the object store's key path yielded a value that is not a valid key.");
      if (at) ({ key } = at);
      else if (!store.auto) throw fail('DataError', "Evaluating the object store's key path did not yield a value.");
      else if (!hasRoom(c, store.keyPath)) throw fail('DataError', 'A generated key could not be inserted into the value.');
      else made = store.keyPath;
    }
    return { c, made, key, send: () => write(request, s, c, made, key, add) };
  }
  function write(request, { t, store }, c, made, key, add) {
    const ids = [], holes = [], keys = [];
    for (const i of store.indexes.values()) for (const k of indexKeys(c, i, made)) { ids.push(i.id); holes.push(k.hole); keys.push(k.key); }
    const bytes = messaging.pack(c);
    store.fresh = false;
    if (bytes.length > TOO_MUCH) {
      const e = place(t, request, 0, null);
      e.error = fail('DataError', 'The value is too large.');
      ready(t, e);
      return;
    }
    const size = bytes.length + keys.reduce((n, k) => n + k.length, 0);
    place(t, request, size, (id) => O.idbPut(t.id, id, store.id, key ?? null, bytes, add, ids, holes, keys), (k) => fromKey(k));
  }

  class IDBObjectStore {
    constructor(s) { mayBeMade(); hide(this, '_s', s); }
    get name() { return this._s.store.name; }
    set name(name) {
      name = String(name);
      const { t, store } = this._s;
      if (store.deleted) throw fail('InvalidStateError', 'The object store has been deleted.');
      if (t.mode !== 'versionchange') throw fail('InvalidStateError', 'The database is not running a version change transaction.');
      if (t.state !== 'active') throw inactive(t);
      if (store.name === name) return;
      const { stores } = t.db._d;
      if (stores.has(name)) throw fail('ConstraintError', 'An object store with the specified name already exists.');
      stores.delete(store.name);
      stores.set(name, store);
      store.name = name;
      namesChanged(t);
      quietly(t, name.length, (id) => O.idbRenameStore(t.id, id, store.id, JSON.stringify(name)));
    }
    get keyPath() { const { store } = this._s; return Array.isArray(store.keyPath) ? (this._path ?? (hide(this, '_path', [...store.keyPath]), this._path)) : store.keyPath; }
    get indexNames() { return nameList(this._s.store.indexes.keys()); }
    get transaction() { return this._s.t.object; }
    get autoIncrement() { return this._s.store.auto; }
    put(value, key) { need(arguments, 1); return addOrPut(this, value, key, false); }
    add(value, key) { need(arguments, 1); return addOrPut(this, value, key, true); }
    delete(query) {
      need(arguments, 1);
      const { t, store } = writable(this), r = toRange(query, true), request = make(IDBRequest, this, t);
      place(t, request, 0, (id) => O.idbDeleteRange(t.id, id, store.id, r.lo, r.hi, flags(r)));
      return request;
    }
    clear() {
      const { t, store } = writable(this), request = make(IDBRequest, this, t);
      place(t, request, 0, (id) => O.idbClear(t.id, id, store.id));
      return request;
    }
    index(name) {
      need(arguments, 1);
      name = String(name);
      const { t, store } = this._s;
      if (store.deleted) throw fail('InvalidStateError', 'The object store has been deleted.');
      if (t.state === 'finished') throw fail('InvalidStateError', 'The transaction has finished.');
      const index = store.indexes.get(name);
      if (!index) throw fail('NotFoundError', 'The specified index was not found.');
      return indexHandle(this, index);
    }
    createIndex(name, keyPath, options) {
      need(arguments, 2);
      name = String(name);
      keyPath = typeof keyPath === 'object' && keyPath !== null && typeof keyPath[Symbol.iterator] === 'function' ? Array.from(keyPath, String) : String(keyPath);
      const unique = !!options?.unique, multi = !!options?.multiEntry;
      const { t, store } = this._s;
      if (t.mode !== 'versionchange') throw fail('InvalidStateError', 'The database is not running a version change transaction.');
      if (store.deleted) throw fail('InvalidStateError', 'The object store has been deleted.');
      if (t.state !== 'active') throw inactive(t);
      if (store.indexes.has(name)) throw fail('ConstraintError', 'An index with the specified name already exists.');
      const path = toPath(keyPath);
      if (Array.isArray(path) && multi) throw fail('InvalidAccessError', 'The keyPath argument was an array and the multiEntry option is true.');
      const index = { id: t.nextId++, name, keyPath: path, unique, multi, deleted: false };
      store.indexes.set(name, index);
      store.made.push(index);
      quietly(t, name.length, (id) => O.idbCreateIndex(t.id, id, store.id, index.id, JSON.stringify(name), JSON.stringify(path), unique, multi));
      if (!store.fresh) submit(t, 0, () => { t.filling = true; fill(t, store, index, null); });
      return indexHandle(this, index);
    }
    deleteIndex(name) {
      need(arguments, 1);
      name = String(name);
      const { t, store } = this._s;
      if (t.mode !== 'versionchange') throw fail('InvalidStateError', 'The database is not running a version change transaction.');
      if (store.deleted) throw fail('InvalidStateError', 'The object store has been deleted.');
      if (t.state !== 'active') throw inactive(t);
      const index = store.indexes.get(name);
      if (!index) throw fail('NotFoundError', 'The specified index was not found.');
      index.deleted = true;
      store.indexes.delete(name);
      quietly(t, 0, (id) => O.idbDeleteIndex(t.id, id, index.id));
    }
  }
  function writable(h) {
    const s = usable(h);
    if (s.t.mode === 'readonly') throw fail('ReadOnlyError', 'The transaction is read-only.');
    return s;
  }
  function addOrPut(h, value, key, add) {
    const s = writable(h), { store, t } = s;
    if (store.keyPath !== null && key !== undefined) throw fail('DataError', 'The object store uses in-line keys and the key parameter was provided.');
    if (store.keyPath === null && !store.auto && key === undefined) throw fail('DataError', 'The object store uses out-of-line keys and has no key generator and the key parameter was not provided.');
    const k = key === undefined ? undefined : toKey(key);
    const request = make(IDBRequest, h, t);
    put(request, s, value, k, add).send();
    return request;
  }
  // The keys of what is in the store already, a part after the other; whatever else the
  // transaction does waits.
  function fill(t, store, index, after) {
    const answer = (then) => { const id = newId(); calls.set(id, (ok, r, more) => { if (t.state === 'finished') return; if (ok) then(r, more); else abort(t, fail(r, more)); }); return id; };
    const done = () => { t.filling = false; goOn(t, 0); if (t.state !== 'active') settle(t); };
    scan(t, answer((l) => {
      const found = recordsOf(l, true), primaries = [], counts = [], keys = [];
      for (const r of found) {
        const c = messaging.serialize(valueOf(store, r), null, 'store'), of = indexKeys(c, index, null);
        primaries.push(r.primary);
        counts.push(of.length);
        for (const k of of) keys.push(k.key);
      }
      if (!found.length) { done(); return; }
      O.idbFillIndex(t.id, answer(() => fill(t, store, index, found[found.length - 1])), index.id, primaries, counts, keys);
    }), { store, index: null }, ALL, SOME | VALUES, 500, after);
  }

  function indexHandle(h, index) {
    const { handles, t, store } = h._s;
    let i = handles.get(index);
    if (!i) { i = make(IDBIndex, { t, store, index, of: h }); handles.set(index, i); }
    return i;
  }
  class IDBIndex {
    constructor(s) { mayBeMade(); hide(this, '_s', s); }
    get name() { return this._s.index.name; }
    set name(name) {
      name = String(name);
      const { t, store, index } = this._s;
      if (index.deleted || store.deleted) throw fail('InvalidStateError', 'The index or its object store has been deleted.');
      if (t.mode !== 'versionchange') throw fail('InvalidStateError', 'The database is not running a version change transaction.');
      if (t.state !== 'active') throw inactive(t);
      if (index.name === name) return;
      if (store.indexes.has(name)) throw fail('ConstraintError', 'An index with the specified name already exists.');
      store.indexes.delete(index.name);
      store.indexes.set(name, index);
      index.name = name;
      quietly(t, name.length, (id) => O.idbRenameIndex(t.id, id, index.id, JSON.stringify(name)));
    }
    get objectStore() { return this._s.of; }
    get keyPath() { const { index } = this._s; return Array.isArray(index.keyPath) ? (this._path ?? (hide(this, '_path', [...index.keyPath]), this._path)) : index.keyPath; }
    get multiEntry() { return this._s.index.multi; }
    get unique() { return this._s.index.unique; }
  }
  Object.defineProperties(IDBObjectStore.prototype, sourceMethods);
  Object.defineProperties(IDBIndex.prototype, sourceMethods);

  // ---------------------------------------------------------------- cursors
  function openCursor(h, query, direction, values) {
    direction = toDirection(direction);
    const s = usable(h), range = toRange(query), request = make(IDBRequest, h, s.t);
    const c = { h, s, range, direction, bits: directions[direction], values, request, object: null, buffer: [], last: null, end: false, batch: 1, got: false, record: null, seen: {} };
    move(c, null, 0);
    return request;
  }
  // Takes the cursor to its next record: from `to` on, and past `skip` others.
  function move(c, to, skip) {
    const { t } = c.s, back = c.bits & BACK;
    const early = (r) => {
      let n = compare(r.key, to.key);
      if (n === 0 && to.primary) n = compare(r.primary, to.primary);
      return back ? n > 0 : n < 0;
    };
    while (c.buffer.length) {
      const r = c.buffer[0];
      if ((to && early(r)) || skip > 0) { if (!(to && early(r))) skip--; c.last = c.buffer.shift(); continue; }
      const e = place(t, c.request, 0, null, () => arrive(c));
      e.answer = [];
      ready(t, e);
      return;
    }
    if (c.end) {
      const e = place(t, c.request, 0, null, () => arrive(c));
      e.answer = [];
      ready(t, e);
      return;
    }
    // Where nothing changes meanwhile, more than one may come at a time.
    const limit = t.mode === 'readonly' ? c.batch : 1;
    c.batch = Math.min(c.batch * 16, 1024);
    place(t, c.request, 0, (id) => scan(t, id, c.s, c.range, c.bits | SOME | (c.values ? VALUES : 0), limit, c.last, to, skip), (l, more) => {
      c.buffer = recordsOf(l, c.values);
      c.end = !more && c.buffer.length < limit;
      return arrive(c);
    });
  }
  function arrive(c) {
    const r = c.buffer.shift();
    c.record = r || null;
    c.seen = {};
    if (!r) { c.got = false; return null; }
    c.last = r;
    c.got = true;
    return (c.object ??= make(c.values ? IDBCursorWithValue : IDBCursor, c));
  }
  class IDBCursor {
    constructor(c) { mayBeMade(); hide(this, '_c', c); }
    get source() { return this._c.h; }
    get direction() { return this._c.direction; }
    get key() { const { seen, record } = this._c; return record ? (seen.key ??= fromKey(record.key)) : undefined; }
    get primaryKey() { const { seen, record } = this._c; return record ? (seen.primary ??= fromKey(record.primary)) : undefined; }
    get request() { return this._c.request; }
    advance(count) {
      need(arguments, 1);
      const n = toCount(count ?? NaN, MOST, 'unsigned long');
      if (n === 0) throw new TypeError("Failed to execute 'advance' on 'IDBCursor': A count argument with value 0 (zero) was supplied, must be greater than 0.");
      const c = movable(this);
      c.got = false;
      move(c, null, n - 1);
    }
    continue(key) {
      const c = movable(this);
      let to = null;
      if (key !== undefined) {
        to = { key: toKey(key), primary: null };
        const n = compare(to.key, c.record.key);
        if (c.bits & BACK ? n >= 0 : n <= 0) throw fail('DataError', "The parameter is not in the cursor's direction from its position.");
      }
      c.got = false;
      move(c, to, 0);
    }
    continuePrimaryKey(key, primaryKey) {
      need(arguments, 2);
      const c = movable(this, () => {
        if (!this._c.s.index) throw fail('InvalidAccessError', "The cursor's source is not an index.");
        if (this._c.bits & UNIQUE) throw fail('InvalidAccessError', "The cursor's direction is not 'next' or 'prev'.");
      });
      const to = { key: toKey(key), primary: toKey(primaryKey) };
      const n = compare(to.key, c.record.key) || compare(to.primary, c.record.primary);
      if (c.bits & BACK ? n >= 0 : n <= 0) throw fail('DataError', "The parameter is not in the cursor's direction from its position.");
      c.got = false;
      move(c, to, 0);
    }
    update(value) {
      need(arguments, 1);
      const c = changeable(this), { s, record } = c, request = make(IDBRequest, this, s.t);
      const p = put(request, s, value, record.primary, false);
      if (s.store.keyPath !== null && (p.made !== null || compare(p.key, record.primary) !== 0)) throw fail('DataError', 'The effective object store of this cursor uses in-line keys and evaluating the key path of the value parameter results in a different value than the cursor\'s effective key.');
      p.send();
      return request;
    }
    delete() {
      const { s, record } = changeable(this), request = make(IDBRequest, this, s.t);
      place(s.t, request, 0, (id) => O.idbDeleteRange(s.t.id, id, s.store.id, record.primary, record.primary, 0));
      return request;
    }
  }
  class IDBCursorWithValue extends IDBCursor {
    get value() { const { seen, record, s } = this._c; if (!record) return undefined; if (!('value' in seen)) seen.value = valueOf(s.store, record); return seen.value; }
  }
  function movable(h, also) {
    const c = h._c, { t, store, index } = c.s;
    if (t.state !== 'active') throw inactive(t);
    if (store.deleted || (index && index.deleted)) throw fail('InvalidStateError', "The cursor's source or effective object store has been deleted.");
    also?.();
    if (!c.got) throw fail('InvalidStateError', 'The cursor is being iterated or has iterated past its end.');
    return c;
  }
  function changeable(h) {
    const c = h._c, { t, store, index } = c.s;
    if (t.state !== 'active') throw inactive(t);
    if (t.mode === 'readonly') throw fail('ReadOnlyError', 'The record may not be changed in a read-only transaction.');
    if (store.deleted || (index && index.deleted)) throw fail('InvalidStateError', "The cursor's source or effective object store has been deleted.");
    if (!c.got) throw fail('InvalidStateError', 'The cursor is being iterated or has iterated past its end.');
    if (!c.values) throw fail('InvalidStateError', 'The cursor is a key cursor.');
    return c;
  }

  const globals = { IDBFactory, IDBDatabase, IDBTransaction, IDBObjectStore, IDBIndex, IDBCursor, IDBCursorWithValue, IDBKeyRange, IDBRequest, IDBOpenDBRequest, IDBVersionChangeEvent, IDBRecord, DOMStringList };
  for (const [name, C] of Object.entries(globals)) {
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    for (const n of Object.getOwnPropertyNames(C.prototype)) if (n !== 'constructor' && !n.startsWith('_')) Object.defineProperty(C.prototype, n, { enumerable: true });
    // (What it is made with is nobody's business.)
    Object.defineProperty(C, 'length', { value: name === 'IDBVersionChangeEvent' ? 1 : 0, configurable: true });
  }

  // ---------------------------------------------------------------- without events
  // For what Oxide itself keeps for a site (caches.js): the same databases and
  // transactions, with promises. A transaction is open until it is told.
  const wait = (send) => new Promise((resolve, reject) => {
    const id = newId();
    calls.set(id, (ok, r, more) => (ok ? resolve([r, more]) : reject(fail(r, more))));
    send(id);
  });
  function plain(kind, name, make1) {
    return new Promise((resolve, reject) => {
      const id = newId();
      const conn = {
        id, gone: false,
        begin(stores, write) {
          const tx = newId();
          let end;
          const done = new Promise((a, b) => { end = (e) => (e ? b(e) : a()); });
          done.catch(() => {});
          txs.set(tx, end);
          O.idbBegin(id, tx, stores, write, false);
          return {
            put: (store, key, bytes, ids = [], keys = []) => Promise.race([wait((q) => O.idbPut(tx, q, store, key, bytes, false, ids, ids.map(() => -1), keys)), done]).then((r) => fromKey(r[0])),
            async scan(store, index, r, values, limit = MOST) {
              const s = { store: { id: store }, index: index === null ? null : { id: index } }, all = [];
              for (;;) {
                const [l, more] = await Promise.race([wait((q) => scan({ id: tx }, q, s, r ?? ALL, values ? VALUES : 0, limit - all.length, all[all.length - 1])), done]);
                for (const x of recordsOf(l, values)) all.push(x);
                if (!more || !l.length || all.length >= limit) return all;
              }
            },
            delete: (store, r) => Promise.race([wait((q) => O.idbDeleteRange(tx, q, store, r.lo, r.hi, flags(r))), done]),
            commit() { O.idbCommit(tx); return done; },
            abort() { O.idbAbort(tx); },
            done,
          };
        },
      };
      calls.set(id, (what, a, b) => {
        if (what === 'upgrade') { txs.set(id, (e) => { if (e) { calls.delete(id); reject(e); } }); make1((f) => { const q = newId(); calls.set(q, () => {}); f(id, q); }); O.idbCommit(id); return; }
        calls.delete(id);
        if (what === 'opened') { conns.set(id, (k) => { if (k === 'closed') { conn.gone = true; conns.delete(id); } else O.idbHeard(id); }); resolve(conn); } else reject(fail(a, b));
      });
      O.idbOpen(id, kind, JSON.stringify(name), 1);
    });
  }
  const estimate = () => new Promise((resolve, reject) => {
    const id = newId();
    calls.set(id, (kind, a, b) => { calls.delete(id); if (kind === 'failed') reject(fail(a, b)); else resolve({ usage: a, quota: b }); });
    O.idbEstimate(id);
  });

  return { globals, indexedDB: make(IDBFactory), heard, next, ended, plain, estimate, only: (v) => toRange(v), toKey, fromKey };
};
