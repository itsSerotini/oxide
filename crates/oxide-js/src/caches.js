'use strict';

// The Cache API, for pages and workers: responses a site keeps by request. They are in a
// database like those of IndexedDB, of a kind that `indexedDB` doesn't show:
// - store 1, the caches: a number -> its name. Index 11 has the names.
// - store 2, their entries: a number -> the request and the head of the response, as JSON.
//   Index 21 has [cache, address without query], index 22 the cache.
// - store 3, the bodies, by the number of their entry.
globalThis.__oxide_caches = function (env) {
  const { O, DOMException, net, idb, TextEncoder } = env;
  const { Request, Response } = net.globals;
  const { stateOf } = net;
  const encoder = new TextEncoder();
  const toBytes = (v) => encoder.encode(JSON.stringify(v));
  const fromBytes = (b) => JSON.parse(O.decodeUtf8(b));
  const hide = (o, k, value) => Object.defineProperty(o, k, { value });
  const CACHES = 1, ENTRIES = 2, BODIES = 3, NAMES = 11, PLACES = 21, OWNERS = 22;

  let conn = null;
  async function open() {
    if (conn && !(await conn.then((c) => c.gone, () => true))) return conn;
    if (!env.mayStore()) throw new DOMException('Access to the Cache API is denied in this context.', 'SecurityError');
    conn = idb.plain(1, 'caches', (op) => {
      const none = JSON.stringify(null), path = JSON.stringify('-');
      for (const [id, name, auto] of [[CACHES, 'caches', true], [ENTRIES, 'entries', true], [BODIES, 'bodies', false]])
        op((tx, q) => O.idbCreateStore(tx, q, id, JSON.stringify(name), none, auto));
      for (const [store, id, name] of [[CACHES, NAMES, 'names'], [ENTRIES, PLACES, 'places'], [ENTRIES, OWNERS, 'owners']])
        op((tx, q) => O.idbCreateIndex(tx, q, store, id, JSON.stringify(name), path, id === NAMES, false));
    });
    return conn;
  }
  // Does `f` in a transaction.
  async function within(stores, write, f) {
    const tx = (await open()).begin(stores, write);
    let r;
    try { r = await f(tx); } catch (e) { tx.abort(); throw e; }
    await tx.commit();
    return r;
  }

  const only = (v) => idb.only(v);
  const bare = (url) => url.split('#')[0];
  const place = (url) => bare(url).split('?')[0];
  // What the page gives as a request.
  const toRequest = (r) => stateOf(r instanceof Request ? r : new Request(r));
  const list = (headers) => [...headers._h].flatMap(([k, all]) => all.map((v) => [k, v]));
  const valueOf = (pairs, name) => { const all = pairs.filter(([k]) => k === name).map(([, v]) => v); return all.length ? all.join(', ') : null; };
  const varies = (pairs) => (valueOf(pairs, 'vary') || '').split(',').map((s) => s.trim().toLowerCase()).filter(Boolean);

  function matches(request, entry, options) {
    if (options.ignoreSearch ? place(request.url) !== place(entry.url) : bare(request.url) !== bare(entry.url)) return false;
    return !!options.ignoreVary || varies(entry.headers).every((h) => h !== '*' && valueOf(entry.sent, h) === request.headers.get(h));
  }
  // The entries of a cache for a request (all of them without one), the oldest first.
  async function find(tx, cache, request, options) {
    if (request && request.method !== 'GET' && !options.ignoreMethod) return [];
    const found = await tx.scan(ENTRIES, request ? PLACES : OWNERS, only(request ? [cache, place(request.url)] : cache), true);
    return found.map((r) => ({ id: idb.fromKey(r.primary), entry: fromBytes(r.value) })).filter((r) => !request || matches(request, r.entry, options));
  }
  async function responseOf(tx, { id, entry }) {
    const { type, status, statusText, rurl, redirected } = entry;
    const headers = new (net.globals.Headers)();
    for (const [k, v] of entry.headers) headers.append(k, v);
    headers._guard = 'immutable';
    let body = null;
    if (entry.body) {
      const [r] = await tx.scan(BODIES, null, only(id), true, 1);
      body = { bytes: r ? r.value : new Uint8Array(), type: null };
    }
    return net.makeResponse({ type, status, statusText, url: rurl, redirected, headers, body });
  }
  async function remove(tx, ids) {
    for (const id of ids) { await tx.delete(ENTRIES, only(id)); await tx.delete(BODIES, only(id)); }
  }
  // Keeps these, instead of what there is for the same requests.
  function keep(cache, items) {
    return within([CACHES, ENTRIES, BODIES], true, async (tx) => {
      // (One that was deleted goes on for whoever has it, but keeps nothing more.)
      if (!(await tx.scan(CACHES, null, only(cache), false, 1)).length) return;
      for (const { request, response, body } of items) {
        await remove(tx, (await find(tx, cache, request, {})).map((r) => r.id));
        const entry = {
          url: request.url, sent: list(request.headers), type: response.type, status: response.status, statusText: response.statusText,
          rurl: response.url, redirected: response.redirected, headers: list(response.headers), body: body !== null,
        };
        const id = await tx.put(ENTRIES, null, toBytes(entry), [PLACES, OWNERS], [idb.toKey([cache, place(request.url)]), idb.toKey(cache)]);
        if (body) await tx.put(BODIES, idb.toKey(id), body);
      }
    });
  }
  const isWeb = (url) => /^https?:/.test(url);
  const starred = (st) => varies(list(st.headers)).includes('*');
  const need = (args, n) => { if (args.length < n) throw new TypeError(`${n} argument${n > 1 ? 's' : ''} required, but only ${args.length} present.`); };

  let making = false;
  const make = (C, ...args) => { making = true; try { return new C(...args); } finally { making = false; } };
  const mayBeMade = () => { if (!making) throw new TypeError('Illegal constructor'); };
  class Cache {
    constructor(id) { mayBeMade(); hide(this, '_id', id); }
    async match(request, options) {
      need(arguments, 1);
      const r = toRequest(request);
      return within([ENTRIES, BODIES], false, async (tx) => { const [f] = await find(tx, this._id, r, options ?? {}); return f && responseOf(tx, f); });
    }
    async matchAll(request, options) {
      const r = request === undefined ? null : toRequest(request);
      return within([ENTRIES, BODIES], false, async (tx) => {
        const out = [];
        for (const f of await find(tx, this._id, r, options ?? {})) out.push(await responseOf(tx, f));
        return out;
      });
    }
    async add(request) { need(arguments, 1); return this.addAll([request]); }
    async addAll(requests) {
      need(arguments, 1);
      const all = Array.from(requests, toRequest);
      for (const r of all) if (!isWeb(r.url) || r.method !== 'GET') throw new TypeError('Only GET requests over HTTP or HTTPS can be added.');
      const stop = [], items = await Promise.all(all.map(async (request) => {
        const copy = stateOf(new Request(request.url, { headers: request.headers, credentials: request.credentials, mode: request.mode, redirect: request.redirect, cache: request.cache, signal: request.signal }));
        stop.push(copy);
        const response = stateOf(await net.fetchRequest(copy));
        if (response.type === 'error' || !(response.status >= 200 && response.status < 300) || response.status === 206 || starred(response)) throw new TypeError('The response can\'t be added.');
        return { request, response, body: response.body && await net.take(response.body) };
      })).catch((e) => { for (const s of stop) net.abortSignal(s.signal); throw e; });
      const before = items.map((a) => ({ url: a.request.url, sent: list(a.request.headers), headers: list(a.response.headers) }));
      items.forEach((a, i) => {
        if (before.slice(0, i).some((was) => matches(a.request, was, {}))) throw new DOMException('Two of the requests are for the same.', 'InvalidStateError');
      });
      await keep(this._id, items);
    }
    async put(request, response) {
      need(arguments, 2);
      const r = toRequest(request);
      if (!isWeb(r.url) || r.method !== 'GET') throw new TypeError('Only responses to GET requests over HTTP or HTTPS can be kept.');
      if (!(response instanceof Response)) throw new TypeError('The value is not a Response.');
      const st = stateOf(response);
      if (st.status === 206) throw new TypeError('A partial response (status code 206) can\'t be kept.');
      if (starred(st)) throw new TypeError('The response has a Vary header that contains *.');
      if (net.isUsed(st.body)) throw new TypeError('The response\'s body has been used already.');
      await keep(this._id, [{ request: r, response: st, body: st.body && await net.take(st.body) }]);
    }
    async delete(request, options) {
      need(arguments, 1);
      const r = toRequest(request);
      return within([ENTRIES, BODIES], true, async (tx) => {
        const found = await find(tx, this._id, r, options ?? {});
        await remove(tx, found.map((f) => f.id));
        return found.length > 0;
      });
    }
    async keys(request, options) {
      const r = request === undefined ? null : toRequest(request);
      const found = await within([ENTRIES], false, (tx) => find(tx, this._id, r, options ?? {}));
      return found.map(({ entry }) => new Request(entry.url, { headers: entry.sent }));
    }
  }
  const byName = async (tx, name) => { const [r] = await tx.scan(CACHES, NAMES, only(name), false, 1); return r ? idb.fromKey(r.primary) : null; };
  class CacheStorage {
    constructor() { mayBeMade(); }
    async open(name) {
      need(arguments, 1);
      name = String(name);
      const id = await within([CACHES], true, async (tx) => (await byName(tx, name)) ?? tx.put(CACHES, null, toBytes(name), [NAMES], [idb.toKey(name)]));
      return make(Cache, id);
    }
    async has(name) { need(arguments, 1); name = String(name); return (await within([CACHES], false, (tx) => byName(tx, name))) !== null; }
    async delete(name) {
      need(arguments, 1);
      name = String(name);
      return within([CACHES, ENTRIES, BODIES], true, async (tx) => {
        const id = await byName(tx, name);
        if (id === null) return false;
        await remove(tx, (await tx.scan(ENTRIES, OWNERS, only(id), false)).map((r) => idb.fromKey(r.primary)));
        await tx.delete(CACHES, only(id));
        return true;
      });
    }
    async keys() { return within([CACHES], false, async (tx) => (await tx.scan(CACHES, null, null, true)).map((r) => fromBytes(r.value))); }
    async match(request, options) {
      need(arguments, 1);
      const r = toRequest(request), name = options?.cacheName;
      return within([CACHES, ENTRIES, BODIES], false, async (tx) => {
        const all = name === undefined ? (await tx.scan(CACHES, null, null, false)).map((c) => idb.fromKey(c.primary)) : [await byName(tx, String(name))];
        for (const id of all) {
          const [f] = id === null ? [] : await find(tx, id, r, options ?? {});
          if (f) return responseOf(tx, f);
        }
        return undefined;
      });
    }
  }
  const globals = { Cache, CacheStorage };
  for (const [name, C] of Object.entries(globals)) {
    Object.defineProperty(C.prototype, Symbol.toStringTag, { value: name, configurable: true });
    for (const n of Object.getOwnPropertyNames(C.prototype)) if (n !== 'constructor') Object.defineProperty(C.prototype, n, { enumerable: true });
  }
  return { globals, caches: make(CacheStorage) };
};
