'use strict';

// What pages and workers reach the network with: FormData, streams, fetch, XMLHttpRequest
// and WebSocket. Both engines evaluate this; `env` is what differs between them.
//
// The browser does the fetching. A response comes as its head, then its body in parts, then
// its end; the page says of each part when it has used it, and only so much is on its way
// that it hasn't.
globalThis.__oxide_net = function (env) {
  const { O, EventTarget, Event, ProgressEvent, MessageEvent, DOMException, fire, handlers, later, files, Blob, File, URL, URLSearchParams, TextEncoder, TextDecoder, blobStore } = env;
  const { isBlob, toBytes, byteString } = files;
  const hide = (o, k, value) => Object.defineProperty(o, k, { value, writable: true, configurable: true });
  const tag = (C) => Object.defineProperty(C.prototype, Symbol.toStringTag, { value: C.name, configurable: true });
  const aborted = () => new DOMException('The operation was aborted.', 'AbortError');
  const wellFormed = (s) => String(s).toWellFormed();
  const encoder = new TextEncoder();
  const sameOrigin = (url) => { try { return new URL(url).origin === env.origin(); } catch (_) { return false; } };

  // ---------------------------------------------------------------- AbortSignal
  let mayMake = false;
  class AbortSignal extends EventTarget {
    constructor() {
      if (!mayMake) throw new TypeError('Illegal constructor');
      super();
      hide(this, '_state', { aborted: false, reason: undefined, first: [] });
    }
    get aborted() { return this._state.aborted; }
    get reason() { return this._state.reason; }
    throwIfAborted() { if (this.aborted) throw this.reason; }
    static abort(reason) { const s = newSignal(); abortSignal(s, reason); return s; }
    static timeout(ms) { const s = newSignal(); later(() => abortSignal(s, new DOMException('The operation timed out.', 'TimeoutError')), Number(ms) || 0); return s; }
    static any(signals) {
      const s = newSignal(), all = [...signals];
      const done = all.find((x) => x.aborted);
      if (done) { abortSignal(s, done.reason); return s; }
      for (const x of all) x._state.first.push(() => abortSignal(s, x.reason));
      return s;
    }
  }
  const newSignal = () => { mayMake = true; try { return new AbortSignal(); } finally { mayMake = false; } };
  function abortSignal(s, reason) {
    const st = s._state;
    if (st.aborted) return;
    st.aborted = true;
    st.reason = reason === undefined ? aborted() : reason;
    for (const f of st.first.splice(0)) f();
    fire(s, new Event('abort'));
  }
  // What the browser itself does when a signal says stop comes before the page's listeners.
  // Gives a way to take it back.
  function whenAborted(signal, f) {
    if (!signal || !signal._state) return () => {};
    const { first } = signal._state;
    first.push(f);
    return () => { const at = first.indexOf(f); if (at >= 0) first.splice(at, 1); };
  }
  handlers(AbortSignal.prototype, ['abort']);
  class AbortController {
    constructor() { hide(this, '_signal', newSignal()); }
    get signal() { return this._signal; }
    abort(reason) { abortSignal(this._signal, reason); }
  }

  // ---------------------------------------------------------------- forms
  const entryValue = (v, name) => (!isBlob(v) ? wellFormed(v) : name === undefined && v instanceof File ? v
    : files.fileOf(v._parts, name ?? v.name ?? 'blob', v.type, v.lastModified ?? Date.now()));
  class FormData {
    constructor(form, submitter) { Object.defineProperty(this, '_e', { value: form !== undefined && form !== null && env.entriesFor ? env.entriesFor(form, submitter || null) : [] }); }
    append(k, v, name) { this._e.push([wellFormed(k), entryValue(v, name)]); }
    set(k, v, name) {
      k = wellFormed(k);
      const at = this._e.findIndex((x) => x[0] === k);
      if (at < 0) { this.append(k, v, name); return; }
      this._e[at] = [k, entryValue(v, name)];
      for (let i = this._e.length - 1; i > at; i--) if (this._e[i][0] === k) this._e.splice(i, 1);
    }
    get(k) { const e = this._e.find((x) => x[0] === String(k)); return e ? e[1] : null; }
    getAll(k) { return this._e.filter((x) => x[0] === String(k)).map((x) => x[1]); }
    has(k) { return this._e.some((x) => x[0] === String(k)); }
    delete(k) { for (let i = this._e.length - 1; i >= 0; i--) if (this._e[i][0] === String(k)) this._e.splice(i, 1); }
    forEach(f, t) { for (const [k, v] of this._e) f.call(t, v, k, this); }
    entries() { return this._e.map((x) => [x[0], x[1]])[Symbol.iterator](); }
    keys() { return this._e.map((x) => x[0])[Symbol.iterator](); }
    values() { return this._e.map((x) => x[1])[Symbol.iterator](); }
    [Symbol.iterator]() { return this.entries(); }
  }
  // multipart/form-data (RFC 7578) as bytes.
  function multipart(entries) {
    const boundary = '----OxideFormBoundary' + Math.random().toString(36).slice(2) + Math.random().toString(36).slice(2);
    const esc = (s) => s.replace(/\n/g, '%0A').replace(/\r/g, '%0D').replace(/"/g, '%22');
    const lines = (s) => String(s).replace(/\r\n?|\n/g, '\r\n');
    const parts = [];
    for (const [k, v] of entries) {
      if (isBlob(v)) {
        parts.push(encoder.encode('--' + boundary + '\r\nContent-Disposition: form-data; name="' + esc(lines(k)) + '"; filename="' + esc(v.name) + '"\r\nContent-Type: ' + (v.type || 'application/octet-stream') + '\r\n\r\n'));
        parts.push(v, encoder.encode('\r\n'));
      } else {
        parts.push(encoder.encode('--' + boundary + '\r\nContent-Disposition: form-data; name="' + esc(lines(k)) + '"\r\n\r\n' + lines(v) + '\r\n'));
      }
    }
    parts.push(encoder.encode('--' + boundary + '--\r\n'));
    return { blob: new Blob(parts), type: 'multipart/form-data; boundary=' + boundary };
  }
  // The other way round.
  function parseMultipart(bytes, type) {
    const bad = () => new TypeError('The body could not be read as FormData.');
    const boundary = /;\s*boundary=(?:"([^"]*)"|([^;\s]*))/i.exec(type);
    if (!boundary) throw bad();
    const all = byteString(bytes), mark = '--' + (boundary[1] ?? boundary[2]);
    const text = (from, to) => O.decodeUtf8(bytes.subarray(from, to));
    const form = new FormData(), unesc = (s) => s.replace(/%0A/gi, '\n').replace(/%0D/gi, '\r').replace(/%22/g, '"');
    let at = all.indexOf(mark);
    if (at < 0) throw bad();
    for (;;) {
      at += mark.length;
      if (all.startsWith('--', at)) return form;
      const body = all.indexOf('\r\n\r\n', at), end = body < 0 ? -1 : all.indexOf('\r\n' + mark, body + 2);
      if (end < 0) throw bad();
      const head = text(at, body);
      const name = /content-disposition:[^\r\n]*[;\s]name="([^"]*)"/i.exec(head), file = /content-disposition:[^\r\n]*filename="([^"]*)"/i.exec(head);
      if (!name) throw bad();
      const from = Math.min(body + 4, end);
      if (file) {
        const kind = /content-type:[ \t]*([^\r\n]*)/i.exec(head);
        form.append(unesc(name[1]), new File([bytes.slice(from, end)], unesc(file[1]), { type: kind ? kind[1] : 'text/plain' }));
      } else form.append(unesc(name[1]), text(from, end));
      at = end + 2;
    }
  }

  // ---------------------------------------------------------------- streams
  // ReadableStream with default readers (WHATWG Streams): enough for `response.body`
  // readers and pages that build their own streams. Network bodies come in parts, as
  // the browser gets them.
  function rsState(s) { return s._s; }
  function rsClose(stream) {
    const st = rsState(stream);
    if (st.state !== 'readable') return;
    st.state = 'closed';
    const r = st.reader;
    if (r) {
      for (const p of r._reads.splice(0)) p.resolve({ value: undefined, done: true });
      r._closed.resolve();
    }
  }
  function rsError(stream, e) {
    const st = rsState(stream);
    if (st.state !== 'readable') return;
    st.state = 'errored'; st.error = e; st.queue.length = 0;
    const r = st.reader;
    if (r) {
      for (const p of r._reads.splice(0)) p.reject(e);
      r._closed.reject(e);
      r._closed.promise.catch(() => {});
    }
  }
  function rsPull(stream) {
    const st = rsState(stream);
    if (!st.started || st.state !== 'readable' || st.closeRequested) return;
    const wanted = (st.reader && st.reader._reads.length > 0) || st.controller.desiredSize > 0;
    if (!wanted || !st.source.pull) return;
    if (st.pulling) { st.pullAgain = true; return; }
    st.pulling = true;
    let p;
    try { p = Promise.resolve(st.source.pull.call(st.source, st.controller)); } catch (e) { p = Promise.reject(e); }
    p.then(() => { st.pulling = false; if (st.pullAgain) { st.pullAgain = false; rsPull(stream); } }, (e) => rsError(stream, e));
  }
  function rsCancel(stream, reason) {
    rsState(stream).disturbed = true;
    const st = rsState(stream);
    if (st.state === 'closed') return Promise.resolve();
    if (st.state === 'errored') return Promise.reject(st.error);
    st.queue.length = 0;
    rsClose(stream);
    try { return Promise.resolve(st.source.cancel ? st.source.cancel.call(st.source, reason) : undefined).then(() => undefined); } catch (e) { return Promise.reject(e); }
  }
  // Two of one. `apart`: the second gets copies, as for the bytes of a body.
  function tee(stream, apart) {
    const reader = stream.getReader(), ends = [null, null], gone = [false, false], why = [undefined, undefined];
    let cancelled;
    const both = new Promise((r) => { cancelled = r; });
    const each = (f) => ends.forEach((c, i) => { if (!gone[i]) try { f(c, i); } catch (_) { /* it is over */ } });
    const pull = () => reader.read().then(({ value, done }) => {
      if (done) { each((c) => c.close()); if (gone[0] !== gone[1]) cancelled(); return; }
      each((c, i) => c.enqueue(apart && i ? value.slice() : value));
    }, (e) => each((c) => c.error(e)));
    const branch = (i) => new ReadableStream({
      start(c) { ends[i] = c; },
      pull,
      cancel(reason) {
        gone[i] = true; why[i] = reason;
        if (gone[0] && gone[1]) cancelled(reader.cancel(why));
        return both;
      },
    }, { highWaterMark: apart ? 0 : 1 });
    return [branch(0), branch(1)];
  }
  class ReadableStreamDefaultController {
    constructor(stream, hwm) { Object.defineProperties(this, { _stream: { value: stream }, _hwm: { value: hwm } }); }
    get desiredSize() {
      const st = rsState(this._stream);
      if (st.state === 'errored') return null;
      if (st.state === 'closed') return 0;
      return this._hwm - st.queue.length;
    }
    enqueue(chunk) {
      const st = rsState(this._stream);
      if (st.state !== 'readable' || st.closeRequested) throw new TypeError('The stream is not in a state that permits enqueue.');
      const r = st.reader;
      if (r && r._reads.length) r._reads.shift().resolve({ value: chunk, done: false });
      else st.queue.push(chunk);
      rsPull(this._stream);
    }
    close() {
      const st = rsState(this._stream);
      if (st.state !== 'readable' || st.closeRequested) throw new TypeError('The stream is not in a state that permits close.');
      st.closeRequested = true;
      if (!st.queue.length) rsClose(this._stream);
    }
    error(e) { rsError(this._stream, e); }
  }
  class ReadableStreamDefaultReader {
    constructor(stream) {
      if (!(stream instanceof ReadableStream)) throw new TypeError('ReadableStreamDefaultReader needs a ReadableStream');
      const st = rsState(stream);
      if (st.reader) throw new TypeError('ReadableStream is locked to a reader.');
      let resolve, reject;
      const promise = new Promise((a, b) => { resolve = a; reject = b; });
      Object.defineProperties(this, { _stream: { value: stream, writable: true }, _reads: { value: [] }, _closed: { value: { promise, resolve, reject } } });
      st.reader = this;
      if (st.state === 'closed') resolve();
      else if (st.state === 'errored') { reject(st.error); promise.catch(() => {}); }
    }
    get closed() { return this._closed.promise; }
    read() {
      const stream = this._stream;
      if (!stream) return Promise.reject(new TypeError('This reader has been released.'));
      const st = rsState(stream);
      st.disturbed = true;
      if (st.queue.length) {
        const value = st.queue.shift();
        if (st.closeRequested && !st.queue.length) rsClose(stream);
        else rsPull(stream);
        return Promise.resolve({ value, done: false });
      }
      if (st.state === 'closed') return Promise.resolve({ value: undefined, done: true });
      if (st.state === 'errored') return Promise.reject(st.error);
      const p = new Promise((resolve, reject) => this._reads.push({ resolve, reject }));
      rsPull(stream);
      return p;
    }
    cancel(reason) { return this._stream ? rsCancel(this._stream, reason) : Promise.reject(new TypeError('This reader has been released.')); }
    releaseLock() {
      if (!this._stream) return;
      const e = new TypeError('The reader was released.');
      for (const p of this._reads.splice(0)) p.reject(e);
      const { state } = rsState(this._stream);
      rsState(this._stream).reader = null;
      this._stream = null;
      if (state === 'readable') this._closed.reject(e); else this._closed.promise = Promise.reject(e);
      this._closed.promise.catch(() => {});
    }
  }
  class ReadableStream {
    constructor(source = {}, strategy = {}) {
      const hwm = strategy.highWaterMark === undefined ? 1 : Number(strategy.highWaterMark);
      const st = { state: 'readable', queue: [], reader: null, source: source || {}, started: false, pulling: false, pullAgain: false, closeRequested: false, disturbed: false, error: undefined, controller: null };
      Object.defineProperty(this, '_s', { value: st });
      st.controller = new ReadableStreamDefaultController(this, hwm);
      let start;
      try { start = st.source.start ? st.source.start.call(st.source, st.controller) : undefined; } catch (e) { rsError(this, e); throw e; }
      Promise.resolve(start).then(() => { st.started = true; rsPull(this); }, (e) => rsError(this, e));
    }
    get locked() { return !!rsState(this).reader; }
    getReader(opts) {
      if (opts && opts.mode !== undefined && opts.mode !== 'default') throw new TypeError('Only default readers are supported.');
      return new ReadableStreamDefaultReader(this);
    }
    cancel(reason) { return this.locked ? Promise.reject(new TypeError('ReadableStream is locked.')) : rsCancel(this, reason); }
    tee() { return tee(this, false); }
    async pipeTo(dest, opts = {}) {
      const { signal } = opts;
      const reader = this.getReader(), writer = dest.getWriter();
      let stop;
      const stopped = new Promise((_, no) => { stop = no; });
      stopped.catch(() => {});
      const undo = whenAborted(signal, () => stop(signal.reason));
      let reading = true;
      try {
        if (signal && signal.aborted) throw signal.reason;
        for (;;) {
          reading = true;
          const { value, done } = await Promise.race([reader.read(), stopped]);
          if (done) break;
          reading = false;
          await writer.write(value);
        }
        if (!opts.preventClose) await writer.close();
      } catch (e) {
        const off = signal && signal.aborted;
        if ((off || reading) && !opts.preventAbort) await writer.abort(e).catch(() => {});
        if ((off || !reading) && !opts.preventCancel) await reader.cancel(e).catch(() => {});
        throw e;
      } finally { undo(); reader.releaseLock(); writer.releaseLock(); }
    }
    pipeThrough(pair, opts) { this.pipeTo(pair.writable, opts).catch(() => {}); return pair.readable; }
    values(opts = {}) {
      const reader = this.getReader();
      return {
        next: () => reader.read().then((r) => { if (r.done) reader.releaseLock(); return r; }, (e) => { reader.releaseLock(); throw e; }),
        return: (v) => { if (!opts.preventCancel) reader.cancel(v); reader.releaseLock(); return Promise.resolve({ value: v, done: true }); },
        [Symbol.asyncIterator]() { return this; },
      };
    }
    [Symbol.asyncIterator](opts) { return this.values(opts); }
    static from(iterable) {
      const it = iterable[Symbol.asyncIterator] ? iterable[Symbol.asyncIterator]() : iterable[Symbol.iterator]();
      return new ReadableStream({
        async pull(c) { const { value, done } = await it.next(); if (done) c.close(); else c.enqueue(value); },
        cancel(r) { if (it.return) it.return(r); },
      });
    }
  }
  // Writable side, for pipeTo targets pages create.
  class WritableStreamDefaultWriter {
    constructor(stream) { Object.defineProperty(this, '_stream', { value: stream, writable: true }); stream._locked = true; }
    get ready() { return Promise.resolve(); }
    get closed() { return this._stream._closed; }
    get desiredSize() { return 1; }
    write(chunk) { const s = this._stream; return Promise.resolve(s._sink.write ? s._sink.write.call(s._sink, chunk, s._controller) : undefined); }
    close() { const s = this._stream; return Promise.resolve(s._sink.close ? s._sink.close.call(s._sink) : undefined).then(() => s._resolveClosed()); }
    abort(r) { const s = this._stream; return Promise.resolve(s._sink.abort ? s._sink.abort.call(s._sink, r) : undefined); }
    releaseLock() { if (this._stream) { this._stream._locked = false; this._stream = null; } }
  }
  class WritableStream {
    constructor(sink = {}) {
      let resolveClosed;
      const closed = new Promise((r) => { resolveClosed = r; });
      Object.defineProperties(this, { _sink: { value: sink }, _locked: { value: false, writable: true }, _closed: { value: closed }, _resolveClosed: { value: resolveClosed }, _controller: { value: { error() {}, signal: new AbortController().signal } } });
      if (sink.start) sink.start.call(sink, this._controller);
    }
    get locked() { return this._locked; }
    getWriter() { if (this._locked) throw new TypeError('WritableStream is locked.'); return new WritableStreamDefaultWriter(this); }
    close() { return this.getWriter().close(); }
    abort(r) { return this.getWriter().abort(r); }
  }
  class TransformStream {
    constructor(t = {}) {
      let rc;
      const readable = new ReadableStream({ start(c) { rc = c; } });
      const controller = { enqueue: (c) => rc.enqueue(c), error: (e) => rc.error(e), terminate: () => rc.close(), get desiredSize() { return rc.desiredSize; } };
      if (t.start) t.start(controller);
      // Whatever goes wrong here goes wrong for the reader too.
      const failing = (work) => async (...args) => { try { return await work(...args); } catch (e) { rc.error(e); throw e; } };
      const writable = new WritableStream({
        write: failing((chunk) => (t.transform ? t.transform(chunk, controller) : controller.enqueue(chunk))),
        close: failing(async () => { if (t.flush) await t.flush(controller); rc.close(); }),
        abort: (reason) => rc.error(reason),
      });
      Object.defineProperties(this, { readable: { value: readable }, writable: { value: writable } });
    }
  }
  // Text to and from UTF-8 (and for reading, other encodings) as it streams by.
  class TextDecoderStream {
    constructor(label, opts) {
      const d = new TextDecoder(label, opts);
      const pass = (c, text) => { if (text) c.enqueue(text); };
      const s = new TransformStream({ transform: (b, c) => pass(c, d.decode(b, { stream: true })), flush: (c) => pass(c, d.decode()) });
      Object.defineProperties(this, { _decoder: { value: d }, readable: { value: s.readable }, writable: { value: s.writable } });
    }
    get encoding() { return this._decoder.encoding; }
    get fatal() { return this._decoder.fatal; }
    get ignoreBOM() { return this._decoder.ignoreBOM; }
  }
  class TextEncoderStream {
    constructor() {
      const e = new TextEncoder();
      let high = ''; // half of a character cut in two between chunks
      const s = new TransformStream({
        transform(text, c) {
          const all = high + String(text);
          high = /[\ud800-\udbff]$/.test(all) ? all.slice(-1) : '';
          if (all.length > high.length) c.enqueue(e.encode(high ? all.slice(0, -1) : all));
        },
        flush(c) { if (high) c.enqueue(e.encode(high)); },
      });
      Object.defineProperties(this, { readable: { value: s.readable }, writable: { value: s.writable } });
    }
    get encoding() { return 'utf-8'; }
  }
  Blob.prototype.stream = function () { return blobStream(this); };
  function blobStream(blob) {
    let it;
    return new ReadableStream({
      pull(c) {
        it ??= files.pieces(blob);
        const { value, done } = it.next();
        if (done) c.close(); else c.enqueue(value.slice());
      },
    }, { highWaterMark: 0 });
  }

  // ---------------------------------------------------------------- headers
  const TOKEN = /^[!#$%&'*+\-.^_`|~0-9A-Za-z]+$/;
  const forbidden = new Set(['accept-charset', 'accept-encoding', 'access-control-request-headers', 'access-control-request-method', 'connection', 'content-length',
    'cookie', 'cookie2', 'date', 'dnt', 'expect', 'host', 'keep-alive', 'origin', 'referer', 'set-cookie', 'te', 'trailer', 'transfer-encoding', 'upgrade', 'via']);
  const isForbidden = (k) => forbidden.has(k) || k.startsWith('proxy-') || k.startsWith('sec-');
  const headerName = (k) => { k = String(k); if (!TOKEN.test(k)) throw new TypeError(`Invalid name: '${k}'.`); return k.toLowerCase(); };
  const headerValue = (v) => {
    v = String(v).replace(/^[\t\n\r ]+|[\t\n\r ]+$/g, '');
    if (/[\0\n\r]|[^\0-\xff]/.test(v)) throw new TypeError('Invalid value.');
    return v;
  };
  class Headers {
    constructor(init) {
      hide(this, '_h', new Map()); // name -> its values
      hide(this, '_guard', '');
      if (init !== undefined) fillHeaders(this, init);
    }
    get(k) { const v = this._h.get(headerName(k)); return v ? v.join(', ') : null; }
    has(k) { return this._h.has(headerName(k)); }
    set(k, v) { k = headerName(k); v = headerValue(v); if (mayChange(this, k)) this._h.set(k, [v]); }
    append(k, v) { k = headerName(k); v = headerValue(v); if (mayChange(this, k)) addHeader(this, k, v); }
    delete(k) { k = headerName(k); if (mayChange(this, k)) this._h.delete(k); }
    forEach(f, t) { for (const [k, v] of this) f.call(t, v, k, this); }
    *entries() {
      // (What a page adds meanwhile is there, if its name comes later.)
      const done = new Set();
      for (;;) {
        const k = [...this._h.keys()].sort().find((n) => !done.has(n));
        if (k === undefined) return;
        done.add(k);
        const v = this._h.get(k);
        if (k === 'set-cookie') for (const one of v) yield [k, one]; else yield [k, v.join(', ')];
      }
    }
    *keys() { for (const e of this.entries()) yield e[0]; }
    *values() { for (const e of this.entries()) yield e[1]; }
    getSetCookie() { return [...(this._h.get('set-cookie') || [])]; }
    [Symbol.iterator]() { return this.entries(); }
  }
  const addHeader = (h, k, v) => { const old = h._h.get(k); if (old) old.push(v); else h._h.set(k, [v]); };
  function mayChange(h, k) {
    if (h._guard === 'immutable') throw new TypeError('Headers are immutable.');
    return !(h._guard === 'request' && isForbidden(k)) && !(h._guard === 'response' && (k === 'set-cookie' || k === 'set-cookie2'));
  }
  function fillHeaders(h, init) {
    if (typeof init !== 'object' && typeof init !== 'function' || init === null) throw new TypeError('The headers are neither a sequence nor a record.');
    if (typeof init[Symbol.iterator] === 'function') {
      for (const e of init) {
        const pair = Array.from(e);
        if (pair.length !== 2) throw new TypeError('A header is not a pair of name and value.');
        h.append(pair[0], pair[1]);
      }
    } else for (const k of Reflect.ownKeys(init)) if (Object.getOwnPropertyDescriptor(init, k)?.enumerable) h.append(k, init[k]);
  }

  // ---------------------------------------------------------------- bodies
  // What comes from the network, as it comes.
  class Incoming {
    constructor(id) { Object.assign(this, { id, chunks: [], ended: false, error: null, wake: null, stop: null }); }
    push(bytes) { this.chunks.push(bytes); this.tell(); }
    end(error) { this.ended = true; this.error = error; this.stop?.(); if (error) this.chunks = []; this.tell(); }
    tell() { const w = this.wake; this.wake = null; if (w) w(); }
    // The next part; `null` after the last.
    async next() {
      while (!this.chunks.length && !this.ended) await new Promise((r) => { this.wake = r; });
      if (this.error) throw this.error;
      const c = this.chunks.shift();
      if (!c) return null;
      if (!this.ended) O.fetchTook(this.id, c.length);
      return c;
    }
    async all() {
      const parts = [];
      for (let c; (c = await this.next()) !== null;) parts.push(c);
      return joined(parts);
    }
    cancel() { if (!this.ended) { pending.delete(this.id); O.fetchAbort(this.id); this.end(null); } this.chunks = []; }
  }
  function joined(parts) {
    if (parts.length === 1 && parts[0].byteLength === parts[0].buffer.byteLength) return parts[0];
    const out = new Uint8Array(parts.reduce((n, p) => n + p.length, 0));
    let at = 0;
    for (const p of parts) { out.set(p, at); at += p.length; }
    return out;
  }
  // Fetch's "extract a body": where it comes from (`text`, `bytes`, `blob`, `stream`; from
  // the network, `net`), and its type.
  function extractBody(body) {
    if (body === undefined || body === null) return null;
    if (body instanceof ReadableStream) {
      if (body.locked || rsState(body).disturbed) throw new TypeError('The stream is locked or has been read.');
      return { stream: body, type: null };
    }
    if (body instanceof URLSearchParams) return { text: body.toString(), type: 'application/x-www-form-urlencoded;charset=UTF-8' };
    if (body instanceof FormData) return multipart(body._e);
    if (isBlob(body)) return { blob: body, type: body.type || null };
    const b = typeof body === 'string' ? null : toBytes(body);
    if (b) return { bytes: b.slice(), type: null };
    return { text: wellFormed(body), type: 'text/plain;charset=UTF-8' };
  }
  const states = new WeakMap(); // Request or Response -> what it is
  const of = (o) => { const s = states.get(o); if (!s) throw new TypeError('Illegal invocation'); return s; };
  const isUsed = (b) => !!b && (b.used || (!!b.stream && rsState(b.stream).disturbed));
  const unusable = (b) => isUsed(b) || (!!b && !!b.stream && b.stream.locked);
  function bodyStream(b) {
    if (b.stream) return b.stream;
    if (b.blob) b.stream = blobStream(b.blob);
    else if (b.net) {
      const net = b.net;
      b.stream = new ReadableStream({
        async pull(c) { const part = await net.next(); if (part) c.enqueue(part); else c.close(); },
        cancel() { net.cancel(); },
      }, { highWaterMark: 0 });
    } else {
      const bytes = b.bytes ?? encoder.encode(b.text);
      b.stream = new ReadableStream({ pull(c) { if (bytes.length) c.enqueue(bytes.slice()); c.close(); } }, { highWaterMark: 0 });
    }
    // (What was read as a whole stays locked.)
    if (b.used) { rsState(b.stream).disturbed = true; b.stream.getReader(); }
    return b.stream;
  }
  async function readStream(stream) {
    const r = stream.getReader(), parts = [];
    for (;;) {
      const { value, done } = await r.read();
      if (done) return joined(parts);
      if (!(value instanceof Uint8Array)) { const e = new TypeError('A part of the stream is not a Uint8Array.'); r.cancel(e).catch(() => {}); throw e; }
      parts.push(value);
    }
  }
  // All of a body, for once.
  async function take(b) {
    if (unusable(b)) throw new TypeError('Body has already been consumed.');
    if (!b) return new Uint8Array();
    if (b.stream) return readStream(b.stream);
    b.used = true;
    if (b.net) return b.net.all();
    if (b.blob) return b.blob.bytes();
    return b.bytes ? b.bytes.slice() : encoder.encode(b.text);
  }
  // The same body for two.
  function cloneBody(b) {
    if (!b) return null;
    if (!b.stream && !b.net) return { ...b };
    const [one, two] = tee(bodyStream(b), true);
    b.stream = one;
    return { stream: two, type: b.type };
  }
  const mimeOf = (o) => of(o).headers.get('content-type') || '';
  const Body = (Base) => class extends Base {
    get body() { const b = of(this).body; return b ? bodyStream(b) : null; }
    get bodyUsed() { return isUsed(of(this).body); }
    async bytes() { return take(of(this).body); }
    async arrayBuffer() { const b = await take(of(this).body); return b.byteLength === b.buffer.byteLength ? b.buffer : b.slice().buffer; }
    async text() {
      const { body } = of(this);
      if (body && body.text !== undefined && !body.stream && !unusable(body)) { body.used = true; return body.text.replace(/^\ufeff/, ''); }
      return O.decodeUtf8(await take(body));
    }
    async json() { return JSON.parse(await this.text()); }
    async blob() {
      const { body } = of(this);
      const type = mimeOf(this).toLowerCase();
      if (body && body.blob && !body.stream && !unusable(body)) { body.used = true; return files.blobOf(body.blob._parts, type); }
      return new Blob([await take(body)], { type });
    }
    async formData() {
      const type = mimeOf(this), bytes = await take(of(this).body);
      if (/^\s*multipart\/form-data/i.test(type)) return parseMultipart(bytes, type);
      if (!/^\s*application\/x-www-form-urlencoded/i.test(type)) throw new TypeError('The body could not be read as FormData.');
      const f = new FormData();
      for (const [k, v] of new URLSearchParams(O.decodeUtf8(bytes))) f.append(k, v);
      return f;
    }
  };

  const oneOf = (v, list, what) => { v = String(v); if (!list.includes(v)) throw new TypeError(`'${v}' is not a valid ${what}.`); return v; };
  class Request extends Body(Object) {
    constructor(input, init = {}) {
      super();
      if (!arguments.length) throw new TypeError("Failed to construct 'Request': 1 argument required, but only 0 present.");
      init = init ?? {};
      const from = input instanceof Request ? of(input) : null;
      let url;
      if (from) ({ url } = from);
      else {
        let u;
        try { u = new URL(String(input), env.baseUrl()); } catch (_) { throw new TypeError(`Failed to parse URL from ${input}`); }
        if (u.username || u.password) throw new TypeError(`Request cannot be constructed from a URL that includes credentials: ${input}`);
        url = u.href;
      }
      const pick = (k, list, fallback) => (init[k] !== undefined ? oneOf(init[k], list, k) : from ? from[k] : fallback);
      if (init.window !== undefined && init.window !== null) throw new TypeError("'window' can only be null.");
      const mode = pick('mode', ['cors', 'no-cors', 'same-origin', 'navigate'], 'cors');
      if (init.mode !== undefined && mode === 'navigate') throw new TypeError("'navigate' is not a mode for pages.");
      let method = from ? from.method : 'GET';
      if (init.method !== undefined) {
        method = String(init.method);
        if (!TOKEN.test(method) || /^(connect|trace|track)$/i.test(method)) throw new TypeError(`'${method}' is not a valid HTTP method.`);
        if (/^(delete|get|head|options|post|put)$/i.test(method)) method = method.toUpperCase();
      }
      const st = {
        url, method, mode,
        credentials: pick('credentials', ['omit', 'same-origin', 'include'], 'same-origin'),
        cache: pick('cache', ['default', 'no-store', 'reload', 'no-cache', 'force-cache', 'only-if-cached'], 'default'),
        redirect: pick('redirect', ['follow', 'error', 'manual'], 'follow'),
        referrer: init.referrer !== undefined ? (init.referrer === '' ? '' : new URL(String(init.referrer), env.baseUrl()).href) : from ? from.referrer : 'about:client',
        referrerPolicy: pick('referrerPolicy', ['', 'no-referrer', 'no-referrer-when-downgrade', 'same-origin', 'origin', 'strict-origin', 'origin-when-cross-origin', 'strict-origin-when-cross-origin', 'unsafe-url'], ''),
        integrity: init.integrity !== undefined ? String(init.integrity) : from ? from.integrity : '',
        keepalive: init.keepalive !== undefined ? !!init.keepalive : from ? from.keepalive : false,
        headers: new Headers(), signal: newSignal(), body: null,
      };
      if (st.cache === 'only-if-cached' && mode !== 'same-origin') throw new TypeError("'only-if-cached' can be set only with 'same-origin' mode.");
      if (mode === 'no-cors' && !['GET', 'HEAD', 'POST'].includes(method)) throw new TypeError(`'${method}' is unsupported in no-cors mode.`);
      let signal = from ? from.signal : null;
      if (init.signal !== undefined) {
        signal = init.signal;
        if (signal !== null && !(signal instanceof AbortSignal)) throw new TypeError('The signal is not an AbortSignal.');
      }
      if (signal) { if (signal.aborted) abortSignal(st.signal, signal.reason); else st.unfollow = whenAborted(signal, () => abortSignal(st.signal, signal.reason)); }
      st.headers._guard = 'request';
      if (init.headers !== undefined) fillHeaders(st.headers, init.headers);
      else if (from) st.headers._h = new Map([...from.headers._h].map(([k, v]) => [k, [...v]]));
      const given = init.body !== undefined && init.body !== null;
      if ((given || (from && from.body)) && (method === 'GET' || method === 'HEAD')) throw new TypeError('Request with GET/HEAD method cannot have body.');
      if (given) {
        st.body = extractBody(init.body);
        if (st.body.stream && init.duplex !== 'half') throw new TypeError("The `duplex` member must be specified for a request with a streaming body.");
        if (st.body.type && !st.headers.has('content-type')) st.headers.append('content-type', st.body.type);
      } else if (from && from.body) {
        if (unusable(from.body)) throw new TypeError('Cannot construct a Request with a Request object that has already been used.');
        st.body = { ...from.body };
        from.body.used = true;
      }
      states.set(this, st);
    }
    get method() { return of(this).method; }
    get url() { return of(this).url; }
    get headers() { return of(this).headers; }
    get destination() { return ''; }
    get referrer() { return of(this).referrer; }
    get referrerPolicy() { return of(this).referrerPolicy; }
    get mode() { return of(this).mode; }
    get credentials() { return of(this).credentials; }
    get cache() { return of(this).cache; }
    get redirect() { return of(this).redirect; }
    get integrity() { return of(this).integrity; }
    get keepalive() { return of(this).keepalive; }
    get isReloadNavigation() { return false; }
    get isHistoryNavigation() { return false; }
    get signal() { return of(this).signal; }
    get duplex() { return 'half'; }
    clone() {
      const st = of(this);
      if (unusable(st.body)) throw new TypeError('Request body is already used.');
      const body = cloneBody(st.body), copy = new Request(st.url, { signal: st.signal });
      const headers = new Headers();
      headers._h = new Map([...st.headers._h].map(([k, v]) => [k, [...v]]));
      headers._guard = st.headers._guard;
      states.set(copy, { ...st, headers, body, signal: copy.signal });
      return copy;
    }
  }

  const nullBody = (status) => status === 101 || status === 103 || status === 204 || status === 205 || status === 304;
  class Response extends Body(Object) {
    constructor(body = null, init = {}) {
      super();
      init = init ?? {};
      const status = init.status === undefined ? 200 : Math.trunc(Number(init.status)) & 0xffff;
      if (status < 200 || status > 599) throw new RangeError(`The status provided (${status}) is outside the range [200, 599].`);
      const statusText = init.statusText === undefined ? '' : String(init.statusText);
      if (/[^\t\x20-\x7e\x80-\xff]/.test(statusText)) throw new TypeError('Invalid statusText');
      const st = { type: 'default', status, statusText, url: '', redirected: false, headers: new Headers(), body: null };
      st.headers._guard = 'response';
      if (init.headers !== undefined) fillHeaders(st.headers, init.headers);
      if (body !== null && body !== undefined) {
        if (nullBody(status)) throw new TypeError('Response with null body status cannot have body');
        st.body = extractBody(body);
        if (st.body.type && !st.headers.has('content-type')) st.headers.append('content-type', st.body.type);
      }
      states.set(this, st);
    }
    get type() { return of(this).type; }
    get url() { return of(this).url; }
    get redirected() { return of(this).redirected; }
    get status() { return of(this).status; }
    get ok() { const { status } = of(this); return status >= 200 && status < 300; }
    get statusText() { return of(this).statusText; }
    get headers() { return of(this).headers; }
    clone() {
      const st = of(this);
      if (unusable(st.body)) throw new TypeError('Response body is already used');
      const headers = new Headers();
      headers._h = new Map([...st.headers._h].map(([k, v]) => [k, [...v]]));
      headers._guard = st.headers._guard;
      return makeResponse({ ...st, headers, body: cloneBody(st.body) });
    }
    static json(data, init = {}) {
      const text = JSON.stringify(data);
      if (text === undefined) throw new TypeError('The data is not JSON serializable.');
      const r = new Response(text, init), given = new Headers(init?.headers ?? undefined);
      if (!given.has('content-type')) of(r).headers.set('content-type', 'application/json');
      return r;
    }
    static error() { return makeResponse({ type: 'error', status: 0 }); }
    static redirect(url, status = 302) {
      const to = new URL(String(url), env.baseUrl()).href;
      if (![301, 302, 303, 307, 308].includes(status)) throw new RangeError('Invalid status code');
      const r = makeResponse({ type: 'default', status });
      addHeader(of(r).headers, 'location', to);
      return r;
    }
  }
  function makeResponse(st) {
    const r = new Response();
    const headers = st.headers || new Headers();
    if (!st.headers) headers._guard = 'immutable';
    states.set(r, { statusText: '', url: '', redirected: false, body: null, ...st, headers });
    return r;
  }

  // ---------------------------------------------------------------- fetch
  const pending = new Map(); // id -> { url, head, fail, incoming }
  // How a body crosses to the browser: text, a string of bytes, or that and where the files go in it.
  function bodyWire(b) {
    if (!b) return [null, false, null];
    if (b.blob) { const w = files.wire(b.blob); return [w.text, true, w.layout]; }
    return b.bytes ? [byteString(b.bytes), true, null] : [b.text, false, null];
  }
  const flat = (headers) => { const out = []; for (const [k, v] of headers) out.push(k, v); return out; };
  // Sends a request; `on.head({status, statusText, url, headers}, incoming)` or `on.fail(error)`
  // follows. Gives a way to stop it.
  function send(st, body, on) {
    const id = O.fetch(st.url, st.method, flat(st.headers), st.mode, st.credentials, ...bodyWire(body), st.redirect, st.cache);
    const incoming = new Incoming(id);
    pending.set(id, { on, incoming });
    return (why) => {
      if (!pending.delete(id)) return;
      O.fetchAbort(id);
      if (incoming.begun) incoming.end(why); else on.fail(why);
    };
  }
  const headOf = (status, statusText, url, list) => {
    const headers = new Headers();
    for (let i = 0; i + 1 < list.length; i += 2) addHeader(headers, list[i].toLowerCase(), list[i + 1]);
    headers._guard = 'immutable';
    return { status, statusText, url, headers };
  };
  function arrived(id, kind, a, b, c, d) {
    const p = pending.get(id);
    if (!p) return;
    if (kind === 'head') {
      p.incoming.begun = true;
      p.on.head(headOf(a, b, c, d), p.incoming);
    } else if (kind === 'data') {
      p.incoming.push(new Uint8Array(a));
      p.on.data?.();
    } else {
      pending.delete(id);
      const e = a === null ? null : new TypeError(p.incoming.begun ? 'network error' : 'Failed to fetch: ' + a);
      if (p.incoming.begun) { p.incoming.end(e); p.on.data?.(); } else p.on.fail(e || new TypeError('Failed to fetch'));
    }
  }
  const bare = (url) => url.split('#')[0];
  function responseFor(st, head, body) {
    if (head.status === 0) return makeResponse({ type: st.redirect === 'manual' && st.mode !== 'no-cors' ? 'opaqueredirect' : 'opaque', status: 0, url: head.url });
    const own = sameOrigin(st.url) || st.url.startsWith('data:') || st.url.startsWith('blob:');
    return makeResponse({ ...head, url: bare(head.url), type: own && (sameOrigin(head.url) || !/^https?:/.test(head.url)) ? 'basic' : 'cors', redirected: bare(head.url) !== bare(st.url),
      body: nullBody(head.status) || st.method === 'HEAD' ? null : body });
  }
  function startFetch(input, init) {
    let st;
    try { st = of(new Request(input, init)); } catch (e) { return Promise.reject(e); }
    return fetchRequest(st);
  }
  function fetchRequest(st) {
    return new Promise((resolve, reject) => {
      const { signal } = st;
      if (signal.aborted) { reject(signal.reason); return; }
      if (st.url.startsWith('blob:')) {
        const b = st.method === 'GET' ? blobStore.get(bare(st.url)) : null;
        if (!isBlob(b)) { reject(new TypeError('Failed to fetch')); return; }
        const headers = new Headers({ 'content-type': b.type, 'content-length': String(b.size) });
        headers._guard = 'immutable';
        resolve(makeResponse({ type: 'basic', status: 200, statusText: 'OK', url: st.url, headers, body: { blob: b, type: b.type } }));
        return;
      }
      let stop = null, over = false;
      const off = whenAborted(signal, () => { over = true; if (stop) stop(signal.reason); else reject(signal.reason); });
      const undo = () => { off(); st.unfollow?.(); };
      const go = (body) => {
        if (over) return;
        stop = send(st, body, {
          head(head, net) {
            net.stop = undo;
            resolve(responseFor(st, head, { net, type: null }));
          },
          fail(e) { undo(); reject(e); },
        });
      };
      const { body } = st;
      if (body && unusable(body)) { reject(new TypeError('Body has already been consumed.')); return; }
      if (body && body.stream) { readStream(body.stream).then((bytes) => go({ bytes }), reject); return; }
      if (body) body.used = true;
      go(body);
    });
  }
  const fetch = function fetch(input, init) { return arguments.length ? startFetch(input, init) : Promise.reject(new TypeError("Failed to execute 'fetch': 1 argument required, but only 0 present.")); };

  // ---------------------------------------------------------------- XMLHttpRequest
  const xhrEvents = ['loadstart', 'progress', 'abort', 'error', 'load', 'timeout', 'loadend'];
  class XMLHttpRequestEventTarget extends EventTarget {}
  handlers(XMLHttpRequestEventTarget.prototype, xhrEvents);
  class XMLHttpRequestUpload extends XMLHttpRequestEventTarget {}
  const invalid = (m) => new DOMException(m, 'InvalidStateError');
  const responseTypes = ['', 'arraybuffer', 'blob', 'document', 'json', 'text'];
  class XMLHttpRequest extends XMLHttpRequestEventTarget {
    constructor() {
      super();
      hide(this, '_x', { state: 0, sent: false, type: '', timeout: 0, credentials: false, mime: null, upload: new XMLHttpRequestUpload(), headers: new Headers(), head: null, parts: [], size: 0, stop: null, run: 0 });
    }
    get readyState() { return this._x.state; }
    get status() { return this._x.head ? this._x.head.status : 0; }
    get statusText() { return this._x.head ? this._x.head.statusText : ''; }
    get responseURL() { return this._x.head ? bare(this._x.head.url) : ''; }
    get upload() { return this._x.upload; }
    get timeout() { return this._x.timeout; }
    set timeout(v) { const x = this._x; x.timeout = Math.max(Number(v) || 0, 0); if (x.sent && !x.sync) xhrClock(this); }
    get withCredentials() { return this._x.credentials; }
    set withCredentials(v) { const x = this._x; if (x.state > 1 || x.sent) throw invalid('The request has been sent.'); x.credentials = !!v; }
    get responseType() { return this._x.type; }
    set responseType(v) {
      if (this._x.state >= 3) throw invalid("The response type cannot be set if the object's state is LOADING or DONE.");
      v = String(v);
      if (responseTypes.includes(v) && !(v === 'document' && !env.parseDocument)) this._x.type = v;
    }
    open(method, url, async = true, user, password) {
      if (arguments.length < 2) throw new TypeError(`Failed to execute 'open' on 'XMLHttpRequest': 2 arguments required, but only ${arguments.length} present.`);
      method = String(method);
      if (!TOKEN.test(method)) throw new DOMException(`'${method}' is not a valid HTTP method.`, 'SyntaxError');
      if (/^(connect|trace|track)$/i.test(method)) throw new DOMException(`'${method}' HTTP method is unsupported.`, 'SecurityError');
      if (/^(delete|get|head|options|post|put)$/i.test(method)) method = method.toUpperCase();
      let u;
      try { u = new URL(String(url), env.baseUrl()); } catch (_) { throw new DOMException(`Failed to execute 'open' on 'XMLHttpRequest': Invalid URL`, 'SyntaxError'); }
      if (user !== undefined && user !== null) { u.username = user; u.password = password ?? ''; }
      const x = this._x, headers = new Headers();
      xhrStop(x);
      headers._guard = 'request';
      const was = x.state;
      Object.assign(x, { method, url: u.href, sync: async === false, headers, sent: false, head: null, parts: [], size: 0, state: 1, text: undefined, object: undefined, failed: false });
      if (was !== 1) xhrState(this, 1);
    }
    setRequestHeader(k, v) {
      const x = this._x;
      if (x.state !== 1 || x.sent) throw invalid("The object's state must be OPENED.");
      try { k = headerName(k); v = headerValue(v); } catch (_) { throw new DOMException(`'${k}' is not a valid HTTP header.`, 'SyntaxError'); }
      if (!isForbidden(k)) { const old = x.headers.get(k); x.headers.set(k, old === null ? v : old + ', ' + v); }
    }
    overrideMimeType(m) { if (this._x.state >= 3) throw invalid('The response is there already.'); this._x.mime = String(m); }
    getResponseHeader(k) { const { head } = this._x; try { return head ? head.headers.get(k) : null; } catch (_) { return null; } }
    getAllResponseHeaders() { const { head } = this._x; return head ? [...head.headers].map(([k, v]) => k + ': ' + v + '\r\n').join('') : ''; }
    abort() {
      const x = this._x;
      xhrStop(x);
      if ((x.state === 1 && x.sent) || x.state === 2 || x.state === 3) xhrFail(this, 'abort');
      if (x.state === 4) { x.state = 0; x.head = null; }
    }
    send(body) {
      const x = this._x;
      if (x.state !== 1 || x.sent) throw invalid("Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.");
      if (x.method === 'GET' || x.method === 'HEAD') body = null;
      if (body !== null && body !== undefined && env.isDocument?.(body)) body = env.serializeDocument(body);
      const b = extractBody(body);
      if (b && b.type && !x.headers.has('content-type')) x.headers.set('content-type', b.type);
      x.sent = true;
      const all = !b ? 0 : b.blob ? b.blob.size : (b.bytes ?? encoder.encode(b.text)).length;
      const st = { url: x.url, method: x.method, headers: x.headers, mode: 'cors', credentials: x.credentials ? 'include' : 'same-origin', redirect: 'follow', cache: 'default' };
      if (x.sync && O.fetchSync) {
        const r = x.url.startsWith('blob:') ? xhrBlob(x) : O.fetchSync(st.url, st.method, flat(st.headers), st.mode, st.credentials, ...bodyWire(b), st.redirect, st.cache, x.timeout);
        if (typeof r === 'string') {
          x.failed = true; x.state = 4;
          throw new DOMException(`Failed to execute 'send' on 'XMLHttpRequest': Failed to load '${x.url}'.`, r === 'timeout' ? 'TimeoutError' : 'NetworkError');
        }
        x.head = headOf(...r); x.parts = [r[4]]; x.size = r[4].length;
        xhrState(this, 4);
        xhrTell(this, 'load'); xhrTell(this, 'loadend');
        return;
      }
      const run = ++x.run, live = () => x.run === run;
      x.uploading = all > 0; x.all = all; x.started = Date.now();
      const sent = (types) => { for (const type of types) if (live()) fire(x.upload, new ProgressEvent(type, { lengthComputable: true, loaded: type === 'loadstart' ? 0 : all, total: all })); };
      xhrTell(this, 'loadstart');
      if (all && live()) sent(['loadstart']);
      if (!live()) return;
      xhrClock(this);
      if (x.url.startsWith('blob:')) {
        const r = xhrBlob(x);
        later(() => {
          if (!live()) return;
          if (typeof r === 'string') { xhrFail(this, 'error'); return; }
          x.head = headOf(...r); x.parts = [r[4]]; x.size = r[4].length;
          xhrState(this, 2); if (live()) xhrDone(this);
        }, 0);
        return;
      }
      let told = 0;
      x.stop = send(st, b, {
        head: (head, net) => {
          // (How far it is isn't known on the way, only when it is through.)
          if (all) sent(['progress', 'load', 'loadend']);
          x.uploading = false; x.net = net;
          if (!live()) return;
          x.head = head;
          xhrState(this, 2);
        },
        data: () => {
          if (!live()) return;
          const { net } = x;
          for (const c of net.chunks.splice(0)) {
            x.parts.push(c); x.size += c.length;
            if (!net.ended) O.fetchTook(net.id, c.length);
          }
          if (net.error) { xhrFail(this, 'error'); return; }
          if (net.ended) { x.stop = null; xhrDone(this); return; }
          if (x.state === 3 && Date.now() - told < 50) return;
          told = Date.now();
          x.text = undefined;
          xhrState(this, 3);
          if (live()) xhrTell(this, 'progress');
        },
        fail: () => { if (live()) xhrFail(this, 'error'); },
      });
    }
    get response() {
      const x = this._x;
      if (x.type === '' || x.type === 'text') return x.state < 3 ? '' : xhrText(x);
      if (x.state !== 4 || x.failed || !x.head) return null;
      if (x.object === undefined) x.object = xhrObject(x);
      return x.object;
    }
    get responseText() {
      const x = this._x;
      if (x.type !== '' && x.type !== 'text') throw invalid(`Failed to read the 'responseText' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'text' (was '${x.type}').`);
      return x.state < 3 ? '' : xhrText(x);
    }
    get responseXML() {
      const x = this._x;
      if (x.type !== '' && x.type !== 'document') throw invalid(`Failed to read the 'responseXML' property from 'XMLHttpRequest': The value is only accessible if the object's 'responseType' is '' or 'document' (was '${x.type}').`);
      if (x.state !== 4 || x.failed || !x.head || !env.parseDocument) return null;
      if (x.object === undefined) x.object = xhrObject(x);
      return x.object;
    }
  }
  if (!env.parseDocument) delete XMLHttpRequest.prototype.responseXML;
  handlers(XMLHttpRequest.prototype, ['readystatechange']);
  for (const o of [XMLHttpRequest, XMLHttpRequest.prototype]) ['UNSENT', 'OPENED', 'HEADERS_RECEIVED', 'LOADING', 'DONE'].forEach((k, value) => Object.defineProperty(o, k, { value, enumerable: true }));
  function xhrBlob(x) {
    const b = x.method === 'GET' ? blobStore.get(bare(x.url)) : null;
    return isBlob(b) ? [200, 'OK', x.url, ['content-type', b.type, 'content-length', String(b.size)], b._bytes.slice()] : 'no such object';
  }
  function xhrState(xhr, state) { xhr._x.state = state; fire(xhr, new Event('readystatechange')); }
  function xhrTell(xhr, type) {
    const x = xhr._x, coded = x.head && x.head.headers.has('content-encoding');
    const total = x.head && !coded ? Number(x.head.headers.get('content-length')) || 0 : 0;
    fire(xhr, new ProgressEvent(type, x.head ? { loaded: x.size, total, lengthComputable: total > 0 } : {}));
  }
  function xhrStop(x) {
    x.run++;
    const { stop } = x;
    x.stop = null;
    if (stop) stop(aborted());
  }
  function xhrFail(xhr, type) {
    const x = xhr._x;
    xhrStop(x);
    Object.assign(x, { sent: false, head: null, parts: [], size: 0, text: undefined, failed: true });
    const { run } = x;
    xhrState(xhr, 4);
    if (x.uploading) { x.uploading = false; for (const t of [type, 'loadend']) fire(x.upload, new ProgressEvent(t)); }
    if (x.run !== run) return;
    xhrTell(xhr, type);
    if (x.run === run) xhrTell(xhr, 'loadend');
  }
  function xhrDone(xhr) {
    const x = xhr._x, { run } = x;
    x.text = undefined;
    const go = (f) => { if (x.run === run) f(); };
    if (x.size && x.state < 3) xhrState(xhr, 3);
    go(() => xhrTell(xhr, 'progress'));
    go(() => { x.sent = false; xhrState(xhr, 4); });
    go(() => xhrTell(xhr, 'load'));
    go(() => xhrTell(xhr, 'loadend'));
  }
  function xhrClock(xhr) {
    const x = xhr._x, { run, timeout } = x;
    if (timeout > 0) later(() => { if (x.run === run && x.timeout === timeout && x.state !== 4) xhrFail(xhr, 'timeout'); }, Math.max(x.started + timeout - Date.now(), 0));
  }
  const xhrBytes = (x) => { if (x.parts.length !== 1) x.parts = [joined(x.parts)]; return x.parts[0]; };
  const xhrMime = (x) => x.mime ?? x.head.headers.get('content-type') ?? 'text/xml';
  function xhrText(x) {
    if (!x.head) return '';
    if (x.text !== undefined) return x.text;
    const charset = /;\s*charset="?([^";\s]+)/i.exec(xhrMime(x));
    let decoder = null;
    if (charset && !/^utf-?8$/i.test(charset[1])) try { decoder = new TextDecoder(charset[1]); } catch (_) { /* unknown: UTF-8 */ }
    return (x.text = decoder ? decoder.decode(xhrBytes(x)) : O.decodeUtf8(xhrBytes(x)));
  }
  function xhrObject(x) {
    const bytes = xhrBytes(x);
    if (x.type === 'arraybuffer') return bytes.slice().buffer;
    if (x.type === 'blob') return new Blob([bytes], { type: x.mime ?? x.head.headers.get('content-type') ?? 'text/xml' });
    if (x.type === 'json') { try { return JSON.parse(O.decodeUtf8(bytes)); } catch (_) { return null; } }
    const type = xhrMime(x).split(';')[0].trim().toLowerCase(), html = type === 'text/html';
    if (html ? x.type !== 'document' : !/^(text|application)\/xml$|\+xml$/.test(type)) return null;
    return env.parseDocument(xhrText(x), html ? 'text/html' : 'application/xml');
  }

  // ---------------------------------------------------------------- WebSocket
  // The browser owns the socket; messages cross as strings and buffers.
  const sockets = new Map();
  class CloseEvent extends Event {
    constructor(t, i = {}) { super(t, i); this.wasClean = !!i.wasClean; this.code = i.code ?? 0; this.reason = i.reason ?? ''; }
  }
  class WebSocket extends EventTarget {
    constructor(url, protocols) {
      super();
      const bad = (m) => new DOMException(`Failed to construct 'WebSocket': ${m}`, 'SyntaxError');
      let u;
      try { u = new URL(String(url), env.baseUrl()); } catch (_) { throw bad(`The URL '${url}' is invalid.`); }
      if (u.protocol === 'http:') u.protocol = 'ws:';
      else if (u.protocol === 'https:') u.protocol = 'wss:';
      if (u.protocol !== 'ws:' && u.protocol !== 'wss:') throw bad(`The URL's scheme must be either 'http', 'https', 'ws', or 'wss'.`);
      if (u.hash) throw bad('The URL contains a fragment identifier.');
      const list = protocols === undefined ? [] : typeof protocols === 'string' ? [protocols] : Array.from(protocols, String);
      if (new Set(list).size !== list.length) throw bad('The subprotocol list contains a duplicate.');
      if (list.some((p) => !TOKEN.test(p))) throw bad('A subprotocol is invalid.');
      hide(this, '_w', { url: u.href, protocol: '', extensions: '', state: 0, waiting: 0, binary: 'blob', id: O.wsOpen(u.href, list) });
      sockets.set(this._w.id, this);
    }
    get url() { return this._w.url; }
    get protocol() { return this._w.protocol; }
    get extensions() { return this._w.extensions; }
    get readyState() { return this._w.state; }
    // What `send` was given and the network hasn't taken yet.
    get bufferedAmount() { return this._w.waiting; }
    get binaryType() { return this._w.binary; }
    set binaryType(v) { if (v === 'blob' || v === 'arraybuffer') this._w.binary = v; }
    send(data) {
      const w = this._w;
      if (!arguments.length) throw new TypeError("Failed to execute 'send' on 'WebSocket': 1 argument required, but only 0 present.");
      if (w.state === 0) throw invalid("Failed to execute 'send' on 'WebSocket': Still in CONNECTING state.");
      const b = typeof data === 'string' ? null : isBlob(data) ? data._bytes : toBytes(data);
      const text = b ? '' : wellFormed(data);
      // (After its end nothing leaves any more, and it stays that much.)
      w.waiting += b ? b.length : O.utf8Length(text);
      if (w.state === 1) O.wsSend(w.id, b ? new Uint8Array(b) : text);
    }
    close(code, reason) {
      const w = this._w;
      if (code !== undefined) code = Math.trunc(Number(code)) & 0xffff;
      if (code !== undefined && code !== 1000 && !(code >= 3000 && code <= 4999))
        throw new DOMException(`Failed to execute 'close' on 'WebSocket': The code must be either 1000, or between 3000 and 4999. ${code} is neither.`, 'InvalidAccessError');
      reason = reason === undefined ? '' : wellFormed(reason);
      if (O.utf8Length(reason) > 123) throw new DOMException("Failed to execute 'close' on 'WebSocket': The close reason must not be greater than 123 UTF-8 bytes.", 'SyntaxError');
      if (w.state >= 2) return;
      w.state = 2;
      O.wsClose(w.id, code === undefined ? -1 : code, reason);
    }
  }
  for (const o of [WebSocket, WebSocket.prototype]) ['CONNECTING', 'OPEN', 'CLOSING', 'CLOSED'].forEach((k, value) => Object.defineProperty(o, k, { value, enumerable: true }));
  handlers(WebSocket.prototype, ['open', 'message', 'error', 'close']);
  function socketEvent(id, kind, a, b, c, d) {
    const ws = sockets.get(id);
    if (!ws) return;
    const w = ws._w;
    if (kind === 'open') {
      if (w.state !== 0) return;
      Object.assign(w, { state: 1, protocol: a, extensions: b });
      fire(ws, new Event('open'));
    } else if (kind === 'message') {
      if (w.state !== 1) return;
      const data = typeof a === 'string' ? a : w.binary === 'arraybuffer' ? a : new Blob([a]);
      fire(ws, new MessageEvent('message', { data, origin: new URL(w.url).origin }));
    } else if (kind === 'sent') {
      w.waiting = Math.max(w.waiting - a, 0);
    } else if (kind === 'close') {
      sockets.delete(id);
      w.state = 3;
      if (d) fire(ws, new Event('error'));
      fire(ws, new CloseEvent('close', { wasClean: !!c, code: a, reason: b }));
    }
  }

  const globals = {
    AbortController, AbortSignal, FormData, Headers, Request, Response, fetch,
    ReadableStream, ReadableStreamDefaultReader, ReadableStreamDefaultController, WritableStream, WritableStreamDefaultWriter, TransformStream, TextDecoderStream, TextEncoderStream,
    XMLHttpRequest, XMLHttpRequestEventTarget, XMLHttpRequestUpload, WebSocket, CloseEvent,
  };
  for (const C of Object.values(globals)) if (C !== fetch) tag(C);
  const visible = (C, names) => { for (const n of names) Object.defineProperty(C.prototype, n, { enumerable: true }); };
  visible(Headers, ['append', 'delete', 'get', 'getSetCookie', 'has', 'set', 'forEach', 'entries', 'keys', 'values']);
  for (const C of [Request, Response, XMLHttpRequest, WebSocket, AbortSignal, AbortController])
    visible(C, Object.getOwnPropertyNames(C.prototype).filter((n) => n !== 'constructor'));
  return { globals, startFetch, multipart, bodyWire, arrived, socketEvent, makeResponse, stateOf: of, take, cloneBody, isUsed: unusable, abortSignal, fetchRequest };
};
