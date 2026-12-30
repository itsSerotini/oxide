'use strict';

// Shared structured-clone and MessagePort runtime, evaluated in both page and
// worker engines so messages and ports follow one wire format across threads.
globalThis.__oxide_messaging = function (env) {
  const hasOwn = Object.prototype.hasOwnProperty;

  // What an ArrayBuffer is, whichever window it comes from.
  const lengthOf = Object.getOwnPropertyDescriptor(ArrayBuffer.prototype, 'byteLength').get;
  const isBuffer = (v) => { try { lengthOf.call(v); return true; } catch (_) { return false; } };
  const isDetached = (b) => b.detached === true;
  // One of this window.
  const ownBuffer = (b) => (b instanceof ArrayBuffer ? b : Object.setPrototypeOf(b, ArrayBuffer.prototype));

  // Local port id -> MessagePort owned by this engine.
  // Same-origin windows share theirs, so a port works in whichever it was sent to.
  let portTable = new Map();

  // Fixed whitelist so untrusted payloads can never index globalThis.
  const VIEW_LIST = [
    ['Int8Array', Int8Array],
    ['Uint8Array', Uint8Array],
    ['Uint8ClampedArray', Uint8ClampedArray],
    ['Int16Array', Int16Array],
    ['Uint16Array', Uint16Array],
    ['Int32Array', Int32Array],
    ['Uint32Array', Uint32Array],
    ['Float32Array', Float32Array],
    ['Float64Array', Float64Array],
    ['DataView', DataView],
  ];
  if (typeof BigInt64Array === 'function') VIEW_LIST.push(['BigInt64Array', BigInt64Array]);
  if (typeof BigUint64Array === 'function') VIEW_LIST.push(['BigUint64Array', BigUint64Array]);

  if (typeof Float16Array === 'function') VIEW_LIST.push(['Float16Array', Float16Array]);

  const VIEW_CTORS = Object.create(null);
  for (let i = 0; i < VIEW_LIST.length; i++) {
    VIEW_CTORS[VIEW_LIST[i][0]] = VIEW_LIST[i][1];
  }

  const ERROR_CTORS = Object.create(null);
  ERROR_CTORS.Error = Error;
  ERROR_CTORS.EvalError = EvalError;
  ERROR_CTORS.RangeError = RangeError;
  ERROR_CTORS.ReferenceError = ReferenceError;
  ERROR_CTORS.SyntaxError = SyntaxError;
  ERROR_CTORS.TypeError = TypeError;
  ERROR_CTORS.URIError = URIError;

  function dataCloneError(message) {
    return new env.DOMException(message || 'The object could not be cloned.', 'DataCloneError');
  }

  // Chunked apply avoids JS engine argument-count limits on large buffers.
  function bytesToBinary(bytes) {
    let out = '';
    for (let i = 0; i < bytes.length; i += 8192) {
      out += String.fromCharCode.apply(null, bytes.subarray(i, i + 8192));
    }
    return out;
  }

  function binaryToBytes(str) {
    const out = new Uint8Array(str.length);
    for (let i = 0; i < str.length; i++) out[i] = str.charCodeAt(i);
    return out;
  }

  function viewTypeName(view) {
    for (let i = 0; i < VIEW_LIST.length; i++) {
      if (view instanceof VIEW_LIST[i][1]) return VIEW_LIST[i][0];
    }
    return null;
  }

  function transferList(arg) {
    if (arg === undefined || arg === null || typeof arg === 'string') return [];
    if (Array.isArray(arg)) return arg;
    if (typeof arg === 'object') {
      if (arg.transfer !== undefined && arg.transfer !== null) {
        if (Array.isArray(arg.transfer)) return arg.transfer;
        if (typeof arg.transfer[Symbol.iterator] === 'function') return Array.from(arg.transfer);
        throw new TypeError('The transfer option must be an iterable.');
      }
      if (typeof arg[Symbol.iterator] === 'function') return Array.from(arg);
    }
    return [];
  }

  function defineHidden(obj, name, value) {
    Object.defineProperty(obj, name, {
      value,
      writable: true,
      enumerable: false,
      configurable: true,
    });
  }

  // Invoke a port's inline onmessage/onmessageerror handler after EventTarget
  // listeners; the page prelude keeps its own handler WeakMap unreachable here.
  function invokePortHandler(port, ev) {
    if (ev._stopNow) return;
    const handler = ev.type === 'message' ? port._onmessage
      : ev.type === 'messageerror' ? port._onmessageerror
      : null;
    if (typeof handler !== 'function') return;
    ev.currentTarget = port;
    ev.eventPhase = 2;
    try {
      if (handler.call(port, ev) === false) ev.preventDefault();
    } catch (e) {
      env.reportError(e);
    } finally {
      ev.currentTarget = null;
      ev.eventPhase = 0;
    }
  }

  function dispatchToPort(port, ev) {
    const proceed = env.dispatch(port, ev);
    invokePortHandler(port, ev);
    return proceed && !ev.defaultPrevented;
  }

  function deliverNow(port, json, ports, buffers) {
    if (port._closed) return;
    let ev;
    try {
      const res = deserialize(json, ports, buffers);
      ev = new env.MessageEvent('message', { data: res.value, ports: res.ports });
    } catch (_) {
      ev = new env.MessageEvent('messageerror', { data: null, ports: [] });
    }
    ev.isTrusted = true;
    dispatchToPort(port, ev);
  }

  function enqueueOrDeliver(port, json, ports, buffers) {
    if (port._closed) return;
    if (!port._started) {
      port._queue.push({ json, ports, buffers });
      return;
    }
    deliverNow(port, json, ports, buffers);
  }

  class MessagePort extends env.EventTarget {
    get [Symbol.toStringTag]() { return 'MessagePort'; }

    constructor() {
      super();
      defineHidden(this, '_id', null);
      defineHidden(this, '_other', null);
      defineHidden(this, '_remote', null);
      defineHidden(this, '_started', false);
      defineHidden(this, '_closed', false);
      defineHidden(this, '_transferred', false);
      defineHidden(this, '_queue', []);
      defineHidden(this, '_onmessage', null);
      defineHidden(this, '_onmessageerror', null);
    }

    postMessage(message, transferOrOptions) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'postMessage' on 'MessagePort': 1 argument required, but only 0 present.");
      }
      const transfer = transferList(transferOrOptions);
      for (let i = 0; i < transfer.length; i++) {
        if (transfer[i] === this) {
          throw dataCloneError('Cannot transfer a MessagePort through itself.');
        }
      }
      const payload = serialize(message, transfer);
      if (this._closed) return;
      const other = this._other;
      if (other) {
        env.setTimeout(function () {
          // If the local partner was transferred before this task ran, forward
          // the already-serialized payload to its new remote home.
          if (other._transferred && other._id !== null) {
            env.portSend(other._id, payload.json, payload.ports, payload.buffers);
          } else {
            enqueueOrDeliver(other, payload.json, payload.ports, payload.buffers);
          }
        }, 0);
      } else if (typeof this._remote === 'number') {
        const remoteId = this._remote;
        if (portTable.has(remoteId)) {
          // Partner lives in this same engine (e.g. after a local structuredClone transfer).
          env.setTimeout(function () {
            const localDest = portTable.get(remoteId);
            if (localDest && !localDest._closed) {
              enqueueOrDeliver(localDest, payload.json, payload.ports, payload.buffers);
            } else {
              env.portSend(remoteId, payload.json, payload.ports, payload.buffers);
            }
          }, 0);
        } else {
          env.portSend(remoteId, payload.json, payload.ports, payload.buffers);
        }
      }
    }

    start() {
      if (this._started || this._closed) return;
      this._started = true;
      while (this._queue.length && !this._closed) {
        const item = this._queue.shift();
        deliverNow(this, item.json, item.ports, item.buffers);
      }
    }

    close() {
      if (this._closed) return;
      this._closed = true;
      this._queue.length = 0;
      if (this._id !== null) portTable.delete(this._id);
      const other = this._other;
      this._other = null;
      this._remote = null;
      if (other && other._other === this) other._other = null;
    }

    dispatchEvent(ev) {
      return dispatchToPort(this, ev);
    }
  }

  Object.defineProperty(MessagePort.prototype, 'onmessage', {
    get() { return this._onmessage; },
    set(fn) {
      this._onmessage = typeof fn === 'function' ? fn : null;
      this.start();
    },
    enumerable: true,
    configurable: true,
  });

  Object.defineProperty(MessagePort.prototype, 'onmessageerror', {
    get() { return this._onmessageerror; },
    set(fn) {
      this._onmessageerror = typeof fn === 'function' ? fn : null;
    },
    enumerable: true,
    configurable: true,
  });

  class MessageChannel {
    constructor() {
      this.port1 = new MessagePort();
      this.port2 = new MessagePort();
      this.port1._other = this.port2;
      this.port2._other = this.port1;
    }
  }

  // What a value is on its way: JSON, ids of ports, and buffers, which nobody else has. How
  // far it goes (`way`):
  // - nowhere but to engines of this process, if nothing is said;
  // - 'far': as JSON alone;
  // - 'store': to stay. Files the user chose are read for it. Gives the tree instead of JSON,
  //   and its nodes by the numbers that lead to them.
  function serialize(value, transfer, way) {
    const far = way === 'far', store = way === 'store';
    const buffers = [], moved = new Map(); // ArrayBuffer -> where in `buffers` it goes
    const transferPorts = new Map();
    const portOrder = [];
    const seenTransfer = new Set();

    if (transfer !== undefined && transfer !== null) {
      for (let i = 0; i < transfer.length; i++) {
        const item = transfer[i];
        if (seenTransfer.has(item)) {
          throw dataCloneError('Duplicate object in transfer list could not be cloned.');
        }
        seenTransfer.add(item);
        if (item instanceof MessagePort) {
          if (item._closed) {
            throw dataCloneError('Closed or detached MessagePort could not be cloned.');
          }
          transferPorts.set(item, portOrder.length);
          portOrder.push(item);
        } else if (isBuffer(item)) {
          if (isDetached(item)) throw dataCloneError('An ArrayBuffer is detached and could not be cloned.');
          moved.set(item, -1);
        } else {
          throw dataCloneError('Value in transfer list is not transferable and could not be cloned.');
        }
      }
    }

    const seen = new Map();
    const nodes = new Map();
    let nextId = 0;

    const keep = (bytes) => buffers.push(bytes) - 1;
    // A buffer in the message: its place among those that go along. One that is transferred
    // has to wait until the rest is done.
    function bufferNode(b) {
      if (isDetached(b)) throw dataCloneError('An ArrayBuffer is detached and could not be cloned.');
      if (far) return { $: 'AB', b: bytesToBinary(new Uint8Array(b)) };
      const at = keep(moved.has(b) ? null : b.slice(0));
      if (moved.has(b)) moved.set(b, at);
      return { $: 'AB', i: at };
    }
    // The bytes of a blob, and where its files go between them.
    function blobNode(v) {
      if (far) {
        const { text, layout } = env.files.wire(v);
        return { b: text, p: layout };
      }
      if (store) {
        const all = v._bytes;
        return { p: all.length ? [keep(all.slice().buffer)] : [] };
      }
      return { p: v._parts.map((p) => (p.bytes ? keep(p.bytes.slice().buffer) : p.file + ':' + p.start + ':' + p.len)) };
    }
    const encode = store ? (v) => {
      const at = nextId, node = encodeOne(v);
      if (nextId > at && node !== null && typeof node === 'object') nodes.set(at, node);
      return node;
    } : encodeOne;

    function encodeOne(v) {
      if (v === null) return null;
      const t = typeof v;
      if (t === 'undefined') return { $: 'u' };
      if (t === 'boolean' || t === 'string') return v;
      if (t === 'number') {
        if (Number.isNaN(v)) return { $: 'n', v: 'NaN' };
        if (v === Infinity) return { $: 'n', v: 'Infinity' };
        if (v === -Infinity) return { $: 'n', v: '-Infinity' };
        if (Object.is(v, -0)) return { $: 'n', v: '-0' };
        return v;
      }
      if (t === 'bigint') return { $: 'big', v: v.toString() };
      if (t === 'function') throw dataCloneError('Function object could not be cloned.');
      if (t === 'symbol') throw dataCloneError('Symbol could not be cloned.');

      if (seen.has(v)) return { $: 'r', i: seen.get(v) };

      if (v instanceof WeakMap) throw dataCloneError('WeakMap object could not be cloned.');
      if (v instanceof WeakSet) throw dataCloneError('WeakSet object could not be cloned.');
      if (v instanceof Promise) throw dataCloneError('Promise object could not be cloned.');
      if (hasOwn.call(v, '__oxideId') && typeof v.__oxideId === 'number') {
        throw dataCloneError('DOM node could not be cloned.');
      }
      if (typeof v.__oxideBitmap === 'function') throw dataCloneError('ImageBitmap object could not be cloned.');

      if (v instanceof MessagePort) {
        if (!transferPorts.has(v)) {
          throw dataCloneError('MessagePort object could not be cloned without transferring it.');
        }
        seen.set(v, nextId++);
        return { $: 'P', i: transferPorts.get(v) };
      }

      if (Array.isArray(v)) {
        seen.set(v, nextId++);
        const len = v.length, keys = Object.keys(v);
        // One with holes, or with more than its elements, goes by names.
        if (keys.length !== len || (len > 0 && keys[len - 1] !== String(len - 1))) {
          const some = Object.create(null);
          for (const k of keys) if (hasOwn.call(v, k)) some[k] = encode(v[k]);
          return { $: 'a', v: some, len, some: true };
        }
        // (A copy first: what is put where nothing is could end in a setter of the page's.)
        const arr = Array.prototype.slice.call(v);
        for (let i = 0; i < len; i++) arr[i] = encode(v[i]);
        return { $: 'a', v: arr, len };
      }

      if (v instanceof Date) {
        seen.set(v, nextId++);
        const time = v.getTime();
        return { $: 'D', v: Number.isNaN(time) ? null : time };
      }

      if (v instanceof RegExp) {
        seen.set(v, nextId++);
        return { $: 'R', s: v.source, f: v.flags };
      }

      if (v instanceof Map) {
        seen.set(v, nextId++);
        const pairs = [];
        v.forEach(function (val, key) {
          pairs.push([encode(key), encode(val)]);
        });
        return { $: 'M', v: pairs };
      }

      if (v instanceof Set) {
        seen.set(v, nextId++);
        const items = [];
        v.forEach(function (val) {
          items.push(encode(val));
        });
        return { $: 'S', v: items };
      }

      if (isBuffer(v)) {
        seen.set(v, nextId++);
        return bufferNode(v);
      }

      if (ArrayBuffer.isView(v)) {
        const name = viewTypeName(v);
        if (!name || isDetached(v.buffer)) throw dataCloneError('Unsupported ArrayBufferView could not be cloned.');
        seen.set(v, nextId++);
        return {
          $: 'TA',
          t: name,
          buf: encode(v.buffer),
          off: v.byteOffset,
          len: name === 'DataView' ? v.byteLength : v.length,
        };
      }

      if (v instanceof Boolean) {
        seen.set(v, nextId++);
        return { $: 'Bo', v: Boolean.prototype.valueOf.call(v) };
      }

      if (v instanceof Number) {
        seen.set(v, nextId++);
        return { $: 'Nu', v: encode(Number.prototype.valueOf.call(v)) };
      }

      if (v instanceof BigInt) {
        seen.set(v, nextId++);
        return { $: 'BI', v: BigInt.prototype.toString.call(v) };
      }

      if (v instanceof String) {
        seen.set(v, nextId++);
        return { $: 'St', v: String.prototype.valueOf.call(v) };
      }

      if (v instanceof Error) {
        seen.set(v, nextId++);
        const name = typeof v.name === 'string' && (v.name in ERROR_CTORS) ? v.name : 'Error';
        const out = { $: 'E', n: name, m: hasOwn.call(v, 'message') ? String(v.message) : null, s: typeof v.stack === 'string' ? v.stack : '' };
        if (hasOwn.call(v, 'cause')) out.c = encode(v.cause);
        return out;
      }

      // Check File before Blob since File extends Blob.
      if (env.files.isBlob(v)) {
        seen.set(v, nextId++);
        // Files the user chose stay where they are; only their numbers go.
        const out = { $: 'Bl', ...blobNode(v), type: v.type, size: v.size };
        return '_name' in v ? { ...out, $: 'Fi', name: v.name, lm: v.lastModified } : out;
      }

      if (env.ImageData && v instanceof env.ImageData) {
        seen.set(v, nextId++);
        return { $: 'ID', w: v.width, h: v.height, d: encode(v.data) };
      }
      // Objects of the browser's that can't be copied.
      if (v instanceof env.EventTarget || env.stays().some((C) => v instanceof C)) throw dataCloneError(`${v.constructor?.name ?? 'The'} object could not be cloned.`);

      seen.set(v, nextId++);
      // Null-prototype holder prevents an own "__proto__" key from mutating the prototype.
      const out = Object.create(null);
      const keys = Object.keys(v);
      for (let i = 0; i < keys.length; i++) {
        const k = keys[i];
        out[k] = encode(v[k]);
      }
      return { $: 'o', v: out };
    }

    const tree = encode(value);
    const json = store ? '' : JSON.stringify(tree);

    for (const [b, at] of moved) {
      let taken;
      try { taken = b.transfer(); } catch (_) { throw dataCloneError('An ArrayBuffer could not be transferred.'); }
      if (at >= 0) buffers[at] = taken;
    }
    if (store) return { tree, nodes, buffers };

    // Commit port transfers only after encoding succeeds so a DataCloneError
    // never neuters ports in the caller's transfer list.
    const ports = [];
    for (let i = 0; i < portOrder.length; i++) {
      const p = portOrder[i];
      if (p._id === null) p._id = env.newPortId();
      let partnerId = 0;
      if (p._other) {
        const q = p._other;
        if (q._id === null) q._id = env.newPortId();
        q._other = null;
        q._remote = p._id;
        portTable.set(q._id, q);
        partnerId = q._id;
      } else if (typeof p._remote === 'number') {
        partnerId = p._remote;
      }
      ports.push(p._id, partnerId);

      const pending = p._queue.length ? p._queue.splice(0) : null;
      const movedId = p._id;
      p._transferred = true;
      p._closed = true;
      p._other = null;
      p._remote = null;
      portTable.delete(movedId);

      if (pending) {
        // Forward queued messages on the next turn so the host has routed the
        // port transfer first.
        env.setTimeout(function () {
          for (let j = 0; j < pending.length; j++) {
            env.portSend(movedId, pending[j].json, pending[j].ports, pending[j].buffers);
          }
        }, 0);
      }
    }

    return { json, ports, buffers };
  }

  function deserialize(json, ports, buffers) {
    const createdPorts = [];
    if (ports && ports.length) {
      for (let i = 0; i + 1 < ports.length; i += 2) {
        const p = new MessagePort();
        p._id = ports[i];
        p._remote = ports[i + 1] > 0 ? ports[i + 1] : null;
        portTable.set(p._id, p);
        createdPorts.push(p);
      }
    }

    const tree = JSON.parse(json);
    const seen = [];

    function decode(node) {
      if (node === null || typeof node !== 'object') return node;
      switch (node.$) {
        case 'u':
          return undefined;
        case 'n':
          if (node.v === 'NaN') return NaN;
          if (node.v === 'Infinity') return Infinity;
          if (node.v === '-Infinity') return -Infinity;
          if (node.v === '-0') return -0;
          return Number(node.v);
        case 'big':
          return BigInt(node.v);
        case 'r':
          return seen[node.i];
        case 'o': {
          const obj = {};
          seen.push(obj);
          const src = node.v;
          const keys = Object.keys(src);
          for (let i = 0; i < keys.length; i++) {
            const k = keys[i];
            Object.defineProperty(obj, k, {
              value: decode(src[k]),
              writable: true,
              enumerable: true,
              configurable: true,
            });
          }
          return obj;
        }
        case 'a': {
          const src = node.v, arr = node.some ? new Array(node.len) : src;
          seen.push(arr);
          if (node.some) for (const k of Object.keys(src)) Object.defineProperty(arr, k, { value: decode(src[k]), writable: true, enumerable: true, configurable: true });
          else for (let i = 0; i < src.length; i++) arr[i] = decode(src[i]);
          return arr;
        }
        case 'D': {
          const d = new Date(node.v === null ? NaN : node.v);
          seen.push(d);
          return d;
        }
        case 'R': {
          const r = new RegExp(node.s, node.f);
          seen.push(r);
          return r;
        }
        case 'M': {
          const m = new Map();
          seen.push(m);
          const pairs = node.v;
          for (let i = 0; i < pairs.length; i++) {
            m.set(decode(pairs[i][0]), decode(pairs[i][1]));
          }
          return m;
        }
        case 'S': {
          const s = new Set();
          seen.push(s);
          const items = node.v;
          for (let i = 0; i < items.length; i++) s.add(decode(items[i]));
          return s;
        }
        case 'AB': {
          const ab = node.b === undefined ? ownBuffer(buffers[node.i]) : binaryToBytes(node.b).buffer;
          seen.push(ab);
          return ab;
        }
        case 'TA': {
          // Reserve the view's slot before decoding its buffer so indices match
          // serialize's pre-order visit order when buffers are shared.
          const idx = seen.length;
          seen.push(null);
          const buf = decode(node.buf);
          const Ctor = (node.t in VIEW_CTORS) ? VIEW_CTORS[node.t] : null;
          if (!Ctor) throw dataCloneError('Unknown ArrayBufferView type.');
          const view = new Ctor(buf, node.off, node.len);
          seen[idx] = view;
          return view;
        }
        case 'Bo': {
          const b = new Boolean(node.v);
          seen.push(b);
          return b;
        }
        case 'Nu': {
          const n = new Number(decode(node.v));
          seen.push(n);
          return n;
        }
        case 'BI': {
          const n = Object(BigInt(node.v));
          seen.push(n);
          return n;
        }
        case 'St': {
          const s = new String(node.v);
          seen.push(s);
          return s;
        }
        case 'E': {
          const Ctor = (node.n in ERROR_CTORS) ? ERROR_CTORS[node.n] : Error;
          const err = typeof node.m === 'string' ? new Ctor(node.m) : new Ctor();
          if (typeof node.s === 'string' && node.s.length) err.stack = node.s;
          seen.push(err);
          if ('c' in node) defineHidden(err, 'cause', decode(node.c));
          return err;
        }
        case 'ID': {
          const at = seen.length;
          seen.push(null);
          const data = decode(node.d);
          return (seen[at] = env.ImageData ? new env.ImageData(data, node.w, node.h) : { data, width: node.w, height: node.h });
        }
        case 'Bl':
        case 'Fi': {
          const blob = node.$ === 'Fi' ? env.files.fileOf(partsOf(node, buffers), node.name, node.type, node.lm) : env.files.blobOf(partsOf(node, buffers), node.type);
          seen.push(blob);
          return blob;
        }
        case 'P': {
          const port = createdPorts[node.i];
          seen.push(port);
          return port;
        }
        default:
          throw dataCloneError('Unknown structured clone tag.');
      }
    }

    return { value: decode(tree), ports: createdPorts };
  }

  // A value made to stay, in one piece: how long its JSON is and how many buffers follow, how
  // long each of those is, and then all of them.
  function pack({ tree, buffers }) {
    const json = new env.TextEncoder().encode(JSON.stringify(tree));
    const head = 8 + 4 * buffers.length;
    const out = new Uint8Array(buffers.reduce((n, b) => n + b.byteLength, head + json.length));
    const view = new DataView(out.buffer);
    view.setUint32(0, json.length);
    view.setUint32(4, buffers.length);
    out.set(json, head);
    let at = head + json.length;
    buffers.forEach((b, i) => {
      view.setUint32(8 + 4 * i, b.byteLength);
      out.set(new Uint8Array(b), at);
      at += b.byteLength;
    });
    return out;
  }

  function unpack(bytes) {
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
    const length = view.getUint32(0), count = view.getUint32(4), head = 8 + 4 * count;
    const buffers = [];
    let at = head + length;
    for (let i = 0; i < count; i++) {
      const n = view.getUint32(8 + 4 * i);
      buffers.push(bytes.slice(at, at + n).buffer);
      at += n;
    }
    return deserialize(env.decodeUtf8(bytes.subarray(head, head + length)), null, buffers).value;
  }

  function structuredClone(value, options) {
    if (arguments.length < 1) {
      throw new TypeError("Failed to execute 'structuredClone': 1 argument required, but only 0 present.");
    }
    const transfer = options && options.transfer !== undefined ? transferList(options) : null;
    const serialized = serialize(value, transfer);
    return deserialize(serialized.json, serialized.ports, serialized.buffers).value;
  }

  // What `files.wire` made of a blob.
  function partsOf(node, buffers) {
    const bytes = binaryToBytes(node.b ?? '');
    let at = 0;
    return node.p.map((entry) => {
      if (typeof entry === 'number') return { bytes: new Uint8Array(buffers[entry]) };
      const [first, start, len] = entry.split(':');
      if (start !== undefined) return { file: first, start: Number(start), len: Number(len) };
      const part = { bytes: bytes.subarray(at, at + Number(first)) };
      at += part.bytes.length;
      return part;
    });
  }

  function deliverPortMessage(portId, json, ports, buffers) {
    const port = portTable.get(portId);
    if (!port || port._closed) return;
    enqueueOrDeliver(port, json, ports, buffers);
  }

  return {
    serialize,
    deserialize,
    pack,
    unpack,
    structuredClone,
    MessagePort,
    MessageChannel,
    deliverPortMessage,
    transferList,
    get portTable() { return portTable; },
    // A frame has one with the page it is in.
    sharePorts(table) { portTable = table; },
  };
};
